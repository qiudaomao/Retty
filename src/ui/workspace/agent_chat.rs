use super::*;
use gpui::{
    ClipboardEntry, FontStyle, HighlightStyle, RenderImage, ScrollDelta, ScrollEvent, StyledText,
    UnderlineStyle,
};
use retty_core::agent_chat::{
    active_at_mention, classify_slash_command, extract_vt_screen_lines, filter_file_mentions,
    format_at_mention_replacement, format_compact_tokens, format_duration,
    resolve_quick_input_bytes, slash_commands_for_agent, AgentApprovalOption,
    AgentConversationSnapshot, AgentImageRef, AgentKind, AgentModelCatalog,
    AgentModelEffortVariant, AgentModelOption, AgentPendingApproval, AgentSessionCandidate,
    AgentTaskItem, AgentTaskStatus, AgentToolCall, AgentTurn, FileMentionCandidate, QuotaWindow,
    SlashCommandKind, SlashCommandSpec, TimelineBlock, ToolCategory, TranscriptTailCache,
};
use retty_core::state::host::FileAttachment;
use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::ops::Range;
use std::path::PathBuf;
use std::time::Instant;

const DEFAULT_VISIBLE_TURNS: usize = 20;
const LOAD_MORE_TURNS_STEP: usize = 16;
const MAX_MD_CACHE_ENTRIES: usize = 128;

fn hash_md_str(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    h.write(s.as_bytes());
    h.finish()
}

/// Returns `true` when a scroll event is horizontal-dominant or Shift-modified, so inner
/// horizontal scroll containers (tables, code blocks, image strips) consume it without
/// leaking vertical scroll/jitter or pausing `follow_latest` on the outer chat viewport.
fn should_consume_horizontal_scroll(ev: &ScrollEvent) -> bool {
    let (dx, dy) = match ev.delta {
        ScrollDelta::Lines(pt) => (pt.x, pt.y),
        ScrollDelta::Pixels(pt) => (f32::from(pt.x), f32::from(pt.y)),
    };
    ev.modifiers.shift || (dx != 0.0 && dx.abs() > dy.abs())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct InlineLinkSpan {
    range: Range<usize>,
    url: String,
}

#[derive(Clone)]
struct CachedStyledText {
    plain: String,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    links: Vec<InlineLinkSpan>,
}

#[derive(Clone)]
enum CachedMdBlock {
    Heading {
        level: u8,
        styled: CachedStyledText,
    },
    Paragraph(CachedStyledText),
    BulletList(Vec<CachedStyledText>),
    OrderedList(Vec<(usize, CachedStyledText)>),
    Quote(CachedStyledText),
    Rule,
    Code {
        language: String,
        code: String,
    },
    Image {
        alt: String,
        path: String,
    },
    Table {
        col_widths: Vec<f32>,
        total_w: f32,
        headers: Vec<CachedStyledText>,
        rows: Vec<Vec<CachedStyledText>>,
    },
}

#[derive(Clone)]
struct CachedMarkdownEntry {
    content_hash: u64,
    content_len: usize,
    theme_name: &'static str,
    theme_dark: bool,
    blocks: Arc<Vec<CachedMdBlock>>,
}

fn build_cached_markdown_blocks(markdown: &str, theme: Theme) -> Vec<CachedMdBlock> {
    let parse_styled = |input: &str| -> CachedStyledText {
        let (plain, highlights, links) = parse_inline_markdown(input, theme);
        CachedStyledText {
            plain,
            highlights,
            links,
        }
    };
    let blocks = parse_markdown_blocks(markdown);
    let mut out = Vec::with_capacity(blocks.len());
    for block in blocks {
        match block {
            MdBlock::Heading { level, text } => out.push(CachedMdBlock::Heading {
                level,
                styled: parse_styled(&text),
            }),
            MdBlock::Paragraph(text) => out.push(CachedMdBlock::Paragraph(parse_styled(&text))),
            MdBlock::BulletList(items) => out.push(CachedMdBlock::BulletList(
                items.iter().map(|s| parse_styled(s)).collect(),
            )),
            MdBlock::OrderedList(items) => out.push(CachedMdBlock::OrderedList(
                items
                    .into_iter()
                    .map(|(num, item)| (num, parse_styled(&item)))
                    .collect(),
            )),
            MdBlock::Quote(text) => out.push(CachedMdBlock::Quote(parse_styled(&text))),
            MdBlock::Rule => out.push(CachedMdBlock::Rule),
            MdBlock::Code { language, code } => out.push(CachedMdBlock::Code { language, code }),
            MdBlock::Image { alt, target } => {
                let path = retty_core::image_preview::extract_http_url(&target)
                    .or_else(|| retty_core::image_preview::decode_file_url_to_path(&target))
                    .unwrap_or(target);
                out.push(CachedMdBlock::Image { alt, path });
            }
            MdBlock::Table { headers, rows } => {
                let col_count = headers
                    .len()
                    .max(rows.iter().map(|r| r.len()).max().unwrap_or(0));
                if col_count == 0 {
                    continue;
                }
                let display_units = |s: &str| -> f32 {
                    s.chars()
                        .map(|c| if c.is_ascii() { 1.0_f32 } else { 1.65_f32 })
                        .sum()
                };
                let col_widths: Vec<f32> = (0..col_count)
                    .map(|ci| {
                        let mut max_units = headers
                            .get(ci)
                            .map(|s| display_units(s))
                            .unwrap_or(0.0);
                        for r in &rows {
                            if let Some(cell) = r.get(ci) {
                                max_units = max_units.max(display_units(cell));
                            }
                        }
                        (max_units * 7.8 + 24.0).clamp(88.0, 300.0)
                    })
                    .collect();
                let total_w: f32 = col_widths.iter().sum::<f32>() + 2.0;
                let parsed_headers: Vec<CachedStyledText> = (0..col_count)
                    .map(|ci| parse_styled(headers.get(ci).map(|s| s.as_str()).unwrap_or("")))
                    .collect();
                let parsed_rows: Vec<Vec<CachedStyledText>> = rows
                    .iter()
                    .map(|r| {
                        (0..col_count)
                            .map(|ci| parse_styled(r.get(ci).map(|s| s.as_str()).unwrap_or("")))
                            .collect()
                    })
                    .collect();
                out.push(CachedMdBlock::Table {
                    col_widths,
                    total_w,
                    headers: parsed_headers,
                    rows: parsed_rows,
                });
            }
        }
    }
    out
}

pub(super) fn render_compact_markdown(
    markdown: &str,
    t: Theme,
    font_family: SharedString,
) -> AnyElement {
    let styled_text = |input: &str| -> StyledText {
        let (plain, highlights, _links) = parse_inline_markdown(input, t);
        if highlights.is_empty() {
            StyledText::new(plain)
        } else {
            StyledText::new(plain).with_highlights(highlights)
        }
    };
    let blocks = parse_markdown_blocks(markdown);
    let mut root = div().w_full().min_w(px(0.0)).flex().flex_col().gap(px(5.0));

    for (idx, block) in blocks.into_iter().enumerate() {
        match block {
            MdBlock::Heading { level, text } => {
                let size = match level {
                    1 => 13.5,
                    2 => 12.5,
                    3 => 12.0,
                    _ => 11.5,
                };
                root = root.child(
                    div()
                        .w_full()
                        .pt(px(if idx == 0 { 0.0 } else { 3.0 }))
                        .text_size(px(size))
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(px(size + 5.0))
                        .text_color(rgb(t.text))
                        .child(styled_text(&text)),
                );
            }
            MdBlock::Paragraph(text) => {
                root = root.child(
                    div()
                        .w_full()
                        .text_size(px(11.5))
                        .line_height(px(17.5))
                        .text_color(rgb(t.text_dim))
                        .child(styled_text(&text)),
                );
            }
            MdBlock::BulletList(items) => {
                let mut list = div().w_full().flex().flex_col().gap(px(3.0));
                for item in items {
                    list = list.child(
                        div()
                            .w_full()
                            .flex()
                            .items_start()
                            .gap(px(6.0))
                            .pl(px(3.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(17.5))
                                    .text_color(rgb(t.text_faint))
                                    .child("•"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(11.5))
                                    .line_height(px(17.5))
                                    .text_color(rgb(t.text_dim))
                                    .child(styled_text(&item)),
                            ),
                    );
                }
                root = root.child(list);
            }
            MdBlock::OrderedList(items) => {
                let mut list = div().w_full().flex().flex_col().gap(px(3.0));
                for (num, item) in items {
                    list = list.child(
                        div()
                            .w_full()
                            .flex()
                            .items_start()
                            .gap(px(6.0))
                            .pl(px(2.0))
                            .child(
                                div()
                                    .min_w(px(15.0))
                                    .text_size(px(11.0))
                                    .line_height(px(17.5))
                                    .text_color(rgb(t.text_faint))
                                    .child(format!("{num}.")),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(11.5))
                                    .line_height(px(17.5))
                                    .text_color(rgb(t.text_dim))
                                    .child(styled_text(&item)),
                            ),
                    );
                }
                root = root.child(list);
            }
            MdBlock::Quote(text) => {
                root = root.child(
                    div()
                        .w_full()
                        .pl(px(8.0))
                        .py(px(2.0))
                        .border_l_2()
                        .border_color(rgb(t.accent))
                        .text_size(px(11.5))
                        .line_height(px(17.0))
                        .text_color(rgb(t.text_dim))
                        .child(styled_text(&text)),
                );
            }
            MdBlock::Rule => {
                root = root.child(
                    div()
                        .w_full()
                        .h(px(1.0))
                        .my(px(2.0))
                        .bg(rgb(t.border_subtle)),
                );
            }
            MdBlock::Code { language, code } => {
                let mut code_box = div()
                    .w_full()
                    .rounded(px(7.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border_subtle))
                    .overflow_hidden()
                    .flex()
                    .flex_col();
                if !language.is_empty() {
                    code_box = code_box.child(
                        div()
                            .px(px(8.0))
                            .py(px(3.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(t.text_faint))
                            .child(language),
                    );
                }
                code_box = code_box.child(
                    div()
                        .px(px(8.0))
                        .py(px(6.0))
                        .font_family(font_family.clone())
                        .text_size(px(10.5))
                        .line_height(px(15.5))
                        .text_color(rgb(t.text))
                        .child(code),
                );
                root = root.child(code_box);
            }
            MdBlock::Image { alt, target } => {
                let caption = if alt.trim().is_empty() {
                    retty_core::image_preview::display_filename(&target)
                } else {
                    alt
                };
                root = root.child(
                    div()
                        .w_full()
                        .text_size(px(11.0))
                        .text_color(rgb(t.accent))
                        .child(caption),
                );
            }
            MdBlock::Table { headers, rows } => {
                let col_count = headers
                    .len()
                    .max(rows.iter().map(|r| r.len()).max().unwrap_or(0));
                if col_count == 0 {
                    continue;
                }
                let mut tbl = div()
                    .w_full()
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(rgb(t.border_subtle))
                    .overflow_hidden()
                    .flex()
                    .flex_col();
                if !headers.is_empty() {
                    let mut hrow = div()
                        .w_full()
                        .flex()
                        .bg(rgb(t.sidebar_bg))
                        .border_b_1()
                        .border_color(rgb(t.border_subtle));
                    for ci in 0..col_count {
                        let cell = headers.get(ci).map(|s| s.as_str()).unwrap_or("");
                        hrow = hrow.child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .px(px(7.0))
                                .py(px(4.5))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(t.text))
                                .child(styled_text(cell)),
                        );
                    }
                    tbl = tbl.child(hrow);
                }
                for (ri, r) in rows.iter().enumerate() {
                    let mut drow = div().w_full().flex().when(ri + 1 < rows.len(), |el| {
                        el.border_b_1().border_color(rgb(t.border_subtle))
                    });
                    for ci in 0..col_count {
                        let cell = r.get(ci).map(|s| s.as_str()).unwrap_or("");
                        drow = drow.child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .px(px(7.0))
                                .py(px(4.0))
                                .text_size(px(11.0))
                                .text_color(rgb(t.text_dim))
                                .child(styled_text(cell)),
                        );
                    }
                    tbl = tbl.child(drow);
                }
                root = root.child(tbl);
            }
        }
    }

    root.into_any_element()
}

#[derive(Clone, Debug)]
pub(super) enum AgentChatPaneEvent {
    SwitchToTerminal {
        host_id: String,
        block_id: String,
    },
    OpenImagePreview {
        host_id: String,
        block_id: String,
        path: String,
        cwd: Option<String>,
    },
    AttachFiles {
        host_id: String,
        block_id: String,
    },
    FocusPane {
        host_id: String,
        block_id: String,
    },
}

#[derive(Clone)]
struct PendingChatAttachment {
    id: u64,
    name: String,
    is_image: bool,
    byte_len: Option<usize>,
    attachment: FileAttachment,
    preview: Option<Arc<RenderImage>>,
}

fn format_byte_size(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{} KB", (bytes + 512) / 1024)
    } else {
        format!("{bytes} B")
    }
}

#[derive(Clone)]
struct PendingUserPrompt {
    id: u64,
    text: String,
    attachments: Vec<(String, Option<Arc<RenderImage>>)>,
    turn_count_before: usize,
    sent_at: Instant,
}

#[derive(Clone)]
struct QueuedUserMessage {
    id: u64,
    text: String,
    attachments: Vec<PendingChatAttachment>,
}

#[derive(Clone)]
struct LiveSelectableBlock {
    key: String,
    plain: String,
    layout: gpui::TextLayout,
    #[allow(dead_code)]
    links: Vec<InlineLinkSpan>,
}

#[derive(Clone, Debug)]
struct ChatTextSelection {
    anchor_key: String,
    anchor_offset: usize,
    cursor_key: String,
    cursor_offset: usize,
    dragging: bool,
}

impl ChatTextSelection {
    fn single_block(key: String, anchor: usize, cursor: usize, dragging: bool) -> Self {
        Self {
            anchor_key: key.clone(),
            anchor_offset: anchor,
            cursor_key: key,
            cursor_offset: cursor,
            dragging,
        }
    }

    fn ordered_endpoints(&self, blocks: &[LiveSelectableBlock]) -> Option<(usize, usize, usize, usize)> {
        let a_idx = blocks.iter().position(|b| b.key == self.anchor_key)?;
        let c_idx = blocks.iter().position(|b| b.key == self.cursor_key)?;
        let a_off = snap_char_boundary(
            &blocks[a_idx].plain,
            self.anchor_offset.min(blocks[a_idx].plain.len()),
        );
        let c_off = snap_char_boundary(
            &blocks[c_idx].plain,
            self.cursor_offset.min(blocks[c_idx].plain.len()),
        );
        if a_idx < c_idx || (a_idx == c_idx && a_off <= c_off) {
            Some((a_idx, a_off, c_idx, c_off))
        } else {
            Some((c_idx, c_off, a_idx, a_off))
        }
    }

    fn range_for_block(
        &self,
        block_key: &str,
        plain: &str,
        blocks: &[LiveSelectableBlock],
    ) -> Option<Range<usize>> {
        if self.anchor_key == self.cursor_key {
            if self.anchor_key != block_key {
                return None;
            }
            let len = plain.len();
            let a = snap_char_boundary(plain, self.anchor_offset.min(len));
            let c = snap_char_boundary(plain, self.cursor_offset.min(len));
            let r = a.min(c)..a.max(c);
            return if r.is_empty() { None } else { Some(r) };
        }
        let (start_idx, start_off, end_idx, end_off) = self.ordered_endpoints(blocks)?;
        let my_idx = blocks.iter().position(|b| b.key == block_key)?;
        if my_idx < start_idx || my_idx > end_idx {
            return None;
        }
        let len = plain.len();
        let r = if my_idx == start_idx && my_idx == end_idx {
            start_off.min(len)..end_off.min(len)
        } else if my_idx == start_idx {
            start_off.min(len)..len
        } else if my_idx == end_idx {
            0..end_off.min(len)
        } else {
            0..len
        };
        if r.is_empty() { None } else { Some(r) }
    }

    fn selected_text(&self, blocks: &[LiveSelectableBlock]) -> Option<String> {
        let (start_idx, start_off, end_idx, end_off) = self.ordered_endpoints(blocks)?;
        if start_idx == end_idx {
            let slice = blocks[start_idx].plain.get(start_off..end_off)?;
            return if slice.is_empty() {
                None
            } else {
                Some(slice.to_string())
            };
        }
        let mut parts = Vec::with_capacity(end_idx - start_idx + 1);
        for (i, b) in blocks.iter().enumerate().take(end_idx + 1).skip(start_idx) {
            let slice = if i == start_idx {
                b.plain.get(start_off..).unwrap_or("")
            } else if i == end_idx {
                b.plain.get(..end_off).unwrap_or("")
            } else {
                b.plain.as_str()
            };
            parts.push(slice);
        }
        let joined = parts.join("\n");
        if joined.is_empty() {
            None
        } else {
            Some(joined)
        }
    }
}

pub(super) struct AgentChatPaneView {
    pub(super) host_id: String,
    pub(super) session_id: String,
    pub(super) block_id: String,
    backend: Arc<Backend>,
    cache: Arc<TranscriptTailCache>,
    pub(super) theme: Theme,
    pub(super) lang: Lang,

    // Synced from live BlockMeta on each WorkspaceView render pass
    pub(super) status_state: Option<String>,
    pub(super) agent_kind_hint: AgentKind,
    pub(super) cwd: Option<String>,
    pub(super) pane_title: String,
    pub(super) is_visible: bool,

    // Conversation & discovery state
    snapshot: Option<Arc<AgentConversationSnapshot>>,
    available_sessions: Vec<AgentSessionCandidate>,
    selected_session_id: Option<String>,
    selected_session_path: Option<String>,
    selected_agent_kind: Option<AgentKind>,
    user_selected_session: bool,
    is_loading: bool,
    is_refreshing: bool,
    error_message: Option<String>,

    // Interactive UI state
    pub(super) composer: Entity<TextInputView>,
    draft_text: String,
    pub(super) chat_focus_handle: FocusHandle,
    pub(super) copy_on_select: bool,
    pub(super) image_proxy: Option<String>,
    pub(super) image_ignore_tls: bool,
    pub(super) font_family: SharedString,
    scroll_handle: ScrollHandle,
    selection: Option<ChatTextSelection>,
    #[cfg(not(target_os = "macos"))]
    chat_text_menu: Option<(Point<Pixels>, String, String)>,
    /// Ordered selectable text blocks from the most recent completed render pass
    /// (enables drag-selection, Shift+Click, and Copy across headings, bullets, paragraphs, and turns).
    live_blocks: Rc<RefCell<Vec<LiveSelectableBlock>>>,
    /// Scratch list populated during the current `render()` and swapped into `live_blocks` at the end.
    building_blocks: Rc<RefCell<Vec<LiveSelectableBlock>>>,
    session_menu_open: bool,
    thinking_menu_open: bool,
    model_menu_open: bool,
    model_catalog: Option<AgentModelCatalog>,
    model_catalog_loading: bool,
    model_catalog_error: Option<String>,
    model_switching: bool,
    tasks_expanded: Option<bool>,
    inline_vt_open: bool,
    live_activity_expanded: bool,
    inline_vt_cmd_label: Option<String>,
    inline_vt_focus_handle: FocusHandle,
    slash_selected_idx: usize,
    slash_menu_dismissed: bool,
    workspace_files: Vec<String>,
    workspace_files_cwd: Option<String>,
    workspace_files_loading: bool,
    at_selected_idx: usize,
    at_menu_dismissed: bool,
    inspected_group: Option<(String, Vec<AgentToolCall>, Option<u64>)>,
    expanded_turns: HashSet<String>,
    did_auto_expand_turn: Option<String>,
    pending_prompts: Vec<PendingUserPrompt>,
    next_pending_id: u64,
    queued_messages: Vec<QueuedUserMessage>,
    next_queued_id: u64,
    queue_flush_scheduled: bool,
    bg_dispatch_at: Option<Instant>,
    bg_saw_busy: bool,
    host_online: bool,
    pending_attachments: Vec<PendingChatAttachment>,
    next_attachment_id: u64,
    burst_until: Option<Instant>,
    copied_key: Option<String>,
    copied_gen: u64,
    in_flight_refresh: bool,
    usage_probe_in_flight: bool,
    sent_prompt_this_turn: bool,
    post_turn_usage_gen: u64,
    pub(super) needs_scroll_bottom: bool,
    pub(super) follow_latest: bool,
    pub(super) config_follow_latest: bool,
    pub(super) user_disabled_follow: bool,
    is_loading_earlier: bool,
    load_earlier_error: Option<String>,
    has_completed_initial_scroll: bool,
    last_auto_load_at: Option<Instant>,
    /// `(old_max_y, old_offset_y, next_frame_scheduled)` captured right before prepending
    /// earlier turns so the viewport stays anchored on the exact same pixel after layout.
    pending_prepend_anchor: Option<(f32, f32, bool)>,
    last_live_scroll_sig: String,
    last_turn_count: usize,
    visible_turn_limit: usize,

    // Cached parsed Markdown blocks & inline spans keyed by turn/scope id
    md_cache: HashMap<String, CachedMarkdownEntry>,

    // Decoded GPU thumbnails keyed by image path
    thumb_cache: HashMap<String, Arc<RenderImage>>,
    thumb_in_flight: HashSet<String>,
    thumb_failed: HashSet<String>,

    /// Recorded on left mouse-down inside an inline Markdown link span so mouse-up can activate
    /// the link without conflicting with text drag-selection.
    pending_link_click: Option<(Point<Pixels>, String)>,

    _poll_task: gpui::Task<()>,
}

impl gpui::EventEmitter<AgentChatPaneEvent> for AgentChatPaneView {}

impl AgentChatPaneView {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        host_id: String,
        session_id: String,
        block_id: String,
        backend: Arc<Backend>,
        cache: Arc<TranscriptTailCache>,
        theme: Theme,
        lang: Lang,
        status_state: Option<String>,
        agent_kind_hint: AgentKind,
        cwd: Option<String>,
        pane_title: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = Self::composer_placeholder(agent_kind_hint, lang);
        let composer_id = SharedString::from(format!("agent-chat-input-{host_id}-{block_id}"));
        let weak_self = cx.entity().downgrade();
        let composer = cx.new(|icx| {
            let mut input =
                TextInputView::new_input(composer_id, String::new(), placeholder, theme, false, icx);
            input.borderless = true;
            input.multiline = true;
            input.max_lines = 6;
            input.lang = lang;
            input.height = 30.0;
            input.font_size = 13.0;
            let weak_submit = weak_self.clone();
            input.on_submit = Some(Rc::new(move |text, window, cx| {
                let _ = weak_submit.update(cx, |this, cx| {
                    this.draft_text = text.clone();
                    // If the `@file` autocomplete menu is open, Enter inserts the selected file
                    // path into the composer without submitting the prompt.
                    if this.try_accept_at_selection(window, cx) {
                        return;
                    }
                    // If the slash-command autocomplete menu is open for a partial command,
                    // pressing Enter selects & runs (or inserts args-hint) the highlighted command.
                    if this.try_accept_slash_selection(true, window, cx) {
                        return;
                    }
                    this.submit_prompt(text, window, cx);
                });
            }));
            let weak_change = weak_self.clone();
            input.on_change = Some(Rc::new(move |text, _window, cx| {
                let _ = weak_change.update(cx, |this, cx| {
                    this.draft_text = text;
                    this.slash_selected_idx = 0;
                    this.slash_menu_dismissed = false;
                    this.at_selected_idx = 0;
                    this.at_menu_dismissed = false;
                    if active_at_mention(&this.draft_text).is_some() {
                        this.ensure_workspace_files_loaded(cx);
                    }
                    cx.notify();
                });
            }));
            let weak_tab = weak_self.clone();
            input.on_tab = Some(Rc::new(move |_shift, window, cx| {
                let _ = weak_tab.update(cx, |this, cx| {
                    if this.try_accept_at_selection(window, cx) {
                        return;
                    }
                    this.try_accept_slash_selection(false, window, cx);
                });
            }));
            let weak_arrow = weak_self.clone();
            input.on_arrow_up_down = Some(Box::new(move |is_down, _window, cx| {
                weak_arrow
                    .update(cx, |this, cx| this.move_menu_selection(is_down, cx))
                    .unwrap_or(false)
            }));
            let weak_cancel = weak_self.clone();
            input.on_cancel = Some(Rc::new(move |_window, cx| {
                let _ = weak_cancel.update(cx, |this, cx| {
                    let has_at = this.filtered_at_mentions().is_some();
                    let has_slash = !this.filtered_slash_commands().is_empty();
                    if has_at && !this.at_menu_dismissed {
                        this.at_menu_dismissed = true;
                        cx.notify();
                    } else if has_slash && !this.slash_menu_dismissed {
                        this.slash_menu_dismissed = true;
                        cx.notify();
                    } else if this.inline_vt_open {
                        if this.inline_vt_cmd_label.take().is_some() {
                            this.send_quick_input("\x1b", cx);
                        }
                        this.inline_vt_open = false;
                        cx.notify();
                    } else if this.inspected_group.is_some()
                        || this.session_menu_open
                        || this.thinking_menu_open
                        || this.model_menu_open
                    {
                        this.inspected_group = None;
                        this.session_menu_open = false;
                        this.thinking_menu_open = false;
                        this.model_menu_open = false;
                        cx.notify();
                    }
                });
            }));
            let weak_paste = weak_self.clone();
            input.on_paste = Some(Box::new(move |_window, cx| {
                weak_paste
                    .update(cx, |this, cx| this.try_paste_attachments_from_clipboard(cx))
                    .unwrap_or(false)
            }));
            let weak_focus = weak_self.clone();
            input.on_focus = Some(Rc::new(move |_window, cx| {
                let _ = weak_focus.update(cx, |this, cx| {
                    cx.emit(AgentChatPaneEvent::FocusPane {
                        host_id: this.host_id.clone(),
                        block_id: this.block_id.clone(),
                    });
                });
            }));
            input
        });

