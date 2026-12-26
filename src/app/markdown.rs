//! Draws the Markdown blocks of [`shellune_core::parse_markdown`]: assistant replies,
//! a reply still streaming and runbook note bodies all go through here (ADR-1, ADR-2).
//!
//! Text blocks are drawn as wrapping selectable text with nested inline marks — monospace
//! inline code on a tint, strong at a heavier weight, emphasis in italics, strikethrough,
//! and safe `http://`/`https://` links with full-URL hover tooltips, click-to-open, and
//! right-click copy. GFM pipe tables, task checkboxes (with an optional toggle hook for
//! Runbook notes), and syntax-highlighted dual-scroll fenced code blocks all share the
//! same selectable text element so users can drag-select and copy any substring.

#![cfg_attr(not(test), allow(dead_code))]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::Hash;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, AnyTooltip, App, AvailableSpace, Bounds, CursorStyle, DispatchPhase, Div, Element,
    ElementId, FontStyle, FontWeight, GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Rgba,
    ScrollHandle, SharedString, StrikethroughStyle, StyledText, TextRun, UnderlineStyle, Window,
    div, point, px, size,
};
use indexmap::{Equivalent, IndexMap};
use shellune_core::{
    CalloutKind, MdBlock, MdInline, NoteCodeBlock, SyntaxKind, TableAlign, highlight_code,
    inline_plain_text, is_risky_shell_command, parse_markdown,
};

use crate::app::components::{self, ControlState};
use crate::app::copy::{self, Locale};
use crate::app::icons::{self, Icon};
use crate::app::terminal::monospace_family;
use crate::app::theme::{self, Metrics, palette, radius, spacing, type_scale};

/// The tallest a code block's text is drawn before it scrolls, before zoom.
pub const CODE_MAX_HEIGHT: f32 = 240.0;

/// The widest the language of a code block is drawn in the worded toolbar of an AI
/// reply, before zoom; a longer name is cut short there.
const CODE_LABELED_LANG_MAX_WIDTH: f32 = 96.0;

/// How much wider than its room a laid out row may measure and still count as fitting:
/// layout rounding, not a real overflow.
const FIT_ROUNDING: f32 = 0.5;

/// How far each level of a nested list is indented, before zoom.
const LIST_INDENT: f32 = 16.0;

/// Size of a task-list checkbox square, before zoom.
const TASK_CHECKBOX_SIZE: f32 = 14.0;

/// Small top offset aligning a task checkbox with the first text line, before zoom.
const TASK_CHECKBOX_TOP_OFFSET: f32 = 2.0;

/// Size of the check icon inside a checked task checkbox, before zoom.
const TASK_CHECK_ICON_SIZE: f32 = 10.0;

/// The narrowest a table column is drawn, before zoom: even a column of one-letter
/// cells keeps room for a short word.
const TABLE_COLUMN_MIN_WIDTH: f32 = 72.0;

/// The most a column's least width asks for, before zoom: a cell holding one long
/// path or token wraps inside it rather than pushing the table wider still.
const TABLE_COLUMN_MIN_CAP: f32 = 220.0;

/// The most a column's natural width (all of its longest cell on one line) asks for
/// as its starting width before sharing the available space.
const TABLE_COLUMN_NATURAL_CAP: f32 = 320.0;

/// How many CJK characters a column keeps on one line at its least width: Chinese
/// breaks between any two characters, so this stands in for its longest word.
const TABLE_CJK_RUN: usize = 4;

/// Estimated advance of a CJK or full-width character, as a share of the font size.
const TABLE_WIDE_CHAR_EM: f32 = 1.0;

/// Estimated advance of any other character, as a share of the font size.
const TABLE_NARROW_CHAR_EM: f32 = 0.6;

/// Keep dense tables between the surrounding body and the smaller metadata.
const TABLE_FONT_SIZE: f32 = (type_scale::BODY + type_scale::CAPTION) / 2.0;

/// How much wider the semibold header text is estimated to run than body text.
const TABLE_HEADER_WEIGHT: f32 = 1.05;

/// Translucent accent fill opacity for partial Markdown text selections.
const SELECTION_FILL_ALPHA: f32 = 0.28;

/// Translucent warning fill opacity for passive in-document find matches.
const FIND_MATCH_FILL_ALPHA: f32 = 0.26;

/// Stronger warning fill opacity for the currently focused in-document find match.
const FIND_ACTIVE_MATCH_FILL_ALPHA: f32 = 0.54;

/// Maximum cached parsed Markdown AST documents per UI thread.
const MARKDOWN_AST_CACHE_CAP: usize = 64;

/// Maximum cached syntax-highlighted code blocks per UI thread.
const SYNTAX_SPAN_CACHE_CAP: usize = 128;

// Source bytes (plus AST/span overhead) limit how much history a thread can pin (R13).
const CACHE_BYTE_BUDGET: usize = 2 * 1024 * 1024;

/// Estimated retained heap multiplier for a parsed Markdown AST relative to its source bytes.
const MARKDOWN_AST_OVERHEAD_FACTOR: usize = 4;

struct BoundedCache<K, V> {
    entries: IndexMap<K, (V, usize)>,
    bytes: usize,
    cap: usize,
}

impl<K: Eq + Hash, V> BoundedCache<K, V> {
    fn new(cap: usize) -> Self {
        Self {
            entries: IndexMap::new(),
            bytes: 0,
            cap,
        }
    }

    /// Looks up `key` and promotes it to the most-recently-used position (R13).
    fn get_lru<Q>(&mut self, key: &Q) -> Option<(&K, &V)>
    where
        Q: ?Sized + Hash + Equivalent<K>,
    {
        let idx = self.entries.get_index_of(key)?;
        let last = self.entries.len() - 1;
        if idx != last {
            self.entries.move_index(idx, last);
        }
        let (k, (v, _)) = self.entries.get_index(last)?;
        Some((k, v))
    }

    /// Called only after a lookup misses.
    fn insert(&mut self, key: K, value: V, bytes: usize) {
        if bytes > CACHE_BYTE_BUDGET {
            return;
        }
        while self.entries.len() >= self.cap || self.bytes + bytes > CACHE_BYTE_BUDGET {
            let (_, (_, evicted_bytes)) = self.entries.shift_remove_index(0).unwrap();
            self.bytes -= evicted_bytes;
        }
        self.entries.insert(key, (value, bytes));
        self.bytes += bytes;
    }
}

type SyntaxCacheKey = (Option<Box<str>>, SharedString);
type SyntaxSpanCache = BoundedCache<SyntaxCacheKey, Rc<Vec<StyledSpan>>>;

#[derive(Hash)]
struct SyntaxLookup<'a>(Option<&'a str>, &'a str);

impl Equivalent<SyntaxCacheKey> for SyntaxLookup<'_> {
    fn equivalent(&self, key: &SyntaxCacheKey) -> bool {
        self.0 == key.0.as_deref() && self.1 == key.1.as_ref()
    }
}

/// Maximum cached horizontal scroll handles per UI thread.
const SCROLL_HANDLE_CACHE_CAP: usize = 128;

thread_local! {
    static MARKDOWN_AST_CACHE: RefCell<BoundedCache<String, Rc<Vec<MdBlock>>>> =
        RefCell::new(BoundedCache::new(MARKDOWN_AST_CACHE_CAP));
    static SYNTAX_SPAN_CACHE: RefCell<SyntaxSpanCache> =
        RefCell::new(BoundedCache::new(SYNTAX_SPAN_CACHE_CAP));
    static MARKDOWN_SCROLL_HANDLES: RefCell<BoundedCache<SharedString, ScrollHandle>> =
        RefCell::new(BoundedCache::new(SCROLL_HANDLE_CACHE_CAP));
}

fn scroll_handle_for(key: &SharedString) -> ScrollHandle {
    MARKDOWN_SCROLL_HANDLES.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((_, handle)) = cache.get_lru(key) {
            return handle.clone();
        }
        let handle = ScrollHandle::new();
        cache.insert(key.clone(), handle.clone(), key.len() + 64);
        handle
    })
}

/// How far code block `index` of the document named `prefix` can scroll sideways, in
/// pixels, for the tests that check a long line is reached and not cut.
#[cfg(test)]
pub fn code_scroll_room_for_test(prefix: &str, index: usize) -> f32 {
    let key = SharedString::from(format!("{prefix}.code.body.{index}"));
    f32::from(scroll_handle_for(&key).max_offset().width)
}

/// Parses Markdown once for repeated draws of the same source.
#[must_use]
pub fn parse_markdown_cached(content: &str) -> Rc<Vec<MdBlock>> {
    MARKDOWN_AST_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((_, parsed)) = cache.get_lru(content) {
            return Rc::clone(parsed);
        }
        let parsed = Rc::new(parse_markdown(content));
        let charged = content
            .len()
            .saturating_mul(MARKDOWN_AST_OVERHEAD_FACTOR)
            .max(64);
        if charged <= CACHE_BYTE_BUDGET {
            cache.insert(content.to_owned(), Rc::clone(&parsed), charged);
        }
        parsed
    })
}

fn highlighted_code(language: Option<&str>, code: &str) -> (SharedString, Rc<Vec<StyledSpan>>) {
    SYNTAX_SPAN_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((key, spans)) = cache.get_lru(&SyntaxLookup(language, code)) {
            return (key.1.clone(), Rc::clone(spans));
        }
        let spans: Rc<Vec<_>> = Rc::new(
            highlight_code(language, code)
                .into_iter()
                .map(|span| StyledSpan {
                    len: span.end - span.start,
                    kind: StyledSpanKind::Syntax(span.kind),
                })
                .collect(),
        );
        let text = SharedString::new(code);
        let bytes =
            code.len() + language.map_or(0, str::len) + spans.capacity() * size_of::<StyledSpan>();
        cache.insert(
            (language.map(Box::from), text.clone()),
            Rc::clone(&spans),
            bytes,
        );
        (text, spans)
    })
}

/// What a press on one of a code block's buttons asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeAction {
    /// Put the code on the clipboard.
    Copy,
    /// Type the code into the active terminal without running it.
    Insert,
    /// Run the code in the active terminal, behind the terminal's confirmation.
    Run,
    /// Save the code block into the Snippets library (R6, R8).
    SaveSnippet,
    /// Save the code block into a new or existing Runbook note (R4, R6).
    SaveNote,
}

/// Vertical layout anchor table populated while rendering Markdown headings so an
/// interactive outline can scroll smoothly to any heading (R5).
#[derive(Default)]
struct HeadingAnchorsState {
    container_top: Option<Pixels>,
    headings: HashMap<usize, Pixels>,
}

/// Handle tracking rendered vertical offsets of Markdown headings relative to the
/// document root.
#[derive(Clone, Default)]
pub struct MarkdownHeadingAnchors {
    state: Rc<RefCell<HeadingAnchorsState>>,
}

impl MarkdownHeadingAnchors {
    /// Creates an empty heading anchor tracker.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears recorded heading positions (for example when switching notes).
    pub fn clear(&self) {
        let mut state = self.state.borrow_mut();
        state.container_top = None;
        state.headings.clear();
    }

    /// Records the window-space top coordinate of the document column.
    pub fn set_container_top(&self, top: Pixels) {
        self.state.borrow_mut().container_top = Some(top);
    }

    /// Records the window-space top coordinate of the `heading_index`-th heading.
    pub fn record_heading(&self, heading_index: usize, top: Pixels) {
        self.state.borrow_mut().headings.insert(heading_index, top);
    }

    /// Returns the vertical offset of `heading_index` relative to the document top, if known.
    #[must_use]
    pub fn offset_for(&self, heading_index: usize) -> Option<Pixels> {
        let state = self.state.borrow();
        let origin = state.container_top?;
        let top = *state.headings.get(&heading_index)?;
        Some((top - origin).max(px(0.0)))
    }

    /// Scrolls `scroll` so `heading_index` aligns near the top of the viewport.
    /// Returns `true` when the heading offset was known and applied.
    pub fn scroll_to_heading(&self, heading_index: usize, scroll: &ScrollHandle) -> bool {
        let mounted = scroll.bounds().size.height > px(0.0);
        let old_y = scroll.offset().y;
        let Some(offset) = (if mounted {
            self.state
                .borrow()
                .headings
                .get(&heading_index)
                .copied()
                .map(|top| (top - scroll.bounds().top() - old_y).max(px(0.0)))
        } else {
            self.offset_for(heading_index)
        }) else {
            return false;
        };
        let max_y = scroll.max_offset().height.max(px(0.0));
        let target = offset.min(max_y).max(px(0.0));
        scroll.set_offset(point(scroll.offset().x, -target));
        if mounted {
            let delta_y = scroll.offset().y - old_y;
            if delta_y != px(0.0) {
                let mut state = self.state.borrow_mut();
                if let Some(origin) = state.container_top.as_mut() {
                    *origin += delta_y;
                }
                for top in state.headings.values_mut() {
                    *top += delta_y;
                }
            }
        }
        true
    }
}

