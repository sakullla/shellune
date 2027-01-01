//! A multi-line text box: wrapped lines, a caret that moves by visual line, selection,
//! the clipboard and input methods.
//!
//! The editing rules are [`LineModel`]'s, with line breaks kept, so the area and the
//! one-line field behave the same way on every key they share. What this adds is the
//! second dimension: the text wraps at the area's width, Up and Down move between drawn
//! lines keeping the column the caret came from, Home and End stay on the caret's own
//! line, Enter inserts a break, and the box scrolls so the caret is always in view.
//!
//! The area does not submit anything. Enter is a line break here; a dialog that holds an
//! area answers Command/Ctrl+Enter and Escape itself, before the area sees them.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::prelude::*;
use gpui::{
    App, AvailableSpace, Bounds, ClipboardItem, Context, Element, ElementId, ElementInputHandler,
    Entity, EntityInputHandler, FocusHandle, GlobalElementId, Hsla, KeyDownEvent, LayoutId,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, ScrollHandle,
    SharedString, Size, Style, TextAlign, TextRun, UTF16Selection, Window, WrappedLine, div, fill,
    point, px, relative, size,
};

use crate::app::components;
use crate::app::copy::Locale;
use crate::app::nav::Platform;
use crate::app::scrollbar;
use crate::app::text_field::LineModel;
use crate::app::theme::{self, palette, spacing};

/// Width of the caret.
const CARET_WIDTH: f32 = 1.5;

/// The least width a selected line break is drawn with, so a selection that runs over
/// an empty line still shows that line is in it.
const BREAK_MARK_WIDTH: f32 = 4.0;

/// Minimum width of the right-click context menu in logical pixels.
const AREA_MENU_MIN_WIDTH: f32 = 168.0;

/// Translucent warning fill opacity for passive in-editor find matches.
const FIND_MATCH_ALPHA: f32 = 0.26;

/// Stronger warning fill opacity for the currently active in-editor find match.
const FIND_ACTIVE_MATCH_ALPHA: f32 = 0.54;

/// Minimum width of the right-aligned line-number gutter in logical pixels before zoom.
const GUTTER_MIN_WIDTH: f32 = 28.0;

/// Minimum positive text-wrapping width in pixels when subtracting the gutter from bounds.
const MIN_TEXT_WIDTH: f32 = 1.0;

type TabHandler = Box<dyn Fn(bool, &mut Window, &mut App) -> bool>;
type PasteImageHandler = Box<dyn Fn(gpui::Image, &mut App)>;

/// Lightweight Markdown formatting action applied to the active selection or caret (R5, R6).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkdownFormat {
    /// Toggle or set a level-1 heading (`# `).
    H1,
    /// Toggle or set a level-2 heading (`## `).
    H2,
    /// Toggle or set a level-3 heading (`### `).
    H3,
    /// Toggle bold markers (`**...**`).
    Bold,
    /// Toggle italic markers (`*...*`).
    Italic,
    /// Toggle strikethrough markers (`~~...~~`).
    Strikethrough,
    /// Toggle inline code backticks (`` `...` ``).
    InlineCode,
    /// Wrap the selection in a Markdown link (`[text](url)`).
    Link,
    /// Wrap the selection in a fenced shell code block.
    CodeBlock,
    /// Toggle an unordered list item (`- `).
    BulletList,
    /// Toggle an ordered list item (`1. `).
    NumberedList,
    /// Toggle a GFM task-list item (`- [ ] `).
    Checklist,
    /// Toggle a blockquote (`> `).
    Quote,
    /// Insert a 2-column GFM Markdown table scaffold.
    Table,
    /// Insert or wrap selection in a GFM callout (`> [!NOTE]`).
    Callout,
    /// Wrap selection or insert a Runbook template placeholder (`{{var}}`).
    TemplateVar,
}

/// A multi-line text input.
pub struct TextArea {
    id: SharedString,
    model: LineModel,
    /// What an input method is composing, shown at the caret until it commits.
    marked: Option<String>,
    /// Hint text shown while the area is empty and not composing.
    placeholder: SharedString,
    focus: FocusHandle,
    /// Callback invoked on Shift+Tab so keyboard users can leave the multi-line editor.
    tab: Option<TabHandler>,
    /// Optional callback invoked when the clipboard carries an image on Paste.
    paste_image: Option<PasteImageHandler>,
    /// Whether the last submission rejected this area's value.
    invalid: bool,
    /// Whether the text renders in the monospace terminal font family (R6).
    monospace: bool,
    /// Whether the area omits its own outer frame/background so a parent card
    /// (such as the AI composer or Notes editor surface) can frame it cleanly.
    frameless: bool,
    /// Whether to draw an integrated right-aligned logical line-number gutter on the
    /// left inside the scrollable text surface, sharing exact font metrics, wrapping,
    /// padding, and scroll offset with the text lines (R7).
    line_numbers: bool,
    /// Optional debug selector emitted for the integrated line-number gutter strip.
    gutter_selector: Option<SharedString>,
    /// Whether pressing plain Enter automatically continues Markdown lists and checklists.
    smart_markdown_enter: bool,
    /// Where the right-click context menu is open, in window coordinates.
    menu: Option<Point<Pixels>>,
    /// Whether the left button is down after a press in the area: dragging selects.
    selecting: bool,
    /// The column Up and Down aim for, kept across a run of vertical moves so a short
    /// line on the way does not pull the caret left for good.
    goal_x: Option<Pixels>,
    /// Whether the caret moved and the box should scroll to show it.
    reveal: bool,
    scroll: ScrollHandle,
    /// The tallest the box grows before it scrolls.
    max_height: Pixels,
    /// Whether the box fills the height its parent gives it instead of growing with
    /// its text up to `max_height`; it scrolls inside either way.
    fills_height: bool,
    /// The lines as they were last drawn, to map the pointer and the arrows.
    layout: Rc<RefCell<Option<AreaLayout>>>,
    /// Optional in-text find query highlighted across the editor (R5).
    find_query: Option<String>,
    /// Optional 0-based index of the active find match highlighted more strongly.
    find_active: Option<usize>,
    /// Matching options (case, whole word, regular expression) for the current find query (R5).
    find_options: FindOptions,
}

/// Matching options for the editor's find and replace bar (R5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FindOptions {
    /// Match letter case exactly.
    pub case_sensitive: bool,
    /// Only match whole words.
    pub whole_word: bool,
    /// Treat the query as a regular expression (capture groups expand in replacements).
    pub regex: bool,
}

fn word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn matches_whole_word(text: &str, range: &Range<usize>) -> bool {
    let before = text[..range.start].chars().next_back();
    let after = text[range.end..].chars().next();
    !before.is_some_and(word_char) && !after.is_some_and(word_char)
}

fn literal_matches(text: &str, query: &str, case_sensitive: bool) -> Vec<Range<usize>> {
    if text.is_empty() || query.is_empty() {
        return Vec::new();
    }
    if case_sensitive {
        text.match_indices(query)
            .map(|(start, matched)| start..start + matched.len())
            .collect()
    } else {
        crate::app::markdown::find_matches_in_text(text, query)
    }
}

fn compile_find_regex(query: &str, case_sensitive: bool) -> Option<regex::Regex> {
    regex::RegexBuilder::new(query)
        .case_insensitive(!case_sensitive)
        .build()
        .ok()
}

/// All non-overlapping UTF-8-safe byte ranges matching `query` under `options` (R5).
pub(crate) fn find_ranges(text: &str, query: &str, options: FindOptions) -> Vec<Range<usize>> {
    if text.is_empty() || query.is_empty() {
        return Vec::new();
    }
    if options.regex {
        let Some(regex) = compile_find_regex(query, options.case_sensitive) else {
            return Vec::new();
        };
        return regex
            .find_iter(text)
            .map(|matched| matched.start()..matched.end())
            .filter(|range| {
                !range.is_empty() && (!options.whole_word || matches_whole_word(text, range))
            })
            .collect();
    }
    literal_matches(text, query, options.case_sensitive)
        .into_iter()
        .filter(|range| !options.whole_word || matches_whole_word(text, range))
        .collect()
}

fn replacement_matches(
    text: &str,
    query: &str,
    replacement: &str,
    options: FindOptions,
) -> Vec<(Range<usize>, String)> {
    if text.is_empty() || query.is_empty() {
        return Vec::new();
    }
    if options.regex {
        let Some(regex) = compile_find_regex(query, options.case_sensitive) else {
            return Vec::new();
        };
        return regex
            .captures_iter(text)
            .filter_map(|captures| {
                let matched = captures.get(0)?;
                let range = matched.start()..matched.end();
                if range.is_empty() || (options.whole_word && !matches_whole_word(text, &range)) {
                    return None;
                }
                let mut expanded = String::new();
                captures.expand(replacement, &mut expanded);
                Some((range, expanded))
            })
            .collect();
    }
    literal_matches(text, query, options.case_sensitive)
        .into_iter()
        .filter(|range| !options.whole_word || matches_whole_word(text, range))
        .map(|range| (range, replacement.to_owned()))
        .collect()
}

/// Replaces every match of `query` in `text`, returning the new text and count (R5).
pub(crate) fn replace_all_in_text(
    text: &str,
    query: &str,
    replacement: &str,
    options: FindOptions,
) -> (String, usize) {
    let matches = replacement_matches(text, query, replacement, options);
    if matches.is_empty() {
        return (text.to_owned(), 0);
    }
    let count = matches.len();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (range, replacement) in &matches {
        out.push_str(&text[cursor..range.start]);
        out.push_str(replacement);
        cursor = range.end;
    }
    out.push_str(&text[cursor..]);
    (out, count)
}