        let dirty_rx = backend.subscribe_pane_dirty(host_id.clone(), block_id.clone());
        let poll_task = cx.spawn(async move |this, cx| {
            // Kick off immediate initial discovery + snapshot
            let _ = this.update(cx, |view, cx| {
                view.trigger_refresh(false, true, cx);
            });
            loop {
                let (heartbeat_ms, coalesce_ms, visible) = this
                    .read_with(cx, |view, _| {
                        if !view.is_visible {
                            return (4000u64, 250u64, false);
                        }
                        let in_burst = view
                            .burst_until
                            .is_some_and(|t| Instant::now() < t);
                        if view.inline_vt_open {
                            (600, 120, true)
                        } else if in_burst || view.status_state.as_deref() == Some("blocked") {
                            (1500, 180, true)
                        } else if view.status_state.as_deref() == Some("working") {
                            (3000, 200, true)
                        } else {
                            // Idle: rely on push dirty events, with a gentle 15s safety heartbeat
                            (15_000, 220, true)
                        }
                    })
                    .unwrap_or((0, 0, false));
                if heartbeat_ms == 0 {
                    break;
                }

                let woke_by_push = {
                    let recv_fut = dirty_rx.recv();
                    let timer_fut = cx
                        .background_executor()
                        .timer(Duration::from_millis(heartbeat_ms));
                    futures_util::pin_mut!(recv_fut, timer_fut);
                    matches!(
                        futures_util::future::select(recv_fut, timer_fut).await,
                        futures_util::future::Either::Left((Ok(()), _))
                    )
                };

                if woke_by_push {
                    // Coalesce bursty PTY chunks + let the agent flush JSONL right after VT write
                    cx.background_executor()
                        .timer(Duration::from_millis(coalesce_ms))
                        .await;
                    while dirty_rx.try_recv().is_ok() {}
                }

                if !visible {
                    continue;
                }

                let ok = this.update(cx, |view, cx| {
                    if view.is_visible {
                        if woke_by_push && view.inline_vt_open {
                            cx.notify();
                        }
                        view.trigger_refresh(false, false, cx);
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
        });

        Self {
            host_id,
            session_id,
            block_id,
            backend,
            cache,
            theme,
            lang,
            status_state,
            agent_kind_hint,
            cwd,
            pane_title,
            is_visible: true,
            snapshot: None,
            available_sessions: Vec::new(),
            selected_session_id: None,
            selected_session_path: None,
            selected_agent_kind: None,
            user_selected_session: false,
            is_loading: true,
            is_refreshing: false,
            error_message: None,
            composer,
            draft_text: String::new(),
            chat_focus_handle: cx.focus_handle(),
            copy_on_select: true,
            image_proxy: None,
            image_ignore_tls: false,
            font_family: default_mono_font_family().into(),
            scroll_handle: ScrollHandle::new(),
            selection: None,
            #[cfg(not(target_os = "macos"))]
            chat_text_menu: None,
            live_blocks: Rc::new(RefCell::new(Vec::new())),
            building_blocks: Rc::new(RefCell::new(Vec::new())),
            session_menu_open: false,
            thinking_menu_open: false,
            model_menu_open: false,
            model_catalog: None,
            model_catalog_loading: false,
            model_catalog_error: None,
            model_switching: false,
            tasks_expanded: None,
            inline_vt_open: false,
            live_activity_expanded: false,
            inline_vt_cmd_label: None,
            inline_vt_focus_handle: cx.focus_handle(),
            slash_selected_idx: 0,
            slash_menu_dismissed: false,
            workspace_files: Vec::new(),
            workspace_files_cwd: None,
            workspace_files_loading: false,
            at_selected_idx: 0,
            at_menu_dismissed: false,
            inspected_group: None,
            expanded_turns: HashSet::new(),
            did_auto_expand_turn: None,
            pending_prompts: Vec::new(),
            next_pending_id: 1,
            queued_messages: Vec::new(),
            next_queued_id: 1,
            queue_flush_scheduled: false,
            bg_dispatch_at: None,
            bg_saw_busy: false,
            host_online: true,
            pending_attachments: Vec::new(),
            next_attachment_id: 1,
            burst_until: None,
            copied_key: None,
            copied_gen: 0,
            in_flight_refresh: false,
            usage_probe_in_flight: false,
            sent_prompt_this_turn: false,
            post_turn_usage_gen: 0,
            needs_scroll_bottom: true,
            follow_latest: true,
            config_follow_latest: true,
            user_disabled_follow: false,
            is_loading_earlier: false,
            load_earlier_error: None,
            has_completed_initial_scroll: false,
            last_auto_load_at: None,
            pending_prepend_anchor: None,
            last_live_scroll_sig: String::new(),
            last_turn_count: 0,
            visible_turn_limit: DEFAULT_VISIBLE_TURNS,
            md_cache: HashMap::new(),
            thumb_cache: HashMap::new(),
            thumb_in_flight: HashSet::new(),
            thumb_failed: HashSet::new(),
            pending_link_click: None,
            _poll_task: poll_task,
        }
    }

    pub(super) fn composer_focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.composer.read(cx).focus_handle.clone()
    }

    fn composer_placeholder(kind: AgentKind, lang: Lang) -> SharedString {
        let name = match kind {
            AgentKind::Unknown => lang.pick("Agent", "Agent"),
            other => other.display_name(),
        };
        if matches!(lang, Lang::Zh) {
            format!("发消息给 {name}… (⏎ 发送 · ⇧⏎ 换行)").into()
        } else {
            format!("Message {name}… (⏎ send · ⇧⏎ newline)").into()
        }
    }

    pub(super) fn latest_usage(&self) -> Option<retty_core::agent_chat::AgentUsageSummary> {
        self.snapshot
            .as_ref()
            .and_then(|s| s.usage.as_ref())
            .filter(|u| !u.is_empty())
            .cloned()
    }

    pub(super) fn sync_context(
        &mut self,
        session_id: &str,
        theme: Theme,
        lang: Lang,
        status_state: Option<String>,
        agent_kind_hint: AgentKind,
        cwd: Option<String>,
        pane_title: String,
        is_visible: bool,
        cx: &mut Context<Self>,
    ) {
        let theme_changed = self.theme.name != theme.name || self.theme.dark != theme.dark;
        let became_visible = !self.is_visible && is_visible;
        let prev_working = self.status_state.as_deref() == Some("working");
        let status_changed = self.status_state != status_state;
        let lang_changed = self.lang != lang;
        let kind_changed = self.agent_kind_hint != agent_kind_hint;
        let cwd_changed = self.cwd != cwd;
        self.session_id = session_id.to_string();
        self.theme = theme;
        self.lang = lang;
        self.status_state = status_state;
        self.agent_kind_hint = agent_kind_hint;
        self.cwd = cwd;
        self.pane_title = pane_title;
        self.is_visible = is_visible;
        self.host_online = true;

        if self.is_agent_busy() {
            // Cancel any pending post-turn `/usage` probe once a new turn starts.
            self.post_turn_usage_gen = self.post_turn_usage_gen.wrapping_add(1);
            if self.bg_dispatch_at.is_some() {
                self.bg_saw_busy = true;
            }
        } else if let Some(at) = self.bg_dispatch_at {
            if should_release_bg_dispatch_gate(self.bg_saw_busy, at.elapsed()) {
                self.bg_dispatch_at = None;
                self.bg_saw_busy = false;
            }
        }
        if prev_working && self.status_state.as_deref() != Some("working") {
            self.live_activity_expanded = false;
        }

        let mut did_rebind_refresh = false;
        // If the live pane's detected agent exited to a shell or disagrees with an auto-discovered
        // session, drop the stale binding and re-discover.
        if !self.user_selected_session
            && ((agent_kind_hint == AgentKind::Unknown && self.selected_session_path.is_some())
                || (agent_kind_hint != AgentKind::Unknown
                    && self
                        .selected_agent_kind
                        .is_some_and(|k| k != AgentKind::Unknown && k != agent_kind_hint)))
        {
            self.selected_session_id = None;
            self.selected_session_path = None;
            self.selected_agent_kind = None;
            self.snapshot = None;
            self.last_turn_count = 0;
            self.visible_turn_limit = DEFAULT_VISIBLE_TURNS;
            self.has_completed_initial_scroll = false;
            self.pending_prepend_anchor = None;
            self.load_earlier_error = None;
            self.md_cache.clear();
            self.needs_scroll_bottom = true;
            if agent_kind_hint != AgentKind::Unknown {
                did_rebind_refresh = true;
                self.trigger_refresh(true, true, cx);
            }
        }

        // React immediately when BlockMeta.pwd arrives or switches directories so a pane that
        // opened before metadata settled binds right away and stale cross-workspace bindings drop.
        if !did_rebind_refresh && !self.user_selected_session && cwd_changed {
            if let Some(ref new_cwd) = self.cwd {
                let cwd_conflicts = self.selected_session_path.is_some()
                    && self
                        .snapshot
                        .as_ref()
                        .and_then(|s| s.cwd.as_deref())
                        .is_some_and(|sc| !retty_core::agent_chat::paths_match_cwd(sc, new_cwd));
                if cwd_conflicts {
                    self.selected_session_id = None;
                    self.selected_session_path = None;
                    self.selected_agent_kind = None;
                    self.snapshot = None;
                    self.last_turn_count = 0;
                    self.visible_turn_limit = DEFAULT_VISIBLE_TURNS;
                    self.has_completed_initial_scroll = false;
                    self.pending_prepend_anchor = None;
                    self.load_earlier_error = None;
                    self.md_cache.clear();
                    self.needs_scroll_bottom = true;
                    did_rebind_refresh = true;
                    self.trigger_refresh(true, true, cx);
                } else if is_visible && self.selected_session_path.is_none() {
                    did_rebind_refresh = true;
                    self.trigger_refresh(false, self.snapshot.is_none(), cx);
                }
            }
        }

        if theme_changed || lang_changed || kind_changed {
            let active_kind = self
                .snapshot
                .as_ref()
                .map(|s| s.agent)
                .filter(|k| *k != AgentKind::Unknown)
                .unwrap_or(self.agent_kind_hint);
            let placeholder = Self::composer_placeholder(active_kind, lang);
            self.composer.update(cx, |input, cx| {
                input.theme = theme;
                input.lang = lang;
                input.placeholder = placeholder;
                cx.notify();
            });
        }
        if !did_rebind_refresh && is_visible && (became_visible || status_changed) {
            self.trigger_refresh(false, self.snapshot.is_none(), cx);
        }
        if !self.is_agent_busy()
            && self.host_online
            && self.agent_kind_hint != AgentKind::Unknown
            && self.bg_dispatch_at.is_none()
            && self.pending_prompts.is_empty()
            && !self.queued_messages.is_empty()
            && !self.queue_flush_scheduled
        {
            self.schedule_queue_flush(cx);
        } else if prev_working
            && !self.is_agent_busy()
            && is_visible
            && self.active_agent_kind() == AgentKind::Agy
            && self.queued_messages.is_empty()
            && self.pending_prompts.is_empty()
        {
            self.schedule_post_turn_usage_probe(cx);
        }
    }

    pub(super) fn needs_background_queue_sync(&self) -> bool {
        !self.queued_messages.is_empty() || self.bg_dispatch_at.is_some()
    }

    pub(super) fn clear_queued_messages(&mut self, cx: &mut Context<Self>) {
        if self.queued_messages.is_empty() && self.bg_dispatch_at.is_none() {
            return;
        }
        self.queued_messages.clear();
        self.bg_dispatch_at = None;
        self.bg_saw_busy = false;
        cx.notify();
    }

    /// Synchronize live pane status for background (hidden/unrendered) Chat panes that have
    /// queued messages or an in-flight background turn, so queues drain reliably in order even
    /// after switching tabs, sessions, or to Terminal mode.
    pub(super) fn sync_background_queue_state(
        &mut self,
        session_id: &str,
        host_online: bool,
        status_state: Option<String>,
        agent_kind_hint: AgentKind,
        cx: &mut Context<Self>,
    ) {
        if !session_id.is_empty() {
            self.session_id = session_id.to_string();
        }
        self.host_online = host_online;
        self.status_state = status_state;
        if host_online {
            self.agent_kind_hint = agent_kind_hint;
        }

        if host_online && agent_kind_hint == AgentKind::Unknown {
            // Foreground agent exited back to a raw shell — never type queued AI prompts into shell.
            self.queued_messages.clear();
            self.pending_prompts.clear();
            self.bg_dispatch_at = None;
            self.bg_saw_busy = false;
            cx.notify();
            return;
        }

        if self.is_agent_busy() {
            if self.bg_dispatch_at.is_some() {
                self.bg_saw_busy = true;
            }
            return;
        }

        if let Some(at) = self.bg_dispatch_at {
            if should_release_bg_dispatch_gate(self.bg_saw_busy, at.elapsed()) {
                self.bg_dispatch_at = None;
                self.bg_saw_busy = false;
                if !self.is_visible {
                    self.pending_prompts.clear();
                }
            }
        }

        if can_flush_queued_message(
            self.host_online,
            self.agent_kind_hint != AgentKind::Unknown,
            self.is_agent_busy(),
            !self.queued_messages.is_empty(),
            self.bg_dispatch_at.is_none(),
            self.is_visible,
            self.pending_prompts.is_empty(),
        ) && !self.queue_flush_scheduled
        {
            self.schedule_queue_flush(cx);
        }
    }

    fn schedule_post_turn_usage_probe(&mut self, cx: &mut Context<Self>) {
        // Only auto-probe from the exact Retty client that initiated this turn in Chat Mode.
        // Prevents random `/usage` popups when working in another terminal and eliminates
        // multi-client `/usage/usage` collisions when Desktop + Mobile view the same pane.
        let initiated_here = std::mem::take(&mut self.sent_prompt_this_turn);
        if !initiated_here {
            return;
        }
        self.post_turn_usage_gen = self.post_turn_usage_gen.wrapping_add(1);
        let gen = self.post_turn_usage_gen;
        let delay_ms = 1_200;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay_ms))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.post_turn_usage_gen != gen
                    || !view.is_visible
                    || view.is_agent_busy()
                    || !view.queued_messages.is_empty()
                    || !view.pending_prompts.is_empty()
                    || view.active_agent_kind() != AgentKind::Agy
                {
                    return;
                }
                view.trigger_usage_slash_probe(false, cx);
            });
        })
        .detach();
    }

    pub(super) fn trigger_usage_slash_probe(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.usage_probe_in_flight
            || self.is_agent_busy()
            || self.agent_kind_hint == AgentKind::Unknown
        {
            return;
        }
        let kind = self.active_agent_kind();
        if kind == AgentKind::Unknown {
            return;
        }
        self.usage_probe_in_flight = true;
        cx.notify();

        let active_model = self
            .snapshot
            .as_ref()
            .and_then(|s| s.usage.as_ref().and_then(|u| u.model.clone()).or_else(|| s.model.clone()));
        let rx = self.backend.agent_chat_probe_usage_via_slash(
            self.cache.clone(),
            self.host_id.clone(),
            self.session_id.clone(),
            self.block_id.clone(),
            kind,
            active_model,
            manual,
        );
        cx.spawn(async move |this, cx| {
            let fresh = rx.recv().await.ok().and_then(|r| r.ok()).flatten();
            let _ = this.update(cx, |view, cx| {
                view.usage_probe_in_flight = false;
                if let Some(u) = fresh {
                    if let Some(ref mut snap_arc) = view.snapshot {
                        let snap = Arc::make_mut(snap_arc);
                        let target = snap.usage.get_or_insert_with(Default::default);
                        if let Some(plan) = u.plan_label {
                            if target.plan_label.is_none() || plan != "Sub" {
                                target.plan_label = Some(plan);
                            }
                        }
                        if !u.quota_windows.is_empty() {
                            target.quota_windows = u.quota_windows;
                        }
                        if u.cost_label.is_some() {
                            target.cost_label = u.cost_label;
                        }
                    }
                }
                view.trigger_refresh(true, false, cx);
            });
        })
        .detach();
    }

    fn is_agent_busy(&self) -> bool {
        matches!(self.status_state.as_deref(), Some("working") | Some("blocked"))
    }

    fn schedule_queue_flush(&mut self, cx: &mut Context<Self>) {
        if self.queue_flush_scheduled
            || !can_flush_queued_message(
                self.host_online,
                self.agent_kind_hint != AgentKind::Unknown,
                self.is_agent_busy(),
                !self.queued_messages.is_empty(),
                self.bg_dispatch_at.is_none(),
                self.is_visible,
                self.pending_prompts.is_empty(),
            )
        {
            return;
        }
        self.queue_flush_scheduled = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(650))
                .await;
            let _ = this.update(cx, |view, cx| {
                view.queue_flush_scheduled = false;
                if !can_flush_queued_message(
                    view.host_online,
                    view.agent_kind_hint != AgentKind::Unknown,
                    view.is_agent_busy(),
                    !view.queued_messages.is_empty(),
                    view.bg_dispatch_at.is_none(),
                    view.is_visible,
                    view.pending_prompts.is_empty(),
                ) {
                    return;
                }
                let next = view.queued_messages.remove(0);
                view.dispatch_prompt_now(next.text, next.attachments, false, cx);
            });
        })
        .detach();
    }

    pub(super) fn trigger_refresh(
        &mut self,
        force_reload: bool,
        initial: bool,
        cx: &mut Context<Self>,
    ) {
        if self.in_flight_refresh && !force_reload {
            return;
        }
        self.in_flight_refresh = true;
        if initial {
            self.is_loading = true;
            cx.notify();
        } else if force_reload {
            self.is_refreshing = true;
            cx.notify();
        }

        let rx = self.backend.agent_chat_fetch_snapshot_with_options(
            self.cache.clone(),
            self.host_id.clone(),
            self.block_id.clone(),
            self.selected_session_id.clone(),
            self.selected_session_path.clone(),
            self.selected_agent_kind.or_else(|| {
                if self.agent_kind_hint == AgentKind::Unknown {
                    None
                } else {
                    Some(self.agent_kind_hint)
                }
            }),
            force_reload,
            false,
            self.user_selected_session,
        );

        cx.spawn(async move |this, cx| {
            let result = match rx.recv().await {
                Ok(res) => res,
                Err(_) => Err(anyhow::anyhow!("Refresh cancelled")),
            };
            let _ = this.update(cx, |view, cx| {
                let was_loading = view.is_loading;
                let was_refreshing = view.is_refreshing;
                let had_error = view.error_message.is_some();
                let prev_pending_len = view.pending_prompts.len();
                let prev_expanded_len = view.expanded_turns.len();
                let prev_needs_scroll = view.needs_scroll_bottom;
                view.in_flight_refresh = false;
                view.is_loading = false;
                view.is_refreshing = false;
                let mut should_notify = was_loading || was_refreshing;
                match result {
                    Ok(snap) => {
                        let snap_changed = view.snapshot.as_deref() != Some(&snap);
                        let was_near_bottom = view.is_near_bottom();
                        let prev_turns = view.last_turn_count;
                        view.error_message = None;
                        if had_error {
                            should_notify = true;
                        }
                        if !view.user_selected_session {
                            if snap.session_path.is_empty() {
                                if view.selected_session_path.is_some() {
                                    view.selected_session_path = None;
                                    view.selected_session_id = None;
                                    view.selected_agent_kind = None;
                                    view.md_cache.clear();
                                }
                            } else if view.selected_session_path.as_deref()
                                != Some(snap.session_path.as_str())
                                && (view.agent_kind_hint == AgentKind::Unknown
                                    || snap.agent == view.agent_kind_hint)
                            {
                                view.selected_session_path = Some(snap.session_path.clone());
                                view.selected_session_id = Some(snap.session_id.clone());
                                view.selected_agent_kind = Some(snap.agent);
                                view.md_cache.clear();
                            }
                        }
                        // Prune optimistic pending prompts once confirmed in transcript
                        let new_turn_count = snap.turns.len();
                        let last_user_norm = snap
                            .turns
                            .last()
                            .map(|t| normalize_prompt(&t.user_text))
                            .filter(|s| !s.is_empty());
                        let now = Instant::now();
                        view.pending_prompts.retain(|p| {
                            if now.duration_since(p.sent_at).as_secs() > 25 {
                                return false;
                            }
                            if new_turn_count > p.turn_count_before {
                                return false;
                            }
                            if let Some(ref norm) = last_user_norm {
                                if norm == &normalize_prompt(&p.text) {
                                    return false;
                                }
                            }
                            true
                        });

                        // Auto-expand the latest active turn once when working/blocked
                        if let Some(last) = snap.turns.last() {
                            let is_active = matches!(
                                view.status_state.as_deref(),
                                Some("working") | Some("blocked")
                            );
                            if is_active
                                && !last.timeline.is_empty()
                                && view.did_auto_expand_turn.as_deref() != Some(last.id.as_str())
                            {
                                view.expanded_turns.insert(last.id.clone());
                                view.did_auto_expand_turn = Some(last.id.clone());
                            }
                        }

                        // Update placeholder if agent kind became known (only when changed)
                        if snap.agent != AgentKind::Unknown {
                            let ph = Self::composer_placeholder(snap.agent, view.lang);
                            if view.composer.read(cx).placeholder != ph {
                                view.composer.update(cx, |input, _| {
                                    input.placeholder = ph;
                                });
                            }
                        }

                        let mut sessions_changed = false;
                        if !snap.available_sessions.is_empty()
                            && view.available_sessions != snap.available_sessions
                        {
                            view.available_sessions = snap.available_sessions.clone();
                            sessions_changed = true;
                        }

                        // Queue thumbnail fetches for any images in the snapshot (user, timeline, and reply Markdown)
                        let mut paths_to_load: Vec<(String, Option<String>, u32)> = Vec::new();
                        let cwd = snap.cwd.clone().or_else(|| view.cwd.clone());
                        for turn in &snap.turns {
                            for img in turn.user_images.iter().chain(turn.timeline.iter().flat_map(|b| match b {
                                TimelineBlock::StepGroup { images, .. } => images.as_slice(),
                                TimelineBlock::AgentNote { .. } => &[],
                            })) {
                                if !view.thumb_cache.contains_key(&img.path)
                                    && !view.thumb_in_flight.contains(&img.path)
                                    && !view.thumb_failed.contains(&img.path)
                                {
                                    paths_to_load.push((img.path.clone(), cwd.clone(), 360));
                                }
                            }
                            if let Some(ref reply) = turn.final_response {
                                for img in retty_core::agent_chat::extract_image_refs_from_markdown(reply) {
                                    if !view.thumb_cache.contains_key(&img.path)
                                        && !view.thumb_in_flight.contains(&img.path)
                                        && !view.thumb_failed.contains(&img.path)
                                    {
                                        paths_to_load.push((img.path, cwd.clone(), 720));
                                    }
                                }
                            }
                        }

                        let _ = was_near_bottom;
                        let live_sig = Self::live_scroll_signature(&snap);
                        let sig_changed = live_sig != view.last_live_scroll_sig;
                        view.last_live_scroll_sig = live_sig;
                        if prev_turns == 0
                            || (sig_changed
                                && view.follow_latest
                                && !view.is_loading_earlier
                                && view.pending_prepend_anchor.is_none())
                        {
                            view.needs_scroll_bottom = true;
                        }
                        view.last_turn_count = new_turn_count;
                        if snap_changed {
                            view.snapshot = Some(Arc::new(snap));
                            should_notify = true;
                        }
                        if view.pending_prompts.len() != prev_pending_len
                            || view.expanded_turns.len() != prev_expanded_len
                            || sessions_changed
                            || (view.needs_scroll_bottom && !prev_needs_scroll)
                        {
                            should_notify = true;
                        }
                        for (path, cwd_opt, max_dim) in paths_to_load {
                            view.request_thumbnail_sized(path, cwd_opt, max_dim, cx);
                        }
                        if view.pending_prompts.is_empty() && !view.is_agent_busy() {
                            if let Some(at) = view.bg_dispatch_at {
                                if new_turn_count > prev_turns
                                    || should_release_bg_dispatch_gate(view.bg_saw_busy, at.elapsed())
                                {
                                    view.bg_dispatch_at = None;
                                    view.bg_saw_busy = false;
                                }
                            }
                        }
                        if can_flush_queued_message(
                            view.host_online,
                            view.agent_kind_hint != AgentKind::Unknown,
                            view.is_agent_busy(),
                            !view.queued_messages.is_empty(),
                            view.bg_dispatch_at.is_none(),
                            view.is_visible,
                            view.pending_prompts.is_empty(),
                        ) && !view.queue_flush_scheduled
                        {
                            view.schedule_queue_flush(cx);
                        }
                    }
                    Err(e) => {
                        if view.snapshot.is_none() {
                            view.error_message = Some(e.to_string());
                            should_notify = true;
                        }
                    }
                }
                if should_notify {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn live_scroll_signature(snap: &AgentConversationSnapshot) -> String {
        let last = snap.turns.last();
        let last_id = last.map(|t| t.id.as_str()).unwrap_or("");
        let tl = last.map(|t| t.timeline.len()).unwrap_or(0);
        let resp_len = last
            .and_then(|t| t.final_response.as_ref())
            .map(|r| r.len())
            .unwrap_or(0);
        let tail = snap.live_tail_lines.last().map(|s| s.as_str()).unwrap_or("");
        format!("{last_id}:{tl}:{resp_len}:{tail}")
    }

    fn capture_prepend_anchor(&mut self) {
        let old_max_y = f32::from(self.scroll_handle.max_offset().y).max(0.0);
        let old_off_y = f32::from(self.scroll_handle.offset().y);
        self.pending_prepend_anchor = Some((old_max_y, old_off_y, false));
    }

    fn trigger_load_earlier(&mut self, cx: &mut Context<Self>) {
        if self.is_loading_earlier {
            return;
        }
        self.is_loading_earlier = true;
        self.load_earlier_error = None;
        cx.notify();

        let rx = self.backend.agent_chat_fetch_snapshot_with_options(
            self.cache.clone(),
            self.host_id.clone(),
            self.block_id.clone(),
            self.selected_session_id.clone(),
            self.selected_session_path.clone(),
            self.selected_agent_kind.or_else(|| {
                if self.agent_kind_hint == AgentKind::Unknown {
                    None
                } else {
                    Some(self.agent_kind_hint)
                }
            }),
            false,
            true,
            self.user_selected_session,
        );

        cx.spawn(async move |this, cx| {
            let result = match rx.recv().await {
                Ok(res) => res,
                Err(_) => Err(anyhow::anyhow!("Load earlier cancelled")),
            };
            let _ = this.update(cx, |view, cx| {
                view.is_loading_earlier = false;
                match result {
                    Ok(snap) => {
                        view.load_earlier_error = None;
                        let prev_turns = view.last_turn_count;
                        let added = snap.turns.len().saturating_sub(prev_turns);
                        if added > 0 {
                            view.capture_prepend_anchor();
                            view.visible_turn_limit = view
                                .visible_turn_limit
                                .saturating_add(added.min(LOAD_MORE_TURNS_STEP).max(1));
                        }
                        view.last_turn_count = snap.turns.len();
                        view.last_live_scroll_sig = Self::live_scroll_signature(&snap);
                        view.snapshot = Some(Arc::new(snap));
                    }
                    Err(err) => {
                        view.load_earlier_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_scroll_event(&mut self, ev: &ScrollEvent, cx: &mut Context<Self>) {
        if should_consume_horizontal_scroll(ev) {
            return;
        }
        // In GPUI (`div.rs`: `scroll_offset.y += delta_y`), positive delta_y scrolls UP
        // toward earlier history and negative delta_y scrolls DOWN toward the latest reply.
        let delta_y = match ev.delta {
            ScrollDelta::Lines(pt) => pt.y,
            ScrollDelta::Pixels(pt) => f32::from(pt.y),
        };
        if delta_y == 0.0 {
            return;
        }
        let max_y = f32::from(self.scroll_handle.max_offset().y);

        // Immediately pause auto-follow whenever the user actively scrolls upward so
        // streaming updates never yank the viewport back down to the bottom.
        if delta_y > 0.0 {
            if max_y > 10.0 && (self.follow_latest || self.needs_scroll_bottom) {
                self.follow_latest = false;
                self.needs_scroll_bottom = false;
                cx.notify();
            }
        } else if delta_y < 0.0
            && max_y > 10.0
            && self.config_follow_latest
            && !self.user_disabled_follow
            && !self.follow_latest
        {
            let cur_y = (-f32::from(self.scroll_handle.offset().y)).max(0.0);
            if (max_y - cur_y) < 32.0 {
                self.follow_latest = true;
                cx.notify();
            }
        }

        if delta_y <= 0.0
            || !self.has_completed_initial_scroll
            || self.needs_scroll_bottom
            || self.is_loading
            || self.is_loading_earlier
            || self.pending_prepend_anchor.is_some()
        {
            return;
        }
        if max_y <= 40.0 {
            return;
        }
        let dist_from_top = -f32::from(self.scroll_handle.offset().y);
        if dist_from_top >= 260.0 {
            return;
        }
        if self
            .last_auto_load_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(350))
        {
            return;
        }
        let Some(ref snap) = self.snapshot else {
            return;
        };
        let total_turns = snap.turns.len();
        let start_idx = total_turns.saturating_sub(self.visible_turn_limit);
        if start_idx > 0 {
            self.last_auto_load_at = Some(Instant::now());
            self.capture_prepend_anchor();
            self.visible_turn_limit = self.visible_turn_limit.saturating_add(LOAD_MORE_TURNS_STEP);
            cx.notify();
        } else if snap.has_earlier_history {
            self.last_auto_load_at = Some(Instant::now());
            self.trigger_load_earlier(cx);
        }
    }

    fn load_session_list(&mut self, cx: &mut Context<Self>) {
        let rx = self
            .backend
            .agent_chat_list_sessions(self.host_id.clone(), self.block_id.clone());
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(list)) = rx.recv().await {
                let _ = this.update(cx, |view, cx| {
                    view.available_sessions = list;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn request_thumbnail_sized(
        &mut self,
        path: String,
        cwd: Option<String>,
        max_dim: u32,
        cx: &mut Context<Self>,
    ) {
        if self.thumb_cache.contains_key(&path)
            || self.thumb_failed.contains(&path)
            || !self.thumb_in_flight.insert(path.clone())
        {
            return;
        }
        let rx = self.backend.agent_chat_fetch_thumb(
            self.host_id.clone(),
            path.clone(),
            cwd,
            max_dim,
            self.image_proxy.clone(),
            self.image_ignore_tls,
        );
        cx.spawn(async move |this, cx| {
            let decoded = match rx.recv().await {
                Ok(Ok(bytes)) => cx
                    .background_executor()
                    .spawn(async move { retty_core::image_preview::decode_image_bytes(&bytes) })
                    .await
                    .ok()
                    .map(|d| d.image),
                _ => None,
            };
            let _ = this.update(cx, |view, cx| {
                view.thumb_in_flight.remove(&path);
                if let Some(img) = decoded {
                    view.thumb_cache.insert(path, img);
                    cx.notify();
                } else {
                    view.thumb_failed.insert(path);
                }
            });
        })
        .detach();
    }

    fn activate_markdown_link(&mut self, raw_url: String, cx: &mut Context<Self>) {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return;
        }
        let cwd = self
            .snapshot
            .as_ref()
            .and_then(|s| s.cwd.clone())
            .or_else(|| self.cwd.clone());
        if let Some(url) = retty_core::image_preview::extract_http_url(trimmed) {
            if retty_core::image_preview::is_image_extension(&url) {
                cx.emit(AgentChatPaneEvent::OpenImagePreview {
                    host_id: self.host_id.clone(),
                    block_id: self.block_id.clone(),
                    path: url,
                    cwd,
                });
            } else {
                cx.open_url(&url);
            }
            return;
        }
        let low = trimmed.to_ascii_lowercase();
        if low.starts_with("http://") || low.starts_with("https://") {
            self.copy_with_feedback("__selection__".to_string(), trimmed.to_string(), cx);
            return;
        }
        let decoded_file = retty_core::image_preview::decode_file_url_to_path(trimmed);
        let is_img = retty_core::image_preview::is_image_extension(trimmed)
            || decoded_file
                .as_deref()
                .is_some_and(retty_core::image_preview::is_image_extension);
        if is_img {
            let target_path = decoded_file.unwrap_or_else(|| trimmed.to_string());
            cx.emit(AgentChatPaneEvent::OpenImagePreview {
                host_id: self.host_id.clone(),
                block_id: self.block_id.clone(),
                path: target_path,
                cwd,
            });
            return;
        }
        if let Some(file_path) = decoded_file {
            if self.backend.is_local_host(&self.host_id) {
                cx.open_url(trimmed);
            } else {
                self.copy_with_feedback("__selection__".to_string(), file_path, cx);
            }
            return;
        }
        self.copy_with_feedback("__selection__".to_string(), trimmed.to_string(), cx);
    }

    pub(super) fn copy_selected_to_clipboard(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.composer.read(cx).focus_handle.is_focused(window) {
            let composer = self.composer.clone();
            composer.update(cx, |inp, cx| inp.copy_selected_to_clipboard(cx));
            return true;
        }
        let selected = {
            let blocks = self.live_blocks.borrow();
            self.selection
                .as_ref()
                .and_then(|s| s.selected_text(&blocks))
        };
        if let Some(selected) = selected {
            self.copy_with_feedback("__selection__".to_string(), selected, cx);
            return true;
        }
        false
    }

    pub(super) fn paste_into_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.try_paste_attachments_from_clipboard(cx) {
            let composer = self.composer.clone();
            composer.update(cx, |inp, cx| {
                window.focus(&inp.focus_handle, cx);
            });
            return;
        }
        let composer = self.composer.clone();
        composer.update(cx, |inp, cx| {
            window.focus(&inp.focus_handle, cx);
            inp.paste_from_clipboard(window, cx);
        });
    }

    pub(super) fn try_paste_attachments_from_clipboard(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(item) = cx.read_from_clipboard() {
            // 1. Copied files (Finder Cmd+C / Explorer Ctrl+C)
            let mut paths: Vec<PathBuf> = Vec::new();
            for entry in &item.entries {
                if let ClipboardEntry::ExternalPaths(ep) = entry {
                    paths.extend(ep.0.iter().cloned());
                }
            }
            if !paths.is_empty() {
                self.stage_local_paths(paths, cx);
                return true;
            }

            // 2. In-memory clipboard images (screenshots, browser Copy Image, Preview, Snipping Tool).
            //    Uses `read_clipboard_image` so macOS pasteboards carrying both PNG/TIFF and
            //    plain-text metadata (Chrome/Safari/WeChat/Snipaste/CleanShot) are handled reliably.
            if let Some((name, bytes)) = crate::ui::terminal_view::read_clipboard_image(&item) {
                self.stage_clipboard_image(name, bytes, cx);
                return true;
            }
            return false;
        }

        if let Some((name, bytes)) = crate::ui::terminal_view::read_macos_pasteboard_image() {
            self.stage_clipboard_image(name, bytes, cx);
            return true;
        }
        false
    }

    pub(super) fn stage_local_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let mut added = false;
        for path in paths {
            if path.as_os_str().is_empty() {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(String::from)
                .unwrap_or_else(|| path.to_string_lossy().into_owned());
            let id = self.next_attachment_id;
            self.next_attachment_id = self.next_attachment_id.wrapping_add(1);
            let is_img = retty_core::image_preview::is_image_extension(&name);
            let byte_len = std::fs::metadata(&path).ok().map(|m| m.len() as usize);
            let path_for_thumb = path.clone();
            self.pending_attachments.push(PendingChatAttachment {
                id,
                name,
                is_image: is_img,
                byte_len,
                attachment: FileAttachment::LocalPath(path),
                preview: None,
            });
            added = true;
            if is_img {
                cx.spawn(async move |this, cx| {
                    let decoded = cx
                        .background_executor()
                        .spawn(async move {
                            let bytes = std::fs::read(&path_for_thumb).ok()?;
                            let (jpeg, _, _) =
                                retty_core::agent_chat::encode_thumbnail_jpeg(&bytes, 160).ok()?;
                            retty_core::image_preview::decode_image_bytes(&jpeg)
                                .ok()
                                .map(|d| d.image)
                        })
                        .await;
                    if let Some(img) = decoded {
                        let _ = this.update(cx, |view, cx| {
                            if let Some(att) =
                                view.pending_attachments.iter_mut().find(|a| a.id == id)
                            {
                                att.preview = Some(img);
                                cx.notify();
                            }
                        });
                    }
                })
                .detach();
            }
        }
        if added {
            cx.notify();
        }
    }

    fn stage_clipboard_image(&mut self, name: String, bytes: Vec<u8>, cx: &mut Context<Self>) {
        let id = self.next_attachment_id;
        self.next_attachment_id = self.next_attachment_id.wrapping_add(1);
        let byte_len = Some(bytes.len());
        let bytes_for_thumb = bytes.clone();
        self.pending_attachments.push(PendingChatAttachment {
            id,
            name: name.clone(),
            is_image: true,
            byte_len,
            attachment: FileAttachment::Bytes { name, bytes },
            preview: None,
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move {
                    let thumb_src = retty_core::agent_chat::encode_thumbnail_jpeg(&bytes_for_thumb, 160)
                        .map(|(j, _, _)| j)
                        .unwrap_or(bytes_for_thumb);
                    retty_core::image_preview::decode_image_bytes(&thumb_src)
                        .ok()
                        .map(|d| d.image)
                })
                .await;
            if let Some(img) = decoded {
                let _ = this.update(cx, |view, cx| {
                    if let Some(att) = view.pending_attachments.iter_mut().find(|a| a.id == id) {
                        att.preview = Some(img);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn remove_pending_attachment(&mut self, id: u64, cx: &mut Context<Self>) {
        self.pending_attachments.retain(|a| a.id != id);
        cx.notify();
    }

    fn filtered_slash_commands(&self) -> Vec<SlashCommandSpec> {
        if self.slash_menu_dismissed {
            return Vec::new();
        }
        let trimmed = self.draft_text.trim_start();
        if !trimmed.starts_with('/') || trimmed.contains('\n') || trimmed.contains(' ') {
            return Vec::new();
        }
        let query = trimmed.to_ascii_lowercase();
        let all = slash_commands_for_agent(self.active_agent_kind());
        let mut prefix_matches = Vec::new();
        let mut sub_matches = Vec::new();
        for cmd in all {
            let cl = cmd.command.to_ascii_lowercase();
            if cl.starts_with(&query) {
                prefix_matches.push(cmd);
            } else if query.len() > 1
                && (cl.contains(&query[1..])
                    || cmd.description.to_ascii_lowercase().contains(&query[1..]))
            {
                sub_matches.push(cmd);
            }
        }
        prefix_matches.extend(sub_matches);
        prefix_matches.truncate(8);
        prefix_matches
    }

    fn ensure_workspace_files_loaded(&mut self, cx: &mut Context<Self>) {
        let cur_cwd = self
            .cwd
            .clone()
            .or_else(|| self.snapshot.as_ref().and_then(|s| s.cwd.clone()));
        if self.workspace_files_loading {
            return;
        }
        if !self.workspace_files.is_empty() && self.workspace_files_cwd == cur_cwd {
            return;
        }
        self.workspace_files_loading = true;
        self.workspace_files_cwd = cur_cwd.clone();
        let rx = self.backend.agent_chat_list_files(
            self.host_id.clone(),
            self.block_id.clone(),
            cur_cwd.clone(),
        );
        cx.spawn(async move |this, cx| {
            let res = rx.recv().await.ok().and_then(|r| r.ok());
            let _ = this.update(cx, |view, cx| {
                view.workspace_files_loading = false;
                if let Some(files) = res {
                    view.workspace_files = files;
                    view.workspace_files_cwd = cur_cwd;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn filtered_at_mentions(&self) -> Option<(usize, Vec<FileMentionCandidate>)> {
        if self.at_menu_dismissed {
            return None;
        }
        let (at_idx, query) = active_at_mention(&self.draft_text)?;
        let matches = filter_file_mentions(&self.workspace_files, query, 10);
        Some((at_idx, matches))
    }

    fn move_menu_selection(&mut self, is_down: bool, cx: &mut Context<Self>) -> bool {
        if let Some((_, matches)) = self.filtered_at_mentions() {
            if !matches.is_empty() {
                let len = matches.len();
                if is_down {
                    self.at_selected_idx = (self.at_selected_idx + 1) % len;
                } else {
                    self.at_selected_idx = (self.at_selected_idx + len - 1) % len;
                }
                cx.notify();
                return true;
            }
        }
        let matches = self.filtered_slash_commands();
        if matches.is_empty() {
            return false;
        }
        let len = matches.len();
        if is_down {
            self.slash_selected_idx = (self.slash_selected_idx + 1) % len;
        } else {
            self.slash_selected_idx = (self.slash_selected_idx + len - 1) % len;
        }
        cx.notify();
        true
    }

    fn apply_at_mention(
        &mut self,
        at_idx: usize,
        rel_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next_text = format_at_mention_replacement(&self.draft_text, at_idx, rel_path);
        self.draft_text = next_text.clone();
        self.at_selected_idx = 0;
        self.at_menu_dismissed = true;
        let composer = self.composer.clone();
        window.defer(cx, move |window, cx| {
            composer.update(cx, |input, cx| {
                input.set_text(next_text, cx);
                window.focus(&input.focus_handle, cx);
            });
        });
        cx.notify();
    }

    fn try_accept_at_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((at_idx, matches)) = self.filtered_at_mentions() else {
            return false;
        };
        if matches.is_empty() {
            return false;
        }
        let idx = self.at_selected_idx.min(matches.len() - 1);
        let picked = matches[idx].path.clone();
        self.apply_at_mention(at_idx, &picked, window, cx);
        true
    }

    fn try_accept_slash_selection(
        &mut self,
        execute_if_no_args: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let matches = self.filtered_slash_commands();
        if matches.is_empty() {
            return false;
        }
        let idx = self.slash_selected_idx.min(matches.len() - 1);
        let picked = matches[idx].clone();
        let current = self.draft_text.trim().to_string();
        if execute_if_no_args && (picked.args_hint.is_none() || current.eq_ignore_ascii_case(picked.command)) {
            self.slash_menu_dismissed = true;
            self.submit_prompt(picked.command.to_string(), window, cx);
            return true;
        }
        let fill = if picked.args_hint.is_some() {
            format!("{} ", picked.command)
        } else {
            picked.command.to_string()
        };
        self.draft_text = fill.clone();
        let composer = self.composer.clone();
        self.slash_menu_dismissed = true;
        window.defer(cx, move |window, cx| {
            composer.update(cx, |input, cx| {
                input.set_text(fill, cx);
                window.focus(&input.focus_handle, cx);
            });
        });
        cx.notify();
        true
    }

    fn run_slash_command_now(
        &mut self,
        cmd: &SlashCommandSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.slash_menu_dismissed = true;
        if cmd.args_hint.is_some() && cmd.kind == SlashCommandKind::Prompt {
            let fill = format!("{} ", cmd.command);
            self.draft_text = fill.clone();
            let composer = self.composer.clone();
            window.defer(cx, move |window, cx| {
                composer.update(cx, |input, cx| {
                    input.set_text(fill, cx);
                    window.focus(&input.focus_handle, cx);
                });
            });
            cx.notify();
        } else {
            self.submit_prompt(cmd.command.to_string(), window, cx);
        }
    }

    fn submit_prompt(&mut self, raw_text: String, window: &mut Window, cx: &mut Context<Self>) {
        let trimmed = raw_text.trim().to_string();
        if trimmed.is_empty() && self.pending_attachments.is_empty() {
            return;
        }
        let staged = std::mem::take(&mut self.pending_attachments);
        self.draft_text.clear();
        self.slash_menu_dismissed = false;
        self.slash_selected_idx = 0;
        self.at_menu_dismissed = false;
        self.at_selected_idx = 0;

        // Defer clearing `TextInputView` so invoking from `on_submit` (inside `TextInputView`'s
        // own `on_key_down` borrow) never causes a re-entrant entity update panic.
        let composer = self.composer.clone();
        window.defer(cx, move |_window, cx| {
            composer.update(cx, |input, cx| {
                input.set_text(String::new(), cx);
            });
        });

        let slash_kind = if staged.is_empty() {
            classify_slash_command(&trimmed)
        } else {
            None
        };

        // Exit commands (/exit, /quit): send to agent PTY and immediately exit Chat mode back to Terminal.
        if slash_kind == Some(SlashCommandKind::Exit) {
            self.inline_vt_open = false;
            self.inline_vt_cmd_label = None;
            self.pending_prompts.clear();
            self.queued_messages.clear();
            self.bg_dispatch_at = None;
            self.bg_saw_busy = false;
            self.backend.agent_chat_send_prompt(
                self.host_id.clone(),
                self.session_id.clone(),
                self.block_id.clone(),
                trimmed,
            );
            cx.emit(AgentChatPaneEvent::SwitchToTerminal {
                host_id: self.host_id.clone(),
                block_id: self.block_id.clone(),
            });
            cx.notify();
            return;
        }

        // Interactive TUI commands (/model, /resume, /cost, /status, /context, /permissions, etc.):
        // dispatch via raw keystrokes and open the inline interactive VT panel right inside Chat.
        if slash_kind == Some(SlashCommandKind::Interactive) {
            self.open_interactive_slash_command(trimmed, window, cx);
            return;
        }

        // Session-reset commands (/clear, /new): dispatch and re-discover the fresh session.
        if slash_kind == Some(SlashCommandKind::SessionReset) {
            self.inline_vt_open = false;
            self.inline_vt_cmd_label = None;
            if let Some(ref p) = self.selected_session_path {
                self.cache.reset_path(&self.host_id, p);
            }
            self.selected_session_id = None;
            self.selected_session_path = None;
            self.selected_agent_kind = None;
            self.user_selected_session = false;
            self.snapshot = None;
            self.visible_turn_limit = DEFAULT_VISIBLE_TURNS;
            self.has_completed_initial_scroll = false;
            self.pending_prepend_anchor = None;
            self.load_earlier_error = None;
            self.last_auto_load_at = None;
            self.md_cache.clear();
            self.pending_prompts.clear();
            self.burst_until = Some(Instant::now() + Duration::from_secs(10));
            self.backend.agent_chat_send_prompt(
                self.host_id.clone(),
                self.session_id.clone(),
                self.block_id.clone(),
                trimmed,
            );
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(750))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    view.trigger_refresh(true, true, cx);
                });
            })
            .detach();
            cx.notify();
            return;
        }

        // Queue normal prompts while the agent is busy (or behind existing queued items)
        // so the user can edit, reorder/remove, or click "Send now" to steer immediately.
        if slash_kind.is_none()
            && (self.is_agent_busy()
                || !self.pending_prompts.is_empty()
                || !self.queued_messages.is_empty())
        {
            let qid = self.next_queued_id;
            self.next_queued_id = self.next_queued_id.wrapping_add(1);
            self.queued_messages.push(QueuedUserMessage {
                id: qid,
                text: trimmed,
                attachments: staged,
            });
            if !self.is_agent_busy() && self.pending_prompts.is_empty() {
                self.schedule_queue_flush(cx);
            }
            cx.notify();
            return;
        }

        self.dispatch_prompt_now(trimmed, staged, false, cx);
    }

    fn dispatch_prompt_now(
        &mut self,
        trimmed: String,
        staged: Vec<PendingChatAttachment>,
        send_immediately: bool,
        cx: &mut Context<Self>,
    ) {
        if trimmed.is_empty() && staged.is_empty() {
            return;
        }
        if !trimmed.starts_with('/') {
            self.sent_prompt_this_turn = true;
            self.post_turn_usage_gen = self.post_turn_usage_gen.wrapping_add(1);
        }
        let pid = self.next_pending_id;
        self.next_pending_id = self.next_pending_id.wrapping_add(1);
        let turn_count_before = self.snapshot.as_ref().map(|s| s.turns.len()).unwrap_or(0);
        let pending_att_previews: Vec<(String, Option<Arc<RenderImage>>)> = staged
            .iter()
            .map(|a| (a.name.clone(), a.preview.clone()))
            .collect();
        let file_attachments: Vec<FileAttachment> =
            staged.into_iter().map(|a| a.attachment).collect();
        self.pending_prompts.push(PendingUserPrompt {
            id: pid,
            text: trimmed.clone(),
            attachments: pending_att_previews,
            turn_count_before,
            sent_at: Instant::now(),
        });
        self.burst_until = Some(Instant::now() + Duration::from_secs(12));
        if self.config_follow_latest && !self.user_disabled_follow {
            self.follow_latest = true;
        }
        self.needs_scroll_bottom = true;
        // For `agy` while working, its default Queue mode queues normal `Enter` (`\r`) presses
        // into `agy`'s own internal queue; sending `Alt+M` (`\x1bm`) steers/sends immediately.
        let submit_seq = if send_immediately
            && self.active_agent_kind() == AgentKind::Agy
            && self.is_agent_busy()
        {
            "\x1bm"
        } else {
            "\r"
        };
        if file_attachments.is_empty() {
            self.backend.agent_chat_send_prompt_with_submit(
                self.host_id.clone(),
                self.session_id.clone(),
                self.block_id.clone(),
                trimmed,
                submit_seq,
            );
        } else {
            self.backend.agent_chat_send_prompt_with_attachments_and_submit(
                self.host_id.clone(),
                self.session_id.clone(),
                self.block_id.clone(),
                trimmed,
                file_attachments,
                submit_seq,
            );
        }
        let dispatched_at = Instant::now();
        self.bg_dispatch_at = Some(dispatched_at);
        self.bg_saw_busy = false;
        if !self.queued_messages.is_empty() {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(6_500))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.bg_dispatch_at == Some(dispatched_at) && !view.is_agent_busy() {
                        view.bg_dispatch_at = None;
                        view.bg_saw_busy = false;
                        if !view.is_visible {
                            view.pending_prompts.clear();
                        }
                        if !view.queued_messages.is_empty() {
                            view.schedule_queue_flush(cx);
                        }
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn edit_queued_message(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pos) = self.queued_messages.iter().position(|q| q.id == id) else {
            return;
        };
        let item = self.queued_messages.remove(pos);
        if !item.attachments.is_empty() {
            let mut merged = item.attachments;
            merged.append(&mut self.pending_attachments);
            self.pending_attachments = merged;
        }
        let current = self.draft_text.trim().to_string();
        let next_text = if current.is_empty() {
            item.text
        } else if item.text.is_empty() {
            current
        } else {
            format!("{}\n{current}", item.text)
        };
        self.draft_text = next_text.clone();
        let composer = self.composer.clone();
        window.defer(cx, move |window, cx| {
            composer.update(cx, |input, cx| {
                input.set_text(next_text, cx);
                window.focus(&input.focus_handle, cx);
            });
        });
        cx.notify();
    }

    fn send_queued_message_now(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(pos) = self.queued_messages.iter().position(|q| q.id == id) else {
            return;
        };
        let item = self.queued_messages.remove(pos);
        self.dispatch_prompt_now(item.text, item.attachments, true, cx);
    }

    fn remove_queued_message(&mut self, id: u64, cx: &mut Context<Self>) {
        self.queued_messages.retain(|q| q.id != id);
        cx.notify();
    }

    fn send_quick_input(&mut self, data: &str, cx: &mut Context<Self>) {
        let raw = resolve_quick_input_bytes(data);
        self.backend.send(HostCommand::WriteBlock {
            host_id: self.host_id.clone(),
            session_id: self.session_id.clone(),
            block_id: self.block_id.clone(),
            text: raw.to_string(),
        });
        self.burst_until = Some(Instant::now() + Duration::from_secs(8));
        cx.notify();
    }

    fn copy_with_feedback(&mut self, key: String, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied_gen = self.copied_gen.wrapping_add(1);
        let gen = self.copied_gen;
        self.copied_key = Some(key);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1400))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.copied_gen == gen {
                    view.copied_key = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn is_near_bottom(&self) -> bool {
        let max_y = f32::from(self.scroll_handle.max_offset().y);
        if max_y <= 1.0 {
            return true;
        }
        let cur_y = -f32::from(self.scroll_handle.offset().y);
        (max_y - cur_y) < 120.0
    }

    fn active_agent_kind(&self) -> AgentKind {
        self.snapshot
            .as_ref()
            .map(|s| s.agent)
            .filter(|k| *k != AgentKind::Unknown)
            .unwrap_or(self.agent_kind_hint)
    }

    fn render_selectable_styled(
        &self,
        block_key: String,
        plain: String,
        base_highlights: Vec<(Range<usize>, HighlightStyle)>,
        links: Vec<InlineLinkSpan>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let sel_bg: Hsla = rgba((t.accent << 8) | if t.dark { 0x5A } else { 0x3D }).into();
        let active_range = if let Some(ref sel) = self.selection {
            let blocks = self.live_blocks.borrow();
            sel.range_for_block(&block_key, &plain, &blocks)
        } else {
            None
        };

        let highlights = if let Some(sel_range) = active_range {
            merge_selection_highlight(base_highlights, sel_range, sel_bg)
        } else {
            base_highlights
        };

        let styled = if highlights.is_empty() {
            StyledText::new(plain.clone())
        } else {
            StyledText::new(plain.clone()).with_highlights(highlights)
        };
        let layout = styled.layout().clone();
        self.building_blocks
            .borrow_mut()
            .push(LiveSelectableBlock {
                key: block_key.clone(),
                plain: plain.clone(),
                layout: layout.clone(),
                links: links.clone(),
            });

        let key_down = block_key.clone();
        let plain_down = plain.clone();
        let layout_down = layout;
        let links_down = links;
        let key_right = block_key;
        let plain_right = plain;

        div()
            .w_full()
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    #[cfg(not(target_os = "macos"))]
                    {
                        this.chat_text_menu = None;
                    }
                    window.focus(&this.chat_focus_handle, cx);
                    cx.emit(AgentChatPaneEvent::FocusPane {
                        host_id: this.host_id.clone(),
                        block_id: this.block_id.clone(),
                    });
                    let idx = closest_char_index(&layout_down, &plain_down, ev.position);
                    this.pending_link_click = if ev.click_count == 1 && !ev.modifiers.shift {
                        links_down
                            .iter()
                            .find(|l| idx >= l.range.start && idx <= l.range.end)
                            .map(|l| (ev.position, l.url.clone()))
                    } else {
                        None
                    };
                    if ev.click_count >= 3 {
                        this.selection = Some(ChatTextSelection::single_block(
                            key_down.clone(),
                            0,
                            plain_down.len(),
                            false,
                        ));
                    } else if ev.click_count == 2 {
                        let (ws, we) = super::text_input::input_word_bounds_at(&plain_down, idx);
                        this.selection = Some(ChatTextSelection::single_block(
                            key_down.clone(),
                            ws,
                            we,
                            false,
                        ));
                    } else if ev.modifiers.shift {
                        if let Some(ref mut sel) = this.selection {
                            sel.cursor_key = key_down.clone();
                            sel.cursor_offset = idx;
                            sel.dragging = true;
                        } else {
                            this.selection = Some(ChatTextSelection::single_block(
                                key_down.clone(),
                                idx,
                                idx,
                                true,
                            ));
                        }
                    } else {
                        this.selection = Some(ChatTextSelection::single_block(
                            key_down.clone(),
                            idx,
                            idx,
                            true,
                        ));
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    let _ = ev;
                    cx.stop_propagation();
                    window.focus(&this.chat_focus_handle, cx);
                    cx.emit(AgentChatPaneEvent::FocusPane {
                        host_id: this.host_id.clone(),
                        block_id: this.block_id.clone(),
                    });
                    let selected_text = {
                        let blocks = this.live_blocks.borrow();
                        this.selection
                            .as_ref()
                            .and_then(|s| s.selected_text(&blocks))
                    };
                    let has_sel = selected_text.is_some();
                    let block_key_menu = key_right.clone();
                    let block_plain_menu = plain_right.clone();

                    #[cfg(target_os = "macos")]
                    {
                        let rx = super::text_input::popup_native_macos_text_menu(
                            false,
                            has_sel,
                            false,
                            !block_plain_menu.is_empty(),
                            matches!(this.lang, Lang::Zh),
                        );
                        cx.spawn_in(window, async move |this, cx| {
                            if let Ok(Some(action)) = rx.recv().await {
                                let _ = this.update_in(cx, |view, _window, cx| {
                                    match action {
                                        super::text_input::NativeTextMenuAction::Copy => {
                                            if let Some(txt) = selected_text.clone() {
                                                view.copy_with_feedback("__selection__".to_string(), txt, cx);
                                            }
                                        }
                                        super::text_input::NativeTextMenuAction::CopyBlock => {
                                            if !block_plain_menu.is_empty() {
                                                view.copy_with_feedback(
                                                    "__selection__".to_string(),
                                                    block_plain_menu.clone(),
                                                    cx,
                                                );
                                            }
                                        }
                                        super::text_input::NativeTextMenuAction::SelectAll => {
                                            let blocks = view.live_blocks.borrow();
                                            if let (Some(first), Some(last)) = (blocks.first(), blocks.last()) {
                                                view.selection = Some(ChatTextSelection {
                                                    anchor_key: first.key.clone(),
                                                    anchor_offset: 0,
                                                    cursor_key: last.key.clone(),
                                                    cursor_offset: last.plain.len(),
                                                    dragging: false,
                                                });
                                                cx.notify();
                                            } else if !block_plain_menu.is_empty() {
                                                view.selection = Some(ChatTextSelection::single_block(
                                                    block_key_menu.clone(),
                                                    0,
                                                    block_plain_menu.len(),
                                                    false,
                                                ));
                                                cx.notify();
                                            }
                                        }
                                        _ => {}
                                    }
                                });
                            }
                        })
                        .detach();
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        let _ = has_sel;
                        let _ = selected_text;
                        this.chat_text_menu = Some((ev.position, block_key_menu, block_plain_menu));
                        cx.notify();
                    }
                }),
            )
            .child(styled)
            .into_any_element()
    }

    #[cfg(not(target_os = "macos"))]
    fn render_chat_text_context_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (pos, block_key, block_plain) = self.chat_text_menu.clone()?;
        let t = self.theme;
        let lang = self.lang;
        let selected_text = {
            let blocks = self.live_blocks.borrow();
            self.selection
                .as_ref()
                .and_then(|s| s.selected_text(&blocks))
        };
        let has_sel = selected_text.is_some();
        let has_text = !block_plain.is_empty();
        let bid = self.block_id.clone();

        let sel_for_copy = selected_text.clone();
        let plain_for_block = block_plain.clone();
        let key_for_all = block_key.clone();
        let plain_for_all = block_plain;

        Some(
            gpui::deferred(
                gpui::anchored()
                    .position(pos)
                    .snap_to_window_with_margin(px(8.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("chat-text-ctx-{bid}")))
                            .w(px(172.0))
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
                            .child(
                                div()
                                    .id(SharedString::from(format!("chat-text-ctx-copy-{bid}")))
                                    .w_full()
                                    .px(px(10.0))
                                    .py(px(5.5))
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_size(px(12.0))
                                    .text_color(rgb(if has_sel { t.text } else { t.text_faint }))
                                    .when(has_sel, |el| {
                                        el.cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.chat_text_menu = None;
                                                if let Some(ref txt) = sel_for_copy {
                                                    this.copy_with_feedback("__selection__".to_string(), txt.clone(), cx);
                                                }
                                            }))
                                    })
                                    .child(lang.pick("Copy", "复制"))
                                    .child(div().text_size(px(10.5)).text_color(rgb(t.text_faint)).child("Ctrl+C")),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("chat-text-ctx-block-{bid}")))
                                    .w_full()
                                    .px(px(10.0))
                                    .py(px(5.5))
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_size(px(12.0))
                                    .text_color(rgb(if has_text { t.text } else { t.text_faint }))
                                    .when(has_text, |el| {
                                        el.cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.chat_text_menu = None;
                                                this.copy_with_feedback("__selection__".to_string(), plain_for_block.clone(), cx);
                                            }))
                                    })
                                    .child(lang.pick("Copy Block", "复制整段")),
                            )
                            .child(div().w_full().h(px(1.0)).my(px(2.0)).bg(rgb(t.border_subtle)))
                            .child(
                                div()
                                    .id(SharedString::from(format!("chat-text-ctx-all-{bid}")))
                                    .w_full()
                                    .px(px(10.0))
                                    .py(px(5.5))
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_size(px(12.0))
                                    .text_color(rgb(if has_text { t.text } else { t.text_faint }))
                                    .when(has_text, |el| {
                                        el.cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.chat_text_menu = None;
                                                let blocks = this.live_blocks.borrow();
                                                if let (Some(first), Some(last)) = (blocks.first(), blocks.last()) {
                                                    this.selection = Some(ChatTextSelection {
                                                        anchor_key: first.key.clone(),
                                                        anchor_offset: 0,
                                                        cursor_key: last.key.clone(),
                                                        cursor_offset: last.plain.len(),
                                                        dragging: false,
                                                    });
                                                } else {
                                                    this.selection = Some(ChatTextSelection::single_block(
                                                        key_for_all.clone(),
                                                        0,
                                                        plain_for_all.len(),
                                                        false,
                                                    ));
                                                }
                                                cx.notify();
                                            }))
                                    })
                                    .child(lang.pick("Select All", "全选"))
                                    .child(div().text_size(px(10.5)).text_color(rgb(t.text_faint)).child("Ctrl+A")),
                            ),
                    ),
            )
            .with_priority(90)
            .into_any_element(),
        )
    }

    fn render_selectable_plain(
        &self,
        block_key: String,
        text: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_selectable_styled(block_key, text, Vec::new(), Vec::new(), cx)
    }

    fn render_blocked_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.status_state.as_deref() != Some("blocked") {
            return None;
        }
        let t = self.theme;
        let lang = self.lang;
        let hid = self.host_id.clone();
        let bid = self.block_id.clone();
        let approval: Option<AgentPendingApproval> = self
            .snapshot
            .as_ref()
            .and_then(|s| s.pending_approval.clone());
        let live_lines: Vec<String> = self
            .snapshot
            .as_ref()
            .map(|s| s.live_tail_lines.clone())
            .unwrap_or_default();

        let tool_badge = approval
            .as_ref()
            .map(|a| a.tool_name.clone())
            .unwrap_or_else(|| lang.pick("Approval", "待审批").to_string());
        let headline = approval
            .as_ref()
            .map(|a| a.summary.clone())
            .unwrap_or_else(|| {
                lang.pick(
                    "Agent is waiting for confirmation",
                    "Agent 正在等待你的确认",
                )
                .to_string()
            });
        let file_path = approval
            .as_ref()
            .and_then(|a| a.file_path.clone())
            .filter(|fp| fp != &headline);
        let cmd_preview = approval.as_ref().and_then(|a| a.command_preview.clone());
        let diff_preview = approval.as_ref().and_then(|a| a.diff_preview.clone());
        let show_fallback_tail = cmd_preview.is_none() && diff_preview.is_none() && !live_lines.is_empty();

        let options: Vec<AgentApprovalOption> = approval
            .map(|a| a.options)
            .filter(|opts| !opts.is_empty())
            .unwrap_or_else(|| {
                vec![
                    AgentApprovalOption {
                        label: lang.pick("Approve ⏎", "确认 ⏎").to_string(),
                        input_seq: "enter".to_string(),
                        style: "approve".to_string(),
                    },
                    AgentApprovalOption {
                        label: lang.pick("Yes", "同意 (y)").to_string(),
                        input_seq: "yes".to_string(),
                        style: "allow_session".to_string(),
                    },
                    AgentApprovalOption {
                        label: lang.pick("Reject", "拒绝 (n)").to_string(),
                        input_seq: "no".to_string(),
                        style: "reject".to_string(),
                    },
                    AgentApprovalOption {
                        label: "Esc".to_string(),
                        input_seq: "esc".to_string(),
                        style: "neutral".to_string(),
                    },
                ]
            });

        let diff_rows: Vec<AnyElement> = diff_preview
            .as_deref()
            .map(|diff| {
                diff.lines()
                    .take(20)
                    .map(|line| {
                        let (row_bg, row_fg) = if line.starts_with('+') && !line.starts_with("+++") {
                            (
                                rgba((t.online << 8) | if t.dark { 0x22 } else { 0x18 }),
                                t.online,
                            )
                        } else if line.starts_with('-') && !line.starts_with("---") {
                            (
                                rgba((t.error << 8) | if t.dark { 0x22 } else { 0x18 }),
                                t.error,
                            )
                        } else if line.starts_with("@@") {
                            (
                                rgba((t.accent << 8) | if t.dark { 0x1A } else { 0x12 }),
                                t.accent,
                            )
                        } else {
                            (rgba(0x00000000), t.text_dim)
                        };
                        div()
                            .w_full()
                            .px(px(6.0))
                            .py(px(1.0))
                            .bg(row_bg)
                            .text_color(rgb(row_fg))
                            .child(line.to_string())
                            .into_any_element()
                    })
                    .collect()
            })
            .unwrap_or_default();

        let option_buttons: Vec<AnyElement> = options
            .into_iter()
            .enumerate()
            .map(|(idx, opt)| {
                let (bg, border, fg) = match opt.style.as_str() {
                    "approve" => (
                        rgba((t.online << 8) | if t.dark { 0x3A } else { 0x28 }),
                        rgba((t.online << 8) | 0x77),
                        t.online,
                    ),
                    "allow_session" => (
                        rgba((t.accent << 8) | if t.dark { 0x32 } else { 0x20 }),
                        rgba((t.accent << 8) | 0x66),
                        t.accent,
                    ),
                    "reject" => (
                        rgba((t.error << 8) | if t.dark { 0x28 } else { 0x1A }),
                        rgba((t.error << 8) | 0x55),
                        t.error,
                    ),
                    _ => (
                        rgba(if t.dark { 0xFFFFFF12 } else { 0x0000000C }),
                        rgba((t.blocked << 8) | 0x33),
                        t.text_dim,
                    ),
                };
                let seq = opt.input_seq.clone();
                div()
                    .id(SharedString::from(format!("blk-opt-{}-{idx}", self.block_id)))
                    .px(px(9.5))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(bg)
                    .border_1()
                    .border_color(border)
                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(fg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.send_quick_input(&seq, cx);
                    }))
                    .child(opt.label)
                    .into_any_element()
            })
            .collect();

        Some(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(12.0))
                .pt(px(8.0))
                .flex()
                .flex_col()
                .items_center()
                .child(
                    div()
                        .w_full()
                        .max_w(px(760.0))
                        .p(px(10.0))
                        .rounded(px(10.0))
                        .bg(rgba((t.blocked << 8) | if t.dark { 0x1A } else { 0x10 }))
                        .border_1()
                        .border_color(rgba((t.blocked << 8) | 0x55))
                        .flex()
                        .flex_col()
                        .gap(px(7.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .min_w_0()
                                .flex_1()
                                .child(icon_alert(t.blocked, 14.0))
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded(px(4.0))
                                        .bg(rgba((t.blocked << 8) | if t.dark { 0x35 } else { 0x22 }))
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(t.blocked))
                                        .flex_shrink_0()
                                        .child(tool_badge),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(t.text))
                                        .child(headline),
                                ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("blk-open-term-{}", self.block_id)))
                                .px(px(7.0))
                                .py(px(2.5))
                                .rounded(px(5.0))
                                .cursor_pointer()
                                .flex_shrink_0()
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .text_size(px(11.0))
                                .text_color(rgb(t.text_dim))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(AgentChatPaneEvent::SwitchToTerminal {
                                        host_id: hid.clone(),
                                        block_id: bid.clone(),
                                    });
                                }))
                                .child(lang.pick("Open Terminal", "切到终端")),
                        ),
                )
                .when_some(file_path, |el, fp| {
                    el.child(
                        div()
                            .font_family(self.font_family.clone())
                            .text_size(px(11.0))
                            .text_color(rgb(t.text_dim))
                            .truncate()
                            .child(fp),
                    )
                })
                .when_some(cmd_preview, |el, cmd| {
                    el.child(
                        div()
                            .w_full()
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .bg(rgba(if t.dark { 0x00000048 } else { 0x0000000A }))
                            .border_l_2()
                            .border_color(rgb(t.blocked))
                            .font_family(self.font_family.clone())
                            .text_size(px(11.5))
                            .text_color(rgb(t.text))
                            .child(format!("$ {cmd}")),
                    )
                })
                .when(!diff_rows.is_empty(), |el| {
                    el.child(
                        div()
                            .id(SharedString::from(format!("blk-diff-{}", self.block_id)))
                            .w_full()
                            .max_h(px(180.0))
                            .overflow_y_scroll()
                            .restrict_scroll_to_axis()
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(rgba(if t.dark { 0x00000048 } else { 0x00000008 }))
                            .border_1()
                            .border_color(rgba(if t.dark { 0xFFFFFF14 } else { 0x00000012 }))
                            .font_family(self.font_family.clone())
                            .text_size(px(11.0))
                            .flex()
                            .flex_col()
                            .children(diff_rows),
                    )
                })
                .when(show_fallback_tail, |el| {
                    el.child(
                        div()
                            .w_full()
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .bg(rgba(if t.dark { 0x00000044 } else { 0x0000000A }))
                            .font_family(self.font_family.clone())
                            .text_size(px(11.0))
                            .text_color(rgb(t.text_dim))
                            .child(live_lines.join("\n")),
                    )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(option_buttons),
                ),
                )
                .into_any_element(),
        )
    }

    fn render_turn(
        &mut self,
        turn: &AgentTurn,
        kind: AgentKind,
        cwd: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let lang = self.lang;
        let expanded = self.expanded_turns.contains(&turn.id);
        let turn_id = turn.id.clone();

        let mut col = div().w_full().flex().flex_col().gap(px(10.0));

        // 1. User prompt bubble (right-aligned pill, including attached user images)
        let has_user_text = !turn.user_text.trim().is_empty();
        let has_user_images = !turn.user_images.is_empty();
        if has_user_text || has_user_images {
            let hid_u = self.host_id.clone();
            let bid_u = self.block_id.clone();
            let cwd_u = cwd.clone();
            let mut bubble = div()
                .max_w(px(560.0))
                .min_w(px(0.0))
                .overflow_hidden()
                .px(px(13.0))
                .py(px(8.5))
                .rounded(px(14.0))
                .bg(rgba((t.accent << 8) | if t.dark { 0x2E } else { 0x1D }))
                .border_1()
                .border_color(rgba((t.accent << 8) | if t.dark { 0x4A } else { 0x36 }))
                .flex()
                .flex_col()
                .gap(px(7.0));

            if has_user_images {
                bubble = bubble.child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(turn.user_images.iter().enumerate().map(|(i, img_ref)| {
                            let path = img_ref.path.clone();
                            let caption = if !img_ref.filename.is_empty() {
                                img_ref.filename.clone()
                            } else {
                                retty_core::image_preview::display_filename(&path)
                            };
                            let decoded = self.thumb_cache.get(&path).cloned();
                            let hid_c = hid_u.clone();
                            let bid_c = bid_u.clone();
                            let cwd_c = cwd_u.clone();
                            let path_c = path.clone();

                            div()
                                .id(SharedString::from(format!("usr-img-{turn_id}-{i}")))
                                .w(px(72.0))
                                .h(px(72.0))
                                .flex_shrink_0()
                                .rounded(px(8.0))
                                .overflow_hidden()
                                .bg(rgb(t.sidebar_bg))
                                .border_1()
                                .border_color(rgb(t.border))
                                .cursor_pointer()
                                .hover(move |s| s.border_color(rgb(t.accent)))
                                .tooltip(hover_tooltip(caption, None, t))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(AgentChatPaneEvent::OpenImagePreview {
                                        host_id: hid_c.clone(),
                                        block_id: bid_c.clone(),
                                        path: path_c.clone(),
                                        cwd: cwd_c.clone(),
                                    });
                                }))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(if let Some(render_img) = decoded {
                                    gpui::img(render_img)
                                        .w(px(72.0))
                                        .h(px(72.0))
                                        .object_fit(gpui::ObjectFit::Cover)
                                        .into_any_element()
                                } else {
                                    icon_image(t.text_faint, 20.0).into_any_element()
                                })
                        })),
                );
            }

            if has_user_text {
                bubble = bubble.child(
                    div()
                        .min_w(px(0.0))
                        .max_w_full()
                        .text_size(px(13.0))
                        .line_height(px(19.0))
                        .text_color(rgb(t.text))
                        .child(self.render_selectable_plain(
                            format!("usr-{turn_id}"),
                            turn.user_text.clone(),
                            cx,
                        )),
                );
            }

            col = col.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .pl(px(42.0))
                    .flex()
                    .justify_end()
                    .child(bubble),
            );
        }

        // 2. Collapsible Sheprd-style Turn Work Summary Header
        if !turn.timeline.is_empty() || turn.work_summary.is_some() {
            let summary_line = format_work_summary(turn, lang);
            let tid_toggle = turn_id.clone();
            col = col.child(
                div()
                    .id(SharedString::from(format!("turn-work-{turn_id}")))
                    .w_full()
                    .px(px(6.0))
                    .py(px(4.5))
                    .rounded(px(8.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(rgba(if t.dark { 0xFFFFFF08 } else { 0x00000006 })))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.expanded_turns.contains(&tid_toggle) {
                            this.expanded_turns.remove(&tid_toggle);
                        } else {
                            this.expanded_turns.insert(tid_toggle.clone());
                        }
                        cx.notify();
                    }))
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .child(program_badge(kind.glyph_key(), &t))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(t.text_dim))
                            .child(summary_line),
                    )
                    .child(if expanded {
                        icon_arrow_down(t.text_faint, 13.0).into_any_element()
                    } else {
                        icon_chevron_right(t.text_faint, 13.0).into_any_element()
                    }),
            );
        }

        // 3. Expanded Connected Timeline Rail (StepGroups + AgentNotes)
        if expanded && !turn.timeline.is_empty() {
            let mut rail_col = div().w_full().pl(px(4.0)).flex().flex_col();
            let total_blocks = turn.timeline.len();
            for (idx, block) in turn.timeline.iter().enumerate() {
                let is_last = idx + 1 == total_blocks;
                match block {
                    TimelineBlock::StepGroup {
                        id,
                        summary,
                        duration_secs,
                        tool_calls,
                        images,
                        ..
                    } => {
                        let cat = tool_calls
                            .first()
                            .map(|tc| tc.category)
                            .unwrap_or(ToolCategory::Other);
                        let has_err = tool_calls.iter().any(|tc| tc.is_error);
                        let icon_col = if has_err { t.error } else { t.text_dim };
                        let dur_label = duration_secs.map(format_duration);
                        let grp_label = summary.clone();
                        let grp_tools = tool_calls.clone();
                        let grp_dur = *duration_secs;
                        rail_col = rail_col.child(
                            div()
                                .id(SharedString::from(format!("sg-{id}")))
                                .w_full()
                                .flex()
                                .items_stretch()
                                .gap(px(8.0))
                                .cursor_pointer()
                                .rounded(px(7.0))
                                .hover(move |s| {
                                    s.bg(rgba(if t.dark { 0xFFFFFF09 } else { 0x00000007 }))
                                })
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.inspected_group = Some((
                                        grp_label.clone(),
                                        grp_tools.clone(),
                                        grp_dur,
                                    ));
                                    cx.notify();
                                }))
                                .child(
                                    // Left rail column
                                    div()
                                        .w(px(20.0))
                                        .flex_shrink_0()
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .child(
                                            div()
                                                .pt(px(5.0))
                                                .pb(px(3.0))
                                                .child(render_category_icon(cat, icon_col, 13.5)),
                                        )
                                        .when(!is_last, |el| {
                                            el.child(
                                                div()
                                                    .w(px(1.5))
                                                    .flex_1()
                                                    .min_h(px(8.0))
                                                    .bg(rgb(t.border_subtle)),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .py(px(4.5))
                                        .pr(px(6.0))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .text_size(px(12.5))
                                                .text_color(rgb(if has_err {
                                                    t.error
                                                } else {
                                                    t.text_dim
                                                }))
                                                .child(summary.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .flex()
                                                .items_center()
                                                .gap(px(4.0))
                                                .when_some(dur_label, |el, d| {
                                                    el.child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(t.text_faint))
                                                            .child(d),
                                                    )
                                                })
                                                .child(icon_chevron_right(t.text_faint, 12.0)),
                                        ),
                                ),
                        );
                        if !images.is_empty() {
                            rail_col = rail_col.child(
                                div()
                                    .pl(px(28.0))
                                    .py(px(4.0))
                                    .child(self.render_image_carousel(id, images, cwd.clone(), cx)),
                            );
                        }
                    }
                    TimelineBlock::AgentNote { text, .. } => {
                        rail_col = rail_col.child(
                            div()
                                .w_full()
                                .flex()
                                .items_stretch()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .w(px(20.0))
                                        .flex_shrink_0()
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .child(
                                            div()
                                                .mt(px(7.0))
                                                .mb(px(4.0))
                                                .w(px(6.0))
                                                .h(px(6.0))
                                                .rounded_full()
                                                .bg(rgb(t.border)),
                                        )
                                        .when(!is_last, |el| {
                                            el.child(
                                                div()
                                                    .w(px(1.5))
                                                    .flex_1()
                                                    .min_h(px(8.0))
                                                    .bg(rgb(t.border_subtle)),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .py(px(3.5))
                                        .text_size(px(12.5))
                                        .line_height(px(18.0))
                                        .text_color(rgb(t.text))
                                        .child(self.render_selectable_plain(
                                            format!("note-{turn_id}-{idx}"),
                                            text.clone(),
                                            cx,
                                        )),
                                ),
                        );
                    }
                }
            }
            col = col.child(rail_col);
        }

        // 4. Turn-level Image Carousel (timeline images when collapsed)
        let mut turn_images: Vec<AgentImageRef> = Vec::new();
        if !expanded {
            for b in &turn.timeline {
                if let TimelineBlock::StepGroup { images, .. } = b {
                    for img in images {
                        if !turn_images.iter().any(|x| x.path == img.path) {
                            turn_images.push(img.clone());
                        }
                    }
                }
            }
        }
        if !turn_images.is_empty() {
            col = col.child(self.render_image_carousel(&turn.id, &turn_images, cwd.clone(), cx));
        }

        // 5. Final Assistant Markdown Answer
        if let Some(ref final_md) = turn.final_response {
            if !final_md.trim().is_empty() {
                let copy_id = format!("ans-{}", turn.id);
                let is_copied = self.copied_key.as_deref() == Some(copy_id.as_str());
                let md_clone = final_md.clone();
                let copy_id_click = copy_id.clone();
                let (md_el, inline_img_paths) =
                    self.render_markdown(final_md, &turn.id, cwd.clone(), cx);
                let linked_reply_images: Vec<AgentImageRef> =
                    retty_core::agent_chat::extract_image_refs_from_markdown(final_md)
                        .into_iter()
                        .filter(|img| !inline_img_paths.contains(&img.path))
                        .collect();
                for img in &linked_reply_images {
                    self.request_thumbnail_sized(img.path.clone(), cwd.clone(), 720, cx);
                }
                col = col.child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .pl(px(4.0))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(md_el)
                        .when(!linked_reply_images.is_empty(), |el| {
                            el.child(self.render_reply_image_gallery(
                                &turn.id,
                                &linked_reply_images,
                                cwd.clone(),
                                cx,
                            ))
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .child(
                                    div()
                                        .id(SharedString::from(format!("copy-ans-{}", turn.id)))
                                        .px(px(6.5))
                                        .py(px(2.5))
                                        .rounded(px(5.0))
                                        .cursor_pointer()
                                        .hover(move |s| {
                                            s.bg(rgba(if t.dark { 0xFFFFFF0E } else { 0x0000000A }))
                                        })
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.copy_with_feedback(
                                                copy_id_click.clone(),
                                                md_clone.clone(),
                                                cx,
                                            );
                                        }))
                                        .flex()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(if is_copied {
                                            icon_check(t.online, 11.5).into_any_element()
                                        } else {
                                            icon_copy(t.text_faint, 11.5).into_any_element()
                                        })
                                        .child(
                                            div()
                                                .text_size(px(10.5))
                                                .text_color(rgb(if is_copied {
                                                    t.online
                                                } else {
                                                    t.text_faint
                                                }))
                                                .child(if is_copied {
                                                    lang.pick("Copied", "已复制")
                                                } else {
                                                    lang.pick("Copy", "复制")
                                                }),
                                        ),
                                ),
                        ),
                );
            }
        }

        col.into_any_element()
    }

    fn render_image_carousel(
        &self,
        turn_id: &str,
        images: &[AgentImageRef],
        cwd: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let hid = self.host_id.clone();
        let bid = self.block_id.clone();

        div()
            .id(SharedString::from(format!("img-strip-{turn_id}")))
            .w_full()
            .min_w(px(0.0))
            .pl(px(4.0))
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .on_scroll(|ev: &ScrollEvent, _window, cx| {
                if should_consume_horizontal_scroll(ev) {
                    cx.stop_propagation();
                }
            })
            .flex()
            .items_center()
            .gap(px(8.0))
            .children(images.iter().enumerate().map(|(i, img_ref)| {
                let path = img_ref.path.clone();
                let caption = if !img_ref.filename.is_empty() {
                    img_ref.filename.clone()
                } else {
                    retty_core::image_preview::display_filename(&path)
                };
                let decoded = self.thumb_cache.get(&path).cloned();
                let hid_c = hid.clone();
                let bid_c = bid.clone();
                let cwd_c = cwd.clone();
                let path_c = path.clone();

                div()
                    .id(SharedString::from(format!("img-tile-{turn_id}-{i}")))
                    .w(px(74.0))
                    .h(px(104.0))
                    .flex_shrink_0()
                    .rounded(px(9.0))
                    .overflow_hidden()
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border_subtle))
                    .cursor_pointer()
                    .hover(move |s| s.border_color(rgb(t.accent)))
                    .tooltip(hover_tooltip(caption, None, t))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(AgentChatPaneEvent::OpenImagePreview {
                            host_id: hid_c.clone(),
                            block_id: bid_c.clone(),
                            path: path_c.clone(),
                            cwd: cwd_c.clone(),
                        });
                    }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(if let Some(render_img) = decoded {
                        gpui::img(render_img)
                            .w(px(74.0))
                            .h(px(104.0))
                            .object_fit(gpui::ObjectFit::Cover)
                            .into_any_element()
                    } else {
                        icon_image(t.text_faint, 20.0).into_any_element()
                    })
            }))
    }

    fn render_reply_image_gallery(
        &self,
        turn_id: &str,
        images: &[AgentImageRef],
        cwd: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let hid = self.host_id.clone();
        let bid = self.block_id.clone();

        div()
            .id(SharedString::from(format!("reply-img-gallery-{turn_id}")))
            .w_full()
            .min_w(px(0.0))
            .pt(px(2.0))
            .flex()
            .flex_wrap()
            .items_start()
            .gap(px(8.0))
            .children(images.iter().enumerate().map(|(i, img_ref)| {
                let path = img_ref.path.clone();
                let caption = if !img_ref.filename.is_empty() {
                    img_ref.filename.clone()
                } else {
                    retty_core::image_preview::display_filename(&path)
                };
                let decoded = self.thumb_cache.get(&path).cloned();
                let hid_c = hid.clone();
                let bid_c = bid.clone();
                let cwd_c = cwd.clone();
                let path_c = path.clone();

                div()
                    .id(SharedString::from(format!("reply-img-{turn_id}-{i}")))
                    .w(px(236.0))
                    .rounded(px(10.0))
                    .overflow_hidden()
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border_subtle))
                    .cursor_pointer()
                    .hover(move |s| s.border_color(rgb(t.accent)))
                    .tooltip(hover_tooltip(caption.clone(), Some(path.clone()), t))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(AgentChatPaneEvent::OpenImagePreview {
                            host_id: hid_c.clone(),
                            block_id: bid_c.clone(),
                            path: path_c.clone(),
                            cwd: cwd_c.clone(),
                        });
                    }))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .w_full()
                            .h(px(142.0))
                            .bg(rgba(if t.dark { 0x00000038 } else { 0x00000008 }))
                            .flex()
                            .items_center()
                            .justify_center()
                            .overflow_hidden()
                            .child(if let Some(render_img) = decoded {
                                gpui::img(render_img)
                                    .size_full()
                                    .object_fit(gpui::ObjectFit::Contain)
                                    .into_any_element()
                            } else {
                                icon_image(t.text_faint, 22.0).into_any_element()
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .px(px(8.0))
                            .py(px(4.5))
                            .border_t_1()
                            .border_color(rgb(t.border_subtle))
                            .text_size(px(10.5))
                            .text_color(rgb(t.text_dim))
                            .truncate()
                            .child(caption),
                    )
            }))
    }

    fn render_markdown(
        &mut self,
        markdown: &str,
        scope_id: &str,
        cwd: Option<String>,
        cx: &mut Context<Self>,
    ) -> (AnyElement, HashSet<String>) {
        let t = self.theme;
        let lang = self.lang;
        let content_hash = hash_md_str(markdown);
        let content_len = markdown.len();
        let blocks: Arc<Vec<CachedMdBlock>> = if let Some(cached) = self.md_cache.get(scope_id) {
            if cached.content_hash == content_hash
                && cached.content_len == content_len
                && cached.theme_name == t.name
                && cached.theme_dark == t.dark
            {
                cached.blocks.clone()
            } else {
                let built = Arc::new(build_cached_markdown_blocks(markdown, t));
                self.md_cache.insert(
                    scope_id.to_string(),
                    CachedMarkdownEntry {
                        content_hash,
                        content_len,
                        theme_name: t.name,
                        theme_dark: t.dark,
                        blocks: built.clone(),
                    },
                );
                built
            }
        } else {
            if self.md_cache.len() >= MAX_MD_CACHE_ENTRIES {
                self.md_cache.clear();
            }
            let built = Arc::new(build_cached_markdown_blocks(markdown, t));
            self.md_cache.insert(
                scope_id.to_string(),
                CachedMarkdownEntry {
                    content_hash,
                    content_len,
                    theme_name: t.name,
                    theme_dark: t.dark,
                    blocks: built.clone(),
                },
            );
            built
        };
        let mut root = div().w_full().min_w(px(0.0)).flex().flex_col().gap(px(7.0));
        let mut inline_img_paths: HashSet<String> = HashSet::new();

        for (idx, block) in blocks.iter().enumerate() {
            match block {
                CachedMdBlock::Heading { level, styled } => {
                    let size = match *level {
                        1 => 17.5,
                        2 => 15.5,
                        3 => 14.0,
                        _ => 13.0,
                    };
                    root = root.child(
                        div()
                            .w_full()
                            .pt(px(if idx == 0 { 0.0 } else { 4.0 }))
                            .text_size(px(size))
                            .font_weight(FontWeight::BOLD)
                            .line_height(px(size + 6.0))
                            .text_color(rgb(t.text))
                            .child(self.render_selectable_styled(
                                format!("md-{scope_id}-h-{idx}"),
                                styled.plain.clone(),
                                styled.highlights.clone(),
                                styled.links.clone(),
                                cx,
                            )),
                    );
                }
                CachedMdBlock::Paragraph(styled) => {
                    root = root.child(
                        div()
                            .w_full()
                            .text_size(px(13.0))
                            .line_height(px(19.5))
                            .text_color(rgb(t.text))
                            .child(self.render_selectable_styled(
                                format!("md-{scope_id}-p-{idx}"),
                                styled.plain.clone(),
                                styled.highlights.clone(),
                                styled.links.clone(),
                                cx,
                            )),
                    );
                }
                CachedMdBlock::BulletList(items) => {
                    let mut list = div().w_full().flex().flex_col().gap(px(3.5));
                    for (li, styled) in items.iter().enumerate() {
                        list = list.child(
                            div()
                                .w_full()
                                .flex()
                                .items_start()
                                .gap(px(7.0))
                                .pl(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .line_height(px(19.0))
                                        .text_color(rgb(t.text_dim))
                                        .child("•"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .text_size(px(13.0))
                                        .line_height(px(19.0))
                                        .text_color(rgb(t.text))
                                        .child(self.render_selectable_styled(
                                            format!("md-{scope_id}-bl-{idx}-{li}"),
                                            styled.plain.clone(),
                                            styled.highlights.clone(),
                                            styled.links.clone(),
                                            cx,
                                        )),
                                ),
                        );
                    }
                    root = root.child(list);
                }
                CachedMdBlock::OrderedList(items) => {
                    let mut list = div().w_full().flex().flex_col().gap(px(3.5));
                    for (li, (num, styled)) in items.iter().enumerate() {
                        list = list.child(
                            div()
                                .w_full()
                                .flex()
                                .items_start()
                                .gap(px(7.0))
                                .pl(px(2.0))
                                .child(
                                    div()
                                        .min_w(px(18.0))
                                        .text_size(px(12.5))
                                        .line_height(px(19.0))
                                        .text_color(rgb(t.text_dim))
                                        .child(format!("{num}.")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .text_size(px(13.0))
                                        .line_height(px(19.0))
                                        .text_color(rgb(t.text))
                                        .child(self.render_selectable_styled(
                                            format!("md-{scope_id}-ol-{idx}-{li}"),
                                            styled.plain.clone(),
                                            styled.highlights.clone(),
                                            styled.links.clone(),
                                            cx,
                                        )),
                                ),
                        );
                    }
                    root = root.child(list);
                }
                CachedMdBlock::Quote(styled) => {
                    root = root.child(
                        div()
                            .w_full()
                            .pl(px(10.0))
                            .py(px(3.0))
                            .border_l_2()
                            .border_color(rgb(t.accent))
                            .text_size(px(12.5))
                            .line_height(px(18.5))
                            .text_color(rgb(t.text_dim))
                            .child(self.render_selectable_styled(
                                format!("md-{scope_id}-q-{idx}"),
                                styled.plain.clone(),
                                styled.highlights.clone(),
                                styled.links.clone(),
                                cx,
                            )),
                    );
                }
                CachedMdBlock::Image { alt, path } => {
                    inline_img_paths.insert(path.clone());
                    self.request_thumbnail_sized(path.clone(), cwd.clone(), 720, cx);
                    let decoded = self.thumb_cache.get(path).cloned();
                    let caption = if !alt.trim().is_empty() {
                        alt.clone()
                    } else {
                        retty_core::image_preview::display_filename(path)
                    };
                    let hid_c = self.host_id.clone();
                    let bid_c = self.block_id.clone();
                    let cwd_c = cwd.clone();
                    let path_c = path.clone();
                    root = root.child(
                        div()
                            .id(SharedString::from(format!("md-{scope_id}-img-{idx}")))
                            .max_w(px(460.0))
                            .w_full()
                            .rounded(px(10.0))
                            .overflow_hidden()
                            .bg(rgb(t.sidebar_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .cursor_pointer()
                            .hover(move |s| s.border_color(rgb(t.accent)))
                            .tooltip(hover_tooltip(caption.clone(), Some(path.clone()), t))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(AgentChatPaneEvent::OpenImagePreview {
                                    host_id: hid_c.clone(),
                                    block_id: bid_c.clone(),
                                    path: path_c.clone(),
                                    cwd: cwd_c.clone(),
                                });
                            }))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .w_full()
                                    .h(px(230.0))
                                    .bg(rgba(if t.dark { 0x00000038 } else { 0x00000008 }))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .overflow_hidden()
                                    .child(if let Some(render_img) = decoded {
                                        gpui::img(render_img)
                                            .size_full()
                                            .object_fit(gpui::ObjectFit::Contain)
                                            .into_any_element()
                                    } else {
                                        icon_image(t.text_faint, 24.0).into_any_element()
                                    }),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .px(px(9.0))
                                    .py(px(5.0))
                                    .border_t_1()
                                    .border_color(rgb(t.border_subtle))
                                    .text_size(px(11.0))
                                    .text_color(rgb(t.text_dim))
                                    .truncate()
                                    .child(caption),
                            ),
                    );
                }
                CachedMdBlock::Rule => {
                    root = root.child(
                        div()
                            .w_full()
                            .h(px(1.0))
                            .my(px(2.0))
                            .bg(rgb(t.border_subtle)),
                    );
                }
                CachedMdBlock::Code { language, code } => {
                    let copy_id = format!("code-{scope_id}-{idx}");
                    let is_copied = self.copied_key.as_deref() == Some(copy_id.as_str());
                    let code_click = code.clone();
                    let copy_id_click = copy_id.clone();
                    let lang_lbl = if language.is_empty() {
                        "code".to_string()
                    } else {
                        language.clone()
                    };
                    root = root.child(
                        div()
                            .w_full()
                            .rounded(px(8.0))
                            .overflow_hidden()
                            .bg(rgba(if t.dark { 0x00000048 } else { 0x00000009 }))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .w_full()
                                    .px(px(10.0))
                                    .py(px(4.5))
                                    .bg(rgba(if t.dark { 0xFFFFFF08 } else { 0x00000006 }))
                                    .border_b_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .font_family(self.font_family.clone())
                                            .text_size(px(10.5))
                                            .text_color(rgb(t.text_dim))
                                            .child(lang_lbl),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("cp-{copy_id}")))
                                            .px(px(5.0))
                                            .py(px(1.5))
                                            .rounded(px(4.0))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.copy_with_feedback(
                                                    copy_id_click.clone(),
                                                    code_click.clone(),
                                                    cx,
                                                );
                                            }))
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .child(if is_copied {
                                                icon_check(t.online, 11.0).into_any_element()
                                            } else {
                                                icon_copy(t.text_dim, 11.0).into_any_element()
                                            })
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(if is_copied {
                                                        t.online
                                                    } else {
                                                        t.text_dim
                                                    }))
                                                    .child(if is_copied {
                                                        lang.pick("Copied", "已复制")
                                                    } else {
                                                        lang.pick("Copy", "复制")
                                                    }),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("code-scroll-{scope_id}-{idx}")))
                                    .w_full()
                                    .min_w(px(0.0))
                                    .overflow_x_scroll()
                                    .restrict_scroll_to_axis()
                                    .on_scroll(|ev: &ScrollEvent, _window, cx| {
                                        if should_consume_horizontal_scroll(ev) {
                                            cx.stop_propagation();
                                        }
                                    })
                                    .px(px(10.0))
                                    .py(px(8.0))
                                    .font_family(self.font_family.clone())
                                    .text_size(px(11.5))
                                    .line_height(px(17.0))
                                    .text_color(rgb(t.text))
                                    .child(self.render_selectable_plain(
                                        format!("md-{scope_id}-code-{idx}"),
                                        code.clone(),
                                        cx,
                                    )),
                            ),
                    );
                }
                CachedMdBlock::Table {
                    col_widths,
                    total_w,
                    headers,
                    rows,
                } => {
                    let mut table_col = div()
                        .w(px(*total_w))
                        .flex_shrink_0()
                        .rounded(px(8.0))
                        .overflow_hidden()
                        .border_1()
                        .border_color(rgb(t.border_subtle))
                        .bg(rgba(if t.dark { 0xFFFFFF05 } else { 0x00000003 }))
                        .flex()
                        .flex_col();

                    // Header row
                    let mut hdr_row = div()
                        .w_full()
                        .flex()
                        .items_stretch()
                        .bg(rgba(if t.dark { 0xFFFFFF0D } else { 0x00000009 }))
                        .border_b_1()
                        .border_color(rgb(t.border_subtle));
                    for (ci, w) in col_widths.iter().enumerate() {
                        let cell = &headers[ci];
                        hdr_row = hdr_row.child(
                            div()
                                .w(px(*w))
                                .flex_shrink_0()
                                .px(px(9.0))
                                .py(px(6.5))
                                .when(ci > 0, |el| el.border_l_1().border_color(rgb(t.border_subtle)))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .line_height(px(16.5))
                                .text_color(rgb(t.text))
                                .child(self.render_selectable_styled(
                                    format!("md-{scope_id}-th-{idx}-{ci}"),
                                    cell.plain.clone(),
                                    cell.highlights.clone(),
                                    cell.links.clone(),
                                    cx,
                                )),
                        );
                    }
                    table_col = table_col.child(hdr_row);

                    // Data rows
                    for (ri, row) in rows.iter().enumerate() {
                        let mut rdiv = div()
                            .w_full()
                            .flex()
                            .items_stretch()
                            .when(ri > 0, |el| el.border_t_1().border_color(rgb(t.border_subtle)))
                            .when(ri % 2 == 1, |el| {
                                el.bg(rgba(if t.dark { 0xFFFFFF04 } else { 0x00000003 }))
                            });
                        for (ci, w) in col_widths.iter().enumerate() {
                            let cell = &row[ci];
                            rdiv = rdiv.child(
                                div()
                                    .w(px(*w))
                                    .flex_shrink_0()
                                    .px(px(9.0))
                                    .py(px(6.0))
                                    .when(ci > 0, |el| {
                                        el.border_l_1().border_color(rgb(t.border_subtle))
                                    })
                                    .text_size(px(11.5))
                                    .line_height(px(16.5))
                                    .text_color(rgb(t.text))
                                    .child(self.render_selectable_styled(
                                        format!("md-{scope_id}-td-{idx}-{ri}-{ci}"),
                                        cell.plain.clone(),
                                        cell.highlights.clone(),
                                        cell.links.clone(),
                                        cx,
                                    )),
                            );
                        }
                        table_col = table_col.child(rdiv);
                    }

                    root = root.child(
                        div()
                            .id(SharedString::from(format!("tbl-{scope_id}-{idx}")))
                            .w_full()
                            .min_w(px(0.0))
                            .flex()
                            .overflow_x_scroll()
                            .restrict_scroll_to_axis()
                            .on_scroll(|ev: &ScrollEvent, _window, cx| {
                                if should_consume_horizontal_scroll(ev) {
                                    cx.stop_propagation();
                                }
                            })
                            .pb(px(2.0))
                            .child(table_col),
                    );
                }
            }
        }

        (root.into_any_element(), inline_img_paths)
    }

    fn live_vt_screen_lines(&self, max_lines: usize) -> Vec<String> {
        self.backend
            .terminal_state(&self.host_id, &self.block_id)
            .map(|st| extract_vt_screen_lines(&st.snapshot_frame().plain_text(), max_lines))
            .filter(|v| !v.is_empty())
            .or_else(|| {
                self.snapshot
                    .as_ref()
                    .map(|s| s.vt_screen_lines.clone())
                    .filter(|v| !v.is_empty())
            })
            .or_else(|| {
                self.snapshot
                    .as_ref()
                    .map(|s| s.live_tail_lines.clone())
                    .filter(|v| !v.is_empty())
            })
            .unwrap_or_default()
    }

    fn render_live_activity_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.status_state.as_deref() != Some("working") || self.inline_vt_open {
            return None;
        }
        let t = self.theme;
        let lang = self.lang;
        let hid = self.host_id.clone();
        let bid = self.block_id.clone();
        let expanded = self.live_activity_expanded;
        let lines = self
            .snapshot
            .as_ref()
            .map(|s| s.live_tail_lines.clone())
            .unwrap_or_default();
        let preview_line = lines.last().cloned().unwrap_or_default();

        Some(
            div()
                .w_full()
                .rounded(px(10.0))
                .bg(rgba((t.working << 8) | if t.dark { 0x18 } else { 0x10 }))
                .border_1()
                .border_color(rgba((t.working << 8) | 0x42))
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "chat-live-activity-toggle-{}",
                            self.block_id
                        )))
                        .w_full()
                        .px(px(11.0))
                        .py(px(7.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(rgba((t.working << 8) | if t.dark { 0x22 } else { 0x16 })))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.live_activity_expanded = !this.live_activity_expanded;
                            cx.notify();
                        }))
                        .flex()
                        .items_center()
                        .gap(px(6.5))
                        .child(
                            div()
                                .w(px(7.0))
                                .h(px(7.0))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(rgb(t.working)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(t.working))
                                .child(lang.pick("Live terminal activity", "终端实时动态")),
                        )
                        .child(if !expanded && !preview_line.is_empty() {
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .font_family(self.font_family.clone())
                                .text_size(px(10.5))
                                .text_color(rgb(t.text_dim))
                                .child(preview_line)
                        } else {
                            div().flex_1().min_w(px(0.0))
                        })
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "chat-live-activity-open-term-{}",
                                    self.block_id
                                )))
                                .w(px(20.0))
                                .h(px(20.0))
                                .flex_shrink_0()
                                .rounded(px(5.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .tooltip(hover_tooltip(
                                    lang.pick("Open Terminal", "切回终端"),
                                    None,
                                    t,
                                ))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(AgentChatPaneEvent::SwitchToTerminal {
                                        host_id: hid.clone(),
                                        block_id: bid.clone(),
                                    });
                                }))
                                .child(icon_terminal(t.text_dim, 12.0)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.0))
                                .text_color(rgb(t.text_faint))
                                .child(if expanded { "▾" } else { "▸" }),
                        ),
                )
                .when(expanded && !lines.is_empty(), |el| {
                    el.child(
                        div()
                            .w_full()
                            .px(px(11.0))
                            .pb(px(8.5))
                            .font_family(self.font_family.clone())
                            .text_size(px(11.0))
                            .line_height(px(16.0))
                            .text_color(rgb(t.text_dim))
                            .child(lines.join("\n")),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_tasks_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tasks = self
            .snapshot
            .as_ref()
            .map(|s| &s.tasks)
            .filter(|t| !t.is_empty())?;
        let t = self.theme;
        let lang = self.lang;
        let total = tasks.len();
        let done_count = tasks
            .iter()
            .filter(|item| matches!(item.status, AgentTaskStatus::Done | AgentTaskStatus::Skipped))
            .count();
        let active_item = tasks
            .iter()
            .find(|item| item.status == AgentTaskStatus::InProgress);
        let all_done = done_count == total;
        if all_done && !self.pending_prompts.is_empty() {
            return None;
        }
        let expanded = self.tasks_expanded.unwrap_or(active_item.is_some());
        let badge_col = if all_done {
            t.online
        } else if active_item.is_some() {
            t.accent
        } else {
            t.text_dim
        };
        let header_title = if let Some(cur) = active_item {
            cur.active_form
                .clone()
                .unwrap_or_else(|| cur.title.clone())
        } else if all_done {
            if matches!(lang, Lang::Zh) {
                format!("全部 {total} 项任务已完成")
            } else {
                format!("All {total} tasks completed")
            }
        } else if matches!(lang, Lang::Zh) {
            format!("任务列表 ({done_count}/{total})")
        } else {
            format!("Tasks ({done_count}/{total})")
        };

        Some(
            div()
                .w_full()
                .mt(px(4.0))
                .flex_shrink_0()
                .rounded(px(10.0))
                .bg(rgb(t.sidebar_bg))
                .border_1()
                .border_color(rgb(t.border_subtle))
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id(SharedString::from(format!("tasks-hdr-{}", self.block_id)))
                        .w_full()
                        .px(px(10.0))
                        .py(px(6.5))
                        .cursor_pointer()
                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.tasks_expanded = Some(!expanded);
                            cx.notify();
                        }))
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded(px(99.0))
                                .bg(rgba((badge_col << 8) | if t.dark { 0x26 } else { 0x1C }))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(badge_col))
                                .child(format!("{done_count}/{total}")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(if active_item.is_some() { t.text } else { t.text_dim }))
                                .child(header_title),
                        )
                        .child(if expanded {
                            icon_arrow_down(t.text_faint, 12.0).into_any_element()
                        } else {
                            icon_arrow_up(t.text_faint, 12.0).into_any_element()
                        }),
                )
                .when(expanded, |el| {
                    el.child(div().w_full().h(px(1.0)).bg(rgb(t.border_subtle)))
                        .child(
                            div()
                                .id(SharedString::from(format!("tasks-list-{}", self.block_id)))
                                .w_full()
                                .max_h(px(152.0))
                                .overflow_y_scroll()
                                .px(px(10.0))
                                .py(px(6.0))
                                .flex()
                                .flex_col()
                                .gap(px(4.5))
                                .children(tasks.iter().map(|item| render_task_row(item, t))),
                        )
                })
                .into_any_element(),
        )
    }

    fn render_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang;
        let draft = self.composer.read(cx).text.clone();
        let has_payload = !draft.trim().is_empty() || !self.pending_attachments.is_empty();
        let is_working = self.status_state.as_deref() == Some("working");
        let show_stop = is_working && !has_payload;
        let hid = self.host_id.clone();
        let bid = self.block_id.clone();
        let upload_status = self
            .backend
            .terminal_state(&self.host_id, &self.block_id)
            .and_then(|st| st.upload_status());
        let att_count = self.pending_attachments.len();
        let img_count = self
            .pending_attachments
            .iter()
            .filter(|a| a.is_image)
            .count();

        let kind = self.active_agent_kind();
        let usage = self
            .snapshot
            .as_ref()
            .and_then(|s| s.usage.as_ref())
            .filter(|u| !u.is_empty());
        let short_model = usage
            .and_then(|u| u.model.as_deref())
            .or_else(|| self.snapshot.as_ref().and_then(|s| s.model.as_deref()))
            .map(format_short_model_name);
        let thinking_label = usage.and_then(|u| u.thinking_level.clone());
        let mode_label = usage.and_then(|u| u.mode_label.clone());
        let thinking_tooltip = match kind {
            AgentKind::Pi | AgentKind::Omp => lang.pick(
                "Click to cycle thinking level (Shift+Tab)",
                "点击循环切换思考深度 (Shift+Tab)",
            ),
            AgentKind::Agy => lang.pick(
                "Select thinking effort level",
                "选择思考深度",
            ),
            AgentKind::Claude => lang.pick(
                "Select effort level or cycle mode",
                "选择思考强度或切换模式",
            ),
            AgentKind::Codex => lang.pick(
                "Select reasoning effort level",
                "选择推理强度",
            ),
            AgentKind::Hermes => lang.pick(
                "Select reasoning effort (/reasoning)",
                "选择推理强度 (/reasoning)",
            ),
            _ => lang.pick(
                "Switch model & thinking level",
                "切换模型与思考深度",
            ),
        };

        div()
            .w_full()
            .flex_shrink_0()
            .pt(px(6.0))
            .pb(px(8.0))
            .flex()
            .flex_col()
            .gap(px(5.0))
            .when_some(upload_status, |el, msg| {
                let is_err = msg.to_ascii_lowercase().contains("fail")
                    || msg.to_ascii_lowercase().contains("error");
                let is_done = msg.to_ascii_lowercase().starts_with("attached")
                    || msg.to_ascii_lowercase().starts_with("uploaded");
                let badge_col = if is_err {
                    t.error
                } else if is_done {
                    t.online
                } else {
                    t.accent
                };
                el.child(
                    div()
                        .w_full()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .bg(rgba((badge_col << 8) | if t.dark { 0x22 } else { 0x16 }))
                        .border_1()
                        .border_color(rgba((badge_col << 8) | 0x48))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(if is_done {
                            icon_check(badge_col, 11.5).into_any_element()
                        } else {
                            div()
                                .w(px(6.5))
                                .h(px(6.5))
                                .rounded_full()
                                .bg(rgb(badge_col))
                                .into_any_element()
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(badge_col))
                                .child(msg),
                        ),
                )
            })
            .child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(16.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .when(!self.pending_attachments.is_empty(), |card| {
                        let summary_lbl = if matches!(lang, Lang::Zh) {
                            if img_count == att_count {
                                format!("已附加 {att_count} 张图片 · 发送时自动上传")
                            } else {
                                format!("已附加 {att_count} 个附件 · 发送时自动上传")
                            }
                        } else if img_count == att_count {
                            format!(
                                "{att_count} {} attached · uploads on send",
                                if att_count == 1 { "image" } else { "images" }
                            )
                        } else {
                            format!(
                                "{att_count} {} attached · uploads on send",
                                if att_count == 1 { "file" } else { "files" }
                            )
                        };
                        card.child(
                            div()
                                .w_full()
                                .px(px(2.0))
                                .pt(px(2.0))
                                .flex()
                                .flex_col()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(5.0))
                                                .child(
                                                    div()
                                                        .w(px(6.0))
                                                        .h(px(6.0))
                                                        .rounded_full()
                                                        .bg(rgb(t.online)),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(10.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(t.text_dim))
                                                        .child(summary_lbl),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "chat-att-clear-{}",
                                                    self.block_id
                                                )))
                                                .px(px(5.0))
                                                .py(px(1.5))
                                                .rounded(px(4.0))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                .text_size(px(10.5))
                                                .text_color(rgb(t.text_faint))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.pending_attachments.clear();
                                                    cx.notify();
                                                }))
                                                .child(lang.pick("Clear", "清空")),
                                        ),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .items_center()
                                        .flex_wrap()
                                        .gap(px(6.0))
                                        .children(self.pending_attachments.iter().map(|att| {
                                            let att_id = att.id;
                                            let size_lbl = att.byte_len.map(format_byte_size);
                                            if att.is_image {
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "chat-att-{att_id}"
                                                    )))
                                                    .relative()
                                                    .w(px(60.0))
                                                    .h(px(60.0))
                                                    .rounded(px(8.0))
                                                    .overflow_hidden()
                                                    .border_1()
                                                    .border_color(rgb(t.border))
                                                    .bg(rgb(t.pane_bg))
                                                    .tooltip(hover_tooltip(
                                                        att.name.clone(),
                                                        size_lbl.clone(),
                                                        t,
                                                    ))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .child(if let Some(ref thumb) = att.preview {
                                                        gpui::img(thumb.clone())
                                                            .size_full()
                                                            .object_fit(gpui::ObjectFit::Cover)
                                                            .into_any_element()
                                                    } else {
                                                        icon_image(t.text_dim, 20.0)
                                                            .into_any_element()
                                                    })
                                                    .when_some(size_lbl, |el, sz| {
                                                        el.child(
                                                            div()
                                                                .absolute()
                                                                .bottom(px(2.0))
                                                                .left(px(2.0))
                                                                .px(px(4.0))
                                                                .py(px(0.5))
                                                                .rounded(px(4.0))
                                                                .bg(rgba(0x000000B0))
                                                                .text_size(px(8.5))
                                                                .text_color(rgb(0xFFFFFF))
                                                                .child(sz),
                                                        )
                                                    })
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "chat-att-rm-{att_id}"
                                                            )))
                                                            .absolute()
                                                            .top(px(2.0))
                                                            .right(px(2.0))
                                                            .w(px(16.0))
                                                            .h(px(16.0))
                                                            .rounded_full()
                                                            .bg(rgba(0x000000B8))
                                                            .hover(|s| s.bg(rgb(t.error)))
                                                            .cursor_pointer()
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                |_, _, cx| {
                                                                    cx.stop_propagation();
                                                                },
                                                            )
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.remove_pending_attachment(
                                                                        att_id, cx,
                                                                    );
                                                                },
                                                            ))
                                                            .child(icon_close(0xFFFFFF, 9.0)),
                                                    )
                                                    .into_any_element()
                                            } else {
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "chat-att-{att_id}"
                                                    )))
                                                    .max_w(px(210.0))
                                                    .px(px(8.0))
                                                    .py(px(4.5))
                                                    .rounded(px(8.0))
                                                    .bg(rgb(t.pane_bg))
                                                    .border_1()
                                                    .border_color(rgb(t.border_subtle))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(5.0))
                                                    .child(icon_paperclip(t.text_dim, 11.5))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w(px(0.0))
                                                            .truncate()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(t.text))
                                                            .child(att.name.clone()),
                                                    )
                                                    .when_some(size_lbl, |el, sz| {
                                                        el.child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .text_size(px(9.5))
                                                                .text_color(rgb(t.text_faint))
                                                                .child(sz),
                                                        )
                                                    })
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "chat-att-rm-{att_id}"
                                                            )))
                                                            .w(px(16.0))
                                                            .h(px(16.0))
                                                            .flex_shrink_0()
                                                            .rounded_full()
                                                            .hover(move |s| {
                                                                s.bg(rgb(t.sidebar_hover))
                                                            })
                                                            .cursor_pointer()
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                |_, _, cx| {
                                                                    cx.stop_propagation();
                                                                },
                                                            )
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.remove_pending_attachment(
                                                                        att_id, cx,
                                                                    );
                                                                },
                                                            ))
                                                            .child(icon_close(t.text_dim, 9.5)),
                                                    )
                                                    .into_any_element()
                                            }
                                        })),
                                ),
                        )
                    })
                    .child(
                        // Top row inside composer card: full-width multiline input
                        div()
                            .w_full()
                            .min_h(px(36.0))
                            .px(px(2.0))
                            .child(self.composer.clone()),
                    )
                    .child(
                        // Bottom toolbar row inside composer card:
                        // Left: Attach + Inline VT + Mode pill; Right: Model + Thinking + Send/Stop
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("chat-attach-{bid}")))
                                            .w(px(28.0))
                                            .h(px(28.0))
                                            .flex_shrink_0()
                                            .rounded(px(8.0))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .tooltip(hover_tooltip(
                                                lang.pick(
                                                    "Attach file or image (or paste image)",
                                                    "添加文件或图片（也可直接粘贴截图）",
                                                ),
                                                None,
                                                t,
                                            ))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.emit(AgentChatPaneEvent::AttachFiles {
                                                    host_id: hid.clone(),
                                                    block_id: bid.clone(),
                                                });
                                            }))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(icon_paperclip(t.text_dim, 14.5)),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "chat-inline-vt-toggle-{}",
                                                self.block_id
                                            )))
                                            .w(px(28.0))
                                            .h(px(28.0))
                                            .flex_shrink_0()
                                            .rounded(px(8.0))
                                            .when(self.inline_vt_open, |el| {
                                                el.bg(rgba(
                                                    (t.accent << 8)
                                                        | if t.dark { 0x30 } else { 0x22 },
                                                ))
                                            })
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .tooltip(hover_tooltip(
                                                lang.pick(
                                                    "Toggle inline interactive VT (/model, /status, /cost)",
                                                    "展开/收起内嵌终端（交互 /命令）",
                                                ),
                                                None,
                                                t,
                                            ))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.inline_vt_open = !this.inline_vt_open;
                                                if this.inline_vt_open {
                                                    window.focus(&this.inline_vt_focus_handle, cx);
                                                }
                                                cx.notify();
                                            }))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(icon_terminal(
                                                if self.inline_vt_open {
                                                    t.accent
                                                } else {
                                                    t.text_dim
                                                },
                                                13.5,
                                            )),
                                    )
                                    .when_some(mode_label, |row, mode| {
                                        row.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "chat-mode-btn-{}",
                                                    self.block_id
                                                )))
                                                .px(px(6.5))
                                                .py(px(2.5))
                                                .rounded(px(6.0))
                                                .bg(rgba(
                                                    (t.blocked << 8)
                                                        | if t.dark { 0x24 } else { 0x18 },
                                                ))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                .tooltip(hover_tooltip(
                                                    if kind == AgentKind::OpenCode {
                                                        lang.pick(
                                                            "Click to toggle Build/Plan (Tab)",
                                                            "点击切换 Build/Plan 模式 (Tab)",
                                                        )
                                                    } else {
                                                        lang.pick(
                                                            "Click to cycle mode (Shift+Tab)",
                                                            "点击切换模式 (Shift+Tab)",
                                                        )
                                                    },
                                                    None,
                                                    t,
                                                ))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if this.active_agent_kind()
                                                        == AgentKind::OpenCode
                                                    {
                                                        this.send_quick_input("\t", cx);
                                                        this.burst_until = Some(
                                                            Instant::now()
                                                                + Duration::from_secs(5),
                                                        );
                                                    } else {
                                                        this.send_shift_tab_and_refresh(cx);
                                                    }
                                                }))
                                                .text_size(px(10.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(t.blocked))
                                                .child(mode),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .min_w(px(0.0))
                                    .child(
                                        // Model selector pill with leading circular ctx progress ring
                                        div()
                                            .id(SharedString::from(format!(
                                                "chat-model-btn-{}",
                                                self.block_id
                                            )))
                                            .px(px(6.5))
                                            .py(px(3.0))
                                            .rounded(px(6.0))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .tooltip(hover_tooltip(
                                                lang.pick("Switch model", "切换模型"),
                                                None,
                                                t,
                                            ))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.toggle_model_menu(cx);
                                            }))
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .when_some(
                                                usage.and_then(|u| {
                                                    u.context_percent.map(|p| {
                                                        (p, u.context_tokens, u.context_window)
                                                    })
                                                }),
                                                |btn, (ctx_pct, ctx_toks, ctx_win)| {
                                                    let clamped = ctx_pct.min(100);
                                                    let ring_col = if clamped >= 90 {
                                                        t.error
                                                    } else if clamped >= 70 {
                                                        t.blocked
                                                    } else {
                                                        t.online
                                                    };
                                                    let track_rgba = if t.dark {
                                                        0xFFFFFF28u32
                                                    } else {
                                                        0x0000001Eu32
                                                    };
                                                    let tip_sub = match (ctx_toks > 0, ctx_win) {
                                                        (true, Some(win)) if win > 0 => Some(format!(
                                                            "{} / {} tokens",
                                                            format_compact_tokens(ctx_toks),
                                                            format_compact_tokens(win)
                                                        )),
                                                        (true, _) => Some(format!(
                                                            "{} tokens",
                                                            format_compact_tokens(ctx_toks)
                                                        )),
                                                        _ => None,
                                                    };
                                                    let tip_title = if matches!(lang, Lang::Zh) {
                                                        format!("上下文已用 {clamped}%")
                                                    } else {
                                                        format!("Context window {clamped}%")
                                                    };
                                                    btn.child(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "chat-ctx-ring-{}",
                                                                self.block_id
                                                            )))
                                                            .relative()
                                                            .w(px(11.0))
                                                            .h(px(11.0))
                                                            .flex_shrink_0()
                                                            .rounded_full()
                                                            .tooltip(hover_tooltip(
                                                                tip_title, tip_sub, t,
                                                            ))
                                                            .child(
                                                                canvas(
                                                                    |_, _, _| (),
                                                                    move |bounds, _, window, _| {
                                                                        let cx = f32::from(
                                                                            bounds.origin.x,
                                                                        ) + f32::from(
                                                                            bounds.size.width,
                                                                        ) * 0.5;
                                                                        let cy = f32::from(
                                                                            bounds.origin.y,
                                                                        ) + f32::from(
                                                                            bounds.size.height,
                                                                        ) * 0.5;
                                                                        let rad = (f32::from(
                                                                            bounds.size.width,
                                                                        )
                                                                        .min(f32::from(
                                                                            bounds.size.height,
                                                                        ))
                                                                            * 0.5)
                                                                            - 1.2;
                                                                        if rad <= 1.0 {
                                                                            return;
                                                                        }
                                                                        let segs = 28usize;
                                                                        let mut track =
                                                                            PathBuilder::stroke(
                                                                                px(1.6),
                                                                            );
                                                                        for i in 0..=segs {
                                                                            let a = -std::f32::consts::FRAC_PI_2
                                                                                + (i as f32 / segs as f32)
                                                                                    * std::f32::consts::TAU;
                                                                            let pt = point(
                                                                                px(cx + rad * a.cos()),
                                                                                px(cy + rad * a.sin()),
                                                                            );
                                                                            if i == 0 {
                                                                                track.move_to(pt);
                                                                            } else {
                                                                                track.line_to(pt);
                                                                            }
                                                                        }
                                                                        if let Ok(path) =
                                                                            track.build()
                                                                        {
                                                                            window.paint_path(
                                                                                path,
                                                                                rgba(track_rgba),
                                                                            );
                                                                        }
                                                                        let frac = (clamped.max(2)
                                                                            as f32)
                                                                            / 100.0;
                                                                        let arc_segs =
                                                                            ((segs as f32 * frac)
                                                                                .ceil()
                                                                                as usize)
                                                                                .max(2);
                                                                        let mut arc =
                                                                            PathBuilder::stroke(
                                                                                px(1.6),
                                                                            );
                                                                        for i in 0..=arc_segs {
                                                                            let a = -std::f32::consts::FRAC_PI_2
                                                                                + (i as f32
                                                                                    / arc_segs
                                                                                        as f32)
                                                                                    * frac
                                                                                    * std::f32::consts::TAU;
                                                                            let pt = point(
                                                                                px(cx + rad * a.cos()),
                                                                                px(cy + rad * a.sin()),
                                                                            );
                                                                            if i == 0 {
                                                                                arc.move_to(pt);
                                                                            } else {
                                                                                arc.line_to(pt);
                                                                            }
                                                                        }
                                                                        if let Ok(path) =
                                                                            arc.build()
                                                                        {
                                                                            window.paint_path(
                                                                                path,
                                                                                rgb(ring_col),
                                                                            );
                                                                        }
                                                                    },
                                                                )
                                                                .absolute()
                                                                .inset_0(),
                                                            ),
                                                    )
                                                },
                                            )
                                            .child(
                                                div()
                                                    .max_w(px(160.0))
                                                    .truncate()
                                                    .text_size(px(11.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(t.text_dim))
                                                    .child(short_model.unwrap_or_else(|| {
                                                        lang.pick("Model", "模型").to_string()
                                                    })),
                                            )
                                            .child(icon_arrow_down(t.text_faint, 9.5)),
                                    )
                                    .child(
                                        // Thinking / Effort level pill
                                        div()
                                            .id(SharedString::from(format!(
                                                "chat-thinking-btn-{}",
                                                self.block_id
                                            )))
                                            .px(px(6.5))
                                            .py(px(3.0))
                                            .rounded(px(6.0))
                                            .bg(rgba(if thinking_label.is_some() {
                                                (t.accent << 8)
                                                    | if t.dark { 0x1E } else { 0x12 }
                                            } else if t.dark {
                                                0xFFFFFF0A
                                            } else {
                                                0x00000007
                                            }))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .tooltip(hover_tooltip(thinking_tooltip, None, t))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                match this.active_agent_kind() {
                                                    AgentKind::Pi | AgentKind::Omp => {
                                                        this.send_shift_tab_and_refresh(cx);
                                                    }
                                                    AgentKind::Agy
                                                    | AgentKind::Claude
                                                    | AgentKind::Hermes
                                                    | AgentKind::Codex => {
                                                        this.session_menu_open = false;
                                                        this.model_menu_open = false;
                                                        this.thinking_menu_open =
                                                            !this.thinking_menu_open;
                                                        if this.thinking_menu_open
                                                            && matches!(
                                                                this.active_agent_kind(),
                                                                AgentKind::Agy | AgentKind::Codex
                                                            )
                                                            && this.model_catalog.as_ref().map(|c| c.agent)
                                                                != Some(this.active_agent_kind())
                                                        {
                                                            this.refresh_model_catalog(false, cx);
                                                        }
                                                        cx.notify();
                                                    }
                                                    _ => {
                                                        this.toggle_model_menu(cx);
                                                    }
                                                }
                                            }))
                                            .flex()
                                            .items_center()
                                            .gap(px(3.0))
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(if thinking_label.is_some() {
                                                        t.accent
                                                    } else {
                                                        t.text_faint
                                                    }))
                                                    .child(match thinking_label {
                                                        Some(lvl) => format!("✦ {lvl}"),
                                                        None => format!(
                                                            "✦ {}",
                                                            lang.pick("Think", "思考")
                                                        ),
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "chat-send-{}",
                                                self.block_id
                                            )))
                                            .w(px(28.0))
                                            .h(px(28.0))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(if show_stop {
                                                rgb(t.error)
                                            } else if has_payload {
                                                rgb(t.accent)
                                            } else {
                                                rgba(if t.dark {
                                                    0xFFFFFF12
                                                } else {
                                                    0x0000000D
                                                })
                                                .into()
                                            })
                                            .when(show_stop || has_payload, |el| {
                                                el.cursor_pointer()
                                            })
                                            .tooltip(hover_tooltip(
                                                if show_stop {
                                                    lang.pick(
                                                        "Stop agent (Ctrl+C)",
                                                        "停止 Agent (Ctrl+C)",
                                                    )
                                                } else if self.is_agent_busy()
                                                    || !self.queued_messages.is_empty()
                                                {
                                                    lang.pick(
                                                        "Queue follow-up message",
                                                        "加入待发送队列（空闲时自动发送）",
                                                    )
                                                } else {
                                                    lang.pick("Send prompt", "发送消息")
                                                },
                                                if show_stop {
                                                    None
                                                } else {
                                                    Some("⏎".to_string())
                                                },
                                                t,
                                            ))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if show_stop {
                                                    this.send_quick_input("\x03", cx);
                                                } else {
                                                    let txt =
                                                        this.composer.read(cx).text.clone();
                                                    this.submit_prompt(txt, window, cx);
                                                }
                                            }))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(if show_stop {
                                                icon_stop(0xFFFFFF, 13.0).into_any_element()
                                            } else {
                                                icon_send_up(
                                                    if has_payload {
                                                        0xFFFFFF
                                                    } else {
                                                        t.text_faint
                                                    },
                                                    14.0,
                                                )
                                                .into_any_element()
                                            }),
                                    ),
                            ),
                    ),
            )
            .child(self.render_footer_strip(cx))
    }

    fn render_at_mention_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (at_idx, matches) = self.filtered_at_mentions()?;
        if matches.is_empty() && !self.workspace_files_loading {
            return None;
        }
        let t = self.theme;
        let lang = self.lang;
        let selected = if matches.is_empty() {
            0
        } else {
            self.at_selected_idx.min(matches.len() - 1)
        };

        Some(
            div()
                .w_full()
                .flex_shrink_0()
                .pb(px(2.0))
                .child(
                    div()
                        .id(SharedString::from(format!("chat-at-menu-{}", self.block_id)))
                        .w_full()
                        .max_h(px(236.0))
                        .overflow_y_scroll()
                        .p(px(5.0))
                        .rounded(px(10.0))
                        .bg(rgb(t.sidebar_bg))
                        .border_1()
                        .border_color(rgb(t.border))
                        .shadow_md()
                        .flex()
                        .flex_col()
                        .gap(px(1.5))
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(2.5))
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(t.text_faint))
                                        .child(lang.pick("Files (@ mention)", "引用文件 (@)")),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(rgb(t.text_faint))
                                        .child("↑↓ · Tab · ⏎ · Esc"),
                                ),
                        )
                        .when(matches.is_empty() && self.workspace_files_loading, |el| {
                            el.child(
                                div()
                                    .px(px(8.0))
                                    .py(px(6.0))
                                    .text_size(px(11.5))
                                    .text_color(rgb(t.text_dim))
                                    .child(lang.pick("Scanning workspace files…", "正在扫描工作区文件…")),
                            )
                        })
                        .children(matches.into_iter().enumerate().map(|(i, item)| {
                            let is_sel = i == selected;
                            let path_click = item.path.clone();
                            div()
                                .id(SharedString::from(format!(
                                    "at-item-{}-{i}",
                                    self.block_id
                                )))
                                .px(px(8.0))
                                .py(px(4.5))
                                .rounded(px(6.5))
                                .cursor_pointer()
                                .when(is_sel, |el| {
                                    el.bg(rgba((t.accent << 8) | if t.dark { 0x2C } else { 0x1E }))
                                })
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.apply_at_mention(at_idx, &path_click, window, cx);
                                }))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .min_w(px(0.0))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .font_family(self.font_family.clone())
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(if is_sel { t.accent } else { t.text }))
                                                .child(item.name),
                                        )
                                        .when(!item.parent.is_empty(), |row| {
                                            row.child(
                                                div()
                                                    .min_w(px(0.0))
                                                    .truncate()
                                                    .font_family(self.font_family.clone())
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(t.text_faint))
                                                    .child(item.parent),
                                            )
                                        }),
                                )
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_slash_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let matches = self.filtered_slash_commands();
        if matches.is_empty() {
            return None;
        }
        let t = self.theme;
        let lang = self.lang;
        let selected = self.slash_selected_idx.min(matches.len() - 1);

        Some(
            div()
                .w_full()
                .flex_shrink_0()
                .pb(px(2.0))
                .child(
                    div()
                        .id(SharedString::from(format!("chat-slash-menu-{}", self.block_id)))
                        .w_full()
                        .max_h(px(236.0))
                        .overflow_y_scroll()
                        .p(px(5.0))
                        .rounded(px(10.0))
                        .bg(rgb(t.sidebar_bg))
                        .border_1()
                        .border_color(rgb(t.border))
                        .shadow_md()
                        .flex()
                        .flex_col()
                        .gap(px(1.5))
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(2.5))
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(t.text_faint))
                                        .child(lang.pick("Slash Commands", "斜杠命令")),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(rgb(t.text_faint))
                                        .child("↑↓ · Tab · ⏎ · Esc"),
                                ),
                        )
                        .children(matches.into_iter().enumerate().map(|(i, cmd)| {
                            let is_sel = i == selected;
                            let cmd_click = cmd.clone();
                            div()
                                .id(SharedString::from(format!(
                                    "slash-item-{}-{i}",
                                    self.block_id
                                )))
                                .px(px(8.0))
                                .py(px(5.0))
                                .rounded(px(6.5))
                                .cursor_pointer()
                                .when(is_sel, |el| {
                                    el.bg(rgba((t.accent << 8) | if t.dark { 0x2C } else { 0x1E }))
                                })
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.run_slash_command_now(&cmd_click, window, cx);
                                }))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .min_w(px(0.0))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .font_family(self.font_family.clone())
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(if is_sel { t.accent } else { t.text }))
                                                .child(cmd.command),
                                        )
                                        .when_some(cmd.args_hint, |el, hint| {
                                            el.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .font_family(self.font_family.clone())
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(t.text_faint))
                                                    .child(hint),
                                            )
                                        })
                                        .child(
                                            div()
                                                .min_w(px(0.0))
                                                .truncate()
                                                .text_size(px(11.5))
                                                .text_color(rgb(t.text_dim))
                                                .child(cmd.description),
                                        ),
                                )
                                .when(cmd.kind == SlashCommandKind::Interactive, |el| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(5.0))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(rgba(if t.dark { 0xFFFFFF10 } else { 0x0000000A }))
                                            .font_family(self.font_family.clone())
                                            .text_size(px(9.5))
                                            .text_color(rgb(t.text_dim))
                                            .child("VT"),
                                    )
                                })
                        })),
                )
                .into_any_element(),
        )
    }

    fn open_interactive_slash_command(
        &mut self,
        cmd: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session_menu_open = false;
        self.thinking_menu_open = false;
        self.inline_vt_open = true;
        self.inline_vt_cmd_label = Some(cmd.clone());
        self.burst_until = Some(Instant::now() + Duration::from_secs(15));
        self.backend.agent_chat_send_prompt(
            self.host_id.clone(),
            self.session_id.clone(),
            self.block_id.clone(),
            cmd,
        );
        let vt_focus = self.inline_vt_focus_handle.clone();
        window.defer(cx, move |window, cx| {
            window.focus(&vt_focus, cx);
        });
        cx.notify();
    }

    fn send_shift_tab_and_refresh(&mut self, cx: &mut Context<Self>) {
        self.thinking_menu_open = false;
        self.send_quick_input("\x1b[Z", cx);
        self.burst_until = Some(Instant::now() + Duration::from_secs(5));
        cx.spawn(async move |weak, cx| {
            tokio::time::sleep(Duration::from_millis(180)).await;
            let _ = cx.update(|cx| {
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |v, cx| v.trigger_refresh(false, false, cx));
                }
            });
            tokio::time::sleep(Duration::from_millis(450)).await;
            let _ = cx.update(|cx| {
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |v, cx| v.trigger_refresh(false, false, cx));
                }
            });
        })
        .detach();
    }

    fn toggle_model_menu(&mut self, cx: &mut Context<Self>) {
        self.session_menu_open = false;
        self.thinking_menu_open = false;
        self.model_menu_open = !self.model_menu_open;
        if self.model_menu_open {
            let kind = self.active_agent_kind();
            let needs_fetch = self
                .model_catalog
                .as_ref()
                .map(|c| c.agent != kind || c.models.is_empty())
                .unwrap_or(true);
            if needs_fetch && !self.model_catalog_loading {
                self.refresh_model_catalog(false, cx);
            }
        }
        cx.notify();
    }

    fn refresh_model_catalog(&mut self, force: bool, cx: &mut Context<Self>) {
        let kind = self.active_agent_kind();
        self.model_catalog_loading = true;
        self.model_catalog_error = None;
        cx.notify();
        let rx = self.backend.agent_chat_list_models(
            self.host_id.clone(),
            self.session_id.clone(),
            self.block_id.clone(),
            kind,
            force,
        );
        cx.spawn(async move |weak, cx| {
            let res = rx.recv().await;
            let _ = cx.update(|cx| {
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |this, cx| {
                        this.model_catalog_loading = false;
                        match res {
                            Ok(Ok(cat)) => {
                                this.model_catalog = Some(cat);
                                this.model_catalog_error = None;
                            }
                            Ok(Err(e)) => {
                                this.model_catalog_error = Some(e.to_string());
                            }
                            Err(_) => {
                                this.model_catalog_error = Some("Cancelled".to_string());
                            }
                        }
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    fn select_graphical_model(
        &mut self,
        model_id: Option<String>,
        model_label: Option<String>,
        effort: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.model_menu_open = false;
        self.thinking_menu_open = false;
        self.model_switching = true;
        self.burst_until = Some(Instant::now() + Duration::from_secs(7));
        let kind = self.active_agent_kind();
        let rx = self.backend.agent_chat_switch_model(
            self.host_id.clone(),
            self.session_id.clone(),
            self.block_id.clone(),
            kind,
            model_id,
            model_label,
            effort,
        );
        cx.spawn(async move |weak, cx| {
            let _ = rx.recv().await;
            tokio::time::sleep(Duration::from_millis(350)).await;
            let _ = cx.update(|cx| {
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |this, cx| {
                        this.model_switching = false;
                        this.trigger_refresh(false, false, cx);
                    });
                }
            });
            tokio::time::sleep(Duration::from_millis(850)).await;
            let _ = cx.update(|cx| {
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |this, cx| {
                        this.trigger_refresh(false, false, cx);
                    });
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn send_direct_effort_command(&mut self, level: &str, cx: &mut Context<Self>) {
        self.select_graphical_model(None, None, Some(level.to_string()), cx);
    }

    fn render_inline_vt_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.inline_vt_open {
            return None;
        }
        let t = self.theme;
        let lang = self.lang;
        let hid = self.host_id.clone();
        let bid = self.block_id.clone();

        // Read directly from the live in-memory libghostty-vt frame for 0ms interactive updates,
        // falling back to snapshot.vt_screen_lines if terminal_state is temporarily absent.
        let lines = self.live_vt_screen_lines(22);

        let title_label = self
            .inline_vt_cmd_label
            .clone()
            .unwrap_or_else(|| lang.pick("Inline Terminal", "内嵌终端").to_string());
        let vt_bg = rgb(if t.dark { 0x0B0E14 } else { 0x151921 });
        let vt_fg = rgb(0xDCE4F0);

        let key_btn = |id_suffix: &str,
                       label: &'static str,
                       seq: &'static str,
                       primary: bool| {
            div()
                .id(SharedString::from(format!(
                    "ivt-k-{id_suffix}-{}",
                    self.block_id
                )))
                .px(px(7.5))
                .py(px(3.0))
                .rounded(px(5.5))
                .bg(if primary {
                    rgb(t.accent).into()
                } else {
                    rgba(if t.dark { 0xFFFFFF10 } else { 0x0000000C })
                })
                .hover(move |s| {
                    s.bg(if primary {
                        rgb(t.accent)
                    } else {
                        rgb(t.sidebar_hover)
                    })
                })
                .cursor_pointer()
                .font_family(self.font_family.clone())
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if primary { 0xFFFFFF } else { t.text }))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.focus(&this.inline_vt_focus_handle, cx);
                    this.send_quick_input(seq, cx);
                }))
                .child(label)
        };

        Some(
            div()
                .w_full()
                .flex_shrink_0()
                .pt(px(4.0))
                .pb(px(2.0))
                .child(
                    div()
                        .id(SharedString::from(format!("chat-inline-vt-{}", self.block_id)))
                        .track_focus(&self.inline_vt_focus_handle)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                window.focus(&this.inline_vt_focus_handle, cx);
                                cx.stop_propagation();
                            }),
                        )
                        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                            let ks = &ev.keystroke;
                            if ks.modifiers.control && ks.key.eq_ignore_ascii_case("c") {
                                this.send_quick_input("\x03", cx);
                                cx.stop_propagation();
                                return;
                            }
                            let seq: Option<String> = match ks.key.to_ascii_lowercase().as_str() {
                                "up" => Some("\x1b[A".to_string()),
                                "down" => Some("\x1b[B".to_string()),
                                "right" => Some("\x1b[C".to_string()),
                                "left" => Some("\x1b[D".to_string()),
                                "enter" | "return" => Some("\r".to_string()),
                                "tab" => Some(if ks.modifiers.shift { "\x1b[Z" } else { "\t" }.to_string()),
                                "escape" => Some("\x1b".to_string()),
                                "backspace" => Some("\x7f".to_string()),
                                "space" => Some(" ".to_string()),
                                _ => ks
                                    .key_char
                                    .as_deref()
                                    .filter(|s| !s.is_empty() && !ks.modifiers.platform && !ks.modifiers.control)
                                    .map(String::from),
                            };
                            if let Some(s) = seq {
                                this.backend.send(HostCommand::WriteBlock {
                                    host_id: this.host_id.clone(),
                                    session_id: this.session_id.clone(),
                                    block_id: this.block_id.clone(),
                                    text: s,
                                });
                                this.burst_until = Some(Instant::now() + Duration::from_secs(10));
                                cx.stop_propagation();
                                cx.notify();
                            }
                        }))
                        .w_full()
                        .rounded(px(10.0))
                        .bg(rgb(t.sidebar_bg))
                        .border_1()
                        .border_color(rgba((t.accent << 8) | if t.dark { 0x66 } else { 0x48 }))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .child(
                            // Header
                            div()
                                .w_full()
                                .px(px(10.0))
                                .py(px(5.5))
                                .border_b_1()
                                .border_color(rgb(t.border_subtle))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .min_w(px(0.0))
                                        .child(
                                            div()
                                                .w(px(6.5))
                                                .h(px(6.5))
                                                .rounded_full()
                                                .bg(rgb(t.online)),
                                        )
                                        .child(
                                            div()
                                                .font_family(self.font_family.clone())
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(t.text))
                                                .child(title_label),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(10.0))
                                                .text_color(rgb(t.text_faint))
                                                .child(lang.pick(
                                                    "Click to focus · ↑↓ ⏎ Esc",
                                                    "点击聚焦 · ↑↓ ⏎ Esc",
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "ivt-open-full-{}",
                                                    self.block_id
                                                )))
                                                .px(px(6.0))
                                                .py(px(2.0))
                                                .rounded(px(5.0))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                .text_size(px(10.5))
                                                .text_color(rgb(t.text_dim))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .on_click(cx.listener(move |_, _, _, cx| {
                                                    cx.emit(AgentChatPaneEvent::SwitchToTerminal {
                                                        host_id: hid.clone(),
                                                        block_id: bid.clone(),
                                                    });
                                                }))
                                                .child(lang.pick("Full Terminal", "完整终端")),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "ivt-close-{}",
                                                    self.block_id
                                                )))
                                                .w(px(20.0))
                                                .h(px(20.0))
                                                .rounded(px(5.0))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if this.inline_vt_cmd_label.take().is_some() {
                                                        this.send_quick_input("\x1b", cx);
                                                    }
                                                    this.inline_vt_open = false;
                                                    cx.notify();
                                                }))
                                                .child(icon_close(t.text_dim, 11.0)),
                                        ),
                                ),
                        )
                        .child(
                            // Live monospace VT screen viewport
                            div()
                                .id(SharedString::from(format!(
                                    "ivt-scroll-{}",
                                    self.block_id
                                )))
                                .w_full()
                                .max_h(px(210.0))
                                .overflow_y_scroll()
                                .px(px(10.0))
                                .py(px(7.0))
                                .bg(vt_bg)
                                .font_family(self.font_family.clone())
                                .text_size(px(11.0))
                                .line_height(px(15.5))
                                .text_color(vt_fg)
                                .child(if lines.is_empty() {
                                    lang.pick("Waiting for terminal output…", "等待终端输出…")
                                        .to_string()
                                } else {
                                    lines.join("\n")
                                }),
                        )
                        .child(
                            // Touch/click control bar
                            div()
                                .w_full()
                                .px(px(8.0))
                                .py(px(5.0))
                                .border_t_1()
                                .border_color(rgb(t.border_subtle))
                                .flex()
                                .items_center()
                                .flex_wrap()
                                .gap(px(4.5))
                                .child(key_btn("up", "↑", "\x1b[A", false))
                                .child(key_btn("down", "↓", "\x1b[B", false))
                                .child(key_btn("left", "←", "\x1b[D", false))
                                .child(key_btn("right", "→", "\x1b[C", false))
                                .child(key_btn("tab", "Tab", "\t", false))
                                .child(key_btn("stab", "⇧Tab", "\x1b[Z", false))
                                .child(key_btn("space", "Space", " ", false))
                                .child(key_btn("enter", "⏎", "\r", true))
                                .child(key_btn("esc", "Esc", "\x1b", false))
                                .child(key_btn("ctrlc", "Ctrl+C", "\x03", false)),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_footer_strip(&self, cx: &mut Context<Self>) -> AnyElement {
        let usage = self
            .snapshot
            .as_ref()
            .and_then(|s| s.usage.as_ref())
            .filter(|u| !u.is_empty());
        let t = self.theme;
        let lang = self.lang;
        let kind = self.active_agent_kind();
        let bid = self.block_id.clone();

        let usage_cmd = match kind {
            AgentKind::Codex => "/status",
            AgentKind::Omp | AgentKind::Pi => "/session",
            AgentKind::OpenCode => "/sessions",
            _ => "/usage",
        };
        let has_usage_metrics = usage.is_some_and(|u| {
            u.plan_label.is_some()
                || u.context_percent.is_some()
                || u.context_tokens > 0
                || !u.quota_windows.is_empty()
                || u.cost_label.as_deref().is_some_and(|c| c != "$0.00")
        });
        let status_dot: Option<u32> = match self.status_state.as_deref() {
            Some("working") => Some(t.working),
            Some("blocked") => Some(t.blocked),
            Some("error") => Some(t.error),
            _ => None,
        };
        let session_label = self
            .snapshot
            .as_ref()
            .map(|s| s.title.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| lang.pick("Sessions", "会话列表").to_string());

        let meter_bar = |pct: u8, width: f32| {
            let clamped = pct.min(100) as f32;
            let fill_w = (width * (clamped / 100.0)).max(if pct > 0 { 2.0 } else { 0.0 });
            let fill_col = if pct >= 90 {
                t.error
            } else if pct >= 70 {
                t.blocked
            } else {
                t.online
            };
            div()
                .w(px(width))
                .h(px(4.5))
                .rounded_full()
                .bg(rgba(if t.dark { 0xFFFFFF18 } else { 0x00000014 }))
                .overflow_hidden()
                .child(div().h_full().w(px(fill_w)).rounded_full().bg(rgb(fill_col)))
        };

        let usage_tooltip_title = {
            let mut parts: Vec<String> = Vec::new();
            if let Some(u) = usage {
                if let Some(ref p) = u.plan_label {
                    parts.push(p.clone());
                }
                if let Some(ctx_pct) = u.context_percent {
                    if u.context_tokens > 0 {
                        parts.push(format!(
                            "ctx {ctx_pct}% ({})",
                            format_compact_tokens(u.context_tokens)
                        ));
                    } else {
                        parts.push(format!("ctx {ctx_pct}%"));
                    }
                } else if u.context_tokens > 0 {
                    parts.push(format!("{} tok", format_compact_tokens(u.context_tokens)));
                }
                for qw in u.quota_windows.iter().take(2) {
                    if let Some(ref rh) = qw.reset_hint {
                        parts.push(format!("{} {}% ({rh})", qw.label, qw.used_percent));
                    } else {
                        parts.push(format!("{} {}%", qw.label, qw.used_percent));
                    }
                }
            }
            if parts.is_empty() {
                lang.pick("Agent Usage", "Agent 用量").to_string()
            } else {
                parts.join(" · ")
            }
        };
        let usage_tooltip_sub = if matches!(lang, Lang::Zh) {
            format!("点击执行 {usage_cmd} 刷新用量与配额")
        } else {
            format!("Click to run {usage_cmd} & refresh quota")
        };

        div()
            .w_full()
            .pt(px(2.0))
            .px(px(2.0))
            .flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(6.0))
            .child(
                // Left: compact session switcher + refresh + optional copied badge
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .min_w(px(0.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("chat-sess-btn-{bid}")))
                            .max_w(px(210.0))
                            .px(px(5.0))
                            .py(px(1.5))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                            .tooltip(hover_tooltip(
                                lang.pick("Switch agent session", "切换 Agent 会话"),
                                None,
                                t,
                            ))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.session_menu_open = !this.session_menu_open;
                                if this.session_menu_open {
                                    this.load_session_list(cx);
                                }
                                cx.notify();
                            }))
                            .flex()
                            .items_center()
                            .gap(px(4.5))
                            .when_some(status_dot, |el, col| {
                                el.child(
                                    div()
                                        .w(px(5.5))
                                        .h(px(5.5))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(rgb(col)),
                                )
                            })
                            .child(
                                div()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(10.5))
                                    .text_color(rgb(t.text_dim))
                                    .child(session_label),
                            )
                            .child(icon_arrow_down(t.text_faint, 10.0)),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("chat-refresh-{bid}")))
                            .w(px(20.0))
                            .h(px(20.0))
                            .flex_shrink_0()
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .tooltip(hover_tooltip(
                                lang.pick("Refresh transcript", "刷新对话记录"),
                                None,
                                t,
                            ))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.trigger_refresh(true, false, cx);
                            }))
                            .child(icon_refresh(
                                if self.is_refreshing {
                                    t.accent
                                } else {
                                    t.text_faint
                                },
                                11.0,
                            )),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("chat-follow-{bid}")))
                            .h(px(20.0))
                            .px(px(6.0))
                            .flex_shrink_0()
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .when(self.follow_latest, |el| {
                                el.bg(rgba((t.accent << 8) | if t.dark { 0x28 } else { 0x1A }))
                            })
                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                            .flex()
                            .items_center()
                            .gap(px(3.0))
                            .tooltip(hover_tooltip(
                                if self.follow_latest {
                                    lang.pick(
                                        "Following latest reply — click to pause auto-scroll",
                                        "已开启自动跟随最新 — 点击暂停",
                                    )
                                } else {
                                    lang.pick(
                                        "Follow latest reply — click to auto-scroll on new messages",
                                        "开启后有新回复自动滚动到底部",
                                    )
                                },
                                None,
                                t,
                            ))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.follow_latest = !this.follow_latest;
                                this.user_disabled_follow = !this.follow_latest;
                                if this.follow_latest {
                                    this.needs_scroll_bottom = true;
                                    this.scroll_handle.scroll_to_bottom();
                                }
                                cx.notify();
                            }))
                            .child(icon_arrow_down(
                                if self.follow_latest {
                                    t.accent
                                } else {
                                    t.text_faint
                                },
                                10.0,
                            ))
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .font_weight(if self.follow_latest {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(rgb(if self.follow_latest {
                                        t.accent
                                    } else {
                                        t.text_faint
                                    }))
                                    .child(lang.pick("Latest", "最新")),
                            ),
                    )
                    .when(self.copied_key.as_deref() == Some("__selection__"), |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .px(px(5.5))
                                .py(px(1.0))
                                .rounded(px(99.0))
                                .bg(rgba((t.online << 8) | if t.dark { 0x26 } else { 0x1C }))
                                .flex()
                                .items_center()
                                .gap(px(3.0))
                                .child(icon_check(t.online, 9.5))
                                .child(
                                    div()
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(t.online))
                                        .child(lang.pick("Copied", "已复制")),
                                ),
                        )
                    }),
            )
            .child(
                // Right: dedicated Usage / Quota status bar (Mode + Model + Thinking now live inside the composer)
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(4.0))
                    .when(
                        self.agent_kind_hint != AgentKind::Unknown
                            && (has_usage_metrics
                                || matches!(
                                    kind,
                                    AgentKind::Agy | AgentKind::Claude | AgentKind::Codex
                                )),
                        |row| {
                            let usage_opt = usage;
                            let is_probing = self.usage_probe_in_flight;
                            row.child(
                                // Dedicated Usage / Quota pill (only shown when a foreground agent is running)
                                div()
                                    .id(SharedString::from(format!("chat-usage-bar-{bid}")))
                                    .px(px(5.0))
                                    .py(px(1.5))
                                    .rounded(px(5.0))
                                    .when(is_probing, |el| {
                                        el.bg(rgba(
                                            (t.accent << 8) | if t.dark { 0x24 } else { 0x18 },
                                        ))
                                    })
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .tooltip(hover_tooltip(
                                        usage_tooltip_title.clone(),
                                        Some(usage_tooltip_sub.clone()),
                                        t,
                                    ))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.trigger_usage_slash_probe(true, cx);
                                    }))
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(7.0))
                                    .when_some(
                                        usage_opt.and_then(|u| u.plan_label.clone()),
                                        |el, plan| {
                                            el.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px(px(4.5))
                                                    .py(px(0.5))
                                                    .rounded(px(4.0))
                                                    .bg(rgba(
                                                        (t.accent << 8)
                                                            | if t.dark { 0x2A } else { 0x1C },
                                                    ))
                                                    .text_size(px(9.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(t.accent))
                                                    .child(plan),
                                            )
                                        },
                                    )
                                    .when_some(
                                        usage_opt.and_then(|u| {
                                            match (u.context_percent, u.context_tokens > 0, u.context_window) {
                                                (Some(pct), true, Some(win)) if win > 0 => Some(format!(
                                                    "{pct}% · {}/{}",
                                                    format_compact_tokens(u.context_tokens),
                                                    format_compact_tokens(win)
                                                )),
                                                (Some(pct), true, _) => Some(format!(
                                                    "{pct}% · {}",
                                                    format_compact_tokens(u.context_tokens)
                                                )),
                                                (Some(pct), false, _) => Some(format!("ctx {pct}%")),
                                                (None, true, Some(win)) if win > 0 => Some(format!(
                                                    "{}/{}",
                                                    format_compact_tokens(u.context_tokens),
                                                    format_compact_tokens(win)
                                                )),
                                                (None, true, _) => Some(format!(
                                                    "{} tok",
                                                    format_compact_tokens(u.context_tokens)
                                                )),
                                                _ => None,
                                            }
                                        }),
                                        |el, ctx_text| {
                                            el.child(
                                                div()
                                                    .font_family(self.font_family.clone())
                                                    .text_size(px(10.0))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(ctx_text),
                                            )
                                        },
                                    )
                                    .children(
                                        usage_opt
                                            .into_iter()
                                            .flat_map(|u| u.quota_windows.iter().take(2))
                                            .map(|qw: &QuotaWindow| {
                                                let full_rh = qw
                                                    .reset_hint
                                                    .as_deref()
                                                    .map(str::trim)
                                                    .filter(|s| !s.is_empty())
                                                    .map(String::from);
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.5))
                                                    .child(meter_bar(qw.used_percent, 28.0))
                                                    .child(
                                                        div()
                                                            .font_family(self.font_family.clone())
                                                            .text_size(px(10.0))
                                                            .text_color(rgb(
                                                                if qw.used_percent >= 85 {
                                                                    t.blocked
                                                                } else {
                                                                    t.text_dim
                                                                },
                                                            ))
                                                            .child(format!(
                                                                "{} {}%",
                                                                qw.label, qw.used_percent
                                                            )),
                                                    )
                                                    .when_some(full_rh, |el, rh| {
                                                        el.child(
                                                            div()
                                                                .font_family(
                                                                    self.font_family.clone(),
                                                                )
                                                                .text_size(px(9.5))
                                                                .text_color(rgb(t.text_faint))
                                                                .child(rh),
                                                        )
                                                    })
                                            }),
                                    )
                                    .when(
                                        usage_opt.is_none_or(|u| u.quota_windows.is_empty())
                                            || is_probing,
                                        |el| {
                                            el.child(
                                                div()
                                                    .px(px(4.5))
                                                    .py(px(0.5))
                                                    .rounded(px(4.0))
                                                    .bg(rgba(if t.dark {
                                                        0xFFFFFF0E
                                                    } else {
                                                        0x0000000A
                                                    }))
                                                    .font_family(self.font_family.clone())
                                                    .text_size(px(9.5))
                                                    .text_color(rgb(if is_probing {
                                                        t.accent
                                                    } else {
                                                        t.text_faint
                                                    }))
                                                    .child(if is_probing { "..." } else { usage_cmd }),
                                            )
                                        },
                                    )
                                    .when_some(
                                        usage_opt
                                            .and_then(|u| u.cost_label.as_ref())
                                            .filter(|c| c.as_str() != "$0.00")
                                            .cloned(),
                                        |el, cost| {
                                            el.child(
                                                div()
                                                    .font_family(self.font_family.clone())
                                                    .text_size(px(10.0))
                                                    .text_color(rgb(t.text_faint))
                                                    .child(cost),
                                            )
                                        },
                                    ),
                            )
                        },
                    ),
            )
            .into_any_element()
    }

    fn render_queued_messages_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.queued_messages.is_empty() {
            return None;
        }
        let t = self.theme;
        let lang = self.lang;
        let count = self.queued_messages.len();
        let header_lbl = if matches!(lang, Lang::Zh) {
            format!("待发送队列 ({count})")
        } else {
            format!("Queued ({count})")
        };

        Some(
            div()
                .w_full()
                .mt(px(4.0))
                .flex_shrink_0()
                .rounded(px(10.0))
                .bg(rgb(t.sidebar_bg))
                .border_1()
                .border_color(rgba((t.accent << 8) | if t.dark { 0x44 } else { 0x32 }))
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .px(px(10.0))
                        .py(px(5.0))
                        .bg(rgba((t.accent << 8) | if t.dark { 0x16 } else { 0x0E }))
                        .border_b_1()
                        .border_color(rgb(t.border_subtle))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .w(px(6.0))
                                        .h(px(6.0))
                                        .rounded_full()
                                        .bg(rgb(t.accent)),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(t.text))
                                        .child(header_lbl),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(rgb(t.text_faint))
                                .child(lang.pick(
                                    "Auto-sends when idle",
                                    "空闲时自动发送",
                                )),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("queued-list-{}", self.block_id)))
                        .w_full()
                        .max_h(px(104.0))
                        .overflow_y_scroll()
                        .px(px(7.0))
                        .py(px(4.0))
                        .flex()
                        .flex_col()
                        .gap(px(3.5))
                        .children(self.queued_messages.iter().enumerate().map(|(idx, q)| {
                            let qid = q.id;
                            let first_thumb = q
                                .attachments
                                .iter()
                                .find_map(|a| a.preview.clone());
                            let att_count = q.attachments.len();
                            let preview_text = if !q.text.is_empty() {
                                q.text.clone()
                            } else if matches!(lang, Lang::Zh) {
                                format!("[{att_count} 个附件]")
                            } else {
                                format!("[{att_count} {}]", if att_count == 1 { "attachment" } else { "attachments" })
                            };

                            div()
                                .id(SharedString::from(format!("queued-row-{qid}")))
                                .w_full()
                                .px(px(7.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .bg(rgba(if t.dark { 0xFFFFFF07 } else { 0x00000005 }))
                                .flex()
                                .items_center()
                                .gap(px(7.0))
                                .child(
                                    div()
                                        .w(px(16.0))
                                        .flex_shrink_0()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(t.text_faint))
                                        .child(format!("{}.", idx + 1)),
                                )
                                .when_some(first_thumb, |el, thumb| {
                                    el.child(
                                        div()
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .flex_shrink_0()
                                            .rounded(px(5.0))
                                            .overflow_hidden()
                                            .border_1()
                                            .border_color(rgb(t.border_subtle))
                                            .child(
                                                gpui::img(thumb)
                                                    .size_full()
                                                    .object_fit(gpui::ObjectFit::Cover),
                                            ),
                                    )
                                })
                                .when(att_count > 0, |el| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(4.5))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(rgba(if t.dark { 0xFFFFFF10 } else { 0x0000000A }))
                                            .flex()
                                            .items_center()
                                            .gap(px(2.5))
                                            .child(icon_paperclip(t.text_dim, 9.5))
                                            .child(
                                                div()
                                                    .text_size(px(9.5))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(format!("{att_count}")),
                                            ),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(12.0))
                                        .text_color(rgb(t.text))
                                        .child(preview_text),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(3.0))
                                        .child(
                                            div()
                                                .id(SharedString::from(format!("queued-edit-{qid}")))
                                                .w(px(22.0))
                                                .h(px(22.0))
                                                .rounded(px(5.5))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                .tooltip(hover_tooltip(
                                                    lang.pick("Edit in composer", "编辑消息"),
                                                    None,
                                                    t,
                                                ))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.edit_queued_message(qid, window, cx);
                                                }))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(icon_edit(t.text_dim, 11.5)),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!("queued-send-{qid}")))
                                                .px(px(6.5))
                                                .h(px(22.0))
                                                .rounded(px(5.5))
                                                .bg(rgba((t.accent << 8) | if t.dark { 0x30 } else { 0x20 }))
                                                .hover(move |s| s.bg(rgb(t.accent)))
                                                .cursor_pointer()
                                                .tooltip(hover_tooltip(
                                                    if self.active_agent_kind() == AgentKind::Agy
                                                        && self.is_agent_busy()
                                                    {
                                                        lang.pick(
                                                            "Send immediately (Alt+M)",
                                                            "立即发送 (Alt+M)",
                                                        )
                                                    } else {
                                                        lang.pick(
                                                            "Send immediately (steer now)",
                                                            "立即发送",
                                                        )
                                                    },
                                                    None,
                                                    t,
                                                ))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.send_queued_message_now(qid, cx);
                                                }))
                                                .flex()
                                                .items_center()
                                                .gap(px(3.0))
                                                .child(icon_send_up(t.accent, 11.0))
                                                .child(
                                                    div()
                                                        .text_size(px(10.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(rgb(t.accent))
                                                        .child(lang.pick("Send", "发送")),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!("queued-rm-{qid}")))
                                                .w(px(20.0))
                                                .h(px(20.0))
                                                .rounded(px(5.5))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                .tooltip(hover_tooltip(
                                                    lang.pick("Remove from queue", "移除"),
                                                    None,
                                                    t,
                                                ))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.remove_queued_message(qid, cx);
                                                }))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(icon_close(t.text_faint, 10.0)),
                                        ),
                                )
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_model_dropdown(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.model_menu_open {
            return None;
        }
        let t = self.theme;
        let lang = self.lang;
        let kind = self.active_agent_kind();
        let model_cmd = match kind {
            AgentKind::OpenCode => "/models",
            _ => "/model",
        };
        let active_model_raw = self
            .snapshot
            .as_ref()
            .and_then(|s| {
                s.usage
                    .as_ref()
                    .and_then(|u| u.model.as_deref())
                    .or(s.model.as_deref())
            })
            .or_else(|| {
                self.model_catalog
                    .as_ref()
                    .and_then(|c| c.current_model.as_deref())
            })
            .unwrap_or("");
        let active_effort = self
            .snapshot
            .as_ref()
            .and_then(|s| s.usage.as_ref())
            .and_then(|u| u.thinking_level.as_deref())
            .unwrap_or("");

        let models: &[AgentModelOption] = self
            .model_catalog
            .as_ref()
            .filter(|c| c.agent == kind)
            .map(|c| c.models.as_slice())
            .unwrap_or(&[]);

        let mut list_items: Vec<AnyElement> = Vec::new();
        let mut last_group: Option<String> = None;

        for (idx, opt) in models.iter().enumerate() {
            if opt.group != last_group {
                last_group = opt.group.clone();
                if let Some(ref grp) = opt.group {
                    list_items.push(
                        div()
                            .px(px(8.0))
                            .pt(px(if idx == 0 { 2.0 } else { 6.0 }))
                            .pb(px(2.0))
                            .text_size(px(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.text_faint))
                            .child(grp.clone())
                            .into_any_element(),
                    );
                }
            }

            let is_cur = model_option_matches_active(opt, active_model_raw);
            let default_pick_variant = if !opt.effort_variants.is_empty() {
                opt.effort_variants
                    .iter()
                    .find(|v| !active_effort.is_empty() && v.label.eq_ignore_ascii_case(active_effort))
                    .or_else(|| {
                        opt.default_effort.as_deref().and_then(|de| {
                            opt.effort_variants
                                .iter()
                                .find(|v| v.effort.eq_ignore_ascii_case(de))
                        })
                    })
                    .or_else(|| opt.effort_variants.first())
            } else {
                None
            };
            let click_model_id = default_pick_variant
                .and_then(|v| v.model_id.clone())
                .unwrap_or_else(|| opt.id.clone());
            let click_label = opt.label.clone();
            let click_effort = if kind == AgentKind::Codex {
                default_pick_variant.map(|v| v.effort.clone())
            } else {
                None
            };

            let mut row = div()
                .id(SharedString::from(format!(
                    "model-opt-{idx}-{}",
                    self.block_id
                )))
                .w_full()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .cursor_pointer()
                .when(is_cur, |el| {
                    el.bg(rgba((t.accent << 8) | if t.dark { 0x22 } else { 0x14 }))
                })
                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_graphical_model(
                        Some(click_model_id.clone()),
                        Some(click_label.clone()),
                        click_effort.clone(),
                        cx,
                    );
                }))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .min_w(px(0.0))
                                .flex_1()
                                .truncate()
                                .text_size(px(11.5))
                                .font_weight(if is_cur {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(rgb(if is_cur { t.accent } else { t.text }))
                                .child(opt.label.clone()),
                        )
                        .when(is_cur, |el| el.child(icon_check(t.accent, 11.0))),
                );

            if let Some(ref desc) = opt.description {
                row = row.child(
                    div()
                        .w_full()
                        .truncate()
                        .text_size(px(10.0))
                        .text_color(rgb(t.text_faint))
                        .child(desc.clone()),
                );
            }

            if !opt.effort_variants.is_empty() {
                let chips = div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.0))
                    .children(opt.effort_variants.iter().enumerate().map(|(eidx, ev)| {
                        let ev_active = is_cur
                            && !active_effort.is_empty()
                            && ev.label.eq_ignore_ascii_case(active_effort);
                        let ev_mid = ev.model_id.clone().unwrap_or_else(|| opt.id.clone());
                        let ev_lbl = opt.label.clone();
                        let ev_eff = if ev.model_id.is_some() {
                            None
                        } else {
                            Some(ev.effort.clone())
                        };
                        div()
                            .id(SharedString::from(format!(
                                "model-opt-{idx}-eff-{eidx}-{}",
                                self.block_id
                            )))
                            .px(px(6.5))
                            .py(px(2.0))
                            .rounded(px(5.0))
                            .bg(if ev_active {
                                rgb(t.accent).into()
                            } else {
                                rgba(if t.dark { 0xFFFFFF12 } else { 0x0000000D })
                            })
                            .hover(move |s| {
                                s.bg(if ev_active {
                                    rgb(t.accent).into()
                                } else {
                                    rgba((t.accent << 8) | if t.dark { 0x38 } else { 0x24 })
                                })
                            })
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.select_graphical_model(
                                    Some(ev_mid.clone()),
                                    Some(ev_lbl.clone()),
                                    ev_eff.clone(),
                                    cx,
                                );
                            }))
                            .text_size(px(9.5))
                            .font_weight(if ev_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(rgb(if ev_active {
                                0xFFFFFF
                            } else {
                                t.text_dim
                            }))
                            .child(ev.label.clone())
                    }));
                row = row.child(chips);
            }

            list_items.push(row.into_any_element());
        }

        Some(
            div()
                .id(SharedString::from(format!(
                    "model-dd-backdrop-{}",
                    self.block_id
                )))
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.model_menu_open = false;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom(px(46.0))
                        .px(px(12.0))
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .w_full()
                                .max_w(px(760.0))
                                .flex()
                                .justify_end()
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "model-dd-panel-{}",
                                            self.block_id
                                        )))
                                        .w(px(336.0))
                                        .rounded(px(12.0))
                                        .bg(rgb(t.sidebar_bg))
                                        .border_1()
                                        .border_color(rgb(t.border_subtle))
                                        .shadow_lg()
                                        .p(px(6.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.0))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(3.0))
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .child(
                                                    div()
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(rgb(t.text_dim))
                                                        .child(lang.pick("Switch Model", "切换模型")),
                                                )
                                                .child(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "model-dd-refresh-{}",
                                                            self.block_id
                                                        )))
                                                        .px(px(6.0))
                                                        .py(px(2.0))
                                                        .rounded(px(5.0))
                                                        .cursor_pointer()
                                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.refresh_model_catalog(true, cx);
                                                        }))
                                                        .text_size(px(10.0))
                                                        .text_color(rgb(t.text_faint))
                                                        .child(if self.model_catalog_loading {
                                                            lang.pick("Loading…", "加载中…")
                                                        } else {
                                                            lang.pick("Refresh", "刷新")
                                                        }),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "model-dd-scroll-{}",
                                                    self.block_id
                                                )))
                                                .w_full()
                                                .max_h(px(340.0))
                                                .overflow_y_scroll()
                                                .flex()
                                                .flex_col()
                                                .gap(px(2.0))
                                                .when(
                                                    self.model_catalog_loading && list_items.is_empty(),
                                                    |el| {
                                                        el.child(
                                                            div()
                                                                .px(px(8.0))
                                                                .py(px(14.0))
                                                                .text_size(px(11.0))
                                                                .text_color(rgb(t.text_faint))
                                                                .child(lang.pick(
                                                                    "Fetching available models…",
                                                                    "正在获取可用模型…",
                                                                )),
                                                        )
                                                    },
                                                )
                                                .when(
                                                    !self.model_catalog_loading && list_items.is_empty(),
                                                    |el| {
                                                        el.child(
                                                            div()
                                                                .px(px(8.0))
                                                                .py(px(10.0))
                                                                .text_size(px(11.0))
                                                                .text_color(rgb(t.text_faint))
                                                                .child(
                                                                    self.model_catalog_error
                                                                        .clone()
                                                                        .unwrap_or_else(|| {
                                                                            lang.pick(
                                                                                "No models found for this host.",
                                                                                "未发现该主机的模型列表。",
                                                                            )
                                                                            .to_string()
                                                                        }),
                                                                ),
                                                        )
                                                    },
                                                )
                                                .children(list_items),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .h(px(1.0))
                                                .my(px(2.0))
                                                .bg(rgb(t.border_subtle)),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "model-dd-open-term-{}",
                                                    self.block_id
                                                )))
                                                .w_full()
                                                .px(px(8.0))
                                                .py(px(5.0))
                                                .rounded(px(6.0))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.model_menu_open = false;
                                                    this.open_interactive_slash_command(
                                                        model_cmd.to_string(),
                                                        window,
                                                        cx,
                                                    );
                                                }))
                                                .text_size(px(10.5))
                                                .text_color(rgb(t.text_faint))
                                                .child(if matches!(lang, Lang::Zh) {
                                                    format!("在终端中打开 {model_cmd}…")
                                                } else {
                                                    format!("Open {model_cmd} in terminal…")
                                                }),
                                        ),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_thinking_dropdown(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.thinking_menu_open {
            return None;
        }
        let t = self.theme;
        let lang = self.lang;
        let kind = self.active_agent_kind();
        let is_hermes = kind == AgentKind::Hermes;
        let active_model_raw = self
            .snapshot
            .as_ref()
            .and_then(|s| {
                s.usage
                    .as_ref()
                    .and_then(|u| u.model.as_deref())
                    .or(s.model.as_deref())
            })
            .unwrap_or("");
        let active_level = self
            .snapshot
            .as_ref()
            .and_then(|s| s.usage.as_ref())
            .and_then(|u| u.thinking_level.as_deref())
            .unwrap_or("");

        // Prefer exact effort variants of the currently active model (e.g. Agy Gemini Carbon vs Neon,
        // or Codex model-specific efforts), falling back to agent defaults.
        let dynamic_variants: Vec<AgentModelEffortVariant> = self
            .model_catalog
            .as_ref()
            .filter(|c| c.agent == kind)
            .and_then(|c| {
                c.models
                    .iter()
                    .find(|m| !m.effort_variants.is_empty() && model_option_matches_active(m, active_model_raw))
                    .map(|m| m.effort_variants.clone())
                    .or_else(|| (!c.effort_options.is_empty()).then(|| c.effort_options.clone()))
            })
            .unwrap_or_else(|| {
                let raw: &[(&str, &str)] = match kind {
                    AgentKind::Hermes => &[
                        ("none", "Off"),
                        ("low", "Low"),
                        ("medium", "Medium"),
                        ("high", "High"),
                        ("xhigh", "XHigh"),
                        ("max", "Max"),
                    ],
                    AgentKind::Agy => &[
                        ("low", "Low"),
                        ("medium", "Medium"),
                        ("high", "High"),
                        ("xhigh", "XHigh"),
                    ],
                    AgentKind::Codex => &[
                        ("low", "Low"),
                        ("medium", "Medium"),
                        ("high", "High"),
                        ("xhigh", "XHigh"),
                        ("max", "Max"),
                    ],
                    _ => &[
                        ("low", "Low"),
                        ("medium", "Medium"),
                        ("high", "High"),
                        ("max", "Max"),
                    ],
                };
                raw.iter()
                    .map(|&(effort, label)| AgentModelEffortVariant {
                        label: label.to_string(),
                        effort: effort.to_string(),
                        model_id: None,
                    })
                    .collect()
            });

        let zh_effort_label = |effort: &str, en: &str| -> String {
            if !matches!(lang, Lang::Zh) {
                return en.to_string();
            }
            match effort {
                "none" => "关闭 (Off)".to_string(),
                "minimal" => "极低 (Minimal)".to_string(),
                "low" => "低 (Low)".to_string(),
                "medium" => "中 (Medium)".to_string(),
                "high" => "高 (High)".to_string(),
                "xhigh" => "极高 (XHigh)".to_string(),
                "max" => "最高 (Max)".to_string(),
                "ultra" => "极限 (Ultra)".to_string(),
                _ => en.to_string(),
            }
        };

        Some(
            div()
                .id(SharedString::from(format!(
                    "think-dd-backdrop-{}",
                    self.block_id
                )))
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.thinking_menu_open = false;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom(px(46.0))
                        .px(px(12.0))
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .w_full()
                                .max_w(px(760.0))
                                .flex()
                                .justify_end()
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "think-dd-panel-{}",
                                            self.block_id
                                        )))
                                        .w(px(200.0))
                                        .rounded(px(10.0))
                                        .bg(rgb(t.sidebar_bg))
                                        .border_1()
                                        .border_color(rgb(t.border_subtle))
                                        .shadow_lg()
                                        .p(px(5.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(3.0))
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(t.text_faint))
                                .child(lang.pick("Effort Level", "思考强度")),
                        )
                        .children(dynamic_variants.into_iter().map(|ev| {
                            let is_cur = active_level.eq_ignore_ascii_case(&ev.label);
                            let label_text = zh_effort_label(&ev.effort, &ev.label);
                            let arg = ev.effort.clone();
                            let ev_mid = ev.model_id.clone();
                            div()
                                .id(SharedString::from(format!(
                                    "think-opt-{}-{}",
                                    ev.effort, self.block_id
                                )))
                                .w_full()
                                .px(px(8.0))
                                .py(px(5.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .when(is_cur, |el| {
                                    el.bg(rgba(
                                        (t.accent << 8) | if t.dark { 0x24 } else { 0x16 },
                                    ))
                                })
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(ref mid) = ev_mid {
                                        this.select_graphical_model(
                                            Some(mid.clone()),
                                            None,
                                            None,
                                            cx,
                                        );
                                    } else {
                                        this.send_direct_effort_command(&arg, cx);
                                    }
                                }))
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(if is_cur {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(rgb(if is_cur { t.accent } else { t.text }))
                                        .child(label_text),
                                )
                                .when(is_cur, |el| el.child(icon_check(t.accent, 11.0)))
                        }))
                        .child(div().w_full().h(px(1.0)).my(px(2.0)).bg(rgb(t.border_subtle)))
                        .when(matches!(kind, AgentKind::Claude | AgentKind::Agy), |el| {
                            el.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "think-cycle-mode-{}",
                                        self.block_id
                                    )))
                                    .w_full()
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.send_shift_tab_and_refresh(cx);
                                    }))
                                    .text_size(px(11.0))
                                    .text_color(rgb(t.text_dim))
                                    .child(lang.pick("Cycle Mode (⇧Tab)", "切换模式 (⇧Tab)")),
                            )
                        })
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "think-open-picker-{}",
                                    self.block_id
                                )))
                                .w_full()
                                .px(px(8.0))
                                .py(px(5.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let cmd = match kind {
                                        AgentKind::Hermes => "/reasoning",
                                        AgentKind::Codex => "/model",
                                        _ => "/effort",
                                    };
                                    this.open_interactive_slash_command(
                                        cmd.to_string(),
                                        window,
                                        cx,
                                    );
                                }))
                                .text_size(px(10.5))
                                .text_color(rgb(t.text_faint))
                                .child(if is_hermes {
                                    lang.pick("Open /reasoning in terminal…", "在终端中打开 /reasoning…")
                                } else if kind == AgentKind::Codex {
                                    lang.pick("Open /model in terminal…", "在终端中打开 /model…")
                                } else {
                                    lang.pick("Open /effort in terminal…", "在终端中打开 /effort…")
                                }),
                        ),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_session_dropdown(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.session_menu_open {
            return None;
        }
        let t = self.theme;
        let lang = self.lang;
        let active_path = self
            .selected_session_path
            .as_deref()
            .or_else(|| self.snapshot.as_ref().map(|s| s.session_path.as_str()));

        Some(
            div()
                .id(SharedString::from(format!("sess-dd-backdrop-{}", self.block_id)))
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.session_menu_open = false;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom(px(46.0))
                        .px(px(12.0))
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .w_full()
                                .max_w(px(760.0))
                                .flex()
                                .justify_start()
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "sess-dd-panel-{}",
                                            self.block_id
                                        )))
                                        .w(px(340.0))
                                        .max_h(px(320.0))
                                        .overflow_y_scroll()
                                        .p(px(6.0))
                                        .rounded(px(10.0))
                                        .bg(rgb(t.sidebar_bg))
                                        .border_1()
                                        .border_color(rgb(t.border))
                                        .shadow_lg()
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(4.0))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(t.text_faint))
                                .child(lang.pick("Switch Session", "切换会话")),
                        )
                        .when(self.available_sessions.is_empty(), |el| {
                            el.child(
                                div()
                                    .px(px(8.0))
                                    .py(px(10.0))
                                    .text_size(px(12.0))
                                    .text_color(rgb(t.text_dim))
                                    .child(lang.pick("Scanning host transcripts…", "正在扫描会话记录…")),
                            )
                        })
                        .children(self.available_sessions.iter().enumerate().map(|(idx, cand)| {
                            let selected = active_path == Some(cand.path.as_str());
                            let title = if cand.title.trim().is_empty() {
                                cand.agent.display_name().to_string()
                            } else {
                                cand.title.clone()
                            };
                            let sub = format!(
                                "{} · {}",
                                cand.agent.display_name(),
                                pretty_path(cand.cwd.as_deref()).unwrap_or_default()
                            );
                            let sid = cand.id.clone();
                            let spath = cand.path.clone();
                            let skind = cand.agent;

                            div()
                                .id(SharedString::from(format!("sess-opt-{}-{idx}", self.block_id)))
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(7.0))
                                .when(selected, |el| {
                                    el.bg(rgba((t.accent << 8) | if t.dark { 0x26 } else { 0x1A }))
                                })
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.selected_session_id = Some(sid.clone());
                                    this.selected_session_path = Some(spath.clone());
                                    this.selected_agent_kind = Some(skind);
                                    this.user_selected_session = true;
                                    this.session_menu_open = false;
                                    this.expanded_turns.clear();
                                    this.did_auto_expand_turn = None;
                                    this.visible_turn_limit = DEFAULT_VISIBLE_TURNS;
                                    this.has_completed_initial_scroll = false;
                                    this.pending_prepend_anchor = None;
                                    this.load_earlier_error = None;
                                    this.last_auto_load_at = None;
                                    this.md_cache.clear();
                                    this.needs_scroll_bottom = true;
                                    this.trigger_refresh(true, true, cx);
                                }))
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(program_badge(cand.agent.glyph_key(), &t))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(t.text))
                                                .child(title),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(10.5))
                                                .text_color(rgb(t.text_dim))
                                                .child(sub),
                                        ),
                                )
                                .when(selected, |el| el.child(icon_check(t.accent, 13.0)))
                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_step_inspector(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (title, tools, dur_ms) = self.inspected_group.as_ref()?;
        let t = self.theme;
        let lang = self.lang;

        Some(
            div()
                .id(SharedString::from(format!("insp-backdrop-{}", self.block_id)))
                .absolute()
                .inset_0()
                .rounded_b(px((PANE_CORNER_RADIUS - 1.0).max(0.0)))
                .bg(rgba(if t.dark { 0x00000088 } else { 0x00000044 }))
                .flex()
                .items_center()
                .justify_center()
                .p(px(18.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.inspected_group = None;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("insp-card-{}", self.block_id)))
                        .w_full()
                        .max_w(px(640.0))
                        .max_h(relative(0.86))
                        .rounded(px(12.0))
                        .bg(rgb(t.pane_bg))
                        .border_1()
                        .border_color(rgb(t.border))
                        .shadow_lg()
                        .overflow_hidden()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .flex()
                        .flex_col()
                        .child(
                            // Header
                            div()
                                .w_full()
                                .px(px(14.0))
                                .py(px(10.0))
                                .bg(rgb(t.sidebar_bg))
                                .border_b_1()
                                .border_color(rgb(t.border_subtle))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(t.text))
                                                .child(title.clone()),
                                        )
                                        .when_some(*dur_ms, |el, d| {
                                            el.child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(format_duration(d)),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "insp-close-{}",
                                            self.block_id
                                        )))
                                        .w(px(24.0))
                                        .h(px(24.0))
                                        .rounded(px(6.0))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.inspected_group = None;
                                            cx.notify();
                                        }))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(icon_close(t.text_dim, 13.0)),
                                ),
                        )
                        .child(
                            // Scrollable tool cards
                            div()
                                .id(SharedString::from(format!("insp-scroll-{}", self.block_id)))
                                .flex_1()
                                .min_h(px(0.0))
                                .overflow_y_scroll()
                                .restrict_scroll_to_axis()
                                .p(px(12.0))
                                .flex()
                                .flex_col()
                                .gap(px(10.0))
                                .children(tools.iter().enumerate().map(|(i, tc)| {
                                    let status_col = if tc.is_error { t.error } else { t.online };
                                    let copy_payload = tc
                                        .diff_preview
                                        .clone()
                                        .or_else(|| tc.output_preview.clone())
                                        .unwrap_or_else(|| {
                                            if tc.input_preview.is_empty() {
                                                tc.title.clone()
                                            } else {
                                                tc.input_preview.clone()
                                            }
                                        });
                                    let copy_id = format!("tool-{}", tc.id);
                                    let is_copied =
                                        self.copied_key.as_deref() == Some(copy_id.as_str());
                                    let copy_id_c = copy_id.clone();

                                    div()
                                        .id(SharedString::from(format!("tool-card-{i}-{}", tc.id)))
                                        .w_full()
                                        .p(px(10.0))
                                        .rounded(px(9.0))
                                        .bg(rgb(t.sidebar_bg))
                                        .border_1()
                                        .border_color(rgb(t.border_subtle))
                                        .flex()
                                        .flex_col()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .w_full()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(8.0))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(6.0))
                                                        .child(
                                                            div()
                                                                .w(px(7.0))
                                                                .h(px(7.0))
                                                                .flex_shrink_0()
                                                                .rounded_full()
                                                                .bg(rgb(status_col)),
                                                        )
                                                        .child(render_category_icon(
                                                            tc.category,
                                                            t.text_dim,
                                                            13.0,
                                                        ))
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w(px(0.0))
                                                                .truncate()
                                                                .text_size(px(12.0))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(rgb(t.text))
                                                                .child(tc.title.clone()),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(6.0))
                                                        .when_some(tc.duration_secs, |el, d| {
                                                            el.child(
                                                                div()
                                                                    .text_size(px(10.5))
                                                                    .text_color(rgb(t.text_faint))
                                                                    .child(format_duration(d)),
                                                            )
                                                        })
                                                        .child(
                                                            div()
                                                                .id(SharedString::from(format!(
                                                                    "cp-tc-{i}-{}",
                                                                    tc.id
                                                                )))
                                                                .px(px(5.0))
                                                                .py(px(2.0))
                                                                .rounded(px(4.0))
                                                                .cursor_pointer()
                                                                .hover(move |s| {
                                                                    s.bg(rgb(t.sidebar_hover))
                                                                })
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        this.copy_with_feedback(
                                                                            copy_id_c.clone(),
                                                                            copy_payload.clone(),
                                                                            cx,
                                                                        );
                                                                    },
                                                                ))
                                                                .child(if is_copied {
                                                                    icon_check(t.online, 11.5)
                                                                        .into_any_element()
                                                                } else {
                                                                    icon_copy(t.text_dim, 11.5)
                                                                        .into_any_element()
                                                                }),
                                                        ),
                                                ),
                                        )
                                        .when_some(tc.diff_preview.clone(), |el, diff| {
                                            el.child(render_diff_block(&diff, &self.font_family, t))
                                        })
                                        .when(
                                            tc.diff_preview.is_none()
                                                && !tc.input_preview.trim().is_empty(),
                                            |el| {
                                                let inp = tc.input_preview.clone();
                                                el.child(
                                                    div()
                                                        .w_full()
                                                        .p(px(7.0))
                                                        .rounded(px(6.0))
                                                        .bg(rgba(if t.dark {
                                                            0x00000040
                                                        } else {
                                                            0x00000008
                                                        }))
                                                        .font_family(self.font_family.clone())
                                                        .text_size(px(11.0))
                                                        .line_height(px(16.0))
                                                        .text_color(rgb(t.text_dim))
                                                        .child(inp),
                                                )
                                            },
                                        )
                                        .when_some(tc.output_preview.clone(), |el, out| {
                                            el.child(
                                                div()
                                                    .w_full()
                                                    .p(px(7.0))
                                                    .rounded(px(6.0))
                                                    .bg(rgba(if t.dark {
                                                        0x00000040
                                                    } else {
                                                        0x00000008
                                                    }))
                                                    .font_family(self.font_family.clone())
                                                    .text_size(px(11.0))
                                                    .line_height(px(16.0))
                                                    .text_color(rgb(if tc.is_error {
                                                        t.error
                                                    } else {
                                                        t.text
                                                    }))
                                                    .child(out),
                                            )
                                        })
                                }))
                                .when(tools.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .py(px(20.0))
                                            .text_size(px(12.0))
                                            .text_color(rgb(t.text_dim))
                                            .child(lang.pick("No tool details.", "暂无工具详情")),
                                    )
                                }),
                        ),
                )
                .into_any_element(),
        )
    }
}