/// Finds all non-overlapping case-insensitive UTF-8-safe byte ranges of `query` in `text`.
#[must_use]
pub fn find_matches_in_text(text: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() || text.is_empty() {
        return Vec::new();
    }
    if text.is_ascii() && query.is_ascii() {
        let hay = text.as_bytes();
        let needle = query.as_bytes();
        if hay.len() < needle.len() {
            return Vec::new();
        }
        let mut matches = Vec::new();
        let mut i = 0;
        while i + needle.len() <= hay.len() {
            if hay[i..i + needle.len()].eq_ignore_ascii_case(needle) {
                matches.push(i..i + needle.len());
                i += needle.len();
            } else {
                i += 1;
            }
        }
        return matches;
    }
    let needle: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut hay: Vec<(char, usize, usize)> = Vec::with_capacity(text.len());
    for (byte_start, ch) in text.char_indices() {
        let byte_end = byte_start + ch.len_utf8();
        for lower in ch.to_lowercase() {
            hay.push((lower, byte_start, byte_end));
        }
    }
    if hay.len() < needle.len() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    let mut i = 0;
    while i + needle.len() <= hay.len() {
        if hay[i..i + needle.len()]
            .iter()
            .zip(&needle)
            .all(|((ch, _, _), expected)| ch == expected)
        {
            let start = hay[i].1;
            let end = hay[i + needle.len() - 1].2;
            if start < end {
                matches.push(start..end);
            }
            i += needle.len();
        } else {
            i += 1;
        }
    }
    matches
}

/// Counts total case-insensitive matches of `query` across a parsed Markdown document.
#[must_use]
pub fn count_markdown_find_matches(blocks: &[MdBlock], query: &str) -> usize {
    if query.is_empty() {
        return 0;
    }
    let mut total = 0usize;
    let count_inlines = |inlines: &[MdInline]| -> usize {
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut links = Vec::new();
        flatten_inlines(
            inlines,
            InlineMark::default(),
            &mut text,
            &mut spans,
            &mut links,
        );
        find_matches_in_text(&text, query).len()
    };
    for block in blocks {
        match block {
            MdBlock::Heading { inlines, .. }
            | MdBlock::Paragraph(inlines)
            | MdBlock::ListItem { inlines, .. }
            | MdBlock::Quote(inlines)
            | MdBlock::Callout { inlines, .. } => {
                total += count_inlines(inlines);
            }
            MdBlock::Table { headers, rows, .. } => {
                for cell in headers {
                    total += count_inlines(cell);
                }
                for row in rows {
                    for cell in row {
                        total += count_inlines(cell);
                    }
                }
            }
            MdBlock::Image { alt, url } => {
                if !alt.trim().is_empty() {
                    total += find_matches_in_text(alt, query).len();
                }
                total += find_matches_in_text(url, query).len();
            }
            MdBlock::Code(code) => {
                total += find_matches_in_text(&code.code, query).len();
            }
            MdBlock::Rule => {}
        }
    }
    total
}

/// What a press on a code block's button does.
pub type CodeActionHandler = Rc<dyn Fn(CodeAction, &NoteCodeBlock, &mut Window, &mut App)>;

/// Called when a user clicks an interactive task-list checkbox (`0`-based source line).
pub type TaskToggleHandler = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// Called when a user secondary-clicks a safe Markdown link to copy its URL.
pub type LinkCopyHandler = Rc<dyn Fn(String, &mut Window, &mut App)>;

#[derive(Clone, Copy)]
pub enum TableAction {
    Copy,
    Expand,
}

pub type TableHandler =
    Rc<dyn Fn(TableAction, std::sync::Arc<str>, SharedString, &mut Window, &mut App)>;

/// Called with a code block's index when its More button is pressed (R8).
pub type CodeMoreHandler = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// The open More menu of one code block: the block's index and the menu, drawn by the
/// caller, which the block takes once and hangs under its More button (R8).
pub type CodeMoreMenu = (usize, Rc<RefCell<Option<AnyElement>>>);

/// The code toolbar of an AI reply: Copy, Insert and Run in words, and the saves in a
/// More menu. Where the words do not fit, the three fall back to icons named by their
/// tooltips, on the same single row (R8). Notes keep the icon toolbar.
#[derive(Clone)]
pub struct LabeledCodeToolbar {
    /// The terminal Insert and Run reach, named in their tooltips.
    pub target: Option<SharedString>,
    /// Opens the More menu of a block.
    pub on_more: CodeMoreHandler,
    /// The More menu that is open, if any.
    pub open_more: Option<CodeMoreMenu>,
}

/// Shared partial-text selection state across rendered Markdown blocks (ADR-2).
#[derive(Default)]
struct MarkdownSelectionState {
    active_id: Option<SharedString>,
    anchor: usize,
    head: usize,
    text: String,
    dragging: bool,
}

/// Handle coordinating partial drag-selection and word-selection across Markdown text
/// and code blocks within one window.
#[derive(Clone, Default)]
pub struct MarkdownSelectionHandle {
    state: Rc<RefCell<MarkdownSelectionState>>,
}

impl MarkdownSelectionHandle {
    /// Creates an empty selection handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the currently selected UTF-8 substring, or `None` when no non-empty
    /// Markdown selection is active.
    #[must_use]
    pub fn selected_text(&self) -> Option<String> {
        let state = self.state.borrow();
        let _ = state.active_id.as_ref()?;
        let (start, end) = normalized_range(state.anchor, state.head, &state.text)?;
        Some(state.text[start..end].to_owned())
    }

    /// Whether a non-empty Markdown selection currently exists.
    #[allow(dead_code)]
    #[must_use]
    pub fn has_selection(&self) -> bool {
        self.selected_text().is_some()
    }

    /// Clears any active Markdown selection.
    pub fn clear(&self) {
        let mut state = self.state.borrow_mut();
        state.active_id = None;
        state.anchor = 0;
        state.head = 0;
        state.text.clear();
        state.dragging = false;
    }

    /// Active selection byte range for `block_id`, if any.
    fn range_for(&self, block_id: &str, text: &str) -> Option<Range<usize>> {
        let state = self.state.borrow();
        if state.active_id.as_ref().map(SharedString::as_ref) != Some(block_id) {
            return None;
        }
        let (start, end) = normalized_range(state.anchor, state.head, text)?;
        Some(start..end)
    }

    fn begin_drag(&self, block_id: SharedString, text: &str, index: usize) {
        let idx = clamp_char_boundary(text, index);
        let mut state = self.state.borrow_mut();
        state.active_id = Some(block_id);
        state.anchor = idx;
        state.head = idx;
        state.text = text.to_owned();
        state.dragging = true;
    }

    fn select_word(&self, block_id: SharedString, text: &str, index: usize) {
        let (start, end) = word_bounds_at(text, index);
        let mut state = self.state.borrow_mut();
        state.active_id = Some(block_id);
        state.anchor = start;
        state.head = end;
        state.text = text.to_owned();
        state.dragging = false;
    }

    fn update_drag(&self, block_id: &str, text: &str, index: usize) -> bool {
        let mut state = self.state.borrow_mut();
        if !state.dragging || state.active_id.as_ref().map(SharedString::as_ref) != Some(block_id) {
            return false;
        }
        let idx = clamp_char_boundary(text, index);
        if state.head == idx {
            return false;
        }
        state.head = idx;
        state.text = text.to_owned();
        true
    }

    /// Finishes an active drag and reports whether the interaction was a plain click
    /// without drag movement.
    fn finish_drag(&self, block_id: &str) -> Option<bool> {
        let mut state = self.state.borrow_mut();
        if !state.dragging || state.active_id.as_ref().map(SharedString::as_ref) != Some(block_id) {
            return None;
        }
        state.dragging = false;
        let plain_click = state.anchor == state.head;
        if plain_click {
            state.active_id = None;
            state.text.clear();
        }
        Some(plain_click)
    }

    /// Sets a selection range programmatically in tests.
    #[cfg(test)]
    pub fn set_for_test(&self, block_id: impl Into<SharedString>, text: &str, range: Range<usize>) {
        let mut state = self.state.borrow_mut();
        state.active_id = Some(block_id.into());
        state.anchor = clamp_char_boundary(text, range.start);
        state.head = clamp_char_boundary(text, range.end);
        state.text = text.to_owned();
        state.dragging = false;
    }
}

/// The buttons a caller puts on the code blocks it draws.
#[derive(Clone)]
pub struct CodeActions {
    /// Whether a live terminal can take the code now; Insert and Run are unavailable
    /// otherwise and say why.
    pub live_terminal: bool,
    /// Whether to show the "Save as snippet" button on each code block (R6).
    pub allow_save_snippet: bool,
    /// Whether to show the "Save as note" button on each code block (R4, R6).
    pub allow_save_note: bool,
    /// What each button does.
    pub on_action: CodeActionHandler,
}

impl CodeActions {
    /// Builds standard Copy/Insert/Run code-block actions.
    #[must_use]
    pub fn new(live_terminal: bool, on_action: CodeActionHandler) -> Self {
        Self {
            live_terminal,
            allow_save_snippet: false,
            allow_save_note: false,
            on_action,
        }
    }

    /// Enables or disables the "Save as snippet" button on code blocks.
    #[must_use]
    pub fn with_save_snippet(mut self, allow: bool) -> Self {
        self.allow_save_snippet = allow;
        self
    }

    /// Enables or disables the "Save as note" button on code blocks.
    #[must_use]
    pub fn with_save_note(mut self, allow: bool) -> Self {
        self.allow_save_note = allow;
        self
    }
}

/// How a caller wants one document drawn.
#[derive(Clone)]
pub struct MarkdownOptions {
    /// The start of every selector this document's parts are named by: block `n` is
    /// `{prefix}.md.{n}`, code block `i` is `{prefix}.code_block.{i}` with its buttons
    /// `{prefix}.code.copy.{i}`, `{prefix}.code.insert.{i}` and `{prefix}.code.run.{i}`.
    pub prefix: SharedString,
    /// The buttons on code blocks; `None` draws the cards without buttons.
    pub actions: Option<CodeActions>,
    /// The language the buttons and tooltips speak.
    pub locale: Locale,
    /// Shared selection handle for partial text drag-selection.
    pub selection: Option<MarkdownSelectionHandle>,
    /// Selector key currently displaying transient "Copied" feedback.
    pub copied_key: Option<SharedString>,
    /// Optional interactive checkbox toggle callback (wired by Runbook notes).
    pub on_toggle_task: Option<TaskToggleHandler>,
    /// Optional callback for secondary-click copying a safe Markdown link URL.
    pub on_copy_link: Option<LinkCopyHandler>,
    /// Table actions in a document, omitted inside the expanded table itself.
    pub on_table: Option<TableHandler>,
    /// An expanded table keeps the column headings visible and scrolls independently.
    pub expanded_table: Option<ExpandedTable>,
    /// Optional heading layout anchor tracker for clickable outline navigation (R5).
    pub heading_anchors: Option<MarkdownHeadingAnchors>,
    /// Optional case-insensitive find query highlighted across rendered text (R5).
    pub find_query: Option<SharedString>,
    /// Optional 0-based global match index highlighted as the active find match (R5).
    pub active_find_index: Option<usize>,
    /// Supplied only when the user requests a jump. Passive highlighting
    /// never overrides a manual scroll.
    find_scroll: Option<ScrollHandle>,
    /// The labelled code toolbar of an AI reply; `None` draws the icon toolbar (R8).
    pub labeled_code: Option<LabeledCodeToolbar>,
    /// Whether code blocks offer only Copy: a reply still being written can be copied,
    /// but its Insert and Run wait for the finished text (R4).
    pub copy_only_code: bool,
}

impl MarkdownOptions {
    /// A document named by `prefix`, without code buttons.
    pub fn new(prefix: impl Into<SharedString>, locale: Locale) -> Self {
        Self {
            prefix: prefix.into(),
            actions: None,
            locale,
            selection: None,
            copied_key: None,
            on_toggle_task: None,
            on_copy_link: None,
            on_table: None,
            expanded_table: None,
            heading_anchors: None,
            find_query: None,
            active_find_index: None,
            find_scroll: None,
            labeled_code: None,
            copy_only_code: false,
        }
    }

    /// The same document whose code blocks offer only Copy (R4).
    #[must_use]
    pub fn with_copy_only_code(mut self) -> Self {
        self.copy_only_code = true;
        self
    }

    /// The same document with the labelled code toolbar of an AI reply (R8).
    #[must_use]
    pub fn with_labeled_code_toolbar(mut self, toolbar: LabeledCodeToolbar) -> Self {
        self.labeled_code = Some(toolbar);
        self
    }

    /// The same document with buttons on its code blocks.
    #[must_use]
    pub fn with_actions(mut self, actions: CodeActions) -> Self {
        self.actions = Some(actions);
        self
    }

    /// Enables partial drag-selection and word-selection backed by `selection`.
    #[must_use]
    pub fn with_selection(mut self, selection: MarkdownSelectionHandle) -> Self {
        self.selection = Some(selection);
        self
    }

    /// Highlights the matching copy control selector with transient checkmark feedback.
    #[must_use]
    pub fn with_copied_key(mut self, key: Option<SharedString>) -> Self {
        self.copied_key = key;
        self
    }

    /// Makes task-list checkboxes clickable, invoking `handler` with the 0-based source line.
    #[allow(dead_code)]
    #[must_use]
    pub fn with_on_toggle_task(mut self, handler: TaskToggleHandler) -> Self {
        self.on_toggle_task = Some(handler);
        self
    }