fn replace_one_match_in_text(
    text: &str,
    query: &str,
    replacement: &str,
    options: FindOptions,
    index: usize,
) -> Option<(String, Range<usize>)> {
    let matches = replacement_matches(text, query, replacement, options);
    if matches.is_empty() {
        return None;
    }
    let (range, replacement) = &matches[index % matches.len()];
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..range.start]);
    out.push_str(replacement);
    out.push_str(&text[range.end..]);
    Some((out, range.start..range.start + replacement.len()))
}

/// One drawn frame of the text: each logical line, shaped and wrapped.
#[derive(Clone)]
struct AreaLayout {
    lines: Vec<DrawnLine>,
    line_height: Pixels,
    /// The text region's own bounds (excluding any left line-number gutter), in window coordinates.
    text_bounds: Bounds<Pixels>,
    /// Width of the right-aligned line-number text column (`0` when line numbers are disabled).
    gutter_text_w: Pixels,
    /// Horizontal offset from the element's left edge to `text_bounds.left()`.
    text_origin_x: Pixels,
}

#[derive(Clone)]
struct DrawnLine {
    /// Where the line starts in the drawn text (the text with the composition in it).
    start: usize,
    /// How far down the element the line starts.
    top: Pixels,
    shaped: WrappedLine,
}

impl AreaLayout {
    /// The point of a drawn-text offset, relative to the element's top-left corner.
    fn position(&self, offset: usize) -> Point<Pixels> {
        let line = self
            .lines
            .iter()
            .rev()
            .find(|line| line.start <= offset)
            .or_else(|| self.lines.first());
        let Some(line) = line else {
            return Point::default();
        };
        let local = (offset - line.start).min(line.shaped.len());
        let at = line
            .shaped
            .position_for_index(local, self.line_height)
            .unwrap_or_default();
        point(at.x, line.top + at.y)
    }

    /// The drawn-text offset closest to a point relative to the element.
    fn offset(&self, position: Point<Pixels>) -> usize {
        let Some(line) = self
            .lines
            .iter()
            .rev()
            .find(|line| line.top <= position.y)
            .or_else(|| self.lines.first())
        else {
            return 0;
        };
        let local = point(
            position.x.max(px(0.0)),
            (position.y - line.top).max(px(0.0)),
        );
        let index = match line
            .shaped
            .closest_index_for_position(local, self.line_height)
        {
            Ok(index) | Err(index) => index,
        };
        line.start + index.min(line.shaped.len())
    }
}