impl Render for AgentChatPaneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.building_blocks.borrow_mut().clear();
        if self.needs_scroll_bottom {
            self.needs_scroll_bottom = false;
            self.pending_prepend_anchor = None;
            self.scroll_handle.scroll_to_bottom();
            let has_turns = self.snapshot.as_ref().is_some_and(|s| !s.turns.is_empty());
            let weak = cx.entity().downgrade();
            window.defer(cx, move |_window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.scroll_handle.scroll_to_bottom();
                    if has_turns {
                        this.has_completed_initial_scroll = true;
                    }
                    cx.notify();
                });
            });
        } else if let Some((old_max_y, old_off_y, false)) = self.pending_prepend_anchor {
            self.pending_prepend_anchor = Some((old_max_y, old_off_y, true));
            let weak = cx.entity().downgrade();
            window.on_next_frame(move |_window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if let Some((old_max_y, old_off_y, _)) = this.pending_prepend_anchor.take() {
                        let new_max_y = f32::from(this.scroll_handle.max_offset().y).max(0.0);
                        let delta = new_max_y - old_max_y;
                        if delta > 1.0 {
                            let mut off = this.scroll_handle.offset();
                            let target_y = (old_off_y - delta).clamp(-new_max_y, 0.0);
                            off.y = px(target_y);
                            this.scroll_handle.set_offset(off);
                            cx.notify();
                        }
                    }
                });
            });
        }

        let t = self.theme;
        let lang = self.lang;
        let kind = self.active_agent_kind();
        let cwd = self
            .snapshot
            .as_ref()
            .and_then(|s| s.cwd.clone())
            .or_else(|| self.cwd.clone());
        let show_scroll_down = !self.is_near_bottom()
            && self
                .snapshot
                .as_ref()
                .is_some_and(|s| !s.turns.is_empty());

        let mut content = div()
            .w_full()
            .max_w(px(860.0))
            .mx_auto()
            .px(px(14.0))
            .py(px(12.0))
            .flex()
            .flex_col()
            .gap(px(16.0));

        let snap_arc = self.snapshot.clone();
        if let Some(ref snap) = snap_arc {
            if snap.turns.is_empty() && self.pending_prompts.is_empty() {
                content = content.child(
                    div()
                        .w_full()
                        .py(px(48.0))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(8.0))
                        .child(program_badge(kind.glyph_key(), &t))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(t.text_dim))
                                .child(lang.pick(
                                    "Send a message to start the conversation",
                                    "发送消息开始对话",
                                )),
                        ),
                );
            } else {
                let total_turns = snap.turns.len();
                let start_idx = total_turns.saturating_sub(self.visible_turn_limit);
                if start_idx > 0 || snap.has_earlier_history {
                    let bid = self.block_id.clone();
                    let mut bar = div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(8.0))
                        .py(px(4.0));
                    if start_idx > 0 {
                        let step = start_idx.min(LOAD_MORE_TURNS_STEP);
                        let load_label = if matches!(lang, Lang::Zh) {
                            format!("显示更早 {step} 轮（已隐藏 {start_idx} 轮）")
                        } else {
                            format!("Show {step} earlier ({start_idx} hidden)")
                        };
                        bar = bar
                            .child(
                                div()
                                    .id(SharedString::from(format!("chat-load-more-{bid}")))
                                    .px(px(11.0))
                                    .py(px(4.5))
                                    .rounded(px(999.0))
                                    .bg(rgb(t.sidebar_bg))
                                    .border_1()
                                    .border_color(rgb(t.border))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .text_size(px(11.5))
                                    .text_color(rgb(t.text_dim))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.capture_prepend_anchor();
                                        this.visible_turn_limit = this
                                            .visible_turn_limit
                                            .saturating_add(LOAD_MORE_TURNS_STEP);
                                        cx.notify();
                                    }))
                                    .child(load_label),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("chat-show-all-{bid}")))
                                    .px(px(9.0))
                                    .py(px(4.5))
                                    .rounded(px(999.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .text_size(px(11.5))
                                    .text_color(rgb(t.text_faint))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.capture_prepend_anchor();
                                        this.visible_turn_limit = total_turns;
                                        cx.notify();
                                    }))
                                    .child(lang.pick("Show all", "显示全部")),
                            );
                    } else if snap.has_earlier_history {
                        let sz = format_byte_size(snap.earlier_bytes as usize);
                        let has_err = self.load_earlier_error.is_some();
                        let earlier_label = if self.is_loading_earlier {
                            lang.pick("Loading earlier history…", "正在加载更早对话历史…")
                                .to_string()
                        } else if has_err {
                            lang.pick(
                                "Failed to load earlier — click to retry",
                                "加载更早历史失败，点击重试",
                            )
                            .to_string()
                        } else if matches!(lang, Lang::Zh) {
                            format!("上滑或点击加载更早历史（约 {sz}）")
                        } else {
                            format!("Scroll up or click to load earlier (~{sz})")
                        };
                        bar = bar.child(
                            div()
                                .id(SharedString::from(format!("chat-load-earlier-{bid}")))
                                .px(px(12.0))
                                .py(px(4.5))
                                .rounded(px(999.0))
                                .bg(rgb(t.sidebar_bg))
                                .border_1()
                                .border_color(rgb(if self.is_loading_earlier {
                                    t.accent
                                } else if has_err {
                                    t.error
                                } else {
                                    t.border
                                }))
                                .cursor_pointer()
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .text_size(px(11.5))
                                .text_color(rgb(if self.is_loading_earlier {
                                    t.accent
                                } else if has_err {
                                    t.error
                                } else {
                                    t.text_dim
                                }))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.trigger_load_earlier(cx);
                                }))
                                .child(earlier_label),
                        );
                    }
                    content = content.child(bar);
                }
                for turn in &snap.turns[start_idx..] {
                    content = content.child(self.render_turn(turn, kind, cwd.clone(), cx));
                }
            }
        } else if self.is_loading {
            content = content.child(
                div()
                    .w_full()
                    .py(px(56.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.0))
                    .child(program_badge(kind.glyph_key(), &t))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(rgb(t.text_dim))
                            .child(lang.pick("Loading agent session…", "正在加载 Agent 会话…")),
                    ),
            );
        } else if let Some(ref err) = self.error_message {
            let hid = self.host_id.clone();
            let bid = self.block_id.clone();
            content = content.child(
                div()
                    .w_full()
                    .py(px(48.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.0))
                    .child(icon_alert(t.text_dim, 24.0))
                    .child(
                        div()
                            .max_w(px(420.0))
                            .text_center()
                            .text_size(px(12.5))
                            .text_color(rgb(t.text_dim))
                            .child(err.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id(SharedString::from(format!("chat-retry-{bid}")))
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(rgb(t.accent))
                                    .cursor_pointer()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.trigger_refresh(true, true, cx);
                                    }))
                                    .child(lang.pick("Retry", "重试")),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("chat-err-term-{bid}")))
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(rgb(t.sidebar_bg))
                                    .border_1()
                                    .border_color(rgb(t.border))
                                    .cursor_pointer()
                                    .text_size(px(12.0))
                                    .text_color(rgb(t.text))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(AgentChatPaneEvent::SwitchToTerminal {
                                            host_id: hid.clone(),
                                            block_id: bid.clone(),
                                        });
                                    }))
                                    .child(lang.pick("Open Terminal", "切回终端")),
                            ),
                    ),
            );
        }

        // Optimistic pending user prompt bubbles (0ms send feedback)
        for pending in &self.pending_prompts {
            content = content.child(
                div()
                    .id(SharedString::from(format!("pending-{}", pending.id)))
                    .w_full()
                    .min_w(px(0.0))
                    .pl(px(42.0))
                    .flex()
                    .justify_end()
                    .child(
                        div()
                            .max_w(px(560.0))
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .px(px(13.0))
                            .py(px(8.5))
                            .rounded(px(14.0))
                            .bg(rgba((t.accent << 8) | if t.dark { 0x22 } else { 0x16 }))
                            .border_1()
                            .border_color(rgba((t.accent << 8) | 0x3A))
                            .opacity(0.84)
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .when(!pending.attachments.is_empty(), |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .flex_wrap()
                                        .gap(px(6.0))
                                        .children(pending.attachments.iter().map(|(name, prev)| {
                                            if let Some(img) = prev {
                                                div()
                                                    .w(px(56.0))
                                                    .h(px(56.0))
                                                    .rounded(px(8.0))
                                                    .overflow_hidden()
                                                    .border_1()
                                                    .border_color(rgb(t.border))
                                                    .child(
                                                        gpui::img(img.clone())
                                                            .size_full()
                                                            .object_fit(gpui::ObjectFit::Cover),
                                                    )
                                                    .into_any_element()
                                            } else {
                                                div()
                                                    .px(px(7.0))
                                                    .py(px(3.0))
                                                    .rounded(px(6.0))
                                                    .bg(rgba(if t.dark {
                                                        0xFFFFFF14
                                                    } else {
                                                        0x0000000C
                                                    }))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .child(icon_paperclip(t.text_dim, 11.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(t.text))
                                                            .child(name.clone()),
                                                    )
                                                    .into_any_element()
                                            }
                                        })),
                                )
                            })
                            .when(!pending.text.is_empty(), |el| {
                                el.child(
                                    div()
                                        .min_w(px(0.0))
                                        .max_w_full()
                                        .text_size(px(13.0))
                                        .line_height(px(19.0))
                                        .text_color(rgb(t.text))
                                        .child(pending.text.clone()),
                                )
                            })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_end()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .w(px(5.5))
                                            .h(px(5.5))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(rgb(t.accent)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(rgb(t.text_dim))
                                            .child(
                                                if pending.text.is_empty()
                                                    && !pending.attachments.is_empty()
                                                {
                                                    lang.pick(
                                                        "Uploading & sending…",
                                                        "正在上传并发送…",
                                                    )
                                                } else {
                                                    lang.pick("Sending…", "发送中…")
                                                },
                                            ),
                                    ),
                            ),
                    ),
            );
        }

        // Live VT activity pill (only shown when working and the floating thumbnail was dismissed)
        if let Some(live_card) = self.render_live_activity_card(cx) {
            content = content.child(live_card);
        }

        let root = div()
            .id(SharedString::from(format!(
                "agent-chat-pane-{}-{}",
                self.host_id, self.block_id
            )))
            .track_focus(&self.chat_focus_handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let primary_mod = if cfg!(target_os = "macos") {
                    ev.keystroke.modifiers.platform && !ev.keystroke.modifiers.control
                } else {
                    ev.keystroke.modifiers.control
                };
                match ev.keystroke.key.as_str() {
                    "c" if primary_mod => {
                        if this.copy_selected_to_clipboard(window, cx) {
                            cx.stop_propagation();
                        }
                    }
                    "v" if primary_mod && !cfg!(target_os = "macos") => {
                        this.paste_into_composer(window, cx);
                        cx.stop_propagation();
                    }
                    "a" if primary_mod => {
                        if !this.composer.read(cx).focus_handle.is_focused(window) {
                            let blocks = this.live_blocks.borrow();
                            if let (Some(first), Some(last)) = (blocks.first(), blocks.last()) {
                                this.selection = Some(ChatTextSelection {
                                    anchor_key: first.key.clone(),
                                    anchor_offset: 0,
                                    cursor_key: last.key.clone(),
                                    cursor_offset: last.plain.len(),
                                    dragging: false,
                                });
                                cx.stop_propagation();
                                cx.notify();
                            }
                        }
                    }
                    "escape" => {
                        #[cfg(not(target_os = "macos"))]
                        let had_menu = this.chat_text_menu.take().is_some();
                        #[cfg(target_os = "macos")]
                        let had_menu = false;
                        if had_menu
                            || this.inspected_group.is_some()
                            || this.session_menu_open
                            || this.selection.is_some()
                        {
                            this.inspected_group = None;
                            this.session_menu_open = false;
                            this.selection = None;
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }
                    _ => {}
                }
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                let Some(ref mut sel) = this.selection else {
                    return;
                };
                if !sel.dragging {
                    return;
                }
                if ev.pressed_button != Some(MouseButton::Left) {
                    sel.dragging = false;
                    cx.notify();
                    return;
                }
                let viewport = this.scroll_handle.bounds();
                let mut hit_pos = ev.position;
                if f32::from(viewport.size.height) > 4.0 {
                    let mut scrolled = false;
                    if hit_pos.y < viewport.top() {
                        let dy = (f32::from(viewport.top() - hit_pos.y) * 0.5).clamp(4.0, 28.0);
                        let mut off = this.scroll_handle.offset();
                        let next_y = (f32::from(off.y) + dy).min(0.0);
                        if (next_y - f32::from(off.y)).abs() > 0.1 {
                            off.y = px(next_y);
                            this.scroll_handle.set_offset(off);
                            scrolled = true;
                        }
                        hit_pos.y = viewport.top() + px(2.0);
                    } else if hit_pos.y > viewport.bottom() {
                        let dy = (f32::from(hit_pos.y - viewport.bottom()) * 0.5).clamp(4.0, 28.0);
                        let max_y = f32::from(this.scroll_handle.max_offset().y).max(0.0);
                        let mut off = this.scroll_handle.offset();
                        let next_y = (f32::from(off.y) - dy).max(-max_y);
                        if (next_y - f32::from(off.y)).abs() > 0.1 {
                            off.y = px(next_y);
                            this.scroll_handle.set_offset(off);
                            scrolled = true;
                        }
                        hit_pos.y = viewport.bottom() - px(2.0);
                    }
                    if scrolled {
                        cx.notify();
                    }
                }
                let blocks = this.live_blocks.borrow();
                if let Some((next_key, next_off)) =
                    hit_test_live_blocks(&blocks, &sel.anchor_key, hit_pos)
                {
                    if next_key != sel.cursor_key || next_off != sel.cursor_offset {
                        sel.cursor_key = next_key;
                        sel.cursor_offset = next_off;
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                    let pending_link = this.pending_link_click.take();
                    let clear = if let Some(ref mut sel) = this.selection {
                        if sel.dragging {
                            sel.dragging = false;
                            let blocks = this.live_blocks.borrow();
                            sel.selected_text(&blocks).is_none()
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if clear {
                        this.selection = None;
                    }
                    if let Some((down_pos, url)) = pending_link {
                        let dx = f32::from(ev.position.x - down_pos.x);
                        let dy = f32::from(ev.position.y - down_pos.y);
                        let is_click = (dx * dx + dy * dy) <= 25.0 && this.selection.is_none();
                        if is_click {
                            this.activate_markdown_link(url, cx);
                        }
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.pending_link_click = None;
                    let clear = if let Some(ref mut sel) = this.selection {
                        if sel.dragging {
                            sel.dragging = false;
                            let blocks = this.live_blocks.borrow();
                            sel.selected_text(&blocks).is_none()
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if clear {
                        this.selection = None;
                    }
                    cx.notify();
                }),
            )
            .relative()
            .size_full()
            .min_h(px(0.0))
            .rounded_b(px((PANE_CORNER_RADIUS - 1.0).max(0.0)))
            .overflow_hidden()
            .flex()
            .flex_col()
            .when_some(self.render_blocked_banner(cx), |el, banner| el.child(banner))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "agent-chat-scroll-{}-{}",
                                self.host_id, self.block_id
                            )))
                            .absolute()
                            .inset_0()
                            .size_full()
                            .overflow_y_scroll()
                            .restrict_scroll_to_axis()
                            .track_scroll(&self.scroll_handle)
                            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _window, cx| {
                                this.handle_scroll_event(ev, cx);
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                    #[cfg(not(target_os = "macos"))]
                                    {
                                        this.chat_text_menu = None;
                                    }
                                    window.focus(&this.chat_focus_handle, cx);
                                    cx.emit(AgentChatPaneEvent::FocusPane {
                                        host_id: this.host_id.clone(),
                                        block_id: this.block_id.clone(),
                                    });
                                    let anchor_hint = this
                                        .selection
                                        .as_ref()
                                        .map(|s| s.anchor_key.clone())
                                        .unwrap_or_default();
                                    let hit = {
                                        let blocks = this.live_blocks.borrow();
                                        hit_test_live_blocks(&blocks, &anchor_hint, ev.position)
                                    };
                                    if let Some((key, off)) = hit {
                                        if ev.modifiers.shift {
                                            if let Some(ref mut sel) = this.selection {
                                                sel.cursor_key = key;
                                                sel.cursor_offset = off;
                                                sel.dragging = true;
                                            } else {
                                                this.selection = Some(ChatTextSelection::single_block(
                                                    key, off, off, true,
                                                ));
                                            }
                                        } else {
                                            this.selection = Some(ChatTextSelection::single_block(
                                                key, off, off, true,
                                            ));
                                        }
                                    } else {
                                        this.selection = None;
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(content),
                    )
                    .when(show_scroll_down, |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!(
                                    "chat-scroll-bottom-{}",
                                    self.block_id
                                )))
                                .absolute()
                                .right(px(14.0))
                                .bottom(px(10.0))
                                .w(px(30.0))
                                .h(px(30.0))
                                .rounded_full()
                                .bg(rgb(t.sidebar_bg))
                                .border_1()
                                .border_color(rgb(t.border))
                                .shadow_md()
                                .cursor_pointer()
                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.config_follow_latest && !this.user_disabled_follow {
                                        this.follow_latest = true;
                                    }
                                    this.scroll_handle.scroll_to_bottom();
                                    cx.notify();
                                }))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon_arrow_down(t.text, 14.0)),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px(px(12.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        div()
                            .w_full()
                            .max_w(px(760.0))
                            .flex()
                            .flex_col()
                            .when_some(self.render_inline_vt_panel(cx), |el, vt| el.child(vt))
                            .when_some(self.render_tasks_card(cx), |el, card| el.child(card))
                            .when_some(self.render_queued_messages_card(cx), |el, q| el.child(q))
                            .when_some(self.render_at_mention_menu(cx), |el, menu| el.child(menu))
                            .when_some(self.render_slash_menu(cx), |el, menu| el.child(menu))
                            .child(self.render_composer(cx)),
                    ),
            )
            .when_some(self.render_session_dropdown(cx), |el, dd| el.child(dd))
            .when_some(self.render_model_dropdown(cx), |el, dd| el.child(dd))
            .when_some(self.render_thinking_dropdown(cx), |el, dd| el.child(dd))
            .when_some(self.render_step_inspector(cx), |el, insp| el.child(insp))
            .when_some(
                {
                    #[cfg(not(target_os = "macos"))]
                    {
                        self.render_chat_text_context_menu(cx)
                    }
                    #[cfg(target_os = "macos")]
                    {
                        None::<AnyElement>
                    }
                },
                |el, menu| el.child(menu),
            );
        std::mem::swap(
            &mut *self.live_blocks.borrow_mut(),
            &mut *self.building_blocks.borrow_mut(),
        );
        root
    }
}