    /// Handles secondary-clicking a safe `http(s)://` link to copy its URL.
    #[must_use]
    pub fn with_on_copy_link(mut self, handler: LinkCopyHandler) -> Self {
        self.on_copy_link = Some(handler);
        self
    }

    #[must_use]
    pub fn with_table_actions(mut self, handler: TableHandler) -> Self {
        self.on_table = Some(handler);
        self
    }

    /// Records heading vertical offsets in `anchors` for clickable outline jumps (R5).
    #[must_use]
    pub fn with_heading_anchors(mut self, anchors: MarkdownHeadingAnchors) -> Self {
        self.heading_anchors = Some(anchors);
        self
    }

    /// Reveal the active match after the document and any nested table or
    /// code scroller have laid out at their final widths.
    #[must_use]
    pub fn with_find_scroll(mut self, scroll: ScrollHandle) -> Self {
        self.find_scroll = Some(scroll);
        self
    }

    /// Highlights occurrences of `query` and optionally emphasizes `active_index` (R5).
    #[must_use]
    pub fn with_find_query(
        mut self,
        query: Option<SharedString>,
        active_index: Option<usize>,
    ) -> Self {
        self.find_query = query.filter(|q| !q.is_empty());
        self.active_find_index = active_index;
        self
    }
}

/// Returns `true` only for safe web URLs (`http://` or `https://`).
///
/// Every other scheme (`javascript:`, `file:`, `data:`, `ssh:`, etc.) is rendered as
/// plain non-interactive text and never opened.
#[must_use]
pub fn is_safe_url(url: &str) -> bool {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Draws a plain text block with partial drag-selection and double-click word selection.
pub fn selectable_plain_text(
    id: impl Into<SharedString>,
    text: &str,
    options: &MarkdownOptions,
) -> SelectableTextElement {
    let inlines = [MdInline::Text(text.to_owned())];
    let mut cursor = 0usize;
    selectable_inlines(id.into(), &inlines, options, &mut cursor)
}

/// Draws a document's blocks in a column as wide as its parent.
pub fn render_markdown(blocks: &[MdBlock], options: &MarkdownOptions, metrics: Metrics) -> Div {
    let mut column = div()
        .relative()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(metrics.scale(spacing::TIGHT))
        .text_size(metrics.body_size())
        .text_color(theme::swatch(palette::TEXT_PRIMARY));
    if let Some(anchors) = options.heading_anchors.clone() {
        column = column.child(
            gpui::canvas(
                move |bounds, _window, _cx| anchors.set_container_top(bounds.top()),
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        );
    }
    let mut heading_index = 0usize;
    let mut find_cursor = 0usize;
    for (n, block) in blocks.iter().enumerate() {
        let prefix = options.prefix.clone();
        let block_id = SharedString::from(format!("{prefix}.md.{n}"));
        let element = match block {
            MdBlock::Code(code) => {
                code_card(code, options, metrics, &mut find_cursor).into_any_element()
            }
            MdBlock::Heading { .. } => {
                let current_heading = heading_index;
                heading_index += 1;
                let mut rendered = text_block(block, block_id, options, metrics, &mut find_cursor)
                    .debug_selector(move || format!("{prefix}.md.{n}"));
                if let Some(anchors) = options.heading_anchors.clone() {
                    rendered = rendered.relative().child(
                        gpui::canvas(
                            move |bounds, _window, _cx| {
                                anchors.record_heading(current_heading, bounds.top());
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    );
                }
                rendered.into_any_element()
            }
            other => text_block(other, block_id, options, metrics, &mut find_cursor)
                .debug_selector(move || format!("{prefix}.md.{n}"))
                .into_any_element(),
        };
        column = column.child(element);
    }
    column
}

/// One block that is not a fenced code card.
fn text_block(
    block: &MdBlock,
    block_id: SharedString,
    options: &MarkdownOptions,
    metrics: Metrics,
    find_cursor: &mut usize,
) -> Div {
    match block {
        MdBlock::Heading { level, inlines } => {
            let size = match level {
                1 => metrics.title_size(),
                2 => metrics.emphasis_size(),
                _ => metrics.body_size(),
            };
            div()
                .w_full()
                .min_w_0()
                .pt(metrics.scale(spacing::HALF))
                .text_size(size)
                .font_weight(FontWeight::SEMIBOLD)
                .child(selectable_inlines(block_id, inlines, options, find_cursor))
        }
        MdBlock::Paragraph(inlines) => div().w_full().min_w_0().child(selectable_inlines(
            block_id,
            inlines,
            options,
            find_cursor,
        )),
        MdBlock::ListItem {
            ordered,
            number,
            depth,
            task,
            task_line,
            inlines,
        } => {
            let leading: AnyElement = if let Some(checked) = *task {
                task_checkbox(checked, *task_line, options, metrics)
            } else {
                let marker = if *ordered {
                    format!("{}.", number.unwrap_or(1))
                } else if *depth == 0 {
                    "•".to_owned()
                } else {
                    "◦".to_owned()
                };
                div()
                    .flex_none()
                    .min_w(metrics.scale(spacing::SNUG))
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(SharedString::from(marker))
                    .into_any_element()
            };
            let mut body = div().flex_1().min_w_0().child(selectable_inlines(
                block_id,
                inlines,
                options,
                find_cursor,
            ));
            if *task == Some(true) {
                body = body.text_color(theme::swatch(palette::TEXT_SECONDARY));
            }
            div()
                .flex()
                .items_start()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::NARROW))
                .pl(metrics.scale(LIST_INDENT) * (*depth as f32))
                .child(leading)
                .child(body)
        }
        MdBlock::Quote(inlines) => div()
            .w_full()
            .min_w_0()
            .pl(metrics.scale(spacing::TIGHT))
            .border_l_2()
            .border_color(theme::swatch(palette::BORDER_STRONG))
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .child(selectable_inlines(block_id, inlines, options, find_cursor)),
        MdBlock::Callout { kind, inlines } => {
            let strings = copy::shared_for(options.locale);
            let (icon, label, accent, surface) = match kind {
                CalloutKind::Note => (
                    Icon::Info,
                    strings.callout_note,
                    theme::swatch(palette::ACCENT),
                    theme::swatch(palette::ACCENT_TINT),
                ),
                CalloutKind::Tip => (
                    Icon::Sparkle,
                    strings.callout_tip,
                    theme::swatch(palette::POSITIVE),
                    theme::swatch(palette::POSITIVE_TINT),
                ),
                CalloutKind::Important => (
                    Icon::Info,
                    strings.callout_important,
                    theme::swatch(palette::ACCENT),
                    theme::swatch(palette::ACCENT_TINT),
                ),
                CalloutKind::Warning => (
                    Icon::AlertTriangle,
                    strings.callout_warning,
                    theme::swatch(palette::WARNING),
                    theme::swatch(palette::WARNING_TINT),
                ),
                CalloutKind::Caution => (
                    Icon::AlertCircle,
                    strings.callout_caution,
                    theme::swatch(palette::DANGER),
                    theme::swatch(palette::DANGER_TINT),
                ),
            };
            div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HALF))
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::NARROW))
                .rounded(px(radius::MEDIUM))
                .border_l_2()
                .border_color(accent)
                .bg(surface)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::HALF))
                        .text_size(metrics.caption_size())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(accent)
                        .child(icons::icon(icon, metrics.caption_size(), accent))
                        .child(SharedString::from(label)),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(selectable_inlines(block_id, inlines, options, find_cursor)),
                )
        }
        MdBlock::Table {
            source,
            headers,
            alignments,
            rows,
        } => {
            let table = table_block(
                headers,
                alignments,
                rows,
                &block_id,
                options,
                metrics,
                find_cursor,
            );
            if let Some(handler) = &options.on_table {
                let size = table_size(rows.len(), headers.len(), options.locale);
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(table)
                    .child(table_actions(
                        source, size, &block_id, handler, options, metrics,
                    ))
            } else {
                table
            }
        }
        MdBlock::Rule => div()
            .w_full()
            .h(px(components::HAIRLINE_WIDTH))
            .my(metrics.scale(spacing::HALF))
            .bg(theme::swatch(palette::BORDER)),
        MdBlock::Image { alt, url } => {
            image_card(alt, url, &block_id, options, metrics, find_cursor)
        }
        // Code is drawn by `code_card`; nothing reaches here for it.
        MdBlock::Code(code) => div().child(SharedString::from(code.code.clone())),
    }
}

/// Renders a safe Markdown image card without making any automatic network requests (R5).
fn image_card(
    alt: &str,
    url: &str,
    block_id: &SharedString,
    options: &MarkdownOptions,
    metrics: Metrics,
    find_cursor: &mut usize,
) -> Div {
    let shared = copy::shared_for(options.locale);
    let safe = is_safe_url(url);
    let card_selector = SharedString::from(format!("{block_id}.image"));
    let alt_trimmed = alt.trim();
    let mut card = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(metrics.scale(spacing::HAIRLINE))
        .px(metrics.scale(spacing::TIGHT))
        .py(metrics.scale(spacing::NARROW))
        .rounded(px(radius::MEDIUM))
        .border_1()
        .border_color(theme::swatch(palette::BORDER))
        .bg(theme::swatch(palette::SURFACE))
        .debug_selector(move || card_selector.to_string())
        .child(
            div()
                .flex()
                .items_center()
                .gap(metrics.scale(spacing::NARROW))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .px(metrics.scale(spacing::NARROW))
                        .py(metrics.scale(spacing::HALF))
                        .rounded(px(radius::SMALL))
                        .bg(theme::swatch(palette::ACCENT_TINT))
                        .text_size(metrics.caption_size())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                        .child(icons::icon(
                            Icon::Camera,
                            metrics.caption_size(),
                            theme::swatch(palette::ACCENT_ON_TINT),
                        ))
                        .child(SharedString::from(shared.md_image_badge)),
                )
                .when(!alt_trimmed.is_empty(), |row| {
                    let alt_inlines = [MdInline::Text(alt_trimmed.to_owned())];
                    let alt_id = SharedString::from(format!("{block_id}.image.alt"));
                    row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(selectable_inlines(
                                alt_id,
                                &alt_inlines,
                                options,
                                find_cursor,
                            )),
                    )
                }),
        );

    let url_id = SharedString::from(format!("{block_id}.image.url"));
    let url_inlines = if safe {
        vec![MdInline::Link {
            inlines: vec![MdInline::Text(url.trim().to_owned())],
            url: url.trim().to_owned(),
        }]
    } else {
        vec![MdInline::Text(url.to_owned())]
    };
    card = card
        .child(
            div()
                .w_full()
                .min_w_0()
                .font_family(monospace_family())
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(if safe {
                    palette::ACCENT
                } else {
                    palette::TEXT_MUTED
                }))
                .child(selectable_inlines(
                    url_id,
                    &url_inlines,
                    options,
                    find_cursor,
                )),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(SharedString::from(if safe {
                    shared.md_image_external_hint
                } else {
                    shared.md_image_local_hint
                })),
        );
    card
}

/// Draws a GFM task-list checkbox, clickable when `options.on_toggle_task` is wired.
fn task_checkbox(
    checked: bool,
    task_line: Option<usize>,
    options: &MarkdownOptions,
    metrics: Metrics,
) -> AnyElement {
    let box_size = metrics.scale(TASK_CHECKBOX_SIZE);
    let mut square = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .mt(metrics.scale(TASK_CHECKBOX_TOP_OFFSET))
        .size(box_size)
        .rounded(px(radius::SMALL))
        .border_1();
    if checked {
        square = square
            .bg(theme::swatch(palette::ACCENT))
            .border_color(theme::swatch(palette::ACCENT))
            .child(icons::icon(
                Icon::Check,
                metrics.scale(TASK_CHECK_ICON_SIZE),
                theme::swatch(palette::ON_ACCENT),
            ));
    } else {
        square = square
            .bg(theme::swatch(palette::CANVAS))
            .border_color(theme::swatch(palette::BORDER_STRONG));
    }
    if let (Some(handler), Some(line)) = (options.on_toggle_task.clone(), task_line) {
        let prefix = options.prefix.clone();
        let selector = format!("{prefix}.task.{line}");
        let named = selector.clone();
        square
            .id(SharedString::from(selector))
            .debug_selector(move || named.clone())
            .cursor_pointer()
            .hover(|style| style.border_color(theme::swatch(palette::ACCENT)))
            .on_click(move |_event, window, cx| {
                cx.stop_propagation();
                handler(line, window, cx);
            })
            .into_any_element()
    } else {
        square.into_any_element()
    }
}

/// Whether `c` is drawn about one em wide: CJK ideographs, kana, Hangul and full-width
/// forms.
fn table_char_is_wide(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x3FFFD
    )
}