impl TextArea {
    /// An area holding `text`, with the caret at its end and a clean undo baseline.
    pub fn new(text: impl Into<String>, max_height: Pixels, cx: &mut Context<Self>) -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let mut model = LineModel::new(String::new());
        model.set_keeps_line_breaks(true);
        model.insert(&text.into());
        model.clear_history();
        Self {
            id: SharedString::from(format!(
                "text-area.{}",
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            )),
            model,
            marked: None,
            placeholder: SharedString::default(),
            focus: cx.focus_handle(),
            tab: None,
            paste_image: None,
            invalid: false,
            monospace: false,
            frameless: false,
            line_numbers: false,
            gutter_selector: None,
            smart_markdown_enter: false,
            menu: None,
            selecting: false,
            goal_x: None,
            reveal: true,
            scroll: ScrollHandle::new(),
            max_height,
            fills_height: false,
            layout: Rc::new(RefCell::new(None)),
            find_query: None,
            find_active: None,
            find_options: FindOptions::default(),
        }
    }

    /// Lets the box take the height its flex parent leaves it, scrolling inside,
    /// instead of stopping at the `max_height` it was made with. Off by default.
    pub fn set_fills_height(&mut self, fills: bool, cx: &mut Context<Self>) {
        if self.fills_height != fills {
            self.fills_height = fills;
            cx.notify();
        }
    }

    /// Sets the hint text shown while the area is empty.
    #[allow(dead_code)]
    pub fn set_placeholder(
        &mut self,
        placeholder: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let placeholder = placeholder.into();
        if self.placeholder != placeholder {
            self.placeholder = placeholder;
            cx.notify();
        }
    }

    /// Enables or disables automatic Markdown list/checklist continuation on Enter.
    pub fn set_smart_markdown_enter(&mut self, enabled: bool) {
        self.smart_markdown_enter = enabled;
    }

    /// Marks the area as invalid so its border and focus halo use the danger swatch.
    #[allow(dead_code)]
    pub fn set_invalid(&mut self, invalid: bool, cx: &mut Context<Self>) {
        if self.invalid != invalid {
            self.invalid = invalid;
            cx.notify();
        }
    }

    /// Whether the area is currently marked invalid.
    #[allow(dead_code)]
    #[must_use]
    pub fn invalid(&self) -> bool {
        self.invalid
    }

    /// Toggles monospace font rendering for editing code-heavy Markdown bodies (R6).
    pub fn set_monospace(&mut self, monospace: bool, cx: &mut Context<Self>) {
        if self.monospace != monospace {
            self.monospace = monospace;
            cx.notify();
        }
    }

    /// Removes the area's own outer border, focus halo, and background so a parent
    /// container can provide a unified card frame around the editor and its toolbar.
    pub fn set_frameless(&mut self, frameless: bool, cx: &mut Context<Self>) {
        if self.frameless != frameless {
            self.frameless = frameless;
            cx.notify();
        }
    }

    /// Enables or disables the integrated line-number gutter inside the scrollable area (R7).
    pub fn set_line_numbers(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.line_numbers != enabled {
            self.line_numbers = enabled;
            cx.notify();
        }
    }

    /// Sets an optional debug selector for the integrated line-number gutter strip.
    pub fn set_gutter_selector(
        &mut self,
        selector: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.gutter_selector = Some(selector.into());
        cx.notify();
    }

    /// Applies a lightweight Markdown formatting action to the current selection or caret (R6).
    pub fn apply_markdown_format(&mut self, format: MarkdownFormat, cx: &mut Context<Self>) {
        self.marked = None;
        self.edit(cx, |model| apply_markdown_format_to_model(model, format));
    }

    /// Include this particular editor when walking the controls around it.
    /// Other multi-line editors continue to manage their own keyboard order.
    pub fn set_tab_stop(&mut self, enabled: bool) {
        self.focus = self.focus.clone().tab_stop(enabled);
    }

    /// Installs a Shift+Tab handler so keyboard focus can leave the multi-line editor.
    #[allow(dead_code)]
    pub fn on_tab(&mut self, tab: impl Fn(bool, &mut Window, &mut App) -> bool + 'static) {
        self.tab = Some(Box::new(tab));
    }

    /// Installs an image-paste handler invoked when the clipboard carries an image entry.
    pub fn on_paste_image(&mut self, handler: impl Fn(gpui::Image, &mut App) + 'static) {
        self.paste_image = Some(Box::new(handler));
    }

    /// The text as it is now.
    #[must_use]
    pub fn text(&self) -> &str {
        self.model.text()
    }

    /// Whether an input method is still editing a candidate at the caret.
    #[must_use]
    pub(crate) fn is_composing(&self) -> bool {
        self.marked.is_some()
    }

    /// The handle that holds the keyboard while the area is being typed in.
    #[must_use]
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// Whether the area currently holds a non-empty text selection.
    #[must_use]
    pub fn has_selection(&self) -> bool {
        !self.model.selection().is_empty()
    }

    /// Text eligible for completion before a single caret at a token boundary.
    /// Do not consume a selection, an IME candidate, or the middle of a word.
    pub(crate) fn completion_prefix(&self) -> Option<&str> {
        if self.has_selection() || self.is_composing() {
            return None;
        }
        let (before, after) = self.text().split_at(self.model.caret());
        (after.is_empty() || after.starts_with(char::is_whitespace)).then_some(before)
    }

    /// Complete the text before the caret, leaving later lines and the caret in place.
    pub(crate) fn replace_prefix(&mut self, prefix: &str, cx: &mut Context<Self>) {
        self.edit(cx, |model| {
            let caret = model.caret();
            model.move_to(0);
            model.select_to(caret);
            model.insert(prefix);
        });
    }

    /// Start reading an existing document at its first line when opening the editor.
    pub fn move_to_start(&mut self) {
        self.model.move_to(0);
        self.goal_x = None;
        self.reveal = true;
    }

    /// Replaces everything, with the caret at the end (recorded as an undoable edit).
    pub fn replace_all(&mut self, text: &str, cx: &mut Context<Self>) {
        self.marked = None;
        self.edit(cx, |model| {
            model.select_all();
            model.insert(text);
        });
    }

    /// Replaces the entire buffer with `text`, clears undo/redo history, and moves the
    /// caret to the start (used when loading or reloading a document baseline, R7).
    pub fn reset_content(&mut self, text: &str, cx: &mut Context<Self>) {
        self.marked = None;
        self.model.set_text("");
        self.model.insert(text);
        self.model.clear_history();
        self.model.move_to(0);
        self.invalid = false;
        self.goal_x = None;
        self.reveal = true;
        cx.notify();
    }

    /// Inserts `text` at the current caret (replacing any active selection).
    #[allow(dead_code)]
    pub fn insert_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.marked = None;
        self.edit(cx, |model| model.insert(text));
    }

    /// Normalized vertical scroll position in `0.0..=1.0`, for split-preview scroll sync (R5).
    #[allow(dead_code)]
    #[must_use]
    pub fn scroll_ratio(&self) -> f32 {
        let max = f32::from(self.scroll.max_offset().height);
        if max <= 0.5 {
            0.0
        } else {
            (-f32::from(self.scroll.offset().y) / max).clamp(0.0, 1.0)
        }
    }

    /// Sets the vertical scroll position from a normalized `0.0..=1.0` ratio (R5).
    #[allow(dead_code)]
    pub fn set_scroll_ratio(&mut self, ratio: f32, cx: &mut Context<Self>) {
        let max = f32::from(self.scroll.max_offset().height);
        if max > 0.5 {
            let y = -(ratio.clamp(0.0, 1.0) * max);
            let x = self.scroll.offset().x;
            self.scroll.set_offset(point(x, px(y)));
            cx.notify();
        }
    }

    /// Applies this editor's normalized vertical scroll ratio onto `target` (for split preview sync).
    #[allow(dead_code)]
    pub fn sync_scroll_handle(&self, target: &ScrollHandle) {
        let ratio = self.scroll_ratio();
        let target_max = f32::from(target.max_offset().height);
        if target_max > 0.5 {
            let y = -(ratio * target_max);
            target.set_offset(point(target.offset().x, px(y)));
        }
    }

    /// Read-only access to the editor's underlying [`ScrollHandle`].
    #[allow(dead_code)]
    #[must_use]
    pub fn scroll_handle(&self) -> &ScrollHandle {
        &self.scroll
    }

    /// Finds all UTF-8-safe byte ranges matching `query` with the current find options (R5).
    #[allow(dead_code)]
    #[must_use]
    pub fn find_matches(&self, query: &str) -> Vec<Range<usize>> {
        find_ranges(self.model.text(), query, self.find_options)
    }

    /// The matching options currently used by the find/replace bar (R5).
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn find_options(&self) -> FindOptions {
        self.find_options
    }

    /// Updates the matching options and returns the new match count (R5).
    pub fn set_find_options(&mut self, options: FindOptions, cx: &mut Context<Self>) -> usize {
        self.find_options = options;
        let count = self.find_match_count();
        if count == 0 {
            self.find_active = None;
        } else if let Some(active) = self.find_active {
            self.find_active = Some(active % count);
        }
        cx.notify();
        count
    }

    /// The number of matches for the current query under the current options (R5).
    #[must_use]
    pub fn find_match_count(&self) -> usize {
        self.find_query
            .as_deref()
            .map_or(0, |query| self.find_matches(query).len())
    }

    /// The active 0-based match index, if any (R5).
    #[must_use]
    pub fn active_find_index(&self) -> Option<usize> {
        self.find_active
    }

    /// Updates the highlighted in-text find query and returns the total number of matches (R5).
    #[allow(dead_code)]
    pub fn set_find_query(&mut self, query: Option<&str>, cx: &mut Context<Self>) -> usize {
        let normalized = query.filter(|q| !q.is_empty()).map(str::to_owned);
        let count = normalized
            .as_deref()
            .map_or(0, |q| self.find_matches(q).len());
        self.find_query = normalized;
        if count == 0 {
            self.find_active = None;
        } else if let Some(active) = self.find_active {
            self.find_active = Some(active % count);
        }
        cx.notify();
        count
    }

    /// Selects and reveals the `index`-th match of the current find query (wrapping modulo count).
    #[allow(dead_code)]
    pub fn select_find_match(
        &mut self,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Option<(usize, usize)> {
        let query = self.find_query.as_deref()?;
        let matches = self.find_matches(query);
        if matches.is_empty() {
            self.find_active = None;
            cx.notify();
            return None;
        }
        let chosen = index % matches.len();
        let range = matches[chosen].clone();
        self.marked = None;
        self.model.move_to(range.start);
        self.model.select_to(range.end);
        self.find_active = Some(chosen);
        self.goal_x = None;
        self.reveal = true;
        cx.notify();
        Some((chosen, matches.len()))
    }

    /// Replaces the active or next match of the current query and advances to the
    /// following match, returning whether anything was replaced (R5).
    pub fn replace_next(
        &mut self,
        replacement: &str,
        forward: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(query) = self.find_query.clone() else {
            return false;
        };
        let text = self.model.text().to_owned();
        let matches = find_ranges(&text, &query, self.find_options);
        if matches.is_empty() {
            self.find_active = None;
            cx.notify();
            return false;
        }
        let selection = self.model.selection();
        let target = matches
            .iter()
            .position(|range| *range == selection)
            .unwrap_or_else(|| {
                if forward {
                    matches
                        .iter()
                        .position(|range| range.start >= selection.end)
                        .unwrap_or(0)
                } else {
                    matches
                        .iter()
                        .rposition(|range| range.end <= selection.start)
                        .unwrap_or(matches.len() - 1)
                }
            });
        let Some((new_text, replaced)) =
            replace_one_match_in_text(&text, &query, replacement, self.find_options, target)
        else {
            return false;
        };
        self.marked = None;
        self.model.select_all();
        self.model.insert(&new_text);
        let remaining = find_ranges(self.model.text(), &query, self.find_options);
        if remaining.is_empty() {
            self.model
                .move_to(replaced.end.min(self.model.text().len()));
            self.find_active = None;
        } else {
            let next = if forward {
                remaining
                    .iter()
                    .position(|range| range.start >= replaced.end)
                    .unwrap_or(0)
            } else {
                remaining
                    .iter()
                    .rposition(|range| range.end <= replaced.start)
                    .unwrap_or(remaining.len() - 1)
            };
            let range = remaining[next].clone();
            self.model.move_to(range.start);
            self.model.select_to(range.end);
            self.find_active = Some(next);
        }
        self.invalid = false;
        self.goal_x = None;
        self.reveal = true;
        cx.notify();
        true
    }

    /// Replaces every match of the current query and returns how many were replaced (R5).
    pub fn replace_all_matches(&mut self, replacement: &str, cx: &mut Context<Self>) -> usize {
        let Some(query) = self.find_query.clone() else {
            return 0;
        };
        let (new_text, count) =
            replace_all_in_text(self.model.text(), &query, replacement, self.find_options);
        if count == 0 {
            self.find_active = None;
            cx.notify();
            return 0;
        }
        self.marked = None;
        self.model.select_all();
        self.model.insert(&new_text);
        self.find_active = (self.find_match_count() > 0).then_some(0);
        self.invalid = false;
        self.goal_x = None;
        self.reveal = true;
        cx.notify();
        count
    }

    /// Number of logical lines in the editor, at least one (R5).
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.model
            .text()
            .bytes()
            .filter(|&byte| byte == b'\n')
            .count()
            + 1
    }

    /// 1-based logical line of the caret (R5).
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn caret_line(&self) -> usize {
        let caret = self.model.caret().min(self.model.text().len());
        self.model.text()[..caret]
            .bytes()
            .filter(|&byte| byte == b'\n')
            .count()
            + 1
    }

    /// Moves the caret to the start of 1-based `line`, revealing it (R5).
    pub fn goto_line(&mut self, line: usize, cx: &mut Context<Self>) -> bool {
        let total = self.line_count();
        if line == 0 || line > total {
            return false;
        }
        let text = self.model.text();
        let offset = if line == 1 {
            0
        } else {
            text.match_indices('\n')
                .nth(line - 2)
                .map_or(text.len(), |(index, _)| index + 1)
        };
        self.model.move_to(offset);
        self.marked = None;
        self.goal_x = None;
        self.reveal = true;
        cx.notify();
        true
    }

    /// Finds and selects the next (or previous) match of `query` relative to the current
    /// caret/selection, wrapping around the ends of the text (R5).
    #[allow(dead_code)]
    pub fn find_next(
        &mut self,
        query: &str,
        forward: bool,
        cx: &mut Context<Self>,
    ) -> Option<(usize, usize)> {
        if query.is_empty() {
            self.clear_find(cx);
            return None;
        }
        self.find_query = Some(query.to_owned());
        let matches = self.find_matches(query);
        if matches.is_empty() {
            self.find_active = None;
            cx.notify();
            return None;
        }
        let sel = self.model.selection();
        let chosen = if forward {
            matches.iter().position(|r| r.start >= sel.end).unwrap_or(0)
        } else {
            matches
                .iter()
                .rposition(|r| r.end <= sel.start)
                .unwrap_or(matches.len() - 1)
        };
        let range = matches[chosen].clone();
        self.marked = None;
        self.model.move_to(range.start);
        self.model.select_to(range.end);
        self.find_active = Some(chosen);
        self.goal_x = None;
        self.reveal = true;
        cx.notify();
        Some((chosen, matches.len()))
    }

    /// Clears any active in-text find highlight (R5).
    #[allow(dead_code)]
    pub fn clear_find(&mut self, cx: &mut Context<Self>) {
        let query = self.find_query.take();
        let active = self.find_active.take();
        if query.is_some() || active.is_some() {
            cx.notify();
        }
    }

    /// Clears and zeroizes the underlying text buffer (used for PEM key editors on close, R4).
    pub fn zeroize_and_clear(&mut self, cx: &mut Context<Self>) {
        self.marked = None;
        self.model.zeroize_and_clear();
        self.invalid = false;
        self.goal_x = None;
        cx.notify();
    }

    /// Replaces the text, for a test.
    #[cfg(test)]
    pub fn set_text_for_test(&mut self, text: &str, cx: &mut Context<Self>) {
        self.replace_all(text, cx);
    }

    fn edit(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut LineModel)) {
        change(&mut self.model);
        self.invalid = false;
        self.goal_x = None;
        self.reveal = true;
        cx.notify();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.model.selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        }
    }

    fn cut(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.model.take_selection() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.reveal = true;
            cx.notify();
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        if let Some(handler) = self.paste_image.as_ref()
            && let Some(image) = item.entries().iter().find_map(|entry| match entry {
                gpui::ClipboardEntry::Image(image) => Some(image.clone()),
                _ => None,
            })
        {
            handler(image, cx);
            return;
        }
        if let Some(text) = item.text() {
            self.marked = None;
            self.edit(cx, |model| model.insert_boundary(&text));
        }
    }

    /// Undoes the last edit in this text area.
    pub fn undo(&mut self, cx: &mut Context<Self>) -> bool {
        self.marked = None;
        if self.model.undo() {
            self.invalid = false;
            self.goal_x = None;
            self.reveal = true;
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Redoes the last undone edit in this text area.
    pub fn redo(&mut self, cx: &mut Context<Self>) -> bool {
        self.marked = None;
        if self.model.redo() {
            self.invalid = false;
            self.goal_x = None;
            self.reveal = true;
            cx.notify();
            true
        } else {
            false
        }
    }

    /// The start and end of the logical line the caret is on.
    fn line_bounds(&self) -> Range<usize> {
        let text = self.model.text();
        let caret = self.model.caret();
        let start = text[..caret].rfind('\n').map_or(0, |index| index + 1);
        let end = text[caret..]
            .find('\n')
            .map_or(text.len(), |index| caret + index);
        start..end
    }

    /// Moves to the drawn line above (`-1`) or below (`1`), keeping the goal column.
    fn vertical(&mut self, direction: i32, extend: bool, cx: &mut Context<Self>) {
        let Some(layout) = self.layout.borrow().clone() else {
            return;
        };
        if !extend && !self.model.selection().is_empty() {
            let edge = if direction < 0 {
                self.model.selection().start
            } else {
                self.model.selection().end
            };
            self.model.move_to(edge);
        }
        let caret = layout.position(self.display_offset(self.model.caret()));
        let goal = *self.goal_x.get_or_insert(caret.x);
        let y = caret.y + layout.line_height * (direction as f32) + layout.line_height / 2.0;
        let target = if y < px(0.0) {
            0
        } else {
            let total = layout.lines.last().map_or(px(0.0), |line| {
                line.top + line.shaped.size(layout.line_height).height
            });
            if y >= total {
                self.model.text().len()
            } else {
                self.text_offset(layout.offset(point(goal, y)))
            }
        };
        if extend {
            self.model.select_to(target);
        } else {
            self.model.move_to(target);
        }
        self.reveal = true;
        cx.notify();
    }

    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing()
            && matches!(
                event.keystroke.key.as_str(),
                "enter" | "up" | "down" | "escape" | "tab"
            )
        {
            cx.stop_propagation();
            return;
        }
        let modifiers = &event.keystroke.modifiers;
        let mac = Platform::current() == Platform::MacOs;
        let command = if mac {
            modifiers.platform
        } else {
            modifiers.control
        };
        let by_word = if mac {
            modifiers.alt
        } else {
            modifiers.control
        };
        let shift = modifiers.shift;
        match event.keystroke.key.as_str() {
            // A modified Enter and Escape belong to the dialog around the area.
            "enter" if command || modifiers.control || modifiers.platform => return,
            "f3" if !command
                && !modifiers.control
                && !modifiers.alt
                && !modifiers.platform
                && self.find_query.is_some() =>
            {
                if let Some(query) = self.find_query.clone() {
                    self.find_next(&query, !shift, cx);
                }
            }
            "escape" if self.menu.is_some() => self.close_menu(cx),
            "escape" if self.model.selection().is_empty() => return,
            "escape" => {
                let caret = self.model.caret();
                self.edit(cx, |model| model.move_to(caret));
            }
            "enter" if self.smart_markdown_enter && !shift && !modifiers.alt => {
                self.edit(cx, apply_smart_markdown_enter);
            }
            "enter" => self.edit(cx, |model| model.insert("\n")),
            "tab" if shift && !modifiers.control && !modifiers.alt && !modifiers.platform => {
                let consumed = match &self.tab {
                    Some(tab) => tab(true, window, cx),
                    None => false,
                };
                if !consumed {
                    return;
                }
            }
            "tab" if !command && !modifiers.alt => self.edit(cx, |model| model.insert("\t")),
            "backspace" => self.edit(cx, |model| model.backspace(by_word)),
            "delete" => self.edit(cx, |model| model.delete(by_word)),
            "up" if mac && command => self.edit(cx, |model| model.home(shift)),
            "down" if mac && command => self.edit(cx, |model| model.end(shift)),
            "up" => self.vertical(-1, shift, cx),
            "down" => self.vertical(1, shift, cx),
            "left" if mac && command => {
                let start = self.line_bounds().start;
                self.edit(cx, |model| line_go(model, start, shift));
            }
            "right" if mac && command => {
                let end = self.line_bounds().end;
                self.edit(cx, |model| line_go(model, end, shift));
            }
            "left" => self.edit(cx, |model| model.left(by_word, shift)),
            "right" => self.edit(cx, |model| model.right(by_word, shift)),
            "home" if modifiers.control => self.edit(cx, |model| model.home(shift)),
            "end" if modifiers.control => self.edit(cx, |model| model.end(shift)),
            "home" => {
                let start = self.line_bounds().start;
                self.edit(cx, |model| line_go(model, start, shift));
            }
            "end" => {
                let end = self.line_bounds().end;
                self.edit(cx, |model| line_go(model, end, shift));
            }
            "a" if command => self.edit(cx, LineModel::select_all),
            "z" if command && shift && !modifiers.alt => {
                self.redo(cx);
            }
            "z" if command && !shift && !modifiers.alt => {
                self.undo(cx);
            }
            "y" if command && !shift && !modifiers.alt => {
                self.redo(cx);
            }
            "c" if command => {
                if self.has_selection() {
                    self.copy(cx);
                } else {
                    // No selection in this area: allow bubble-phase Markdown partial-text copy.
                    return;
                }
            }
            "x" if command => self.cut(cx),
            "v" if command => self.paste(cx),
            "insert" if shift && !modifiers.control && !modifiers.alt && !modifiers.platform => {
                self.paste(cx)
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    // -- Mapping between the text and the drawn text -------------------------------

    /// The text as drawn: the composition sits at the caret.
    fn display_text(&self) -> String {
        let caret = self.model.caret();
        let text = self.model.text();
        let mut shown = text[..caret].to_owned();
        if let Some(marked) = &self.marked {
            shown.push_str(marked);
        }
        shown.push_str(&text[caret..]);
        shown
    }

    fn display_offset(&self, offset: usize) -> usize {
        let offset = offset.min(self.model.text().len());
        match &self.marked {
            Some(marked) if offset >= self.model.caret() => offset + marked.len(),
            _ => offset,
        }
    }

    fn text_offset(&self, display: usize) -> usize {
        let caret = self.model.caret();
        let marked = self.marked.as_ref().map_or(0, String::len);
        if display < caret {
            display
        } else if display < caret + marked {
            caret
        } else {
            (display - marked).min(self.model.text().len())
        }
    }

    fn offset_for_point(&self, position: Point<Pixels>) -> usize {
        let layout = self.layout.borrow();
        let Some(layout) = layout.as_ref() else {
            return self.model.text().len();
        };
        let local = position - layout.text_bounds.origin;
        self.text_offset(layout.offset(local))
    }

    // -- Pointer ---------------------------------------------------------------------

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu = None;
        window.focus(&self.focus);
        let offset = self.offset_for_point(event.position);
        match event.click_count {
            2 => self.model.select_word_at(offset),
            count if count >= 3 => self.model.select_all(),
            _ if event.modifiers.shift => self.model.select_to(offset),
            _ => self.model.move_to(offset),
        }
        self.goal_x = None;
        self.selecting = event.click_count < 2;
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.selecting && event.pressed_button == Some(MouseButton::Left) {
            let offset = self.offset_for_point(event.position);
            if offset != self.model.caret() {
                self.model.select_to(offset);
                self.reveal = true;
                cx.notify();
            }
        }
    }

    fn open_menu(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus);
        let offset = self.offset_for_point(event.position);
        if !self.model.selection().contains(&offset) {
            self.model.move_to(offset);
        }
        self.menu = Some(event.position);
        cx.notify();
    }

    fn close_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
        }
    }

    /// The right-click context menu: cut, copy, paste and select all.
    fn menu(&self, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let position = self.menu?;
        let metrics = theme::metrics();
        let strings = Locale::current().strings();
        let viewport = window.viewport_size();
        let has_selection = !self.model.selection().is_empty();
        let can_paste = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .is_some_and(|text| !text.is_empty());
        let can_select_all = !self.model.text().is_empty();
        let platform = Platform::current();
        let key = |letter: &str| match platform {
            Platform::MacOs => format!("\u{2318}{letter}"),
            Platform::Windows | Platform::Linux => format!("Ctrl+{letter}"),
        };

        let item = |label: &'static str, shortcut: String, enabled: bool, id: &'static str| {
            components::menu_entry(label, id, None, enabled, false, metrics).child(
                components::menu_shortcut(SharedString::from(shortcut), metrics),
            )
        };
        let menu = components::menu_card("area.menu", metrics)
            .min_w(metrics.scale(AREA_MENU_MIN_WIDTH))
            .child(
                item(strings.field_cut, key("X"), has_selection, "area.menu.cut").when(
                    has_selection,
                    |item| {
                        item.on_click(cx.listener(|this, _event, _window, cx| {
                            this.cut(cx);
                            this.close_menu(cx);
                        }))
                    },
                ),
            )
            .child(
                item(
                    strings.field_copy,
                    key("C"),
                    has_selection,
                    "area.menu.copy",
                )
                .when(has_selection, |item| {
                    item.on_click(cx.listener(|this, _event, _window, cx| {
                        this.copy(cx);
                        this.close_menu(cx);
                    }))
                }),
            )
            .child(
                item(strings.field_paste, key("V"), can_paste, "area.menu.paste").when(
                    can_paste,
                    |item| {
                        item.on_click(cx.listener(|this, _event, _window, cx| {
                            this.paste(cx);
                            this.close_menu(cx);
                        }))
                    },
                ),
            )
            .child(components::menu_divider(metrics))
            .child(
                item(
                    strings.field_select_all,
                    key("A"),
                    can_select_all,
                    "area.menu.select_all",
                )
                .when(can_select_all, |item| {
                    item.on_click(cx.listener(|this, _event, _window, cx| {
                        this.model.select_all();
                        this.close_menu(cx);
                    }))
                }),
            );

        Some(
            gpui::deferred(
                gpui::anchored().position(Point::default()).child(
                    div()
                        .relative()
                        .w(viewport.width)
                        .h(viewport.height)
                        .child(
                            div()
                                .id("area.menu.backdrop")
                                .absolute()
                                .inset_0()
                                .occlude()
                                .on_any_mouse_down(cx.listener(|this, _event, _window, cx| {
                                    this.close_menu(cx);
                                })),
                        )
                        .child(
                            gpui::anchored()
                                .position(position)
                                .snap_to_window_with_margin(metrics.scale(spacing::TIGHT))
                                .child(
                                    div()
                                        .occlude()
                                        .child(components::menu_enter(menu, "area.menu.enter")),
                                ),
                        ),
                ),
            )
            .with_priority(3),
        )
    }
}