// =============================================================================
// Formatting, Diff, and GFM Markdown Helpers
// =============================================================================

fn normalize_prompt(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn model_option_matches_active(opt: &AgentModelOption, active_raw: &str) -> bool {
    let active = active_raw.trim();
    if active.is_empty() {
        return false;
    }
    let a_low = active.to_ascii_lowercase();
    let id_low = opt.id.trim().to_ascii_lowercase();
    let lbl_low = opt.label.trim().to_ascii_lowercase();
    if a_low == id_low || a_low == lbl_low {
        return true;
    }
    if opt.effort_variants.iter().any(|v| {
        v.model_id
            .as_deref()
            .is_some_and(|mid| mid.eq_ignore_ascii_case(active))
    }) {
        return true;
    }
    // Match family labels like `"Gemini Neon"` against `"Gemini Neon (High)"` or `"Gemini 4 Neon"`
    let a_base = a_low
        .split('(')
        .next()
        .unwrap_or(&a_low)
        .trim();
    if !a_base.is_empty() && a_base == lbl_low {
        return true;
    }
    let a_short = format_short_model_name(active).to_ascii_lowercase();
    let lbl_short = format_short_model_name(&opt.label).to_ascii_lowercase();
    let id_short = format_short_model_name(&opt.id).to_ascii_lowercase();
    !a_short.is_empty() && (a_short == lbl_short || a_short == id_short)
}

pub(super) fn format_short_model_name(raw: &str) -> String {
    let t = raw.trim();
    let low = t.to_ascii_lowercase();
    if let Some(rest) = low.strip_prefix("claude-") {
        let parts: Vec<&str> = rest.split('-').collect();
        if parts.len() >= 3 && parts[1].chars().all(|c| c.is_ascii_digit()) {
            let fam = match parts[0] {
                "opus" => "Opus",
                "sonnet" => "Sonnet",
                "haiku" => "Haiku",
                other => other,
            };
            return format!("{fam} {}.{}", parts[1], parts[2]);
        }
    }
    if low.starts_with("gemini-") {
        let pretty: Vec<String> = t
            .split('-')
            .take(3)
            .map(|p| {
                let mut ch = p.chars();
                match ch.next() {
                    Some(c) => format!("{}{}", c.to_ascii_uppercase(), ch.as_str()),
                    None => String::new(),
                }
            })
            .collect();
        return pretty.join(" ");
    }
    t.chars().take(24).collect()
}

fn format_work_summary(turn: &AgentTurn, lang: Lang) -> String {
    let Some(s) = &turn.work_summary else {
        return lang.pick("Worked", "已执行").to_string();
    };
    if !matches!(lang, Lang::Zh) && !s.headline.trim().is_empty() {
        return s.headline.clone();
    }
    let mut parts: Vec<String> = Vec::new();
    if s.duration_secs > 0 {
        let d = format_duration(s.duration_secs);
        parts.push(if matches!(lang, Lang::Zh) {
            format!("执行了 {d}")
        } else {
            format!("Worked {d}")
        });
    } else {
        parts.push(lang.pick("Worked", "已执行").to_string());
    }
    if s.step_count > 0 {
        parts.push(if matches!(lang, Lang::Zh) {
            format!("{} 步", s.step_count)
        } else if s.step_count == 1 {
            "1 step".to_string()
        } else {
            format!("{} steps", s.step_count)
        });
    }
    if s.files_touched > 0 {
        parts.push(if matches!(lang, Lang::Zh) {
            format!("{} 个文件", s.files_touched)
        } else if s.files_touched == 1 {
            "1 file".to_string()
        } else {
            format!("{} files", s.files_touched)
        });
    }
    if s.images_count > 0 {
        parts.push(if matches!(lang, Lang::Zh) {
            format!("{} 张图片", s.images_count)
        } else if s.images_count == 1 {
            "1 picture".to_string()
        } else {
            format!("{} pictures", s.images_count)
        });
    }
    parts.join(" · ")
}

fn render_task_row(item: &AgentTaskItem, t: Theme) -> AnyElement {
    let is_in_progress = item.status == AgentTaskStatus::InProgress;
    let is_done = matches!(item.status, AgentTaskStatus::Done | AgentTaskStatus::Skipped);
    let label = if is_in_progress {
        item.active_form
            .clone()
            .unwrap_or_else(|| item.title.clone())
    } else {
        item.title.clone()
    };
    let text_col = match item.status {
        AgentTaskStatus::InProgress => t.text,
        AgentTaskStatus::Failed => t.error,
        AgentTaskStatus::Done | AgentTaskStatus::Skipped => t.text_faint,
        AgentTaskStatus::Pending => t.text_dim,
    };
    let icon: AnyElement = match item.status {
        AgentTaskStatus::Done => div()
            .w(px(14.0))
            .h(px(14.0))
            .flex_shrink_0()
            .rounded_full()
            .bg(rgba((t.online << 8) | if t.dark { 0x30 } else { 0x22 }))
            .flex()
            .items_center()
            .justify_center()
            .child(icon_check(t.online, 9.5))
            .into_any_element(),
        AgentTaskStatus::InProgress => div()
            .w(px(14.0))
            .h(px(14.0))
            .flex_shrink_0()
            .rounded_full()
            .bg(rgba((t.accent << 8) | if t.dark { 0x34 } else { 0x22 }))
            .flex()
            .items_center()
            .justify_center()
            .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(rgb(t.accent)))
            .into_any_element(),
        AgentTaskStatus::Failed => div()
            .w(px(14.0))
            .h(px(14.0))
            .flex_shrink_0()
            .rounded_full()
            .bg(rgba((t.error << 8) | 0x2A))
            .flex()
            .items_center()
            .justify_center()
            .child(icon_close(t.error, 8.5))
            .into_any_element(),
        AgentTaskStatus::Skipped => div()
            .w(px(14.0))
            .h(px(14.0))
            .flex_shrink_0()
            .rounded_full()
            .border_1()
            .border_color(rgb(t.border))
            .flex()
            .items_center()
            .justify_center()
            .child(div().w(px(6.0)).h(px(1.5)).bg(rgb(t.text_faint)))
            .into_any_element(),
        AgentTaskStatus::Pending => div()
            .w(px(14.0))
            .h(px(14.0))
            .flex_shrink_0()
            .rounded_full()
            .border_1()
            .border_color(rgb(t.border))
            .into_any_element(),
    };

    div()
        .w_full()
        .px(px(4.0))
        .py(px(2.5))
        .rounded(px(6.0))
        .when(is_in_progress, |el| {
            el.bg(rgba((t.accent << 8) | if t.dark { 0x16 } else { 0x0F }))
        })
        .flex()
        .items_center()
        .gap(px(7.0))
        .child(icon)
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(11.5))
                .font_weight(if is_in_progress {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(rgb(text_col))
                .when(is_done, |el| el.line_through())
                .child(label),
        )
        .into_any_element()
}