/// The estimated widths, in ems, of one cell's text: the longest piece it cannot
/// break (a word, a path, or [`TABLE_CJK_RUN`] CJK characters) and the longest line
/// it takes when nothing wraps.
fn table_cell_ems(text: &str) -> (f32, f32) {
    let mut longest_piece: f32 = 0.0;
    let mut longest_line: f32 = 0.0;
    for line in text.lines() {
        let mut line_ems = 0.0;
        let mut word_ems = 0.0;
        let mut cjk_run = 0usize;
        for c in line.chars() {
            if c.is_whitespace() {
                longest_piece = longest_piece.max(word_ems);
                word_ems = 0.0;
                cjk_run = 0;
                line_ems += TABLE_NARROW_CHAR_EM;
            } else if table_char_is_wide(c) {
                // A line may break before any CJK character, so a run counts only up
                // to the share kept together on one line.
                longest_piece = longest_piece.max(word_ems);
                word_ems = 0.0;
                cjk_run += 1;
                let run = cjk_run.min(TABLE_CJK_RUN) as f32 * TABLE_WIDE_CHAR_EM;
                longest_piece = longest_piece.max(run);
                line_ems += TABLE_WIDE_CHAR_EM;
            } else {
                cjk_run = 0;
                word_ems += TABLE_NARROW_CHAR_EM;
                line_ems += TABLE_NARROW_CHAR_EM;
            }
        }
        longest_piece = longest_piece.max(word_ems);
        longest_line = longest_line.max(line_ems);
    }
    (longest_piece, longest_line)
}

/// The width each column of a table starts from: its least width, which no cell
/// shrinks below so a word or four CJK characters stay on one line, and its natural
/// width, which the column starts at before room is shared out or taken back.
///
/// Both are estimated from the text and the table font size alone, with no measuring
/// pass, so a table lays out in the frame it is built (ADR-5).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TableColumnWidth {
    /// The narrowest the column is drawn.
    pub(crate) min: Pixels,
    /// The width the column starts from, never below `min`.
    pub(crate) natural: Pixels,
}

/// A single, read-only table. Measure it once when the reader opens.
#[derive(Clone)]
pub(crate) struct ExpandedTable {
    pub columns: Rc<[TableColumnWidth]>,
    pub horizontal: ScrollHandle,
    pub vertical: ScrollHandle,
    pub rows_max_height: Pixels,
}

impl TableColumnWidth {
    /// Spare space goes primarily to descriptive columns. Short labels such as
    /// ranks and priorities stay near their natural width. A table with uniformly
    /// short values shares the space evenly. Every column grows by at least one
    /// flex unit so the table fills its viewport, even with just a single column.
    fn growth(self, metrics: Metrics) -> f32 {
        let ratio = self.natural / metrics.scale(TABLE_COLUMN_MIN_WIDTH);
        ratio * ratio
    }
}

/// The least and natural width of each of the `col_count` columns of a table.
pub(crate) fn table_column_widths(
    headers: &[Vec<MdInline>],
    rows: &[Vec<Vec<MdInline>>],
    col_count: usize,
    metrics: Metrics,
) -> Vec<TableColumnWidth> {
    let em = TABLE_FONT_SIZE;
    let padding = spacing::TIGHT * 2.0 + 1.0;
    (0..col_count)
        .map(|col| {
            let mut piece: f32 = 0.0;
            let mut line: f32 = 0.0;
            let header = headers.get(col).map(|cell| (cell, TABLE_HEADER_WEIGHT));
            let body = rows.iter().filter_map(|row| row.get(col)).map(|c| (c, 1.0));
            for (cell, weight) in header.into_iter().chain(body) {
                let (cell_piece, cell_line) = table_cell_ems(&inline_plain_text(cell));
                piece = piece.max(cell_piece * weight);
                line = line.max(cell_line * weight);
            }
            let min = (piece * em + padding).clamp(TABLE_COLUMN_MIN_WIDTH, TABLE_COLUMN_MIN_CAP);
            let natural = (line * em + padding).clamp(min, TABLE_COLUMN_NATURAL_CAP.max(min));
            TableColumnWidth {
                min: metrics.scale(min),
                natural: metrics.scale(natural),
            }
        })
        .collect()
}

pub fn table_size(rows: usize, cols: usize, locale: Locale) -> String {
    copy::fill(
        copy::shared_for(locale).md_table_size,
        &[("rows", &rows.to_string()), ("cols", &cols.to_string())],
    )
}

fn table_actions(
    source: &std::sync::Arc<str>,
    size: String,
    block_id: &SharedString,
    handler: &TableHandler,
    options: &MarkdownOptions,
    metrics: Metrics,
) -> Div {
    let words = copy::shared_for(options.locale);
    let button = |name: &'static str, action, icon, label, tip| {
        let id = SharedString::from(format!("{block_id}.table.{name}"));
        let selector = id.clone();
        let copied = options.copied_key.as_ref() == Some(&id);
        let source = source.clone();
        let handler = handler.clone();
        components::icon_label_button_sized(
            if copied { Icon::Check } else { icon },
            if copied { words.copied_short } else { label },
            components::Variant::Ghost,
            components::ButtonSize::Compact,
            metrics,
        )
        .id(id.clone())
        .debug_selector(move || selector.to_string())
        .tooltip(components::tooltip(tip))
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            if event.click_count() == 1 {
                handler(action, source.clone(), id.clone(), window, cx);
            }
        })
    };
    div()
        .flex()
        .items_center()
        .min_w_0()
        .w_full()
        .pt(metrics.space(spacing::HAIRLINE))
        .gap(metrics.space(spacing::HAIRLINE))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(size),
        )
        .child(button(
            "copy",
            TableAction::Copy,
            Icon::Copy,
            words.md_table_copy,
            words.md_table_copy_tip,
        ))
        .child(button(
            "expand",
            TableAction::Expand,
            Icon::Fit,
            words.md_table_expand,
            words.md_table_expand,
        ))
}

/// Draws a bordered GFM pipe table inside a sideways scroll. Each column is held at
/// least as wide as its longest word (or four CJK characters), estimated from the
/// text, and starts from its natural width: a table narrower than its room stretches
/// to fill it, and one wider scrolls rather than squeezing Chinese down to a
/// character a line (ADR-5).
fn table_block(
    headers: &[Vec<MdInline>],
    alignments: &[TableAlign],
    rows: &[Vec<Vec<MdInline>>],
    block_id: &SharedString,
    options: &MarkdownOptions,
    metrics: Metrics,
    find_cursor: &mut usize,
) -> Div {
    let col_count = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    let cell_align = |col: usize, cell: Div| -> Div {
        match alignments.get(col).copied().unwrap_or(TableAlign::Left) {
            TableAlign::Left => cell.text_left(),
            TableAlign::Center => cell.text_center(),
            TableAlign::Right => cell.text_right(),
        }
    };

    let expanded = options.expanded_table.as_ref();
    let inline_widths;
    let widths = if let Some(table) = expanded {
        table.columns.as_ref()
    } else {
        inline_widths = table_column_widths(headers, rows, col_count, metrics);
        &inline_widths
    };
    let least_width = widths
        .iter()
        .fold(px(0.0), |total, width| total + width.min);

    let scroll_id = SharedString::from(format!("{block_id}.table_scroll"));
    let hbar_id = SharedString::from(format!("{block_id}.table_scroll.hbar"));
    let handle = expanded
        .map(|table| table.horizontal.clone())
        .unwrap_or_else(|| scroll_handle_for(&scroll_id));
    let build_cell =
        |col: usize, cell_id: SharedString, inlines: &[MdInline], find_cursor: &mut usize| -> Div {
            let selector = cell_id.clone();
            let width = widths[col];
            let mut cell = div()
                .flex_shrink()
                .flex_basis(width.natural)
                .min_w(width.min)
                .overflow_hidden()
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::NARROW))
                .whitespace_normal()
                .debug_selector(move || selector.to_string())
                .child(
                    selectable_inlines(cell_id, inlines, options, find_cursor)
                        .in_scroll_area(&handle),
                );
            cell.style().flex_grow = Some(width.growth(metrics));
            if col > 0 {
                cell = cell
                    .border_l_1()
                    .border_color(theme::swatch(palette::BORDER_SUBTLE));
            }
            cell_align(col, cell)
        };

    let mut header_row = div()
        .flex()
        .flex_row()
        .w_full()
        .min_w_0()
        .bg(theme::swatch(palette::SURFACE_HOVER))
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(metrics.text_scale(TABLE_FONT_SIZE))
        .text_color(theme::swatch(palette::TEXT_PRIMARY));
    for col in 0..col_count {
        let inlines = headers.get(col).map(Vec::as_slice).unwrap_or(&[]);
        let cell_id = SharedString::from(format!("{block_id}.th.{col}"));
        header_row = header_row.child(build_cell(col, cell_id, inlines, find_cursor));
    }

    let table_selector = format!("{block_id}.table");
    let mut table_inner = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w(least_width)
        .debug_selector(move || table_selector.clone())
        .child(header_row.flex_none());

    let mut body = Vec::with_capacity(rows.len());
    for (row_idx, row) in rows.iter().enumerate() {
        let mut tr = div()
            .flex()
            .flex_row()
            .w_full()
            .min_w_0()
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .hover(|row| row.bg(theme::swatch(palette::SURFACE_HOVER)))
            .text_size(metrics.text_scale(TABLE_FONT_SIZE))
            .text_color(theme::swatch(palette::TEXT_PRIMARY));
        for col in 0..col_count {
            let inlines = row.get(col).map(Vec::as_slice).unwrap_or(&[]);
            let cell_id = SharedString::from(format!("{block_id}.tr.{row_idx}.{col}"));
            tr = tr.child(build_cell(col, cell_id, inlines, find_cursor));
        }
        body.push(tr.flex_none());
    }

    // Reserve room inside the reader's height limit. Discovering horizontal
    // overflow after layout must not move a long table's header or controls.
    let overflows = handle.max_offset().width > px(FIT_ROUNDING);
    let bar_space = if overflows {
        crate::app::scrollbar::track_height(metrics) * 0.5
    } else {
        Pixels::ZERO
    };
    // Keep the header and body in one horizontal scroll area, so columns can
    // never drift out of step. Only the rows scroll vertically in the reader.
    table_inner = if let Some(table) = expanded {
        let body_id = SharedString::from(format!("{block_id}.table.rows"));
        let selector = body_id.clone();
        let y_overflow = table.vertical.max_offset().height > px(FIT_ROUNDING);
        table_inner
            .when(y_overflow, |table| {
                let gutter = crate::app::scrollbar::track_width(metrics);
                table.min_w(least_width + gutter).pr(gutter)
            })
            .child(
                div()
                    .id(body_id)
                    .debug_selector(move || selector.to_string())
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .max_h(table.rows_max_height - bar_space)
                    .overflow_y_scroll()
                    .track_scroll(&table.vertical)
                    .children(body),
            )
    } else {
        table_inner.children(body)
    };

    let frame = div()
        .w_full()
        .min_w_0()
        .rounded(px(radius::MEDIUM))
        .border_1()
        .border_color(theme::swatch(palette::BORDER))
        .bg(theme::swatch(palette::SURFACE))
        .overflow_hidden();

    let scroll_selector = scroll_id.to_string();
    frame
        .relative()
        .child(
            div()
                .id(scroll_id)
                .debug_selector(move || scroll_selector.clone())
                .track_scroll(&handle)
                .w_full()
                .min_w_0()
                .overflow_x_scroll()
                .pb(bar_space)
                .child(table_inner),
        )
        .when_some(expanded, |frame, table| {
            frame.child(crate::app::scrollbar::bar_in_viewport(
                SharedString::from(format!("{block_id}.table.vbar")),
                table.vertical.clone(),
                Some(handle.clone()),
            ))
        })
        .child(crate::app::scrollbar::horizontal_bar(hbar_id, handle))
}

/// Style attributes inherited down nested inline spans.
#[derive(Clone, Copy, Default)]
struct InlineMark {
    strong: bool,
    emphasis: bool,
    strike: bool,
    code: bool,
    safe_link: bool,
}

/// One styled span emitted by flattening nested [`MdInline`]s or [`highlight_code`].
#[derive(Clone, Copy)]
enum StyledSpanKind {
    Inline(InlineMark),
    Syntax(SyntaxKind),
}

#[derive(Clone, Copy)]
struct StyledSpan {
    len: usize,
    kind: StyledSpanKind,
}

/// Byte range of a verified safe (`http://`/`https://`) link inside a block's plain text.
#[derive(Clone)]
struct LinkSpan {
    range: Range<usize>,
    url: SharedString,
}

fn flatten_inlines(
    inlines: &[MdInline],
    mark: InlineMark,
    out_text: &mut String,
    out_spans: &mut Vec<StyledSpan>,
    out_links: &mut Vec<LinkSpan>,
) {
    for inline in inlines {
        match inline {
            MdInline::Text(text) => {
                if !text.is_empty() {
                    out_text.push_str(text);
                    out_spans.push(StyledSpan {
                        len: text.len(),
                        kind: StyledSpanKind::Inline(mark),
                    });
                }
            }
            MdInline::Code(code) => {
                if !code.is_empty() {
                    let mut next = mark;
                    next.code = true;
                    out_text.push_str(code);
                    out_spans.push(StyledSpan {
                        len: code.len(),
                        kind: StyledSpanKind::Inline(next),
                    });
                }
            }
            MdInline::Strong(children) => {
                let mut next = mark;
                next.strong = true;
                flatten_inlines(children, next, out_text, out_spans, out_links);
            }
            MdInline::Emphasis(children) => {
                let mut next = mark;
                next.emphasis = true;
                flatten_inlines(children, next, out_text, out_spans, out_links);
            }
            MdInline::Strike(children) => {
                let mut next = mark;
                next.strike = true;
                flatten_inlines(children, next, out_text, out_spans, out_links);
            }
            MdInline::Link {
                inlines: children,
                url,
            } => {
                let safe = is_safe_url(url);
                let start = out_text.len();
                let mut next = mark;
                if safe {
                    next.safe_link = true;
                }
                flatten_inlines(children, next, out_text, out_spans, out_links);
                let end = out_text.len();
                if safe && end > start {
                    out_links.push(LinkSpan {
                        range: start..end,
                        url: SharedString::from(url.trim().to_owned()),
                    });
                }
            }
            MdInline::Image { alt, url } => {
                let label = if alt.trim().is_empty() {
                    url.as_str()
                } else {
                    alt.as_str()
                };
                let safe = is_safe_url(url);
                let start = out_text.len();
                let mut next = mark;
                if safe {
                    next.safe_link = true;
                }
                if !label.is_empty() {
                    out_text.push_str(label);
                    out_spans.push(StyledSpan {
                        len: label.len(),
                        kind: StyledSpanKind::Inline(next),
                    });
                }
                let end = out_text.len();
                if safe && end > start {
                    out_links.push(LinkSpan {
                        range: start..end,
                        url: SharedString::from(url.trim().to_owned()),
                    });
                }
            }
        }
    }
}