/// Continues Markdown bullet, numbered, and task list items on Enter; clears an
/// empty list marker when Enter is pressed with nothing after the prefix.
fn apply_smart_markdown_enter(model: &mut LineModel) {
    if !model.selection().is_empty() {
        model.insert("\n");
        return;
    }
    let caret = model.caret();
    let text = model.text();
    let line_start = text[..caret].rfind('\n').map_or(0, |idx| idx + 1);
    let before_caret = &text[line_start..caret];
    let rest_of_line_end = text[caret..]
        .find('\n')
        .map_or(text.len(), |idx| caret + idx);
    let after_caret = &text[caret..rest_of_line_end];

    let indent_len = before_caret
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    let indent = &before_caret[..indent_len];
    let rest = &before_caret[indent_len..];

    let next_prefix: Option<(usize, String)> = if let Some(after_task) = rest
        .strip_prefix("- [ ] ")
        .or_else(|| rest.strip_prefix("- [x] "))
        .or_else(|| rest.strip_prefix("- [X] "))
    {
        let marker_len = indent_len + 6;
        if after_task.trim().is_empty() && after_caret.trim().is_empty() {
            Some((marker_len, String::new()))
        } else {
            Some((marker_len, format!("\n{indent}- [ ] ")))
        }
    } else if let Some(after_bullet) = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))
        .or_else(|| rest.strip_prefix("+ "))
    {
        let bullet = rest.as_bytes()[0] as char;
        let marker_len = indent_len + 2;
        if after_bullet.trim().is_empty() && after_caret.trim().is_empty() {
            Some((marker_len, String::new()))
        } else {
            Some((marker_len, format!("\n{indent}{bullet} ")))
        }
    } else if let Some(digits) = {
        let count = rest.bytes().take_while(u8::is_ascii_digit).count();
        (count > 0 && count <= 9).then_some(count)
    } && matches!(rest.as_bytes().get(digits), Some(b'.' | b')'))
        && rest.as_bytes().get(digits + 1) == Some(&b' ')
    {
        let delim = rest.as_bytes()[digits] as char;
        let num = rest[..digits].parse::<u64>().unwrap_or(1);
        let marker_len = indent_len + digits + 2;
        let after_num = &rest[digits + 2..];
        if after_num.trim().is_empty() && after_caret.trim().is_empty() {
            Some((marker_len, String::new()))
        } else {
            Some((marker_len, format!("\n{indent}{}{delim} ", num + 1)))
        }
    } else {
        None
    };

    match next_prefix {
        Some((marker_len, replacement)) if replacement.is_empty() => {
            model.move_to(line_start);
            model.select_to(line_start + marker_len);
            model.insert("");
        }
        Some((_, continuation)) => {
            model.insert(&continuation);
        }
        None => {
            model.insert("\n");
        }
    }
}