fn render_category_icon(cat: ToolCategory, color: u32, size: f32) -> AnyElement {
    match cat {
        ToolCategory::Command => icon_terminal(color, size).into_any_element(),
        ToolCategory::ReadFile => icon_file_text(color, size).into_any_element(),
        ToolCategory::WriteFile => icon_edit(color, size).into_any_element(),
        ToolCategory::ReadImage => icon_image(color, size).into_any_element(),
        ToolCategory::Search => icon_search(color, size).into_any_element(),
        ToolCategory::Web => icon_globe(color, size).into_any_element(),
        ToolCategory::Subagent => icon_chat(color, size).into_any_element(),
        ToolCategory::Other => icon_wrench(color, size).into_any_element(),
    }
}

fn default_mono_font_family() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Menlo"
    }
    #[cfg(target_os = "windows")]
    {
        "Cascadia Mono"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "Noto Sans Mono"
    }
}

fn render_diff_block(diff: &str, mono_font: &SharedString, t: Theme) -> AnyElement {
    let mut col = div()
        .w_full()
        .rounded(px(6.0))
        .overflow_hidden()
        .bg(rgba(if t.dark { 0x00000044 } else { 0x00000008 }))
        .border_1()
        .border_color(rgb(t.border_subtle))
        .py(px(4.0))
        .font_family(mono_font.clone())
        .text_size(px(11.0))
        .line_height(px(16.0))
        .flex()
        .flex_col();

    for line in diff.lines().take(120) {
        let (fg, bg) = if line.starts_with('+') && !line.starts_with("+++") {
            (
                t.online,
                Some(rgba((t.online << 8) | if t.dark { 0x22 } else { 0x18 })),
            )
        } else if line.starts_with('-') && !line.starts_with("---") {
            (
                t.error,
                Some(rgba((t.error << 8) | if t.dark { 0x22 } else { 0x18 })),
            )
        } else if line.starts_with("@@") {
            (
                t.accent,
                Some(rgba((t.accent << 8) | if t.dark { 0x1A } else { 0x12 })),
            )
        } else {
            (t.text_dim, None)
        };
        col = col.child(
            div()
                .w_full()
                .px(px(8.0))
                .when_some(bg, |el, c| el.bg(c))
                .text_color(rgb(fg))
                .child(line.to_string()),
        );
    }

    col.into_any_element()
}