fn compute_find_highlights(
    text: &str,
    options: &MarkdownOptions,
    find_cursor: &mut usize,
) -> (Vec<Range<usize>>, Option<usize>) {
    let Some(query) = options.find_query.as_deref().filter(|q| !q.is_empty()) else {
        return (Vec::new(), None);
    };
    let ranges = find_matches_in_text(text, query);
    let count = ranges.len();
    let active_local = options
        .active_find_index
        .and_then(|global| global.checked_sub(*find_cursor))
        .filter(|local| *local < count);
    *find_cursor += count;
    (ranges, active_local)
}

fn selectable_inlines(
    block_id: SharedString,
    inlines: &[MdInline],
    options: &MarkdownOptions,
    find_cursor: &mut usize,
) -> SelectableTextElement {
    let mut text = String::new();
    let mut spans = Vec::new();
    let mut links = Vec::new();
    flatten_inlines(
        inlines,
        InlineMark::default(),
        &mut text,
        &mut spans,
        &mut links,
    );
    let (find_ranges, active_find) = compute_find_highlights(&text, options, find_cursor);
    SelectableTextElement::new(
        block_id,
        text.into(),
        Rc::new(spans),
        links,
        find_ranges,
        active_find,
        options,
        options.on_copy_link.clone(),
    )
}

fn selectable_code(
    block_id: SharedString,
    block: &NoteCodeBlock,
    options: &MarkdownOptions,
    find_cursor: &mut usize,
) -> SelectableTextElement {
    let (text, spans) = highlighted_code(block.language.as_deref(), &block.code);
    let (find_ranges, active_find) = compute_find_highlights(text.as_ref(), options, find_cursor);
    SelectableTextElement::new(
        block_id,
        text,
        spans,
        Vec::new(),
        find_ranges,
        active_find,
        options,
        None,
    )
}

fn syntax_token(kind: SyntaxKind) -> theme::Token {
    match kind {
        SyntaxKind::Plain => palette::TEXT_PRIMARY,
        SyntaxKind::Keyword => palette::SYNTAX_KEYWORD,
        SyntaxKind::String => palette::SYNTAX_STRING,
        SyntaxKind::Comment => palette::SYNTAX_COMMENT,
        SyntaxKind::Number => palette::SYNTAX_NUMBER,
        SyntaxKind::Variable => palette::SYNTAX_VARIABLE,
        SyntaxKind::Flag => palette::SYNTAX_FLAG,
        SyntaxKind::Key => palette::SYNTAX_KEY,
    }
}

/// The match is measured in window coordinates. Move a nested scroller
/// first and pass its *actual*, clamped movement on to the outer reader.
struct FindReveal {
    document: ScrollHandle,
    inner: Option<ScrollHandle>,
}

impl FindReveal {
    fn apply(self, mut target: Bounds<Pixels>) -> bool {
        let mut moved = false;
        for scroll in self.inner.iter().chain(std::iter::once(&self.document)) {
            let viewport = scroll.bounds();
            let limit = scroll.max_offset();
            let old = scroll.offset();
            let new = point(
                reveal_axis(
                    old.x,
                    limit.width,
                    viewport.left(),
                    viewport.size.width,
                    target.left(),
                    target.size.width,
                ),
                reveal_axis(
                    old.y,
                    limit.height,
                    viewport.top(),
                    viewport.size.height,
                    target.top(),
                    target.size.height,
                ),
            );
            if new != old {
                scroll.set_offset(new);
                target.origin += new - old;
                moved = true;
            }
        }
        moved
    }
}

/// Leave a visible result still. When jumping, show enough surrounding text
/// to read it, including the start of matches longer than the viewport.
fn reveal_axis(
    offset: Pixels,
    limit: Pixels,
    start: Pixels,
    extent: Pixels,
    at: Pixels,
    length: Pixels,
) -> Pixels {
    if extent <= px(0.0) || limit <= px(0.0) {
        return offset;
    }
    let room = (extent - length).max(px(0.0));
    let inset = px(spacing::SNUG).min(room * 0.5);
    if at >= start + inset && at <= start + room - inset {
        offset
    } else {
        (offset + start + room * 0.5 - at).clamp(-limit, px(0.0))
    }
}

/// Custom GPUI element wrapping [`StyledText`] with partial drag-selection, double-click
/// word selection, selection highlight quads, and safe-link hover tooltips / click / copy.
pub struct SelectableTextElement {
    element_id: ElementId,
    block_id: SharedString,
    plain_text: SharedString,
    spans: Rc<Vec<StyledSpan>>,
    links: Vec<LinkSpan>,
    find_ranges: Vec<Range<usize>>,
    active_find: Option<usize>,
    reveal: Option<FindReveal>,
    locale: Locale,
    selection: Option<MarkdownSelectionHandle>,
    on_copy_link: Option<LinkCopyHandler>,
    styled: StyledText,
}

#[derive(Default)]
struct SelectableTextState {
    hovered_link: Rc<Cell<Option<usize>>>,
}

impl SelectableTextElement {
    #[allow(clippy::too_many_arguments)]
    fn new(
        block_id: SharedString,
        plain_text: SharedString,
        spans: Rc<Vec<StyledSpan>>,
        links: Vec<LinkSpan>,
        find_ranges: Vec<Range<usize>>,
        active_find: Option<usize>,
        options: &MarkdownOptions,
        on_copy_link: Option<LinkCopyHandler>,
    ) -> Self {
        let element_id = ElementId::Name(SharedString::from(format!("sel.{block_id}")));
        let styled = StyledText::new(plain_text.clone());
        Self {
            element_id,
            block_id,
            plain_text,
            spans,
            links,
            find_ranges,
            active_find,
            reveal: active_find
                .and(options.find_scroll.as_ref())
                .map(|scroll| FindReveal {
                    document: scroll.clone(),
                    inner: None,
                }),
            locale: options.locale,
            selection: options.selection.clone(),
            on_copy_link,
            styled,
        }
    }

    fn in_scroll_area(mut self, handle: &ScrollHandle) -> Self {
        if let Some(reveal) = &mut self.reveal {
            reveal.inner = Some(handle.clone());
        }
        self
    }

    fn build_runs(&self, window: &Window) -> Vec<TextRun> {
        let base_style = window.text_style();
        let base_font = base_style.font();
        let base_color = base_style.color;
        let mono_family = SharedString::from(monospace_family());
        let mut runs = Vec::with_capacity(self.spans.len());
        let mut covered = 0usize;

        for span in self.spans.iter() {
            if span.len == 0 {
                continue;
            }
            covered += span.len;
            let mut font = base_font.clone();
            let mut color = base_color;
            let mut background_color = None;
            let mut underline = None;
            let mut strikethrough = None;

            match span.kind {
                StyledSpanKind::Inline(mark) => {
                    if mark.strong {
                        font.weight = FontWeight::SEMIBOLD;
                    }
                    if mark.emphasis {
                        font.style = FontStyle::Italic;
                    }
                    if mark.strike {
                        strikethrough = Some(StrikethroughStyle {
                            thickness: px(components::HAIRLINE_WIDTH),
                            color: None,
                        });
                    }
                    if mark.code {
                        font.family = mono_family.clone();
                        background_color = Some(theme::swatch(palette::SURFACE_HOVER).into());
                        color = theme::swatch(palette::TEXT_PRIMARY).into();
                    }
                    if mark.safe_link {
                        let accent: gpui::Hsla = theme::swatch(palette::ACCENT).into();
                        color = accent;
                        underline = Some(UnderlineStyle {
                            thickness: px(components::HAIRLINE_WIDTH),
                            color: Some(accent),
                            wavy: false,
                        });
                    }
                }
                StyledSpanKind::Syntax(kind) => {
                    font.family = mono_family.clone();
                    color = theme::swatch(syntax_token(kind)).into();
                }
            }

            runs.push(TextRun {
                len: span.len,
                font,
                color,
                background_color,
                underline,
                strikethrough,
            });
        }

        if covered < self.plain_text.len() {
            runs.push(TextRun {
                len: self.plain_text.len() - covered,
                font: base_font,
                color: base_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            });
        }
        runs
    }

    fn link_at_index(&self, index: usize) -> Option<usize> {
        self.links
            .iter()
            .position(|link| link.range.contains(&index))
    }

    fn paint_highlight(
        &self,
        bounds: Bounds<Pixels>,
        range: Range<usize>,
        fill_color: Rgba,
        window: &mut Window,
    ) {
        let layout = self.styled.layout();
        let line_height = layout.line_height();
        let Some(start_pos) = layout.position_for_index(range.start) else {
            return;
        };
        let Some(end_pos) = layout.position_for_index(range.end) else {
            return;
        };
        let half_line = line_height * 0.5;
        if (end_pos.y - start_pos.y).abs() < half_line {
            let width = (end_pos.x - start_pos.x).max(px(0.0));
            if width > px(0.0) {
                let rect = Bounds::new(start_pos, size(width, line_height));
                window.paint_quad(gpui::fill(rect, fill_color));
            }
            return;
        }

        // Multi-line highlight: first visual line, full middle lines, then final visual line.
        let first_width = (bounds.right() - start_pos.x).max(px(0.0));
        if first_width > px(0.0) {
            window.paint_quad(gpui::fill(
                Bounds::new(start_pos, size(first_width, line_height)),
                fill_color,
            ));
        }
        let mut y = start_pos.y + line_height;
        while y + half_line < end_pos.y {
            let rect = Bounds::new(
                point(bounds.left(), y),
                size(bounds.size.width, line_height),
            );
            window.paint_quad(gpui::fill(rect, fill_color));
            y += line_height;
        }
        let last_width = (end_pos.x - bounds.left()).max(px(0.0));
        if last_width > px(0.0) {
            window.paint_quad(gpui::fill(
                Bounds::new(
                    point(bounds.left(), end_pos.y),
                    size(last_width, line_height),
                ),
                fill_color,
            ));
        }
    }

    fn paint_selection(&self, bounds: Bounds<Pixels>, range: Range<usize>, window: &mut Window) {
        let fill_color = theme::faded(theme::swatch(palette::ACCENT), SELECTION_FILL_ALPHA);
        self.paint_highlight(bounds, range, fill_color, window);
    }
}

impl Element for SelectableTextElement {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.element_id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        if !self.plain_text.is_empty() {
            let runs = self.build_runs(window);
            self.styled = StyledText::new(self.plain_text.clone()).with_runs(runs);
        }
        self.styled.request_layout(None, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        self.styled
            .prepaint(None, inspector_id, bounds, state, window, cx);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);

        if let Some(reveal) = self.reveal.take()
            && let Some(index) = self.active_find
            && let Some(range) = self.find_ranges.get(index)
        {
            let layout = self.styled.layout();
            if let Some(start) = layout.position_for_index(range.start) {
                let end = layout.position_for_index(range.end).unwrap_or(start);
                let line = layout.line_height();
                let extent = size(
                    (end.x - start.x).max(line),
                    (end.y - start.y).max(px(0.0)) + line,
                );
                window.defer(cx, move |window, _| {
                    if reveal.apply(Bounds::new(start, extent)) {
                        window.refresh();
                    }
                });
            }
        }

        // Show full-URL tooltip while hovering a verified safe link.
        if !self.links.is_empty() {
            let mouse_pos = window.mouse_position();
            if bounds.contains(&mouse_pos)
                && let Ok(ix) = self.styled.layout().index_for_position(mouse_pos)
                && let Some(link_ix) = self.link_at_index(ix)
            {
                let link = self.links[link_ix].clone();
                let label = copy::fill(
                    copy::shared_for(self.locale).md_link_tooltip,
                    &[("url", link.url.as_ref())],
                );
                let tooltip_view = components::tooltip(label)(window, cx);
                let layout = self.styled.layout().clone();
                let link_range = link.range;
                let source_bounds = bounds;
                window.set_tooltip(AnyTooltip {
                    view: tooltip_view,
                    mouse_position: mouse_pos,
                    check_visible_and_update: Rc::new(move |_tooltip_bounds, window, _cx| {
                        let pos = window.mouse_position();
                        source_bounds.contains(&pos)
                            && layout
                                .index_for_position(pos)
                                .ok()
                                .is_some_and(|idx| link_range.contains(&idx))
                    }),
                });
            }
        }