/// Returns `true` when `before` ends with `marker` and `after` starts with `marker`,
/// guarding single-character markers (`*`, `` ` ``) against colliding with doubled markers (`**`, ```` ``` ````).
fn is_delimited_by(before: &str, after: &str, marker: &str, avoid_double: bool) -> bool {
    if !before.ends_with(marker) || !after.starts_with(marker) {
        return false;
    }
    if !avoid_double || marker.len() != 1 {
        return true;
    }
    let ch = marker.as_bytes()[0];
    let left_run = before.bytes().rev().take_while(|&b| b == ch).count();
    let right_run = after.bytes().take_while(|&b| b == ch).count();
    if ch == b'*' {
        // `*x*` (1,1) and `***x***` (3,3) have an italic layer; `**x**` (2,2) is bold only.
        left_run % 2 == 1 && right_run % 2 == 1
    } else {
        left_run == 1 && right_run == 1
    }
}

/// Returns `true` when `selected` itself starts and ends with `marker`, guarding
/// single-character markers (`*`, `` ` ``) against colliding with doubled markers (`**`, ```` ``` ````)
/// using byte runs so multi-byte UTF-8 selections are never sliced mid-character.
fn is_wrapped_selection(selected: &str, marker: &str, avoid_double: bool) -> bool {
    let m = marker.len();
    if selected.len() < m * 2 || !selected.starts_with(marker) || !selected.ends_with(marker) {
        return false;
    }
    if !avoid_double || m != 1 {
        return true;
    }
    let ch = marker.as_bytes()[0];
    let left_run = selected.bytes().take_while(|&b| b == ch).count();
    let right_run = selected.bytes().rev().take_while(|&b| b == ch).count();
    if ch == b'*' {
        left_run % 2 == 1 && right_run % 2 == 1
    } else {
        left_run == 1 && right_run == 1
    }
}

/// Applies a bidirectional inline Markdown delimiter toggle (`**`, `*`, `` ` ``, `~~`).
fn toggle_inline_wrap(model: &mut LineModel, marker: &str, avoid_double: bool) {
    let sel = model.selection();
    let m = marker.len();
    if let Some(selected) = model.selected_text().map(str::to_owned) {
        // Case 1: selection itself includes the delimiters (e.g. `**foo**`).
        if is_wrapped_selection(&selected, marker, avoid_double) {
            let inner = selected[m..selected.len() - m].to_owned();
            let start = sel.start;
            model.insert(&inner);
            model.move_to(start);
            model.select_to(start + inner.len());
            return;
        }
        // Case 2: delimiters sit immediately outside the selection.
        let full = model.text().to_owned();
        let before = &full[..sel.start];
        let after = &full[sel.end..];
        if is_delimited_by(before, after, marker, avoid_double) {
            let new_start = sel.start - m;
            model.move_to(new_start);
            model.select_to(sel.end + m);
            model.insert(&selected);
            model.move_to(new_start);
            model.select_to(new_start + selected.len());
            return;
        }
        // Case 3: wrap the selection.
        let start = sel.start;
        let wrapped = format!("{marker}{selected}{marker}");
        model.insert(&wrapped);
        model.move_to(start + m);
        model.select_to(start + m + selected.len());
    } else {
        let full = model.text().to_owned();
        let before = &full[..sel.start];
        let after = &full[sel.start..];
        if is_delimited_by(before, after, marker, avoid_double) {
            let new_start = sel.start - m;
            model.move_to(new_start);
            model.select_to(sel.start + m);
            model.insert("");
            return;
        }
        let start = sel.start;
        let empty = format!("{marker}{marker}");
        model.insert(&empty);
        model.move_to(start + m);
    }
}

/// Strips any ATX heading prefix (`# `, `## `, ..., `###### `) from `line`, returning its
/// heading level and remaining text.
fn strip_heading_prefix(line: &str) -> Option<(usize, &str)> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) && line.as_bytes().get(hashes) == Some(&b' ') {
        Some((hashes, &line[hashes + 1..]))
    } else {
        None
    }
}