enum MdBlock {
    Heading { level: u8, text: String },
    Paragraph(String),
    BulletList(Vec<String>),
    OrderedList(Vec<(usize, String)>),
    Quote(String),
    Rule,
    Code { language: String, code: String },
    Image { alt: String, target: String },
    Table { headers: Vec<String>, rows: Vec<Vec<String>> },
}

fn parse_standalone_markdown_image(trimmed: &str) -> Option<(String, String)> {
    let rest = trimmed.strip_prefix("![")?;
    let close_br = rest.find("](")?;
    let alt = rest[..close_br].trim().to_string();
    let after = &rest[close_br + 2..];
    let target_raw = after.strip_suffix(')')?;
    let target = target_raw
        .trim()
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(target_raw.trim())
        .trim()
        .to_string();
    if target.is_empty() {
        return None;
    }
    Some((alt, target))
}

fn is_table_separator(line: &str) -> bool {
    let trimmed = line.trim().trim_matches('|');
    if !trimmed.contains('-') {
        return false;
    }
    trimmed.split('|').all(|cell| {
        let c = cell.trim();
        !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':' | ' '))
    })
}

fn split_table_cells(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let stripped = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed);
    let stripped = stripped
        .strip_suffix('|')
        .unwrap_or(stripped);
    stripped
        .split('|')
        .map(|s| s.trim().to_string())
        .collect()
}