        hitbox
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let current_view = window.current_view();
        let layout = self.styled.layout().clone();

        if !self.find_ranges.is_empty() {
            let passive_fill = theme::faded(theme::swatch(palette::WARNING), FIND_MATCH_FILL_ALPHA);
            let active_fill = theme::faded(
                theme::swatch(palette::WARNING),
                FIND_ACTIVE_MATCH_FILL_ALPHA,
            );
            for (idx, range) in self.find_ranges.iter().enumerate() {
                let fill = if self.active_find == Some(idx) {
                    active_fill
                } else {
                    passive_fill
                };
                self.paint_highlight(bounds, range.clone(), fill, window);
            }
        }

        if let Some(range) = self
            .selection
            .as_ref()
            .and_then(|selection| selection.range_for(self.block_id.as_ref(), &self.plain_text))
        {
            self.paint_selection(bounds, range, window);
        }

        let mouse_pos = window.mouse_position();
        let hovered_link_now = hitbox
            .is_hovered(window)
            .then(|| layout.index_for_position(mouse_pos).ok())
            .flatten()
            .and_then(|ix| self.link_at_index(ix));
        if hovered_link_now.is_some() {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        } else if self.selection.is_some() {
            window.set_cursor_style(CursorStyle::IBeam, hitbox);
        }

        self.styled
            .paint(None, inspector_id, bounds, &mut (), &mut (), window, cx);

        let Some(global_id) = global_id else {
            return;
        };

        window.with_element_state::<SelectableTextState, _>(global_id, |state, window| {
            let state = state.unwrap_or_default();
            state.hovered_link.set(hovered_link_now);

            // Mouse down: start selection drag, double-click word select, or right-click copy link.
            {
                let hitbox = hitbox.clone();
                let layout = layout.clone();
                let block_id = self.block_id.clone();
                let plain_text = self.plain_text.clone();
                let selection = self.selection.clone();
                let links = self.links.clone();
                let on_copy_link = self.on_copy_link.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
                        return;
                    }
                    match event.button {
                        MouseButton::Left => {
                            let Some(selection) = selection.as_ref() else {
                                return;
                            };
                            let idx = index_from_point(&layout, &plain_text, event.position);
                            if event.click_count >= 2 {
                                selection.select_word(block_id.clone(), &plain_text, idx);
                            } else {
                                selection.begin_drag(block_id.clone(), &plain_text, idx);
                            }
                            cx.notify(current_view);
                        }
                        MouseButton::Right => {
                            if let Ok(idx) = layout.index_for_position(event.position)
                                && let Some(link) =
                                    links.iter().find(|link| link.range.contains(&idx))
                                && let Some(handler) = on_copy_link.as_ref()
                            {
                                handler(link.url.to_string(), window, cx);
                            }
                        }
                        _ => {}
                    }
                });
            }

            // Mouse move: update active drag selection and refresh when link hover changes.
            {
                let hitbox = hitbox.clone();
                let layout = layout.clone();
                let block_id = self.block_id.clone();
                let plain_text = self.plain_text.clone();
                let selection = self.selection.clone();
                let links = self.links.clone();
                let hovered_link = state.hovered_link.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    if let Some(selection) = selection.as_ref() {
                        let idx = index_from_point(&layout, &plain_text, event.position);
                        if selection.update_drag(block_id.as_ref(), &plain_text, idx) {
                            cx.notify(current_view);
                        }
                    }
                    if !links.is_empty() {
                        let next_link = hitbox
                            .is_hovered(window)
                            .then(|| layout.index_for_position(event.position).ok())
                            .flatten()
                            .and_then(|idx| {
                                links.iter().position(|link| link.range.contains(&idx))
                            });
                        if hovered_link.get() != next_link {
                            hovered_link.set(next_link);
                            cx.notify(current_view);
                        }
                    }
                });
            }

            // Mouse up: finish selection drag; open safe URL on plain click without drag.
            {
                let hitbox = hitbox.clone();
                let layout = layout.clone();
                let block_id = self.block_id.clone();
                let selection = self.selection.clone();
                let links = self.links.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                        return;
                    }
                    let plain_click = if let Some(selection) = selection.as_ref() {
                        let result = selection.finish_drag(block_id.as_ref());
                        if result.is_some() {
                            cx.notify(current_view);
                        }
                        result.unwrap_or(false)
                    } else {
                        true
                    };
                    if plain_click
                        && hitbox.is_hovered(window)
                        && let Ok(idx) = layout.index_for_position(event.position)
                        && let Some(link) = links.iter().find(|link| link.range.contains(&idx))
                    {
                        cx.open_url(link.url.as_ref());
                    }
                });
            }

            ((), state)
        });
    }
}

impl IntoElement for SelectableTextElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

fn index_from_point(layout: &gpui::TextLayout, text: &str, position: Point<Pixels>) -> usize {
    let raw = match layout.index_for_position(position) {
        Ok(idx) | Err(idx) => idx,
    };
    clamp_char_boundary(text, raw)
}

fn clamp_char_boundary(text: &str, index: usize) -> usize {
    let mut clamped = index.min(text.len());
    while clamped > 0 && !text.is_char_boundary(clamped) {
        clamped -= 1;
    }
    clamped
}

fn normalized_range(anchor: usize, head: usize, text: &str) -> Option<(usize, usize)> {
    let a = clamp_char_boundary(text, anchor);
    let b = clamp_char_boundary(text, head);
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    (end > start).then_some((start, end))
}

fn word_bounds_at(text: &str, index: usize) -> (usize, usize) {
    if text.is_empty() {
        return (0, 0);
    }
    let idx = clamp_char_boundary(text, index).min(text.len());
    let mut probe = idx;
    if probe == text.len() {
        probe = text.floor_char_boundary(probe.saturating_sub(1));
    }
    let is_word = |ch: char| ch.is_alphanumeric() || ch == '_' || ch == '-' || ch == '.';
    let target_is_word = text[probe..].chars().next().is_some_and(is_word);

    let mut start = probe;
    for (pos, ch) in text[..probe].char_indices().rev() {
        if is_word(ch) == target_is_word && !ch.is_whitespace() {
            start = pos;
        } else {
            break;
        }
    }
    let mut end = probe;
    for (rel, ch) in text[probe..].char_indices() {
        if is_word(ch) == target_is_word && !ch.is_whitespace() {
            end = probe + rel + ch.len_utf8();
        } else {
            break;
        }
    }
    if end == start
        && let Some(ch) = text[probe..].chars().next()
    {
        end = probe + ch.len_utf8();
    }
    (start, end)
}

/// A fenced code block where it stands in the text: its language, its buttons and the
/// syntax-highlighted code in the terminal's face with dual-axis scrolling.
fn code_card(
    block: &NoteCodeBlock,
    options: &MarkdownOptions,
    metrics: Metrics,
    find_cursor: &mut usize,
) -> Div {
    let strings = copy::shared_for(options.locale);
    let index = block.index;
    let prefix = options.prefix.clone();
    let language = block
        .language
        .clone()
        .unwrap_or_else(|| strings.code_plain.to_owned());
    // One compact row: the language on the left and three square buttons of one size
    // on the right, so Copy, Insert and Run read as a set and none outweighs another.
    // The row never wraps: the language gives way, truncated, before a button does.
    let labeled_code = options
        .labeled_code
        .as_ref()
        .filter(|_| !options.copy_only_code);
    let header: AnyElement = match (options.actions.as_ref(), labeled_code) {
        (Some(actions), Some(labeled)) => {
            labeled_code_header(block, &language, options, actions, labeled, metrics)
        }
        (actions, _) => {
            let mut header = code_header_frame(&prefix, index, &language, None, metrics);
            if let Some(actions) = actions {
                header = icon_code_buttons(header, block, options, actions, metrics);
            }
            header.into_any_element()
        }
    };
    // An open More menu hangs under the More button, which ends the header's row.
    let more_menu = options
        .labeled_code
        .as_ref()
        .and_then(|labeled| labeled.open_more.as_ref())
        .filter(|(block, _)| *block == index)
        .and_then(|(_, menu)| menu.borrow_mut().take())
        .map(|menu| {
            div()
                .absolute()
                .top_0()
                .right(metrics.scale(spacing::HALF))
                .w(metrics.hit_target())
                .h(metrics.compact_control_height())
                .child(menu)
        });
    let body_prefix = prefix.clone();
    let code_id = SharedString::from(format!("{body_prefix}.code.body.{index}"));
    let scroll_handle = scroll_handle_for(&code_id);
    let hbar_id = SharedString::from(format!("{body_prefix}.code.body.{index}.hbar"));
    let vbar_id = SharedString::from(format!("{body_prefix}.code.body.{index}.vbar"));
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .rounded(px(radius::MEDIUM))
        .border_1()
        .border_color(theme::swatch(palette::BORDER))
        .bg(theme::swatch(palette::CANVAS))
        .overflow_hidden()
        .debug_selector(move || format!("{prefix}.code_block.{index}"))
        .child(
            div()
                .relative()
                .flex()
                .flex_none()
                .w_full()
                .min_w_0()
                .child(header)
                .children(more_menu),
        )
        .child(
            div()
                .relative()
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .id(code_id.clone())
                        .track_scroll(&scroll_handle)
                        .debug_selector(move || format!("{body_prefix}.code.body.{index}"))
                        .w_full()
                        .min_w_0()
                        .max_h(metrics.scale(CODE_MAX_HEIGHT))
                        .overflow_scroll()
                        .whitespace_nowrap()
                        .px(metrics.scale(spacing::TIGHT))
                        .py(metrics.scale(spacing::NARROW))
                        .font_family(monospace_family())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        // The code is as wide as its longest line, not as the card: a
                        // block child would be stretched to the card's width, leave the
                        // scroller nothing to scroll and cut a long command at the edge.
                        // Lines are never wrapped, because a command must stay as written.
                        .flex()
                        // Keep the code at its full height even when its viewport
                        // is capped. Stretch would report no vertical scroll room.
                        .items_start()
                        .child(
                            div().flex_none().child(
                                selectable_code(code_id, block, options, find_cursor)
                                    .in_scroll_area(&scroll_handle),
                            ),
                        ),
                )
                .child(crate::app::scrollbar::bar(vbar_id, scroll_handle.clone()))
                .child(crate::app::scrollbar::horizontal_bar(
                    hbar_id,
                    scroll_handle,
                )),
        )
}

/// The row a code block's buttons sit in, holding the block's language on the left,
/// which gives way, truncated, before a button does.
fn code_header_frame(
    prefix: &SharedString,
    index: usize,
    language: &str,
    lang_max: Option<Pixels>,
    metrics: Metrics,
) -> Div {
    let header_prefix = prefix.clone();
    let lang_prefix = prefix.clone();
    div()
        .debug_selector(move || format!("{header_prefix}.code.header.{index}"))
        .flex()
        .flex_none()
        .flex_nowrap()
        .items_center()
        .w_full()
        .min_w_0()
        .h(metrics.compact_control_height())
        .gap(metrics.scale(spacing::HALF))
        .pl(metrics.scale(spacing::TIGHT))
        .pr(metrics.scale(spacing::HALF))
        .border_b_1()
        .border_color(theme::swatch(palette::BORDER))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(monospace_family())
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(move || format!("{lang_prefix}.code.lang.{index}"))
                .when_some(lang_max, |lang, max| lang.max_w(max))
                .child(SharedString::from(language.to_owned())),
        )
}

/// The icon toolbar notes and the other documents use: Copy, Insert and Run as three
/// squares of one size, then the saves the caller allows.
fn icon_code_buttons(
    mut header: Div,
    block: &NoteCodeBlock,
    options: &MarkdownOptions,
    actions: &CodeActions,
    metrics: Metrics,
) -> Div {
    let strings = copy::shared_for(options.locale);
    let prefix = &options.prefix;
    let index = block.index;
    let action_block = Rc::new(block.clone());
    let copy_selector = format!("{prefix}.code.copy.{index}");
    let copied =
        options.copied_key.as_ref().map(SharedString::as_ref) == Some(copy_selector.as_str());
    let terminal_hint = |hint: &'static str| {
        SharedString::from(if actions.live_terminal {
            hint
        } else {
            strings.code_no_terminal
        })
    };
    let risky = is_risky_shell_command(&block.code);
    header = header.child(code_button(
        CodeAction::Copy,
        SharedString::from(if copied {
            strings.copied_short
        } else {
            strings.code_copy_hint
        }),
        copied,
        false,
        true,
        &action_block,
        prefix,
        actions,
        metrics,
    ));
    if options.copy_only_code {
        return header;
    }
    header = header
        .child(code_button(
            CodeAction::Insert,
            terminal_hint(strings.code_insert_hint),
            false,
            false,
            actions.live_terminal,
            &action_block,
            prefix,
            actions,
            metrics,
        ))
        .child(code_button(
            CodeAction::Run,
            terminal_hint(if risky {
                strings.code_run_risky_hint
            } else {
                strings.code_run_hint
            }),
            false,
            risky && actions.live_terminal,
            actions.live_terminal,
            &action_block,
            prefix,
            actions,
            metrics,
        ));
    if actions.allow_save_snippet {
        header = header.child(code_button(
            CodeAction::SaveSnippet,
            SharedString::from(strings.code_save_snippet),
            false,
            false,
            true,
            &action_block,
            prefix,
            actions,
            metrics,
        ));
    }
    if actions.allow_save_note {
        header = header.child(code_button(
            CodeAction::SaveNote,
            SharedString::from(strings.code_save_note),
            false,
            false,
            true,
            &action_block,
            prefix,
            actions,
            metrics,
        ));
    }
    header
}