/// Toggles an ATX heading prefix of `level` (`# `, `## `, `### `) on selected lines or the caret line.
fn toggle_heading(model: &mut LineModel, level: usize) {
    let prefix = format!("{} ", "#".repeat(level));
    let sel = model.selection();
    if let Some(text) = model.selected_text().map(str::to_owned) {
        let all_same = text
            .split('\n')
            .filter(|line| !line.is_empty())
            .all(|line| strip_heading_prefix(line).is_some_and(|(lvl, _)| lvl == level));
        let updated = text
            .split('\n')
            .map(|line| {
                if all_same {
                    strip_heading_prefix(line)
                        .map_or_else(|| line.to_owned(), |(_, rest)| rest.to_owned())
                } else if let Some((_, rest)) = strip_heading_prefix(line) {
                    format!("{prefix}{rest}")
                } else {
                    format!("{prefix}{line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let start = sel.start;
        model.insert(&updated);
        model.move_to(start);
        model.select_to(start + updated.len());
    } else {
        let full = model.text().to_owned();
        let line_start = full[..sel.start].rfind('\n').map_or(0, |idx| idx + 1);
        let line_end = full[sel.start..]
            .find('\n')
            .map_or(full.len(), |idx| sel.start + idx);
        let line = &full[line_start..line_end];
        if let Some((existing, rest)) = strip_heading_prefix(line) {
            let delta = if existing == level {
                rest.to_owned()
            } else {
                format!("{prefix}{rest}")
            };
            model.move_to(line_start);
            model.select_to(line_end);
            model.insert(&delta);
        } else if sel.start == line_start {
            model.insert(&prefix);
        } else {
            model.insert(&format!("\n{prefix}"));
        }
    }
}

/// Toggles a fixed line prefix (`- `, `- [ ] `, `> `) across selected lines or the caret line.
fn toggle_line_prefix(model: &mut LineModel, prefix: &str) {
    let sel = model.selection();
    if let Some(text) = model.selected_text().map(str::to_owned) {
        let non_empty_all_prefixed = text
            .split('\n')
            .filter(|line| !line.is_empty())
            .all(|line| line.starts_with(prefix));
        let has_non_empty = text.split('\n').any(|line| !line.is_empty());
        let updated = text
            .split('\n')
            .map(|line| {
                if has_non_empty && non_empty_all_prefixed {
                    line.strip_prefix(prefix).unwrap_or(line).to_owned()
                } else {
                    format!("{prefix}{line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let start = sel.start;
        model.insert(&updated);
        model.move_to(start);
        model.select_to(start + updated.len());
    } else {
        let full = model.text().to_owned();
        let line_start = full[..sel.start].rfind('\n').map_or(0, |idx| idx + 1);
        let line_end = full[sel.start..]
            .find('\n')
            .map_or(full.len(), |idx| sel.start + idx);
        let line = &full[line_start..line_end];
        if let Some(stripped) = line.strip_prefix(prefix) {
            let caret_rel = sel
                .start
                .saturating_sub(line_start)
                .saturating_sub(prefix.len());
            model.move_to(line_start);
            model.select_to(line_end);
            model.insert(stripped);
            model.move_to(line_start + caret_rel.min(stripped.len()));
        } else if sel.start == line_start {
            model.insert(prefix);
        } else {
            model.insert(&format!("\n{prefix}"));
        }
    }
}

/// Strips a leading ordered-list marker (`1. `, `2) `, etc.) from `line`.
fn strip_ordered_prefix(line: &str) -> Option<&str> {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && digits <= 9
        && matches!(line.as_bytes().get(digits), Some(b'.' | b')'))
        && line.as_bytes().get(digits + 1) == Some(&b' ')
    {
        Some(&line[digits + 2..])
    } else {
        None
    }
}

/// Toggles an ordered list (`1. `, `2. `, ...) across selected lines or the caret line.
fn toggle_numbered_list(model: &mut LineModel) {
    let sel = model.selection();
    if let Some(text) = model.selected_text().map(str::to_owned) {
        let non_empty_all = text
            .split('\n')
            .filter(|line| !line.is_empty())
            .all(|line| strip_ordered_prefix(line).is_some());
        let has_non_empty = text.split('\n').any(|line| !line.is_empty());
        let updated = text
            .split('\n')
            .enumerate()
            .map(|(idx, line)| {
                if has_non_empty && non_empty_all {
                    strip_ordered_prefix(line).unwrap_or(line).to_owned()
                } else {
                    format!("{}. {line}", idx + 1)
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let start = sel.start;
        model.insert(&updated);
        model.move_to(start);
        model.select_to(start + updated.len());
    } else {
        let full = model.text().to_owned();
        let line_start = full[..sel.start].rfind('\n').map_or(0, |idx| idx + 1);
        let line_end = full[sel.start..]
            .find('\n')
            .map_or(full.len(), |idx| sel.start + idx);
        let line = &full[line_start..line_end];
        if let Some(stripped) = strip_ordered_prefix(line) {
            model.move_to(line_start);
            model.select_to(line_end);
            model.insert(stripped);
        } else if sel.start == line_start {
            model.insert("1. ");
        } else {
            model.insert("\n1. ");
        }
    }
}

/// Applies a Markdown formatting action to `model`, supporting bidirectional toggles and
/// placing the caret inside inserted delimiters when nothing is selected (R5, R6).
fn apply_markdown_format_to_model(model: &mut LineModel, format: MarkdownFormat) {
    let sel = model.selection();
    let selected = model.selected_text().map(str::to_owned);
    match format {
        MarkdownFormat::Bold => toggle_inline_wrap(model, "**", false),
        MarkdownFormat::Italic => toggle_inline_wrap(model, "*", true),
        MarkdownFormat::Strikethrough => toggle_inline_wrap(model, "~~", false),
        MarkdownFormat::InlineCode => toggle_inline_wrap(model, "`", true),
        MarkdownFormat::H1 => toggle_heading(model, 1),
        MarkdownFormat::H2 => toggle_heading(model, 2),
        MarkdownFormat::H3 => toggle_heading(model, 3),
        MarkdownFormat::BulletList => toggle_line_prefix(model, "- "),
        MarkdownFormat::NumberedList => toggle_numbered_list(model),
        MarkdownFormat::Checklist => toggle_line_prefix(model, "- [ ] "),
        MarkdownFormat::Quote => toggle_line_prefix(model, "> "),
        MarkdownFormat::Link => {
            if let Some(text) = selected {
                let start = sel.start;
                let trimmed = text.trim();
                if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                    let wrapped = format!("[link]({trimmed})");
                    model.insert(&wrapped);
                    model.move_to(start + 1);
                    model.select_to(start + 5);
                } else {
                    let wrapped = format!("[{text}](https://)");
                    model.insert(&wrapped);
                    let url_start = start + 1 + text.len() + 2;
                    model.move_to(url_start);
                    model.select_to(url_start + "https://".len());
                }
            } else {
                let start = sel.start;
                model.insert("[text](https://)");
                model.move_to(start + 1);
                model.select_to(start + 5);
            }
        }
        MarkdownFormat::CodeBlock => {
            let needs_leading_newline = sel.start > 0 && !model.text()[..sel.start].ends_with('\n');
            let lead = if needs_leading_newline { "\n" } else { "" };
            if let Some(text) = selected {
                let block = format!("{lead}```sh\n{text}\n```\n");
                model.insert(&block);
            } else {
                let start = sel.start;
                let prefix = format!("{lead}```sh\n");
                let block = format!("{prefix}\n```");
                model.insert(&block);
                model.move_to(start + prefix.len());
            }
        }
        MarkdownFormat::Table => {
            let needs_leading_newline = sel.start > 0 && !model.text()[..sel.start].ends_with('\n');
            let lead = if needs_leading_newline { "\n" } else { "" };
            let scaffold =
                format!("{lead}| Column 1 | Column 2 |\n| --- | --- |\n| Value 1 | Value 2 |\n");
            model.insert(&scaffold);
        }
        MarkdownFormat::Callout => {
            let needs_leading_newline = sel.start > 0 && !model.text()[..sel.start].ends_with('\n');
            let lead = if needs_leading_newline { "\n" } else { "" };
            if let Some(text) = selected {
                let body = text
                    .split('\n')
                    .map(|line| format!("> {line}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                model.insert(&format!("{lead}> [!NOTE]\n{body}"));
            } else {
                model.insert(&format!("{lead}> [!NOTE]\n> "));
            }
        }
        MarkdownFormat::TemplateVar => {
            if let Some(text) = selected {
                let start = sel.start;
                let wrapped = format!("{{{{{text}}}}}");
                model.insert(&wrapped);
                model.move_to(start + 2);
                model.select_to(start + 2 + text.len());
            } else {
                let start = sel.start;
                model.insert("{{var}}");
                model.move_to(start + 2);
                model.select_to(start + 5);
            }
        }
    }
}

/// Moves the caret to `offset`, extending the selection when `extend`.
fn line_go(model: &mut LineModel, offset: usize, extend: bool) {
    if extend {
        model.select_to(offset);
    } else {
        model.move_to(offset);
    }
}

impl Render for TextArea {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = theme::metrics();
        let focused = self.focus.is_focused(window);
        let invalid = self.invalid;
        let state = components::field_state(focused, invalid);
        let inset = |space: f32| {
            let space = metrics.scale(space);
            if self.frameless {
                space
            } else {
                components::field_inset(state, space)
            }
        };
        let (inset_x, inset_y) = (
            inset(spacing::TIGHT),
            inset(if self.frameless {
                spacing::TIGHT
            } else {
                spacing::HALF + 2.0
            }),
        );
        let scrollbar_id = SharedString::from(format!("{}.scrollbar", self.id));
        let fills = self.fills_height;
        let max_height = self.max_height;
        let monospace = self.monospace;
        let frameless = self.frameless;
        let box_view = div()
            .id(self.id.clone())
            .w_full()
            .min_w_0()
            .when(monospace, |area| {
                area.font_family(crate::app::terminal::monospace_family())
            })
            .map(|area| {
                if fills {
                    area.flex_1().min_h_0()
                } else {
                    area.max_h(max_height)
                }
            })
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            // The frame of a `TextField`, so one-line and longer inputs match.
            .when(!frameless, |area| {
                components::field_surface(area, state, metrics).when(focused && invalid, |area| {
                    area.shadow(components::focus_glow(palette::DANGER))
                })
            })
            .px(inset_x)
            .py(inset_y)
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .track_focus(&self.focus)
            .when(self.is_composing(), |area| {
                area.key_context(crate::app::text_field::IME_CONTEXT)
            })
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.on_mouse_down(event, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_menu(event, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                this.on_mouse_move(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseUpEvent, _window, _cx| {
                    this.selecting = false;
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseUpEvent, _window, _cx| {
                    this.selecting = false;
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_key(event, window, cx);
            }))
            .child(AreaElement { area: cx.entity() });

        let gutter_marker = (self.line_numbers)
            .then(|| self.gutter_selector.clone())
            .flatten()
            .map(|selector| {
                let line_count = self.model.text().bytes().filter(|&b| b == b'\n').count() + 1;
                let gutter_w = self
                    .layout
                    .borrow()
                    .as_ref()
                    .map(|layout| layout.gutter_text_w)
                    .filter(|w| *w > px(0.0))
                    .unwrap_or_else(|| {
                        gutter_layout(line_count, metrics.caption_size(), metrics).0
                    });
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(inset_x)
                    .w(gutter_w)
                    .debug_selector(move || selector.to_string())
            });

        div()
            .relative()
            .w_full()
            .min_w_0()
            .when(fills, |root| root.flex().flex_col().flex_1().min_h_0())
            .children(gutter_marker)
            .child(box_view)
            .child(scrollbar::bar(scrollbar_id, self.scroll.clone()))
            .children(self.menu(window, cx))
    }
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

/// Width of the right-aligned line-number text column and total horizontal offset
/// (including the gutter-to-text gap) before the editable text begins.
fn gutter_layout(
    line_count: usize,
    font_size: Pixels,
    metrics: theme::Metrics,
) -> (Pixels, Pixels) {
    let digits = line_count.max(1).ilog10() as usize + 1;
    let text_w = px((digits.max(3) as f32) * (f32::from(font_size) * 0.65))
        .max(metrics.scale(GUTTER_MIN_WIDTH));
    let gap = metrics.space(spacing::TIGHT);
    (text_w, text_w + gap)
}

struct AreaElement {
    area: Entity<TextArea>,
}

impl IntoElement for AreaElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// Shapes every logical line of `text` at `width`.
fn shape(
    text: &str,
    width: Option<Pixels>,
    color: Option<Hsla>,
    window: &Window,
) -> (Vec<DrawnLine>, Pixels) {
    let style = window.text_style();
    let font_size = style.font_size.to_pixels(window.rem_size());
    let line_height = window.line_height();
    let ink = color.unwrap_or(style.color);
    let mut lines = Vec::new();
    let mut top = px(0.0);
    let mut start = 0;
    for piece in text.split('\n') {
        let run = TextRun {
            len: piece.len(),
            font: style.font(),
            color: ink,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = window
            .text_system()
            .shape_text(
                SharedString::from(piece.to_owned()),
                font_size,
                &[run],
                width,
                None,
            )
            .ok()
            .and_then(|mut lines| (!lines.is_empty()).then(|| lines.remove(0)))
            .unwrap_or_default();
        let height = shaped.size(line_height).height.max(line_height);
        lines.push(DrawnLine { start, top, shaped });
        top += height;
        start += piece.len() + 1;
    }
    (lines, top)
}

impl Element for AreaElement {
    type RequestLayoutState = ();
    type PrepaintState = Option<AreaLayout>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let (text, is_placeholder, line_numbers) = {
            let area = self.area.read(cx);
            let display = area.display_text();
            if display.is_empty() && !area.placeholder.is_empty() {
                (area.placeholder.to_string(), true, area.line_numbers)
            } else {
                (display, false, area.line_numbers)
            }
        };
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let layout = window.request_measured_layout(
            style,
            move |known: Size<Option<Pixels>>, available: Size<AvailableSpace>, window, _cx| {
                let width = known.width.or(match available.width {
                    AvailableSpace::Definite(width) => Some(width),
                    _ => None,
                });
                let text_width = width.map(|w| {
                    if line_numbers {
                        let font_size = window.text_style().font_size.to_pixels(window.rem_size());
                        let line_count = text.bytes().filter(|&b| b == b'\n').count() + 1;
                        let (_, origin_x) = gutter_layout(line_count, font_size, theme::metrics());
                        (w - origin_x).max(px(MIN_TEXT_WIDTH))
                    } else {
                        w
                    }
                });
                let color = is_placeholder.then(|| theme::swatch(palette::TEXT_MUTED).into());
                let (_, height) = shape(&text, text_width, color, window);
                size(width.unwrap_or(px(0.0)), height)
            },
        );
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let area = self.area.read(cx);
        let display = area.display_text();
        let (text, color) = if display.is_empty() && !area.placeholder.is_empty() {
            (
                area.placeholder.as_str(),
                Some(theme::swatch(palette::TEXT_MUTED).into()),
            )
        } else {
            (display.as_str(), None)
        };
        let (gutter_text_w, text_origin_x) = if area.line_numbers {
            let font_size = window.text_style().font_size.to_pixels(window.rem_size());
            let line_count = text.bytes().filter(|&b| b == b'\n').count() + 1;
            gutter_layout(line_count, font_size, theme::metrics())
        } else {
            (px(0.0), px(0.0))
        };
        let text_width = (bounds.size.width - text_origin_x).max(px(MIN_TEXT_WIDTH));
        let text_bounds = Bounds::new(
            point(bounds.left() + text_origin_x, bounds.top()),
            size(text_width, bounds.size.height),
        );
        let (lines, _) = shape(text, Some(text_width), color, window);
        let layout = AreaLayout {
            lines,
            line_height: window.line_height(),
            text_bounds,
            gutter_text_w,
            text_origin_x,
        };
        // Keep the caret inside the box after it moved: the box scrolls by the least
        // that shows the caret's line.
        if area.reveal {
            let caret = layout.position(area.display_offset(area.model.caret()));
            let scroll = area.scroll.clone();
            let viewport = scroll.bounds();
            let offset = scroll.offset();
            if viewport.size.height > px(0.0) {
                // Positions inside the content, from the top of the scrolled content.
                let content_top = bounds.top() - offset.y - viewport.top();
                let caret_top = content_top + caret.y;
                let caret_bottom = caret_top + layout.line_height;
                let pad = layout.line_height / 2.0;
                let mut y = -offset.y;
                if caret_top - pad < y {
                    y = (caret_top - pad).max(px(0.0));
                } else if caret_bottom + pad > y + viewport.size.height {
                    y = caret_bottom + pad - viewport.size.height;
                }
                if y != -offset.y {
                    scroll.set_offset(point(offset.x, -y));
                }
            }
            self.area.update(cx, |area, _cx| area.reveal = false);
        }
        Some(layout)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(layout) = prepaint.take() else {
            return;
        };
        let (focus, selection, caret, find_ranges, find_active, viewport) = {
            let area = self.area.read(cx);
            let selection = area.model.selection();
            let find_ranges: Vec<Range<usize>> = area
                .find_query
                .as_deref()
                .map(|query| {
                    area.find_matches(query)
                        .into_iter()
                        .map(|r| area.display_offset(r.start)..area.display_offset(r.end))
                        .collect()
                })
                .unwrap_or_default();
            (
                area.focus.clone(),
                area.display_offset(selection.start)..area.display_offset(selection.end),
                area.display_offset(area.model.caret()),
                find_ranges,
                area.find_active,
                area.scroll.bounds(),
            )
        };
        window.handle_input(
            &focus,
            ElementInputHandler::new(bounds, self.area.clone()),
            cx,
        );
        let focused = focus.is_focused(window);
        let line_height = layout.line_height;
        let text_bounds = layout.text_bounds;
        let paint_band = |range: Range<usize>, color: gpui::Rgba, window: &mut Window| {
            if range.is_empty() {
                return;
            }
            let start = layout.position(range.start);
            let end = layout.position(range.end);
            let mut y = start.y;
            while y <= end.y {
                let from = if y == start.y { start.x } else { px(0.0) };
                let to = if y == end.y {
                    end.x
                } else {
                    text_bounds.size.width
                };
                if to > from || y != end.y {
                    window.paint_quad(fill(
                        Bounds::from_corners(
                            point(text_bounds.left() + from, text_bounds.top() + y),
                            point(
                                text_bounds.left() + to.max(from + px(BREAK_MARK_WIDTH)),
                                text_bounds.top() + y + line_height,
                            ),
                        ),
                        color,
                    ));
                }
                y += line_height;
            }
        };
        // In-text find matches, painted beneath the selection so the active selection stays clear.
        if !find_ranges.is_empty() {
            let passive = theme::faded(theme::swatch(palette::WARNING), FIND_MATCH_ALPHA);
            let active = theme::faded(theme::swatch(palette::WARNING), FIND_ACTIVE_MATCH_ALPHA);
            for (idx, range) in find_ranges.into_iter().enumerate() {
                let color = if find_active == Some(idx) {
                    active
                } else {
                    passive
                };
                paint_band(range, color, window);
            }
        }
        let tint = theme::faded(
            theme::swatch(palette::ACCENT),
            if focused { 0.32 } else { 0.14 },
        );
        // The selection, one band per drawn row it covers.
        paint_band(selection.clone(), tint, window);
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let gutter_color: Hsla = theme::swatch(palette::TEXT_MUTED).into();
        let cull = viewport.size.height > px(0.0);
        for (idx, line) in layout.lines.iter().enumerate() {
            let line_y = bounds.top() + line.top;
            let line_h = line.shaped.size(line_height).height.max(line_height);
            if cull
                && (line_y + line_h < viewport.top() - line_height
                    || line_y > viewport.bottom() + line_height)
            {
                continue;
            }
            if layout.gutter_text_w > px(0.0) {
                let label = (idx + 1).to_string();
                let run = TextRun {
                    len: label.len(),
                    font: style.font(),
                    color: gutter_color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped_num = window.text_system().shape_line(
                    SharedString::from(label),
                    font_size,
                    &[run],
                    None,
                );
                let num_x = bounds.left() + (layout.gutter_text_w - shaped_num.width).max(px(0.0));
                let _ = shaped_num.paint(point(num_x, line_y), line_height, window, cx);
            }
            let _ = line.shaped.paint(
                point(text_bounds.left(), line_y),
                line_height,
                TextAlign::Left,
                Some(text_bounds),
                window,
                cx,
            );
        }
        if focused && selection.is_empty() {
            let at = layout.position(caret);
            window.paint_quad(fill(
                Bounds::new(
                    point(text_bounds.left() + at.x, text_bounds.top() + at.y),
                    size(px(CARET_WIDTH), line_height),
                ),
                theme::swatch(palette::ACCENT),
            ));
        }
        *self.area.read(cx).layout.borrow_mut() = Some(layout);
    }
}

// ---------------------------------------------------------------------------
// Input methods
// ---------------------------------------------------------------------------

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn offset_from_utf16(text: &str, utf16: usize) -> usize {
    let mut counted = 0;
    for (index, character) in text.char_indices() {
        if counted >= utf16 {
            return index;
        }
        counted += character.len_utf16();
    }
    text.len()
}

impl EntityInputHandler for TextArea {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.model.text();
        let start = offset_from_utf16(text, range_utf16.start);
        let end = offset_from_utf16(text, range_utf16.end);
        *adjusted_range = Some(utf16_len(&text[..start])..utf16_len(&text[..end]));
        Some(text[start..end].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let text = self.model.text();
        let selection = self.model.selection();
        Some(UTF16Selection {
            range: utf16_len(&text[..selection.start])..utf16_len(&text[..selection.end]),
            reversed: self.model.reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let text = self.model.text();
        let caret = utf16_len(&text[..self.model.caret()]);
        self.marked
            .as_ref()
            .map(|marked| caret..caret + utf16_len(marked))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.marked.take().is_none()
            && let Some(range) = range_utf16
        {
            let current = self.model.text().to_owned();
            let start = offset_from_utf16(&current, range.start);
            let end = offset_from_utf16(&current, range.end);
            self.model.move_to(start);
            self.model.select_to(end);
        }
        self.edit(cx, |model| model.insert(text));
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.model.selection().is_empty() {
            self.model.insert("");
        }
        self.marked = (!new_text.is_empty()).then(|| new_text.to_owned());
        self.reveal = true;
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.borrow();
        let Some(layout) = layout.as_ref() else {
            return Some(element_bounds);
        };
        let text = self.model.text();
        let at = layout.position(self.display_offset(offset_from_utf16(text, range_utf16.start)));
        let origin = element_bounds.origin + point(layout.text_origin_x, px(0.0)) + at;
        Some(Bounds::new(
            origin,
            size(px(CARET_WIDTH), layout.line_height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let offset = self.offset_for_point(point);
        Some(utf16_len(&self.model.text()[..offset]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_format_toggles_bidirectionally_and_supports_extended_blocks() {
        // Bold wraps and unwraps cleanly.
        let mut bold = LineModel::new("nginx");
        bold.set_keeps_line_breaks(true);
        bold.select_all();
        apply_markdown_format_to_model(&mut bold, MarkdownFormat::Bold);
        assert_eq!(bold.text(), "**nginx**");
        assert_eq!(bold.selected_text(), Some("nginx"));
        apply_markdown_format_to_model(&mut bold, MarkdownFormat::Bold);
        assert_eq!(bold.text(), "nginx");
        assert_eq!(bold.selected_text(), Some("nginx"));

        // Italic does not confuse `**bold**` with italic.
        let mut bold_then_italic = LineModel::new("word");
        bold_then_italic.set_keeps_line_breaks(true);
        bold_then_italic.select_all();
        apply_markdown_format_to_model(&mut bold_then_italic, MarkdownFormat::Bold);
        apply_markdown_format_to_model(&mut bold_then_italic, MarkdownFormat::Italic);
        assert_eq!(bold_then_italic.text(), "***word***");
        apply_markdown_format_to_model(&mut bold_then_italic, MarkdownFormat::Italic);
        assert_eq!(bold_then_italic.text(), "**word**");

        // Strikethrough toggles both ways.
        let mut strike = LineModel::new("old");
        strike.set_keeps_line_breaks(true);
        strike.select_all();
        apply_markdown_format_to_model(&mut strike, MarkdownFormat::Strikethrough);
        assert_eq!(strike.text(), "~~old~~");
        apply_markdown_format_to_model(&mut strike, MarkdownFormat::Strikethrough);
        assert_eq!(strike.text(), "old");

        // Headings switch levels instead of stacking `# ## `, and toggle off on repeat.
        let mut heading = LineModel::new("Title");
        heading.set_keeps_line_breaks(true);
        heading.select_all();
        apply_markdown_format_to_model(&mut heading, MarkdownFormat::H2);
        assert_eq!(heading.text(), "## Title");
        apply_markdown_format_to_model(&mut heading, MarkdownFormat::H1);
        assert_eq!(heading.text(), "# Title");
        apply_markdown_format_to_model(&mut heading, MarkdownFormat::H1);
        assert_eq!(heading.text(), "Title");
        apply_markdown_format_to_model(&mut heading, MarkdownFormat::H3);
        assert_eq!(heading.text(), "### Title");

        // Bullet and numbered lists toggle cleanly.
        let mut list = LineModel::new("a\nb");
        list.set_keeps_line_breaks(true);
        list.select_all();
        apply_markdown_format_to_model(&mut list, MarkdownFormat::BulletList);
        assert_eq!(list.text(), "- a\n- b");
        apply_markdown_format_to_model(&mut list, MarkdownFormat::BulletList);
        assert_eq!(list.text(), "a\nb");
        apply_markdown_format_to_model(&mut list, MarkdownFormat::NumberedList);
        assert_eq!(list.text(), "1. a\n2. b");
        apply_markdown_format_to_model(&mut list, MarkdownFormat::NumberedList);
        assert_eq!(list.text(), "a\nb");

        // Table, Callout, and TemplateVar helpers.
        let mut table = LineModel::new("");
        table.set_keeps_line_breaks(true);
        apply_markdown_format_to_model(&mut table, MarkdownFormat::Table);
        assert!(table.text().contains("| Column 1 | Column 2 |"));

        let mut callout = LineModel::new("Check disk space");
        callout.set_keeps_line_breaks(true);
        callout.select_all();
        apply_markdown_format_to_model(&mut callout, MarkdownFormat::Callout);
        assert_eq!(callout.text(), "> [!NOTE]\n> Check disk space");

        let mut tpl = LineModel::new("");
        tpl.set_keeps_line_breaks(true);
        apply_markdown_format_to_model(&mut tpl, MarkdownFormat::TemplateVar);
        assert_eq!(tpl.text(), "{{var}}");
        assert_eq!(tpl.selected_text(), Some("var"));

        // R5: find/replace supports case, whole-word, regex and replace-all.
        let text = "cat concat cat_cat\nCat";
        let case_insensitive = FindOptions::default();
        assert_eq!(find_ranges(text, "cat", case_insensitive).len(), 5);
        let whole = FindOptions {
            whole_word: true,
            ..FindOptions::default()
        };
        assert_eq!(find_ranges(text, "cat", whole).len(), 2);
        let exact = FindOptions {
            case_sensitive: true,
            whole_word: true,
            regex: false,
        };
        assert_eq!(find_ranges(text, "cat", exact).len(), 1);
        let (replaced, count) = replace_all_in_text(text, "cat", "dog", whole);
        assert_eq!(count, 2);
        assert_eq!(replaced, "dog concat cat_cat\ndog");

        let (plain, count) = replace_all_in_text("Cat cat", "cat", "dog", case_insensitive);
        assert_eq!((plain.as_str(), count), ("dog dog", 2));
        let regex = FindOptions {
            case_sensitive: true,
            whole_word: false,
            regex: true,
        };
        let (regex_all, count) = replace_all_in_text("id=10 id=20", r"id=(\d+)", "key:$1", regex);
        assert_eq!((regex_all.as_str(), count), ("key:10 key:20", 2));
        let (single, range) =
            replace_one_match_in_text("id=10 id=20", r"id=(\d+)", "key:$1", regex, 1)
                .expect("second regex match replaces");
        assert_eq!(single, "id=10 key:20");
        assert_eq!(&single[range], "key:20");
        assert_eq!(
            replace_all_in_text("id=10", "(", "x", regex).1,
            0,
            "invalid regex matches nothing"
        );
    }
}