fn parse_markdown_blocks(input: &str) -> Vec<MdBlock> {
    let lines: Vec<&str> = input.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Fenced code block
        if trimmed.starts_with("```") {
            let lang = trimmed.trim_start_matches('`').trim().to_string();
            i += 1;
            let mut buf = Vec::new();
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                buf.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            blocks.push(MdBlock::Code {
                language: lang,
                code: buf.join("\n"),
            });
            continue;
        }

        // Horizontal rule
        if trimmed.len() >= 3
            && (trimmed.chars().all(|c| c == '-' || c == ' ') && trimmed.contains("---")
                || trimmed.chars().all(|c| c == '*' || c == ' ') && trimmed.contains("***"))
        {
            blocks.push(MdBlock::Rule);
            i += 1;
            continue;
        }

        // Standalone Markdown image: ![alt](target)
        if let Some((alt, target)) = parse_standalone_markdown_image(trimmed) {
            blocks.push(MdBlock::Image { alt, target });
            i += 1;
            continue;
        }

        // Heading
        if trimmed.starts_with('#') {
            let hashes = trimmed.chars().take_while(|c| *c == '#').count();
            if hashes <= 6 && trimmed.chars().nth(hashes) == Some(' ') {
                blocks.push(MdBlock::Heading {
                    level: hashes as u8,
                    text: trimmed[hashes + 1..].trim().to_string(),
                });
                i += 1;
                continue;
            }
        }

        // GFM Table
        if trimmed.contains('|') && i + 1 < lines.len() && is_table_separator(lines[i + 1]) {
            let headers = split_table_cells(trimmed);
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() {
                let r = lines[i].trim();
                if r.is_empty() || !r.contains('|') {
                    break;
                }
                rows.push(split_table_cells(r));
                i += 1;
            }
            blocks.push(MdBlock::Table { headers, rows });
            continue;
        }

        // Blockquote
        if trimmed.starts_with('>') {
            let mut q = Vec::new();
            while i < lines.len() && lines[i].trim().starts_with('>') {
                q.push(
                    lines[i]
                        .trim()
                        .trim_start_matches('>')
                        .trim_start()
                        .to_string(),
                );
                i += 1;
            }
            blocks.push(MdBlock::Quote(q.join("\n")));
            continue;
        }

        // Bullet list
        if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("• ") {
            let mut items = Vec::new();
            while i < lines.len() {
                let lt = lines[i].trim();
                if let Some(rest) = lt
                    .strip_prefix("- ")
                    .or_else(|| lt.strip_prefix("* "))
                    .or_else(|| lt.strip_prefix("• "))
                {
                    items.push(rest.to_string());
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(MdBlock::BulletList(items));
            continue;
        }

        // Ordered list
        if let Some((num, rest)) = parse_ordered_list_item(trimmed) {
            let mut items = vec![(num, rest.to_string())];
            i += 1;
            while i < lines.len() {
                if let Some((n, r)) = parse_ordered_list_item(lines[i].trim()) {
                    items.push((n, r.to_string()));
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(MdBlock::OrderedList(items));
            continue;
        }

        // Paragraph
        let mut para = Vec::new();
        while i < lines.len() {
            let lt = lines[i].trim();
            if lt.is_empty()
                || lt.starts_with("```")
                || lt.starts_with('#')
                || lt.starts_with('>')
                || lt.starts_with("- ")
                || lt.starts_with("* ")
                || parse_standalone_markdown_image(lt).is_some()
                || parse_ordered_list_item(lt).is_some()
                || (lt.contains('|') && i + 1 < lines.len() && is_table_separator(lines[i + 1]))
            {
                break;
            }
            para.push(lt);
            i += 1;
        }
        if !para.is_empty() {
            blocks.push(MdBlock::Paragraph(para.join(" ")));
        } else {
            i += 1;
        }
    }

    blocks
}

fn parse_ordered_list_item(s: &str) -> Option<(usize, &str)> {
    let dot = s.find(". ")?;
    if dot == 0 || dot > 4 {
        return None;
    }
    let num = s[..dot].parse::<usize>().ok()?;
    Some((num, &s[dot + 2..]))
}

fn snap_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn safe_layout_bounds(layout: &gpui::TextLayout) -> Option<Bounds<Pixels>> {
    let b = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| layout.bounds())).ok()?;
    if f32::from(b.size.width) <= 0.0 && f32::from(b.size.height) <= 0.0 {
        return None;
    }
    Some(b)
}

fn hit_test_live_blocks(
    blocks: &[LiveSelectableBlock],
    anchor_key: &str,
    pos: Point<Pixels>,
) -> Option<(String, usize)> {
    let painted: Vec<(usize, &LiveSelectableBlock, Bounds<Pixels>)> = blocks
        .iter()
        .enumerate()
        .filter_map(|(idx, b)| safe_layout_bounds(&b.layout).map(|bounds| (idx, b, bounds)))
        .collect();
    if painted.is_empty() {
        return None;
    }

    // 1. Direct hit inside a block's painted bounds
    for &(_, block, bounds) in &painted {
        if bounds.contains(&pos) {
            return Some((
                block.key.clone(),
                closest_char_index(&block.layout, &block.plain, pos),
            ));
        }
    }

    // 2. Pointer is vertically aligned with one or more blocks (e.g. left/right margin or table row)
    let mut best_band: Option<(&LiveSelectableBlock, Bounds<Pixels>, f32)> = None;
    for &(_, block, bounds) in &painted {
        if pos.y >= bounds.top() && pos.y <= bounds.bottom() {
            let dx = if pos.x < bounds.left() {
                f32::from(bounds.left() - pos.x)
            } else if pos.x > bounds.right() {
                f32::from(pos.x - bounds.right())
            } else {
                0.0
            };
            if best_band.is_none_or(|(_, _, best_dx)| dx < best_dx) {
                best_band = Some((block, bounds, dx));
            }
        }
    }
    if let Some((block, bounds, _)) = best_band {
        let clamped_x = if pos.x < bounds.left() {
            bounds.left()
        } else if pos.x > bounds.right() {
            bounds.right()
        } else {
            pos.x
        };
        let idx = closest_char_index(&block.layout, &block.plain, point(clamped_x, pos.y));
        return Some((block.key.clone(), idx));
    }

    // 3. Pointer is in vertical whitespace above, below, or between blocks
    let first = painted.first()?;
    if pos.y < first.2.top() {
        return Some((first.1.key.clone(), 0));
    }
    let last = painted.last()?;
    if pos.y > last.2.bottom() {
        return Some((last.1.key.clone(), last.1.plain.len()));
    }

    let anchor_idx = blocks.iter().position(|b| b.key == anchor_key);
    let above = painted.iter().rev().find(|(_, _, b)| b.bottom() < pos.y);
    let below = painted.iter().find(|(_, _, b)| b.top() > pos.y);
    match (above, below) {
        (Some(&(_a_idx, a_blk, _)), Some(&(b_idx, b_blk, _))) => {
            if anchor_idx.is_some_and(|ai| ai >= b_idx) {
                Some((b_blk.key.clone(), 0))
            } else {
                Some((a_blk.key.clone(), a_blk.plain.len()))
            }
        }
        (Some(&(_, a_blk, _)), None) => Some((a_blk.key.clone(), a_blk.plain.len())),
        (None, Some(&(_, b_blk, _))) => Some((b_blk.key.clone(), 0)),
        (None, None) => None,
    }
}

fn closest_char_index(layout: &gpui::TextLayout, plain: &str, pos: Point<Pixels>) -> usize {
    let mut query = pos;
    if let Some(bounds) = safe_layout_bounds(layout) {
        if pos.y < bounds.top() {
            return 0;
        }
        if pos.y >= bounds.bottom() {
            return plain.len();
        }
        // Guard against GPUI WrappedLine::_index_for_position returning Err(0)
        // when query.y falls on or within floating-point rounding of bounds.bottom().
        let max_y = (bounds.bottom() - px(0.5)).max(bounds.top());
        if query.y > max_y {
            query.y = max_y;
        }
    }
    let raw = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        match layout.index_for_position(query) {
            Ok(ix) | Err(ix) => ix,
        }
    }))
    .unwrap_or(0);
    snap_char_boundary(plain, raw)
}