/// The labelled toolbar of an AI reply's code block (R8): Copy, Insert and Run in
/// words and a More button for the saves. When the words do not fit the row the block
/// is given, the same row is drawn with the three as icons named by their tooltips.
fn labeled_code_header(
    block: &NoteCodeBlock,
    language: &str,
    options: &MarkdownOptions,
    actions: &CodeActions,
    labeled: &LabeledCodeToolbar,
    metrics: Metrics,
) -> AnyElement {
    let wide = labeled_code_row(true, block, language, options, actions, labeled, metrics);
    let narrow = labeled_code_row(false, block, language, options, actions, labeled, metrics);
    FitSwitch {
        wide: Some(wide.into_any_element()),
        narrow: Some(narrow.into_any_element()),
        height: metrics.compact_control_height(),
        key: SharedString::from(format!("{}.code.header.{}", options.prefix, block.index)),
        drawn: None,
    }
    .into_any_element()
}

/// One form of [`labeled_code_header`]: with `words`, the buttons carry their names.
fn labeled_code_row(
    words: bool,
    block: &NoteCodeBlock,
    language: &str,
    options: &MarkdownOptions,
    actions: &CodeActions,
    labeled: &LabeledCodeToolbar,
    metrics: Metrics,
) -> Div {
    let strings = copy::shared_for(options.locale);
    let ux = copy::ai_ux::ai_ux_for(options.locale);
    let prefix = &options.prefix;
    let index = block.index;
    let action_block = Rc::new(block.clone());
    let copy_selector = format!("{prefix}.code.copy.{index}");
    let copied =
        options.copied_key.as_ref().map(SharedString::as_ref) == Some(copy_selector.as_str());
    let live = actions.live_terminal;
    let risky = is_risky_shell_command(&block.code);
    let copy_hint = SharedString::from(if copied {
        strings.copied_short
    } else {
        strings.code_copy_hint
    });
    let (insert_hint, run_hint) = labeled_terminal_hints(
        live,
        labeled.target.as_ref().map(AsRef::as_ref),
        risky,
        options.locale,
    );
    let buttons: [(CodeAction, &'static str, SharedString, bool, bool, bool); 3] = [
        (
            CodeAction::Copy,
            if copied {
                strings.copied_short
            } else {
                ux.code_copy_label
            },
            copy_hint,
            copied,
            false,
            true,
        ),
        (
            CodeAction::Insert,
            ux.code_insert_label,
            insert_hint,
            false,
            false,
            live,
        ),
        (
            CodeAction::Run,
            ux.code_run_label,
            run_hint,
            false,
            risky && live,
            live,
        ),
    ];
    // A long language name is cut short in the worded row rather than costing the
    // buttons their words.
    let lang_max = words.then(|| metrics.scale(CODE_LABELED_LANG_MAX_WIDTH));
    let header = code_header_frame(prefix, index, language, lang_max, metrics);
    // The language keeps the left of the row and the actions end at its right inset in
    // both forms: the cluster takes whatever room the capped language leaves and packs
    // its buttons at its end, so a short name never pulls the buttons to the left.
    let actions_prefix = prefix.clone();
    let mut cluster = div()
        .debug_selector(move || format!("{actions_prefix}.code.actions.{index}"))
        .flex()
        .flex_1()
        .flex_nowrap()
        .items_center()
        .justify_end()
        .gap(metrics.scale(spacing::HALF));
    for (action, label, hint, check, caution, enabled) in buttons {
        cluster = cluster.child(if words {
            worded_code_button(
                action,
                label,
                hint,
                check,
                caution,
                enabled,
                &action_block,
                prefix,
                actions,
                metrics,
            )
        } else {
            code_button(
                action,
                hint,
                check,
                caution,
                enabled,
                &action_block,
                prefix,
                actions,
                metrics,
            )
        });
    }
    let more_selector = format!("{prefix}.code.more.{index}");
    let named_more = more_selector.clone();
    let on_more = labeled.on_more.clone();
    header.child(
        cluster.child(
            components::icon_only_button(Icon::More, metrics)
                .id(SharedString::from(more_selector))
                .debug_selector(move || named_more.clone())
                .tooltip(components::tooltip(ux.code_more))
                .on_click(move |_event, window, cx| {
                    cx.stop_propagation();
                    on_more(index, window, cx);
                }),
        ),
    )
}

/// The tooltips of a labelled toolbar's Insert and Run: they name the terminal they
/// reach when one is `live`, Run warns about a `risky` command, and without a live
/// terminal both say why they are unavailable (R8).
pub(crate) fn labeled_terminal_hints(
    live: bool,
    target: Option<&str>,
    risky: bool,
    locale: Locale,
) -> (SharedString, SharedString) {
    let strings = copy::shared_for(locale);
    let ux = copy::ai_ux::ai_ux_for(locale);
    let target = target.filter(|name| !name.trim().is_empty());
    let named = |with_target: &'static str, without: &'static str| -> SharedString {
        match (live, target) {
            (false, _) => SharedString::from(strings.code_no_terminal),
            (true, Some(name)) => SharedString::from(copy::fill(with_target, &[("name", name)])),
            (true, None) => SharedString::from(without),
        }
    };
    let insert = named(ux.code_insert_target, strings.code_insert_hint);
    let run = if risky {
        named(ux.code_run_risky_target, strings.code_run_risky_hint)
    } else {
        named(ux.code_run_target, strings.code_run_hint)
    };
    (insert, run)
}

/// The selector name and icon of a code block's button for `action`.
fn code_action_parts(action: CodeAction) -> (&'static str, Icon) {
    match action {
        CodeAction::Copy => ("copy", Icon::Copy),
        CodeAction::Insert => ("insert", Icon::Terminal),
        CodeAction::Run => ("run", Icon::Play),
        CodeAction::SaveSnippet => ("save_snippet", Icon::Star),
        CodeAction::SaveNote => ("save_note", Icon::File),
    }
}

/// A code block's button in words, with its icon before them: as tall as the row, quiet
/// until pointed at. An unavailable one keeps its place in the disabled ink and its
/// tooltip says why; Run of a destructive command sits on the danger tint; Copy turns
/// into a check in the positive colour once it copied.
#[allow(clippy::too_many_arguments)]
fn worded_code_button(
    action: CodeAction,
    label: &'static str,
    hint: SharedString,
    show_check: bool,
    caution: bool,
    enabled: bool,
    block: &Rc<NoteCodeBlock>,
    prefix: &SharedString,
    actions: &CodeActions,
    metrics: Metrics,
) -> AnyElement {
    let (name, icon) = code_action_parts(action);
    let icon = if show_check { Icon::Check } else { icon };
    let selector = format!("{prefix}.code.{name}.{}", block.index);
    let label_selector = format!("{selector}.label");
    let ink = theme::swatch(if !enabled {
        palette::DISABLED_TEXT
    } else if caution {
        palette::DANGER
    } else if show_check {
        palette::POSITIVE
    } else {
        palette::TEXT_SECONDARY
    });
    let hover_ink = theme::swatch(if caution {
        palette::DANGER
    } else {
        palette::TEXT_PRIMARY
    });
    let hover_fill = theme::swatch(if caution {
        palette::DANGER_TINT
    } else {
        palette::SURFACE_HOVER
    });
    let named = selector.clone();
    let button = div()
        .id(SharedString::from(selector))
        .debug_selector(move || named.clone())
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.scale(spacing::HALF))
        .h(metrics.compact_control_height())
        .px(metrics.scale(spacing::TIGHT))
        .rounded(px(radius::SMALL))
        .text_size(metrics.caption_size())
        .text_color(ink)
        .when(caution, |button| {
            button.bg(theme::swatch(palette::DANGER_TINT))
        })
        .child(icons::icon(icon, metrics.small_icon_size(), ink).flex_none())
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .debug_selector(move || label_selector.clone())
                .child(label),
        )
        .tooltip(components::tooltip(hint));
    if !enabled {
        return button.into_any_element();
    }
    let handler = actions.on_action.clone();
    let block = block.clone();
    button
        .cursor_pointer()
        .hover(move |style| style.bg(hover_fill).text_color(hover_ink))
        .on_click(move |_event, window, cx| {
            cx.stop_propagation();
            handler(action, &block, window, cx);
        })
        .into_any_element()
}

#[cfg(test)]
thread_local! {
    /// Whether the labelled code toolbar named by its header selector was last drawn
    /// in words, for the tests.
    static LABELED_CODE_DRAWN: RefCell<HashMap<SharedString, bool>> =
        RefCell::new(HashMap::new());
}

/// Whether code block `index` of the document named `prefix` last drew its labelled
/// toolbar in words (`Some(true)`) or as icons (`Some(false)`), for a test.
#[cfg(test)]
pub fn labeled_code_in_words_for_test(prefix: &str, index: usize) -> Option<bool> {
    let key = SharedString::from(format!("{prefix}.code.header.{index}"));
    LABELED_CODE_DRAWN.with(|drawn| drawn.borrow().get(&key).copied())
}

/// Draws `wide` when its natural width fits the width its parent gives this element,
/// else `narrow`; both on one row of `height`. Which one fits is read from the laid
/// out row itself, so it holds in every language and at every text size.
struct FitSwitch {
    wide: Option<AnyElement>,
    narrow: Option<AnyElement>,
    height: Pixels,
    key: SharedString,
    drawn: Option<AnyElement>,
}

impl IntoElement for FitSwitch {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for FitSwitch {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = gpui::Style::default();
        style.size.width = gpui::relative(1.0).into();
        style.size.height = self.height.into();
        style.min_size.width = px(0.0).into();
        style.flex_shrink = 1.0;
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let Some(mut wide) = self.wide.take() else {
            return;
        };
        let height = AvailableSpace::Definite(self.height);
        let natural = wide
            .layout_as_root(size(AvailableSpace::MaxContent, height), window, cx)
            .width;
        let fits = natural <= bounds.size.width + px(FIT_ROUNDING);
        let mut drawn = match self.narrow.take() {
            Some(narrow) if !fits => narrow,
            _ => wide,
        };
        drawn.layout_as_root(
            size(AvailableSpace::Definite(bounds.size.width), height),
            window,
            cx,
        );
        drawn.prepaint_at(bounds.origin, window, cx);
        #[cfg(test)]
        LABELED_CODE_DRAWN.with(|drawn| {
            drawn.borrow_mut().insert(self.key.clone(), fits);
        });
        self.drawn = Some(drawn);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(drawn) = self.drawn.as_mut() {
            drawn.paint(window, cx);
        }
    }
}

/// One of a code block's buttons: a square icon of the same size as its neighbours,
/// named by its tooltip. An unavailable one stays in its place in the disabled ink and
/// its tooltip says why; Copy turns into a check in the positive colour once it copied.
#[allow(clippy::too_many_arguments)]
fn code_button(
    action: CodeAction,
    hint: SharedString,
    show_check: bool,
    caution: bool,
    enabled: bool,
    block: &Rc<NoteCodeBlock>,
    prefix: &SharedString,
    actions: &CodeActions,
    metrics: Metrics,
) -> AnyElement {
    let (name, icon) = code_action_parts(action);
    let selector = format!("{prefix}.code.{name}.{}", block.index);
    let state = if enabled {
        ControlState::Resting
    } else {
        ControlState::Disabled
    };
    let button = if show_check {
        components::done_icon_button(metrics)
    } else if caution {
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(metrics.compact_control_height())
            .rounded(px(radius::SMALL))
            .bg(theme::swatch(palette::DANGER_TINT))
            .cursor_pointer()
            .hover(|style| style.bg(theme::swatch(palette::DANGER_TINT)))
            .child(icons::icon(
                icon,
                metrics.icon_size(),
                theme::swatch(palette::DANGER),
            ))
    } else {
        components::icon_only_button_with_state(icon, state, metrics)
    };
    let named = selector.clone();
    let button = button
        .id(SharedString::from(selector))
        .debug_selector(move || named.clone())
        .tooltip(components::tooltip(hint));
    if !enabled {
        return button.into_any_element();
    }
    let handler = actions.on_action.clone();
    let block = block.clone();
    button
        .on_click(move |_event, window, cx| {
            cx.stop_propagation();
            handler(action, &block, window, cx);
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_code_shares_text_and_spans_only_for_the_same_language() {
        let (first_text, first) = highlighted_code(Some("sh"), "echo $HOME");
        let (again_text, again) = highlighted_code(Some("sh"), "echo $HOME");
        assert_eq!(first_text.as_ptr(), again_text.as_ptr());
        assert!(Rc::ptr_eq(&first, &again));
        let (_, plain) = highlighted_code(None, "echo $HOME");
        assert!(!Rc::ptr_eq(&first, &plain));
    }

    #[test]
    fn cache_evicts_by_bytes_and_skips_oversized_entries() {
        let mut cache = BoundedCache::new(2);
        cache.insert("one", (), CACHE_BYTE_BUDGET - 1);
        cache.insert("two", (), 2);
        cache.insert("oversized", (), CACHE_BYTE_BUDGET + 1);
        assert_eq!(cache.entries.keys().copied().collect::<Vec<_>>(), ["two"]);
        assert_eq!(cache.bytes, 2);
    }

    #[test]
    fn only_http_and_https_urls_are_safe() {
        assert!(is_safe_url("https://example.com/docs"));
        assert!(is_safe_url("  HTTP://127.0.0.1:8080/health  "));
        assert!(!is_safe_url("javascript:alert(1)"));
        assert!(!is_safe_url("file:///etc/passwd"));
        assert!(!is_safe_url("data:text/html,hi"));
        assert!(!is_safe_url("ssh://root@10.0.0.1"));
        assert!(!is_safe_url("/relative/path"));
    }

    #[test]
    fn flatten_nested_inlines_keeps_text_and_filters_unsafe_links() {
        let inlines = vec![
            MdInline::Strong(vec![
                MdInline::Text("bold ".to_owned()),
                MdInline::Emphasis(vec![MdInline::Code("cmd".to_owned())]),
            ]),
            MdInline::Text(" ".to_owned()),
            MdInline::Strike(vec![MdInline::Text("old".to_owned())]),
            MdInline::Text(" ".to_owned()),
            MdInline::Link {
                inlines: vec![MdInline::Text("safe".to_owned())],
                url: "https://shellune.dev".to_owned(),
            },
            MdInline::Text(" ".to_owned()),
            MdInline::Link {
                inlines: vec![MdInline::Text("unsafe".to_owned())],
                url: "javascript:void(0)".to_owned(),
            },
        ];
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut links = Vec::new();
        flatten_inlines(
            &inlines,
            InlineMark::default(),
            &mut text,
            &mut spans,
            &mut links,
        );
        assert_eq!(text, "bold cmd old safe unsafe");
        let total_len: usize = spans.iter().map(|s| s.len).sum();
        assert_eq!(total_len, text.len());
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].url.as_ref(), "https://shellune.dev");
        assert_eq!(&text[links[0].range.clone()], "safe");
    }

    #[test]
    fn selection_handle_slices_utf8_and_word_bounds() {
        let handle = MarkdownSelectionHandle::new();
        let text = "Run systemctl reload nginx now";
        handle.begin_drag("b1".into(), text, 4);
        assert!(handle.update_drag("b1", text, 13));
        assert_eq!(handle.selected_text().as_deref(), Some("systemctl"));
        handle.select_word("b1".into(), text, 16);
        assert_eq!(handle.selected_text().as_deref(), Some("reload"));
        handle.clear();
        assert_eq!(handle.selected_text(), None);
    }

    #[test]
    fn find_matches_is_case_insensitive_utf8_safe_and_non_overlapping() {
        let text = "Restart NGINX and reload nginx; 中文测试";
        let hits = find_matches_in_text(text, "nginx");
        assert_eq!(hits.len(), 2);
        assert_eq!(&text[hits[0].clone()], "NGINX");
        assert_eq!(&text[hits[1].clone()], "nginx");

        let cjk = find_matches_in_text(text, "中文");
        assert_eq!(cjk.len(), 1);
        assert_eq!(&text[cjk[0].clone()], "中文");

        assert_eq!(find_matches_in_text("aaaa", "aa"), vec![0..2, 2..4]);
        assert!(find_matches_in_text("hello", "").is_empty());

        let doc =
            parse_markdown("# Nginx Guide\n\nCheck `nginx` status.\n\n```sh\nnginx -t\n```\n");
        assert_eq!(count_markdown_find_matches(&doc, "nginx"), 3);
    }

    #[test]
    fn the_active_match_belongs_to_exactly_one_block_in_a_long_document() {
        let options = MarkdownOptions::new("note", Locale::English)
            .with_find_query(Some("日志".into()), Some(1));
        let mut cursor = 0;
        for (text, expected) in [
            ("第一份日志", None),
            ("没有命中", None),
            ("日志和日志", Some(0)),
            ("最后的日志", None),
        ] {
            assert_eq!(
                compute_find_highlights(text, &options, &mut cursor).1,
                expected
            );
        }
        assert_eq!(cursor, 4);
    }

    #[test]
    fn a_find_jump_keeps_visible_text_still_and_clamps_large_targets() {
        let move_to = |at, length| {
            reveal_axis(
                px(-125.0),
                px(450.0),
                px(50.0),
                px(150.0),
                px(at),
                px(length),
            )
        };
        assert_eq!(move_to(85.0, 20.0), px(-125.0));
        assert_eq!(move_to(-200.0, 20.0), px(0.0));
        assert_eq!(move_to(900.0, 20.0), px(-450.0));
        assert_eq!(move_to(180.0, 300.0), px(-255.0));
    }

    #[test]
    fn heading_anchors_compute_relative_offsets_and_clear() {
        let anchors = MarkdownHeadingAnchors::new();
        let scroll = ScrollHandle::new();
        assert_eq!(anchors.offset_for(0), None);
        assert!(!anchors.scroll_to_heading(0, &scroll));
        anchors.set_container_top(px(120.0));
        anchors.record_heading(0, px(120.0));
        anchors.record_heading(1, px(360.0));
        assert_eq!(anchors.offset_for(0), Some(px(0.0)));
        assert_eq!(anchors.offset_for(1), Some(px(240.0)));
        assert!(anchors.scroll_to_heading(1, &scroll));
        anchors.clear();
        assert_eq!(anchors.offset_for(1), None);
    }

    struct NestedFindHost {
        scroll: ScrollHandle,
        blocks: Vec<MdBlock>,
        reveal: bool,
    }

    impl gpui::Render for NestedFindHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let mut options = MarkdownOptions::new("nested-find", Locale::English)
                .with_find_query(Some(SharedString::from("TARGET")), Some(0));
            if std::mem::take(&mut self.reveal) {
                options = options.with_find_scroll(self.scroll.clone());
            }
            div()
                .id("find.reader")
                .w(px(320.0))
                .h(px(210.0))
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .child(render_markdown(&self.blocks, &options, Metrics::default()))
        }
    }

    #[gpui::test]
    fn a_find_in_long_code_moves_both_scrollers_only_once(cx: &mut gpui::TestAppContext) {
        let scroll = ScrollHandle::new();
        let document = scroll.clone();
        let markdown = format!(
            "{}\n\n```text\n{}{}TARGET\n```\n\n{}",
            "paragraph before\n\n".repeat(24),
            "short line\n".repeat(48),
            "abcdefghijk ".repeat(18),
            "paragraph after\n\n".repeat(24)
        );
        let blocks = parse_markdown(&markdown);
        let (view, cx) = cx.add_window_view(move |_, _| NestedFindHost {
            scroll: document,
            blocks,
            reveal: true,
        });
        cx.run_until_parked();
        let code = scroll_handle_for(&SharedString::from("nested-find.code.body.0"));
        let limit = code.max_offset();
        assert!(limit.width > px(0.0) && limit.height > px(0.0));
        assert!((code.offset().x + limit.width).abs() < px(1.0));
        assert!((code.offset().y + limit.height).abs() < px(1.0));
        assert!(scroll.offset().y < px(0.0));
        let last_line = code.bounds().bottom() - px(spacing::NARROW);
        assert!(last_line > scroll.bounds().top() && last_line <= scroll.bounds().bottom());

        scroll.set_offset(point(px(0.0), px(0.0)));
        code.set_offset(point(px(0.0), px(0.0)));
        cx.update(|_, app| view.update(app, |_, cx| cx.notify()));
        cx.run_until_parked();
        assert_eq!(scroll.offset().y, px(0.0));
        assert_eq!(code.offset(), point(px(0.0), px(0.0)));
    }

    struct HeadingScrollHost {
        scroll: ScrollHandle,
        anchors: MarkdownHeadingAnchors,
        blocks: Vec<MdBlock>,
        header_height: Pixels,
    }

    impl gpui::Render for HeadingScrollHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let options = MarkdownOptions::new("host", Locale::English)
                .with_heading_anchors(self.anchors.clone());
            div()
                .id("heading.scroll.host")
                .w(px(360.0))
                .h(px(240.0))
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .child(div().h(self.header_height).w_full())
                        .child(render_markdown(&self.blocks, &options, Metrics::default()))
                        .child(div().h(px(600.0)).w_full()),
                )
        }
    }

    #[gpui::test]
    fn scroll_to_heading_accounts_for_content_above_markdown_and_current_scroll(
        cx: &mut gpui::TestAppContext,
    ) {
        let header_height = px(200.0);
        let markdown = format!(
            "# First Section\n\n{}\n\n## Second Section\n\nBody text.",
            (0..12)
                .map(|idx| format!(
                    "Paragraph line {idx} with enough text to occupy vertical space."
                ))
                .collect::<Vec<_>>()
                .join("\n\n")
        );
        let blocks = parse_markdown(&markdown);
        let scroll = ScrollHandle::new();
        let anchors = MarkdownHeadingAnchors::new();
        let scroll_ref = scroll.clone();
        let anchors_ref = anchors.clone();

        let (view, cx) = cx.add_window_view(move |_window, _cx| HeadingScrollHost {
            scroll: scroll_ref,
            anchors: anchors_ref,
            blocks,
            header_height,
        });
        cx.run_until_parked();

        // From scroll offset 0, scrolling to heading 0 must advance past the 200px header
        // above `render_markdown` rather than staying at 0.
        let heading_0_rel = anchors.offset_for(0).expect("heading 0 recorded");
        assert_eq!(heading_0_rel, px(0.0));
        let heading_1_rel = anchors.offset_for(1).expect("heading 1 recorded");
        assert!(heading_1_rel > px(100.0));

        cx.update(|_window, app| {
            assert!(anchors.scroll_to_heading(0, &scroll));
            view.update(app, |_, cx| cx.notify());
        });
        cx.run_until_parked();
        let scrolled_to_0 = -scroll.offset().y;
        assert!(
            (scrolled_to_0 - header_height).abs() <= px(2.0),
            "expected scroll offset near header_height ({header_height:?}), got {scrolled_to_0:?}"
        );

        // After repainting at the non-zero scroll offset, scrolling to heading 1 must align
        // heading 1 near the top of the scroll viewport (header_height + heading_1_rel).
        cx.update(|_window, app| {
            assert!(anchors.scroll_to_heading(1, &scroll));
            view.update(app, |_, cx| cx.notify());
        });
        cx.run_until_parked();
        let scrolled_to_1 = -scroll.offset().y;
        let expected_1 = header_height + heading_1_rel;
        assert!(
            (scrolled_to_1 - expected_1).abs() <= px(2.0),
            "expected scroll offset near {expected_1:?}, got {scrolled_to_1:?}"
        );

        // Even consecutive scroll_to_heading calls without an intervening repaint stay exact.
        cx.update(|_window, _app| {
            assert!(anchors.scroll_to_heading(0, &scroll));
            assert!(anchors.scroll_to_heading(1, &scroll));
        });
        let scrolled_again = -scroll.offset().y;
        assert!(
            (scrolled_again - expected_1).abs() <= px(2.0),
            "expected consecutive scroll offset near {expected_1:?}, got {scrolled_again:?}"
        );
    }

    #[test]
    fn options_and_code_actions_builders_configure_find_anchors_and_save_buttons() {
        let anchors = MarkdownHeadingAnchors::new();
        let actions = CodeActions::new(true, Rc::new(|_, _, _, _| {}))
            .with_save_snippet(true)
            .with_save_note(true);
        assert!(actions.live_terminal);
        assert!(actions.allow_save_snippet);
        assert!(actions.allow_save_note);

        let opts = MarkdownOptions::new("doc", Locale::English)
            .with_actions(actions)
            .with_heading_anchors(anchors)
            .with_find_query(Some(SharedString::from("nginx")), Some(1));
        assert!(opts.heading_anchors.is_some());
        assert_eq!(
            opts.find_query.as_ref().map(SharedString::as_ref),
            Some("nginx")
        );
        assert_eq!(opts.active_find_index, Some(1));

        let empty_find = MarkdownOptions::new("doc", Locale::English)
            .with_find_query(Some(SharedString::from("")), Some(0));
        assert_eq!(empty_find.find_query, None);
    }

    #[test]
    fn bounded_cache_promotes_lru_hits_before_eviction() {
        let mut cache = BoundedCache::new(2);
        cache.insert("hot", 1usize, 64);
        cache.insert("cold", 2usize, 64);
        // Touch "hot" so "cold" becomes the least-recently-used entry.
        assert_eq!(cache.get_lru("hot"), Some((&"hot", &1)));
        cache.insert("fresh", 3usize, 64);
        assert!(cache.get_lru("hot").is_some());
        assert!(cache.get_lru("fresh").is_some());
        assert!(cache.get_lru("cold").is_none());
    }

    #[test]
    fn find_matches_ascii_fast_path_finds_non_overlapping_ranges() {
        assert_eq!(find_matches_in_text("AAAaa", "aa"), vec![0..2, 2..4]);
        assert_eq!(
            find_matches_in_text("Check Nginx and NGINX logs", "nginx"),
            vec![6..11, 16..21]
        );
        assert!(find_matches_in_text("short", "longer").is_empty());
    }
}