fn merge_selection_highlight(
    base: Vec<(Range<usize>, HighlightStyle)>,
    sel: Range<usize>,
    sel_bg: Hsla,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if sel.is_empty() {
        return base;
    }
    let mut out: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(base.len() + 3);
    let mut cursor = sel.start;

    for (r, style) in base {
        if r.end <= sel.start || r.start >= sel.end {
            if r.start >= sel.end && cursor < sel.end {
                out.push((
                    cursor..sel.end,
                    HighlightStyle {
                        background_color: Some(sel_bg),
                        ..Default::default()
                    },
                ));
                cursor = sel.end;
            }
            out.push((r, style));
            continue;
        }
        // Part before selection
        if r.start < sel.start {
            out.push((r.start..sel.start, style));
        }
        // Gap inside selection before this highlight
        let ov_start = r.start.max(sel.start);
        let ov_end = r.end.min(sel.end);
        if cursor < ov_start {
            out.push((
                cursor..ov_start,
                HighlightStyle {
                    background_color: Some(sel_bg),
                    ..Default::default()
                },
            ));
        }
        // Overlapping selected slice
        if ov_end > ov_start {
            let mut merged = style;
            merged.background_color = Some(sel_bg);
            out.push((ov_start..ov_end, merged));
            cursor = ov_end;
        }
        // Part after selection
        if r.end > sel.end {
            out.push((sel.end..r.end, style));
        }
    }

    if cursor < sel.end {
        out.push((
            cursor..sel.end,
            HighlightStyle {
                background_color: Some(sel_bg),
                ..Default::default()
            },
        ));
    }
    out
}

fn parse_inline_markdown(
    input: &str,
    t: Theme,
) -> (String, Vec<(Range<usize>, HighlightStyle)>, Vec<InlineLinkSpan>) {
    let mut plain = String::with_capacity(input.len());
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut links: Vec<InlineLinkSpan> = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // Inline code: `...`
        if bytes[i] == b'`' {
            if let Some(end_rel) = input[i + 1..].find('`') {
                let start = plain.len();
                plain.push_str(&input[i + 1..i + 1 + end_rel]);
                let end = plain.len();
                if end > start {
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            color: Some(rgb(t.accent).into()),
                            background_color: Some(
                                rgba(if t.dark { 0xFFFFFF14 } else { 0x0000000D }).into(),
                            ),
                            ..Default::default()
                        },
                    ));
                }
                i += end_rel + 2;
                continue;
            }
        }
        // Bold: **...** (also parses nested `code` spans cleanly)
        if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            if let Some(end_rel) = input[i + 2..].find("**") {
                let inner = &input[i + 2..i + 2 + end_rel];
                let mut k = 0usize;
                let ib = inner.as_bytes();
                while k < ib.len() {
                    if ib[k] == b'`' {
                        if let Some(c_end) = inner[k + 1..].find('`') {
                            let s = plain.len();
                            plain.push_str(&inner[k + 1..k + 1 + c_end]);
                            let e = plain.len();
                            if e > s {
                                highlights.push((
                                    s..e,
                                    HighlightStyle {
                                        font_weight: Some(FontWeight::BOLD),
                                        color: Some(rgb(t.accent).into()),
                                        background_color: Some(
                                            rgba(if t.dark { 0xFFFFFF14 } else { 0x0000000D }).into(),
                                        ),
                                        ..Default::default()
                                    },
                                ));
                            }
                            k += c_end + 2;
                            continue;
                        }
                    }
                    let next_tick = inner[k..].find('`').unwrap_or(ib.len() - k);
                    let chunk = if next_tick == 0 {
                        let ch = inner[k..].chars().next().unwrap();
                        &inner[k..k + ch.len_utf8()]
                    } else {
                        &inner[k..k + next_tick]
                    };
                    let s = plain.len();
                    plain.push_str(chunk);
                    let e = plain.len();
                    if e > s {
                        highlights.push((
                            s..e,
                            HighlightStyle {
                                font_weight: Some(FontWeight::BOLD),
                                ..Default::default()
                            },
                        ));
                    }
                    k += chunk.len();
                }
                i += end_rel + 4;
                continue;
            }
        }
        // Inline image or link: ![alt](url) or [label](url)
        let is_img_syntax = bytes[i] == b'!' && i + 1 < bytes.len() && bytes[i + 1] == b'[';
        if is_img_syntax || bytes[i] == b'[' {
            let open_br = if is_img_syntax { i + 1 } else { i };
            if let Some(close_br) = input[open_br + 1..].find("](") {
                let after = open_br + 1 + close_br + 2;
                let mut depth = 1usize;
                let mut j = after;
                while j < bytes.len() && depth > 0 {
                    match bytes[j] {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        b'\n' | b'\r' => break,
                        _ => {}
                    }
                    if depth > 0 {
                        j += 1;
                    }
                }
                if depth == 0 && j > after {
                    let raw_label = &input[open_br + 1..open_br + 1 + close_br];
                    let raw_url = input[after..j]
                        .trim()
                        .strip_prefix('<')
                        .and_then(|s| s.strip_suffix('>'))
                        .unwrap_or(input[after..j].trim())
                        .trim();
                    let label = if raw_label.is_empty() {
                        retty_core::image_preview::display_filename(raw_url)
                    } else {
                        raw_label.to_string()
                    };
                    let start = plain.len();
                    plain.push_str(&label);
                    let end = plain.len();
                    if end > start {
                        highlights.push((
                            start..end,
                            HighlightStyle {
                                color: Some(rgb(t.accent).into()),
                                underline: Some(UnderlineStyle {
                                    thickness: px(1.0),
                                    color: Some(rgb(t.accent).into()),
                                    wavy: false,
                                }),
                                ..Default::default()
                            },
                        ));
                        if !raw_url.is_empty() {
                            links.push(InlineLinkSpan {
                                range: start..end,
                                url: raw_url.to_string(),
                            });
                        }
                    }
                    i = j + 1;
                    continue;
                }
            }
        }
        // Italic: *...*
        if bytes[i] == b'*' && (i + 1 >= bytes.len() || bytes[i + 1] != b' ') {
            if let Some(end_rel) = input[i + 1..].find('*') {
                if end_rel > 0 {
                    let start = plain.len();
                    plain.push_str(&input[i + 1..i + 1 + end_rel]);
                    let end = plain.len();
                    if end > start {
                        highlights.push((
                            start..end,
                            HighlightStyle {
                                font_style: Some(FontStyle::Italic),
                                ..Default::default()
                            },
                        ));
                    }
                    i += end_rel + 2;
                    continue;
                }
            }
        }

        let ch = input[i..].chars().next().unwrap();
        plain.push(ch);
        i += ch.len_utf8();
    }

    (plain, highlights, links)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_block(key: &str, plain: &str) -> LiveSelectableBlock {
        LiveSelectableBlock {
            key: key.to_string(),
            plain: plain.to_string(),
            layout: gpui::TextLayout::default(),
            links: Vec::new(),
        }
    }

    #[test]
    fn chat_selection_spans_multiple_blocks_forward_and_backward() {
        let blocks = vec![
            mk_block("h0", "English — What's New"),
            mk_block("h1", "1. Expanded Native Agent Chat"),
            mk_block("b0", "Three new AI coding agents"),
            mk_block("b1", "Interactive Mode & Thinking"),
        ];

        // Forward drag across heading -> subheading -> bullet
        let fwd = ChatTextSelection {
            anchor_key: "h0".to_string(),
            anchor_offset: "English — ".len(),
            cursor_key: "b0".to_string(),
            cursor_offset: "Three new".len(),
            dragging: false,
        };
        assert_eq!(
            fwd.range_for_block("h0", &blocks[0].plain, &blocks),
            Some("English — ".len()..blocks[0].plain.len())
        );
        assert_eq!(
            fwd.range_for_block("h1", &blocks[1].plain, &blocks),
            Some(0..blocks[1].plain.len())
        );
        assert_eq!(
            fwd.range_for_block("b0", &blocks[2].plain, &blocks),
            Some(0.."Three new".len())
        );
        assert_eq!(fwd.range_for_block("b1", &blocks[3].plain, &blocks), None);
        assert_eq!(
            fwd.selected_text(&blocks).as_deref(),
            Some("What's New\n1. Expanded Native Agent Chat\nThree new")
        );

        // Backward drag (bottom-to-top) produces the exact same ordered ranges & text
        let bwd = ChatTextSelection {
            anchor_key: "b0".to_string(),
            anchor_offset: "Three new".len(),
            cursor_key: "h0".to_string(),
            cursor_offset: "English — ".len(),
            dragging: false,
        };
        assert_eq!(
            bwd.selected_text(&blocks),
            fwd.selected_text(&blocks)
        );
        assert_eq!(
            bwd.range_for_block("h1", &blocks[1].plain, &blocks),
            Some(0..blocks[1].plain.len())
        );
    }

    #[test]
    fn chat_selection_handles_utf8_boundaries_and_missing_keys() {
        let blocks = vec![
            mk_block("zh0", "中文标题测试"),
            mk_block("zh1", "第二行内容"),
        ];
        // Deliberately pass a mid-character byte offset to ensure safe snapping
        let sel = ChatTextSelection {
            anchor_key: "zh0".to_string(),
            anchor_offset: 4, // snaps to 3 ("中")
            cursor_key: "zh1".to_string(),
            cursor_offset: 7, // snaps to 6 ("第二")
            dragging: false,
        };
        assert_eq!(
            sel.selected_text(&blocks).as_deref(),
            Some("文标题测试\n第二")
        );

        let stale = ChatTextSelection {
            anchor_key: "gone".to_string(),
            anchor_offset: 0,
            cursor_key: "zh1".to_string(),
            cursor_offset: 3,
            dragging: false,
        };
        assert_eq!(stale.selected_text(&blocks), None);
        assert_eq!(stale.range_for_block("zh1", &blocks[1].plain, &blocks), None);
    }

    #[test]
    fn horizontal_scroll_consumption_filters_shift_and_dominant_x() {
        let mk_scroll = |delta: ScrollDelta, shift: bool| ScrollEvent {
            position: gpui::point(px(0.0), px(0.0)),
            delta,
            modifiers: gpui::Modifiers {
                shift,
                ..gpui::Modifiers::default()
            },
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        };

        assert!(should_consume_horizontal_scroll(&mk_scroll(
            ScrollDelta::Lines(gpui::point(3.0, 0.0)),
            true,
        )));
        assert!(should_consume_horizontal_scroll(&mk_scroll(
            ScrollDelta::Lines(gpui::point(0.0, 3.0)),
            true,
        )));
        assert!(should_consume_horizontal_scroll(&mk_scroll(
            ScrollDelta::Pixels(gpui::point(px(-14.0), px(2.0))),
            false,
        )));
        assert!(!should_consume_horizontal_scroll(&mk_scroll(
            ScrollDelta::Lines(gpui::point(0.0, -3.0)),
            false,
        )));
        assert!(!should_consume_horizontal_scroll(&mk_scroll(
            ScrollDelta::Pixels(gpui::point(px(2.0), px(-15.0))),
            false,
        )));
        assert!(!should_consume_horizontal_scroll(&mk_scroll(
            ScrollDelta::Pixels(gpui::point(px(5.0), px(5.0))),
            false,
        )));
    }

    #[test]
    fn parse_markdown_blocks_and_inline_links_capture_images_and_link_spans() {
        let md = concat!(
            "Look at [mockup.png](file:///tmp/mockup.png) and [site](https://retty.dev).\n\n",
            "![Preview](/tmp/preview.png)\n"
        );
        let blocks = parse_markdown_blocks(md);
        assert_eq!(blocks.len(), 2);
        match &blocks[0] {
            MdBlock::Paragraph(p) => {
                let (plain, _hl, links) = parse_inline_markdown(p, Theme::REX_DARK);
                assert_eq!(plain, "Look at mockup.png and site.");
                assert_eq!(links.len(), 2);
                assert_eq!(&plain[links[0].range.clone()], "mockup.png");
                assert_eq!(links[0].url, "file:///tmp/mockup.png");
                assert_eq!(&plain[links[1].range.clone()], "site");
                assert_eq!(links[1].url, "https://retty.dev");
            }
            other => panic!("expected Paragraph, got {:?}", std::mem::discriminant(other)),
        }
        match &blocks[1] {
            MdBlock::Image { alt, target } => {
                assert_eq!(alt, "Preview");
                assert_eq!(target, "/tmp/preview.png");
            }
            other => panic!("expected Image, got {:?}", std::mem::discriminant(other)),
        }
    }

    #[test]
    fn background_queue_gate_and_flush_invariants() {
        // Gate stays closed immediately after dispatch before agent turns busy
        assert!(!should_release_bg_dispatch_gate(false, Duration::from_millis(500)));
        assert!(!should_release_bg_dispatch_gate(false, Duration::from_secs(5)));
        // Gate releases once agent actually became busy and then returned to idle
        assert!(should_release_bg_dispatch_gate(true, Duration::from_millis(100)));
        // Fallback timeout releases gate after 6s for instant replies without `working` state
        assert!(should_release_bg_dispatch_gate(false, Duration::from_secs(6)));

        // Hidden pane can flush once online, agent alive, idle, and gate clear (even if hidden pending_prompts non-empty)
        assert!(can_flush_queued_message(true, true, false, true, true, false, false));
        // Visible pane waits for pending_prompts to confirm in transcript
        assert!(!can_flush_queued_message(true, true, false, true, true, true, false));
        assert!(can_flush_queued_message(true, true, false, true, true, true, true));
        // Never flush when offline, agent exited, busy, empty queue, or post-dispatch gate active
        assert!(!can_flush_queued_message(false, true, false, true, true, false, true));
        assert!(!can_flush_queued_message(true, false, false, true, true, false, true));
        assert!(!can_flush_queued_message(true, true, true, true, true, false, true));
        assert!(!can_flush_queued_message(true, true, false, false, true, false, true));
        assert!(!can_flush_queued_message(true, true, false, true, false, false, true));
    }
}

fn should_release_bg_dispatch_gate(saw_busy: bool, elapsed: Duration) -> bool {
    saw_busy || elapsed >= Duration::from_secs(6)
}

fn can_flush_queued_message(
    host_online: bool,
    agent_alive: bool,
    is_busy: bool,
    has_queued: bool,
    gate_clear: bool,
    is_visible: bool,
    pending_empty: bool,
) -> bool {
    host_online
        && agent_alive
        && !is_busy
        && has_queued
        && gate_clear
        && (!is_visible || pending_empty)
}
