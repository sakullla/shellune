//! A single-line text field with selection, the clipboard and input-method support.
//!
//! The shell path, the host form, the connection form and the searches are the places
//! a user types free text before a terminal exists. They behave like every other text
//! box on the platform: a caret that can be placed with the mouse, a selection made by
//! dragging, Shift+arrows or a double click, and cut, copy, paste and select-all from
//! the keyboard or the right-click menu. An input method composes first and commits
//! once, instead of sending a letter per key.
//!
//! The editing rules live in [`LineModel`], which knows nothing about drawing, so they
//! are tested without a window; [`TextField`] draws the model and routes input to it.
//! It is deliberately not an editor: one line, no undo, no wrapping.
//!
//! A field that keeps line breaks ([`TextField::set_keeps_line_breaks`]) stores them and
//! draws each one as `\n`, so the break is visible in the same single line rather than
//! becoming a space the user cannot see. The snippet body uses this: a saved command may
//! be a short block, and the text a user typed has to be the text that is saved.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    App, Bounds, BoxShadow, ClipboardItem, Context, Element, ElementId, ElementInputHandler,
    Entity, EntityInputHandler, FocusHandle, GlobalElementId, KeyDownEvent, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Render, ShapedLine,
    SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, Window, div, fill, point, px,
    relative, size,
};

use crate::app::components;
use crate::app::copy::Locale;
use crate::app::icons::{self, Icon};
use crate::app::nav::Platform;
use crate::app::theme::{self, palette, radius, spacing};

/// Mark only the focused composition. Window-level shortcuts run before
/// field listeners, so they need to know which keys belong to the platform.
pub(crate) const IME_CONTEXT: &str = "ComposingText";

pub(crate) fn composing_key(window: &Window, key: &str) -> bool {
    matches!(
        key,
        "escape" | "enter" | "tab" | "up" | "down" | "pageup" | "pagedown" | "home" | "end"
    ) && window
        .context_stack()
        .iter()
        .any(|context| context.contains(IME_CONTEXT))
}

/// The character drawn in place of a masked character.
const MASK: char = '•';

/// What is drawn in place of a kept line break.
///
/// Two ASCII characters rather than a corner glyph: every font draws them, and a reader
/// can tell a break in the middle of a saved command from a space that was typed there.
const BREAK: &str = "\\n";

/// Width of the caret.
const CARET_WIDTH: f32 = 1.5;

/// How far the caret and the selection stop short of the field's top and bottom.
const CARET_INSET: f32 = 2.0;

/// The thickness of the line under text being composed by an input method.
const COMPOSITION_UNDERLINE: f32 = 1.0;

/// The soft ring outside a field that has the keyboard.
const FOCUS_HALO: f32 = 3.0;

/// The narrowest a field's own menu (cut, copy, paste) becomes, in logical pixels
/// before zoom.
const FIELD_MENU_MIN_WIDTH: f32 = 180.0;

/// What a path field's browse button chooses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Browse {
    /// One file, such as a private key or a file to upload.
    File,
    /// One folder, such as where a download goes.
    Directory,
}

/// What the field does with the text the user submitted.
///
/// The window comes with it because a submit usually replaces the field with
/// whatever the text started, and moving keyboard focus needs the window. The
/// answer says whether the text became something real: if it did, the field
/// empties itself, so pressing Enter again does not repeat the same submit.
type SubmitHandler = Box<dyn Fn(String, &mut Window, &mut App) -> bool + 'static>;

/// Moves focus to the adjacent field in a form when Tab (`false`) or Shift+Tab (`true`)
/// is pressed. Returning `true` marks the keystroke handled.
type TabHandler = Box<dyn Fn(bool, &mut Window, &mut App) -> bool + 'static>;

// ---------------------------------------------------------------------------
// The editing model
// ---------------------------------------------------------------------------

/// Maximum number of undo (and redo) snapshots kept by one [`LineModel`] (R8).
pub const MAX_UNDO_FRAMES: usize = 200;

/// Window within which contiguous single-character typing or single-character
/// deletion merges into one undo frame (R8).
const UNDO_COALESCE_WINDOW: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq, Eq)]
struct UndoSnapshot {
    text: String,
    selection: Range<usize>,
    reversed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditKind {
    /// Single-character insertion at an empty selection.
    Insert,
    /// Single-character backspace/delete at an empty selection.
    Delete,
    /// Paste, cut, bulk/word/selection edit, or line break: always its own frame.
    Boundary,
}

/// One line of text with a selection, bounded Undo/Redo history, and every edit a
/// text box offers.
///
/// Offsets are byte indices into `text`, always on a character boundary. An empty
/// selection is the caret. `reversed` says which end the caret is at: a selection made
/// leftwards keeps the caret at its start, so Shift+Right shrinks it from there.
#[derive(Clone, Debug, Default)]
pub struct LineModel {
    text: String,
    // Track an edit without copying secret values or counting focus/selection changes.
    revision: u64,
    selection: Range<usize>,
    pub(crate) reversed: bool,
    /// Whether a line break is text this field keeps, as a snippet body does.
    keeps_line_breaks: bool,
    /// Whether this model holds sensitive text (masked password) whose evicted or
    /// cleared undo/redo frames must be zeroized immediately.
    sensitive: bool,
    undo_stack: VecDeque<UndoSnapshot>,
    redo_stack: Vec<UndoSnapshot>,
    last_edit: Option<(EditKind, Instant, usize)>,
}

impl PartialEq for LineModel {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
            && self.selection == other.selection
            && self.reversed == other.reversed
            && self.keeps_line_breaks == other.keeps_line_breaks
    }
}

impl Eq for LineModel {}

impl LineModel {
    /// A model holding `text`, with the caret at its end.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let end = text.len();
        Self {
            text,
            revision: 0,
            selection: end..end,
            reversed: false,
            keeps_line_breaks: false,
            sensitive: false,
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            last_edit: None,
        }
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn selection(&self) -> Range<usize> {
        self.selection.clone()
    }

    /// Where the caret is: the moving end of the selection.
    #[must_use]
    pub fn caret(&self) -> usize {
        if self.reversed {
            self.selection.start
        } else {
            self.selection.end
        }
    }

    /// The selected text, when anything is selected.
    #[must_use]
    pub fn selected_text(&self) -> Option<&str> {
        (!self.selection.is_empty()).then(|| &self.text[self.selection.clone()])
    }

    /// Marks whether this model holds sensitive text (e.g. a masked password field).
    pub fn set_sensitive(&mut self, sensitive: bool) {
        self.sensitive = sensitive;
        if sensitive && self.text.is_empty() {
            self.clear_history();
        }
    }

    /// Clears undo and redo history, zeroizing every buffered snapshot when
    /// `zeroize` is true (or when the model is marked sensitive).
    pub fn clear_history(&mut self) {
        self.clear_history_with_zeroize(self.sensitive);
    }

    fn clear_history_with_zeroize(&mut self, zeroize: bool) {
        if zeroize {
            for snap in self.undo_stack.drain(..) {
                let _wipe = shellune_core::SecretString::new(snap.text);
            }
            for snap in self.redo_stack.drain(..) {
                let _wipe = shellune_core::SecretString::new(snap.text);
            }
        } else {
            self.undo_stack.clear();
            self.redo_stack.clear();
        }
        self.last_edit = None;
    }

    /// Replaces everything, with the caret at the end, resetting undo history.
    ///
    /// What the field does with line breaks is a property of the field, not of the text
    /// it holds, so a new value does not change it.
    pub fn set_text(&mut self, text: impl Into<String>) {
        let keeps_line_breaks = self.keeps_line_breaks;
        let sensitive = self.sensitive;
        if sensitive {
            self.zeroize_and_clear();
        }
        let revision = self.revision.wrapping_add(1);
        *self = Self::new(text);
        self.revision = revision;
        self.keeps_line_breaks = keeps_line_breaks;
        self.sensitive = sensitive;
    }

    /// Wipes the underlying text buffer and every Undo/Redo snapshot via
    /// [`shellune_core::SecretString`] and resets the selection, leaving no sensitive
    /// plaintext behind in memory (R4, R8).
    pub fn zeroize_and_clear(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        let _wipe = shellune_core::SecretString::new(std::mem::take(&mut self.text));
        self.clear_history_with_zeroize(true);
        self.selection = 0..0;
        self.reversed = false;
    }

    /// Whether there is an edit that can be undone.
    #[cfg(test)]
    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// Whether there is an undone edit that can be redone.
    #[cfg(test)]
    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Ends the current coalescing burst so the next edit creates its own undo frame.
    #[cfg(test)]
    pub fn break_undo_group(&mut self) {
        self.last_edit = None;
    }

    /// Undoes the most recent edit frame, restoring text and selection/caret.
    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop_back() else {
            return false;
        };
        let current = self.snapshot();
        if self.redo_stack.len() >= MAX_UNDO_FRAMES {
            let evicted = self.redo_stack.remove(0);
            if self.sensitive {
                let _wipe = shellune_core::SecretString::new(evicted.text);
            }
        }
        self.redo_stack.push(current);
        self.restore(prev);
        self.last_edit = None;
        true
    }

    /// Redoes the most recently undone edit frame, restoring text and selection/caret.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        let current = self.snapshot();
        if self.undo_stack.len() >= MAX_UNDO_FRAMES
            && let Some(evicted) = self.undo_stack.pop_front()
            && self.sensitive
        {
            let _wipe = shellune_core::SecretString::new(evicted.text);
        }
        self.undo_stack.push_back(current);
        self.restore(next);
        self.last_edit = None;
        true
    }

    fn snapshot(&self) -> UndoSnapshot {
        UndoSnapshot {
            text: self.text.clone(),
            selection: self.selection.clone(),
            reversed: self.reversed,
        }
    }

    fn restore(&mut self, snapshot: UndoSnapshot) {
        self.revision = self.revision.wrapping_add(1);
        self.text = snapshot.text;
        self.selection = snapshot.selection;
        self.reversed = snapshot.reversed;
    }

    fn record_undo(&mut self, kind: EditKind, now: Instant) {
        if self.sensitive {
            for snap in self.redo_stack.drain(..) {
                let _wipe = shellune_core::SecretString::new(snap.text);
            }
        } else {
            self.redo_stack.clear();
        }
        let coalesced = kind != EditKind::Boundary
            && !self.undo_stack.is_empty()
            && self
                .last_edit
                .is_some_and(|(prev_kind, prev_time, prev_caret)| {
                    prev_kind == kind
                        && prev_caret == self.caret()
                        && now.saturating_duration_since(prev_time) <= UNDO_COALESCE_WINDOW
                });
        if !coalesced {
            if self.undo_stack.len() >= MAX_UNDO_FRAMES
                && let Some(evicted) = self.undo_stack.pop_front()
                && self.sensitive
            {
                let _wipe = shellune_core::SecretString::new(evicted.text);
            }
            self.undo_stack.push_back(self.snapshot());
        }
    }

    fn apply_replace(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        kind: EditKind,
        now: Instant,
    ) {
        if range.is_empty() && replacement.is_empty() {
            return;
        }
        self.revision = self.revision.wrapping_add(1);
        self.record_undo(kind, now);
        self.text.replace_range(range.clone(), replacement);
        self.move_to(range.start + replacement.len());
        self.last_edit = if kind == EditKind::Boundary {
            None
        } else {
            Some((kind, now, self.caret()))
        };
    }

    #[cfg(test)]
    #[must_use]
    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    #[cfg(test)]
    #[must_use]
    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    /// Whether this field stores line breaks instead of flattening them.
    #[must_use]
    pub fn keeps_line_breaks(&self) -> bool {
        self.keeps_line_breaks
    }

    /// Sets whether line breaks are text or become spaces.
    pub fn set_keeps_line_breaks(&mut self, keeps: bool) {
        self.keeps_line_breaks = keeps;
    }

    /// Puts the caret at `offset`, dropping the selection.
    pub fn move_to(&mut self, offset: usize) {
        let offset = self.clamp(offset);
        self.selection = offset..offset;
        self.reversed = false;
    }

    /// Moves the caret to `offset` and keeps the other end of the selection where it is.
    pub fn select_to(&mut self, offset: usize) {
        let offset = self.clamp(offset);
        let anchor = if self.reversed {
            self.selection.end
        } else {
            self.selection.start
        };
        if offset < anchor {
            self.selection = offset..anchor;
            self.reversed = true;
        } else {
            self.selection = anchor..offset;
            self.reversed = false;
        }
    }

    pub fn select_all(&mut self) {
        self.selection = 0..self.text.len();
        self.reversed = false;
    }

    /// Selects the word around `offset`, or the run of spaces or punctuation there.
    pub fn select_word_at(&mut self, offset: usize) {
        let offset = self.clamp(offset);
        let class_at = |index: usize| self.text[index..].chars().next().map(char_class);
        // A double click just past the end of a word selects that word.
        let probe = if offset == self.text.len() || class_at(offset) == Some(CharClass::Space) {
            self.previous_char(offset)
        } else {
            offset
        };
        let Some(class) = class_at(probe) else {
            return;
        };
        let mut start = probe;
        while start > 0 {
            let before = self.previous_char(start);
            if class_at(before) != Some(class) {
                break;
            }
            start = before;
        }
        let mut end = probe;
        while end < self.text.len() && class_at(end) == Some(class) {
            end = self.next_char(end);
        }
        self.selection = start..end;
        self.reversed = false;
    }

    /// Moves left: to the start of a selection, or one character (or word) back.
    pub fn left(&mut self, by_word: bool, extend: bool) {
        if !extend && !self.selection.is_empty() {
            self.move_to(self.selection.start);
            return;
        }
        let target = if by_word {
            self.previous_word(self.caret())
        } else {
            self.previous_char(self.caret())
        };
        self.go(target, extend);
    }

    /// Moves right: to the end of a selection, or one character (or word) on.
    pub fn right(&mut self, by_word: bool, extend: bool) {
        if !extend && !self.selection.is_empty() {
            self.move_to(self.selection.end);
            return;
        }
        let target = if by_word {
            self.next_word(self.caret())
        } else {
            self.next_char(self.caret())
        };
        self.go(target, extend);
    }

    pub fn home(&mut self, extend: bool) {
        self.go(0, extend);
    }

    pub fn end(&mut self, extend: bool) {
        self.go(self.text.len(), extend);
    }

    /// Replaces the selection with `text`, leaving the caret after it.
    ///
    /// The field is one line, so line breaks in pasted text become spaces instead of
    /// being dropped silently: a path or a command copied with its newline still
    /// arrives whole. A field that keeps breaks keeps them, normalised to `\n`, so a
    /// body copied out of a script stays the block that was copied.
    pub fn insert(&mut self, text: &str) {
        self.insert_with_kind(text, None, Instant::now());
    }

    /// Replaces the selection with `text` as an explicit undo boundary (used for
    /// paste and bulk replacements so they never merge into adjacent typing).
    pub fn insert_boundary(&mut self, text: &str) {
        self.insert_with_kind(text, Some(EditKind::Boundary), Instant::now());
    }

    fn insert_with_kind(&mut self, text: &str, forced: Option<EditKind>, now: Instant) {
        let text = if self.keeps_line_breaks {
            kept_breaks(text)
        } else {
            single_line(text)
        };
        let range = self.selection.clone();
        let kind = forced.unwrap_or_else(|| {
            if !range.is_empty() || text.contains('\n') || text.chars().count() != 1 {
                EditKind::Boundary
            } else {
                EditKind::Insert
            }
        });
        self.apply_replace(range, &text, kind, now);
    }

    /// Deletes the selection, or the character (or word) before the caret.
    pub fn backspace(&mut self, by_word: bool) {
        let had_selection = !self.selection.is_empty();
        let range = if had_selection {
            self.selection.clone()
        } else {
            let start = if by_word {
                self.previous_word(self.caret())
            } else {
                self.previous_char(self.caret())
            };
            start..self.caret()
        };
        let kind = if had_selection || by_word {
            EditKind::Boundary
        } else {
            EditKind::Delete
        };
        self.apply_replace(range, "", kind, Instant::now());
    }

    /// Deletes the selection, or the character (or word) after the caret.
    pub fn delete(&mut self, by_word: bool) {
        let had_selection = !self.selection.is_empty();
        let range = if had_selection {
            self.selection.clone()
        } else {
            let end = if by_word {
                self.next_word(self.caret())
            } else {
                self.next_char(self.caret())
            };
            self.caret()..end
        };
        let kind = if had_selection || by_word {
            EditKind::Boundary
        } else {
            EditKind::Delete
        };
        self.apply_replace(range, "", kind, Instant::now());
    }

    /// Removes the selection and returns it, for cut.
    pub fn take_selection(&mut self) -> Option<String> {
        let taken = self.selected_text()?.to_owned();
        let range = self.selection.clone();
        self.apply_replace(range, "", EditKind::Boundary, Instant::now());
        Some(taken)
    }

    fn go(&mut self, offset: usize, extend: bool) {
        if extend {
            self.select_to(offset);
        } else {
            self.move_to(offset);
        }
    }

    fn clamp(&self, offset: usize) -> usize {
        let mut offset = offset.min(self.text.len());
        while !self.text.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    fn previous_char(&self, offset: usize) -> usize {
        self.text[..offset]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index)
    }

    fn next_char(&self, offset: usize) -> usize {
        self.text[offset..]
            .chars()
            .next()
            .map_or(offset, |character| offset + character.len_utf8())
    }

    /// The start of the word before `offset`, skipping the spaces in between.
    fn previous_word(&self, offset: usize) -> usize {
        let mut index = offset;
        while index > 0 && self.class_before(index) == Some(CharClass::Space) {
            index = self.previous_char(index);
        }
        let Some(class) = self.class_before(index) else {
            return index;
        };
        while index > 0 && self.class_before(index) == Some(class) {
            index = self.previous_char(index);
        }
        index
    }

    /// The end of the word after `offset`, skipping the spaces before it.
    fn next_word(&self, offset: usize) -> usize {
        let class_at = |index: usize| self.text[index..].chars().next().map(char_class);
        let mut index = offset;
        while class_at(index) == Some(CharClass::Space) {
            index = self.next_char(index);
        }
        let Some(class) = class_at(index) else {
            return index;
        };
        while class_at(index) == Some(class) {
            index = self.next_char(index);
        }
        index
    }

    fn class_before(&self, offset: usize) -> Option<CharClass> {
        self.text[..offset].chars().next_back().map(char_class)
    }
}

/// What a word is made of, for word moves and double clicks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharClass {
    Space,
    Word,
    Punctuation,
}

fn char_class(character: char) -> CharClass {
    if character.is_whitespace() {
        CharClass::Space
    } else if character.is_alphanumeric() || character == '_' {
        CharClass::Word
    } else {
        CharClass::Punctuation
    }
}

/// Text made fit for one line: every line break is a space.
fn single_line(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\r', '\n'], " ")
}

/// Text whose line breaks are kept, with every break written as `\n`.
fn kept_breaks(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// How long `text` is once drawn, counting a kept break as the marker that replaces it.
fn drawn_len(text: &str, keeps_line_breaks: bool) -> usize {
    if keeps_line_breaks {
        text.chars()
            .map(|character| {
                if character == '\n' {
                    BREAK.len()
                } else {
                    character.len_utf8()
                }
            })
            .sum()
    } else {
        text.len()
    }
}

/// The byte offset in `text` of a drawn position, for a field that shows breaks as
/// markers. A point inside the marker is the break it stands for.
fn text_offset_in_drawn(text: &str, keeps_line_breaks: bool, drawn: usize) -> usize {
    if !keeps_line_breaks {
        return drawn.min(text.len());
    }
    let mut width = 0;
    for (index, character) in text.char_indices() {
        let piece = if character == '\n' {
            BREAK.len()
        } else {
            character.len_utf8()
        };
        if drawn < width + piece {
            return index;
        }
        width += piece;
    }
    text.len()
}

// ---------------------------------------------------------------------------
// The view
// ---------------------------------------------------------------------------

/// One stop of a form's Tab ring: a text field, or another control that takes the
/// keyboard through its own focus handle (a choice of segments, a list of rows).
#[derive(Clone)]
pub enum TabStop {
    /// A text field of the form.
    Field(Entity<TextField>),
    /// Any other control, by the handle it tracks focus with.
    Control(FocusHandle),
}

impl TabStop {
    /// Whether this stop is `field`.
    #[must_use]
    pub fn is_field(&self, field: &Entity<TextField>) -> bool {
        matches!(self, Self::Field(entry) if entry == field)
    }

    /// Whether this stop is the control tracked by `handle`.
    #[must_use]
    pub fn is_control(&self, handle: &FocusHandle) -> bool {
        matches!(self, Self::Control(entry) if entry == handle)
    }

    fn handle(&self, app: &App) -> FocusHandle {
        match self {
            Self::Field(field) => field.read(app).focus_handle().clone(),
            Self::Control(handle) => handle.clone(),
        }
    }

    /// Moves the keyboard from the stop at `index` of `ring` to the next one, or the
    /// previous one for Shift+Tab, wrapping at both ends. Returns whether it moved.
    pub fn step(
        ring: &[TabStop],
        index: usize,
        shift: bool,
        window: &mut Window,
        app: &App,
    ) -> bool {
        let len = ring.len();
        if len < 2 || index >= len {
            return false;
        }
        let next = if shift {
            (index + len - 1) % len
        } else {
            (index + 1) % len
        };
        window.focus(&ring[next].handle(app));
        true
    }
}

/// A one-line text input.
pub struct TextField {
    /// Element id, unique per field, so interactivity and click handling work.
    id: SharedString,
    model: LineModel,
    /// What an input method is composing, shown at the caret until it commits.
    marked: Option<String>,
    placeholder: SharedString,
    focus: FocusHandle,
    /// Focus handle for the trailing password reveal toggle so Tab can reach it.
    reveal_focus: FocusHandle,
    submit: Option<SubmitHandler>,
    tab: Option<TabHandler>,
    /// Whether the line is drawn as bullets.
    ///
    /// A password or a passphrase is typed into a field like any other, but what is
    /// on screen must not be readable over a shoulder. The model keeps the real text:
    /// only the drawing changes, so the input method path stays exactly the same.
    masked: bool,
    /// Whether a masked field offers the button that shows its text.
    revealable: bool,
    /// Whether a masked field is showing its text for now.
    revealed: bool,
    /// Invalidates an older automatic-hide callback after every reveal/reset.
    reveal_generation: u64,
    /// Whether a non-empty field offers a trailing clear button.
    clearable: bool,
    /// Whether the field holds a path, and the system chooser can fill it.
    browse: Option<Browse>,
    /// A quiet icon before the text, such as the magnifier of a search field.
    leading: Option<Icon>,
    /// Whether the field is drawn without a box of its own, inside a frame the caller
    /// draws: the home page's search sits in [`crate::app::components::search_field`],
    /// which owns the edge, the focus ring and the magnifier.
    bare: bool,
    /// Whether Escape empties the field when it holds text (for search/filter boxes).
    clear_on_escape: bool,
    /// Whether Up/Down arrow keys are allowed to bubble to an enclosing list handler
    /// (for search fields inside a list that listens in bubble phase, such as Notes).
    /// Defaults to `false` so Settings and form inputs never let Up/Down jump focus (R8).
    bubbles_vertical_arrows: bool,
    /// Whether the last submission rejected this field's value.
    invalid: bool,
    /// Whether the left button is down after a press in the field: dragging selects.
    selecting: bool,
    /// How far the line is scrolled left so the caret stays in view.
    scroll: Pixels,
    /// Where the right-click menu is open, in window coordinates.
    menu: Option<Point<Pixels>>,
    /// The line as it was last drawn, to map the pointer to a character.
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
}

impl Drop for TextField {
    fn drop(&mut self) {
        if self.masked {
            self.model.zeroize_and_clear();
            if let Some(marked) = self.marked.take() {
                let _wipe = shellune_core::SecretString::new(marked);
            }
        }
    }
}

impl TextField {
    /// Replaces the placeholder, for a field whose language changed.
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

    /// Builds an empty field with a placeholder.
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self::with_text(placeholder, String::new(), cx)
    }

    /// Builds a field that already holds text, with the caret at the end.
    pub fn with_text(
        placeholder: impl Into<SharedString>,
        text: impl Into<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let id = SharedString::from(format!(
            "text-field.{}",
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        Self {
            id,
            model: LineModel::new(text),
            marked: None,
            placeholder: placeholder.into(),
            focus: cx.focus_handle(),
            reveal_focus: cx.focus_handle().tab_stop(true),
            submit: None,
            tab: None,
            masked: false,
            revealable: false,
            revealed: false,
            reveal_generation: 0,
            clearable: false,
            browse: None,
            leading: None,
            bare: false,
            clear_on_escape: false,
            bubbles_vertical_arrows: false,
            invalid: false,
            selecting: false,
            scroll: px(0.0),
            menu: None,
            last_layout: None,
            last_bounds: None,
        }
    }

    /// Replaces the text, and puts the caret at its end.
    ///
    /// A field that is reused for another attempt has to start from what that
    /// attempt needs, not from what was left in it.
    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        if self.masked {
            self.model.zeroize_and_clear();
        }
        self.model.set_text(text);
        self.marked = None;
        self.veil_when_empty();
        cx.notify();
    }

    /// Clears and zeroizes the field's text buffer, hiding any revealed secret (R4).
    pub fn zeroize_and_clear(&mut self, cx: &mut Context<Self>) {
        self.model.zeroize_and_clear();
        self.marked = None;
        self.revealed = false;
        self.reveal_generation = self.reveal_generation.wrapping_add(1);
        cx.notify();
    }

    /// Draws the line as bullets instead of characters.
    pub fn set_masked(&mut self, masked: bool, cx: &mut Context<Self>) {
        if self.masked != masked {
            self.reveal_generation = self.reveal_generation.wrapping_add(1);
            self.masked = masked;
            self.model.set_sensitive(masked);
            self.revealed = false;
            cx.notify();
        }
    }

    /// Controls whether Up/Down arrow keys bubble out of this field to an enclosing list.
    pub fn set_bubbles_vertical_arrows(&mut self, bubbles: bool) {
        self.bubbles_vertical_arrows = bubbles;
    }

    /// Offers a button that shows a masked field's text while the user wants it.
    pub fn set_revealable(&mut self, revealable: bool, cx: &mut Context<Self>) {
        if self.revealable != revealable {
            self.revealable = revealable;
            cx.notify();
        }
    }

    /// Shows or hides the secret, and starts a 30-second timer for this reveal only.
    pub fn toggle_reveal(&mut self, cx: &mut Context<Self>) {
        self.reveal_generation = self.reveal_generation.wrapping_add(1);
        self.revealed = !self.revealed;
        let generation = self.reveal_generation;
        if self.revealed {
            cx.spawn(async move |field, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(30))
                    .await;
                let _ = field.update(cx, |field, cx| {
                    if field.reveal_generation == generation && field.revealed {
                        field.revealed = false;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// Immediately masks the field and invalidates its outstanding reveal timer.
    pub fn reset_reveal(&mut self, cx: &mut Context<Self>) {
        self.reveal_generation = self.reveal_generation.wrapping_add(1);
        if self.revealed {
            self.revealed = false;
            cx.notify();
        }
    }

    /// Offers a trailing clear button whenever the field holds text.
    pub fn set_clearable(&mut self, clearable: bool, cx: &mut Context<Self>) {
        if self.clearable != clearable {
            self.clearable = clearable;
            self.clear_on_escape = clearable;
            cx.notify();
        }
    }

    /// Whether pressing Escape clears the field when it holds text.
    #[allow(dead_code)]
    pub fn set_clear_on_escape(&mut self, clear_on_escape: bool, cx: &mut Context<Self>) {
        if self.clear_on_escape != clear_on_escape {
            self.clear_on_escape = clear_on_escape;
            cx.notify();
        }
    }

    pub(crate) fn is_invalid(&self) -> bool {
        self.invalid
    }

    /// Marks whether this field's current value was rejected by validation.
    pub fn set_invalid(&mut self, invalid: bool, cx: &mut Context<Self>) {
        if self.invalid != invalid {
            self.invalid = invalid;
            cx.notify();
        }
    }

    /// Draws a quiet icon before the text, such as a search field's magnifier.
    pub fn set_leading_icon(&mut self, icon: Icon, cx: &mut Context<Self>) {
        self.leading = Some(icon);
        cx.notify();
    }

    /// Draws the field without its own box: no edge, no fill, no ring and no leading
    /// icon, so it can sit inside a frame the caller draws.
    pub fn set_bare(&mut self, bare: bool, cx: &mut Context<Self>) {
        if self.bare != bare {
            self.bare = bare;
            cx.notify();
        }
    }

    /// Makes the field a path field: a button at its end opens the system chooser, and
    /// the path picked replaces the text.
    pub fn set_browse(&mut self, browse: Browse, cx: &mut Context<Self>) {
        self.browse = Some(browse);
        cx.notify();
    }

    /// Lets the field hold line breaks, drawn as `\n` and inserted with Shift+Enter.
    ///
    /// The saved command body is the one field that needs this: a shortcut command can
    /// be a short block, and the text that is saved has to be the text that was typed.
    /// Enter still submits, so the dialog keeps its single keyboard path to save.
    pub fn set_keeps_line_breaks(&mut self, keeps: bool, cx: &mut Context<Self>) {
        if self.model.keeps_line_breaks() != keeps {
            self.model.set_keeps_line_breaks(keeps);
            cx.notify();
        }
    }

    /// Opens the system chooser through [`crate::app::file_prompt::choose_paths`];
    /// the path picked, if any, becomes the text.
    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.browse else {
            return;
        };
        let request = match kind {
            Browse::File => crate::app::file_prompt::PathRequest::FILE,
            Browse::Directory => crate::app::file_prompt::PathRequest::DIRECTORY,
        };
        let answer = crate::app::file_prompt::choose_paths(cx, request);
        let focus = self.focus.clone();
        cx.spawn_in(window, async move |this, cx| {
            // A cancelled chooser, or one the system could not open, changes nothing.
            let Ok(Some(paths)) = answer.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |field, window, cx| {
                field.marked = None;
                field.model.set_text(path.display().to_string());
                window.focus(&focus);
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether the text is shown while a masked field's eye is pressed, for the tests
    /// that check the eye really changes what is drawn.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn is_revealed(&self) -> bool {
        self.revealed
    }

    /// Whether the line is drawn as bullets.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn is_masked(&self) -> bool {
        self.masked
    }

    /// The current text.
    #[must_use]
    pub fn text(&self) -> &str {
        self.model.text()
    }

    pub(crate) fn revision(&self) -> u64 {
        self.model.revision
    }

    /// The focus handle the caller focuses to type here.
    #[must_use]
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// The password toggle is a tab stop only while it is visible.
    pub(crate) fn reveal_handle(&self) -> Option<&FocusHandle> {
        (self.masked && self.revealable && !self.model.text().is_empty())
            .then_some(&self.reveal_focus)
    }

    /// Includes this field in the window's tab order alongside ordinary buttons.
    pub(crate) fn set_tab_stop(&mut self, enabled: bool) {
        self.focus = self.focus.clone().tab_stop(enabled);
    }

    /// True while the input method is showing a candidate. A parent capturing
    /// keys must leave its Enter, arrow and Escape events to the input method.
    #[must_use]
    pub(crate) fn is_composing(&self) -> bool {
        self.marked.is_some()
    }

    /// Whether the field currently holds a non-empty text selection.
    #[must_use]
    pub fn has_selection(&self) -> bool {
        !self.model.selection().is_empty()
    }

    /// Called with the text when the user presses Enter.
    pub fn on_submit(&mut self, submit: impl Fn(String, &mut Window, &mut App) -> bool + 'static) {
        self.submit = Some(Box::new(submit));
    }

    /// Called when the user presses Tab (`false`) or Shift+Tab (`true`).
    pub fn on_tab(&mut self, tab: impl Fn(bool, &mut Window, &mut App) -> bool + 'static) {
        self.tab = Some(Box::new(tab));
    }

    /// Wires `Tab` and `Shift+Tab` to cycle focus across `fields` in visual order.
    pub fn wire_tab_ring(fields: &[Entity<Self>], cx: &mut App) {
        let len = fields.len();
        if len < 2 {
            return;
        }
        let ring: Vec<gpui::WeakEntity<Self>> = fields.iter().map(Entity::downgrade).collect();
        for (index, field) in fields.iter().enumerate() {
            let ring = ring.clone();
            field.update(cx, |text_field, _cx| {
                text_field.on_tab(move |shift, window, app| {
                    let next = if shift {
                        (index + len - 1) % len
                    } else {
                        (index + 1) % len
                    };
                    if let Some(target) = ring[next].upgrade() {
                        let handle = target.read(app).focus_handle().clone();
                        window.focus(&handle);
                        return true;
                    }
                    false
                });
            });
        }
    }

    /// Wires `Tab` and `Shift+Tab` across a form whose visible fields change dynamically.
    pub fn wire_dynamic_tab_ring(
        candidates: &[Entity<Self>],
        visible: impl Fn(&App) -> Vec<Entity<Self>> + Clone + 'static,
        cx: &mut App,
    ) {
        Self::wire_dynamic_tab_stops(
            candidates,
            move |app| visible(app).into_iter().map(TabStop::Field).collect(),
            cx,
        );
    }

    /// Wires `Tab` and `Shift+Tab` across a form whose visible stops change
    /// dynamically, where some stops are controls other than text fields.
    ///
    /// A control in the ring answers its own Tab with [`TabStop::step`] over the same
    /// list, so the walk is one ring whichever stop holds the keyboard.
    pub fn wire_dynamic_tab_stops(
        candidates: &[Entity<Self>],
        visible: impl Fn(&App) -> Vec<TabStop> + Clone + 'static,
        cx: &mut App,
    ) {
        for field in candidates {
            let current = field.downgrade();
            let visible = visible.clone();
            field.update(cx, |text_field, _cx| {
                text_field.on_tab(move |shift, window, app| {
                    let Some(me) = current.upgrade() else {
                        return false;
                    };
                    let active = visible(app);
                    let Some(index) = active.iter().position(|stop| stop.is_field(&me)) else {
                        return false;
                    };
                    TabStop::step(&active, index, shift, window, app)
                });
            });
        }
    }

    /// Whether the text is hidden on screen right now.
    fn hidden(&self) -> bool {
        self.masked && !self.revealed
    }

    fn edit(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut LineModel)) {
        change(&mut self.model);
        self.invalid = false;
        self.veil_when_empty();
        cx.notify();
    }

    /// A field that no longer holds anything is hidden again: the eye is not drawn on
    /// an empty field, and text typed after clearing must not reappear in the clear.
    /// Masked password fields also wipe undo/redo history on empty so cleared secrets
    /// never linger in memory (R8).
    fn veil_when_empty(&mut self) {
        if self.model.text().is_empty() {
            self.reveal_generation = self.reveal_generation.wrapping_add(1);
            self.revealed = false;
            if self.masked {
                self.model.clear_history();
            }
        }
    }

    /// Undoes the last edit in this field.
    pub fn undo(&mut self, cx: &mut Context<Self>) -> bool {
        self.marked = None;
        if self.model.undo() {
            self.invalid = false;
            self.veil_when_empty();
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Redoes the last undone edit in this field.
    pub fn redo(&mut self, cx: &mut Context<Self>) -> bool {
        self.marked = None;
        if self.model.redo() {
            self.invalid = false;
            self.veil_when_empty();
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Replace a draft as one editor operation, preserving Undo for intentional
    /// transformations such as shortening a tab name or restoring its default.
    pub fn replace_all(&mut self, text: &str, cx: &mut Context<Self>) {
        self.marked = None;
        self.edit(cx, |model| {
            model.select_all();
            model.insert_boundary(text);
        });
    }

    /// Selects the entire field contents.
    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.edit(cx, LineModel::select_all);
    }

    /// Moves the caret by one word (`forward == true` moves right, `false` moves left).
    pub fn move_word(&mut self, forward: bool, extend: bool, cx: &mut Context<Self>) {
        self.edit(cx, |model| {
            if forward {
                model.right(true, extend);
            } else {
                model.left(true, extend);
            }
        });
    }

    /// Deletes the active selection or the word preceding the caret.
    pub fn delete_word_backward(&mut self, cx: &mut Context<Self>) {
        self.edit(cx, |model| model.backspace(true));
    }

    /// Copies the selection; a hidden password is never put on the clipboard.
    fn copy(&mut self, cx: &mut Context<Self>) {
        if self.hidden() {
            return;
        }
        if let Some(text) = self.model.selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        }
    }

    fn cut(&mut self, cx: &mut Context<Self>) {
        if self.hidden() {
            return;
        }
        if let Some(text) = self.model.take_selection() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.veil_when_empty();
            cx.notify();
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.marked = None;
            self.edit(cx, |model| model.insert_boundary(&text));
        }
    }

    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // The platform owns a marked candidate until it commits or cancels.
        // A key used to choose the candidate must never also submit a form or
        // move the selection of the list behind its search field.
        if self.marked.is_some()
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
        // The command key is Ctrl on Windows and Linux; a word move is Option on macOS.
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
            // A field that keeps line breaks takes Shift+Enter as a break; Enter alone is
            // still the submit that saves what was typed.
            "enter" if shift && self.model.keeps_line_breaks() => {
                self.edit(cx, |model| model.insert("\n"));
            }
            "enter" => {
                let text = self.model.text().to_owned();
                let consumed = match &self.submit {
                    Some(submit) => submit(text, window, cx),
                    None => false,
                };
                if consumed {
                    self.model.set_text("");
                    cx.notify();
                }
            }
            "tab" if !modifiers.control && !modifiers.alt && !modifiers.platform => {
                if !shift && self.masked && self.revealable && !self.model.text().is_empty() {
                    window.focus(&self.reveal_focus);
                } else {
                    let consumed = match &self.tab {
                        Some(tab) => tab(shift, window, cx),
                        None => false,
                    };
                    if !consumed {
                        return;
                    }
                }
            }
            // Escape first drops a selection; in a search/filter box it clears non-empty
            // text; otherwise it bubbles so the enclosing dialog, menu or page can answer.
            "escape" if !self.model.selection().is_empty() => {
                let caret = self.model.caret();
                self.edit(cx, |model| model.move_to(caret));
            }
            "escape" if self.clear_on_escape && !self.model.text().is_empty() => {
                self.edit(cx, |model| model.set_text(""));
            }
            "escape" => return,
            "backspace" => self.edit(cx, |model| model.backspace(by_word)),
            "delete" if shift && !mac => self.cut(cx),
            "delete" => self.edit(cx, |model| model.delete(by_word)),
            "left" if mac && command => self.edit(cx, |model| model.home(shift)),
            "right" if mac && command => self.edit(cx, |model| model.end(shift)),
            "left" => self.edit(cx, |model| model.left(by_word, shift)),
            "right" => self.edit(cx, |model| model.right(by_word, shift)),
            "up" | "down" if !self.bubbles_vertical_arrows => {
                // Single-line inputs own vertical arrows so enclosing pages (such as
                // Settings category navigation) never hijack focus while editing (R8).
            }
            "home" => self.edit(cx, |model| model.home(shift)),
            "end" => self.edit(cx, |model| model.end(shift)),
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
                if self.hidden() {
                    // Consume copy on hidden/masked fields without touching the clipboard.
                } else if self.has_selection() {
                    self.copy(cx);
                } else {
                    // No selection in this field: allow bubble-phase Markdown partial-text copy.
                    return;
                }
            }
            "x" if command => self.cut(cx),
            "v" if command => self.paste(cx),
            "insert" if modifiers.control => self.copy(cx),
            "insert" if shift => self.paste(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    // -- Mapping between the text and the drawn line --------------------------------

    /// The line as drawn: the text or bullets, with the composition at the caret.
    ///
    /// A field that keeps line breaks draws each one as [`BREAK`], inside the same
    /// single line, so the break is visible where it is.
    fn display_text(&self) -> String {
        let caret = self.model.caret();
        let text = self.model.text();
        let mut shown = if self.hidden() {
            text[..caret].chars().map(|_| MASK).collect::<String>()
        } else {
            text[..caret].to_owned()
        };
        if let Some(marked) = &self.marked {
            shown.push_str(marked);
        }
        if self.hidden() {
            shown.extend(text[caret..].chars().map(|_| MASK));
        } else {
            shown.push_str(&text[caret..]);
        }
        if self.model.keeps_line_breaks() && !self.hidden() {
            return shown.replace('\n', BREAK);
        }
        shown
    }

    /// Where a text offset is in the drawn line.
    fn display_offset(&self, offset: usize) -> usize {
        let text = self.model.text();
        let offset = offset.min(text.len());
        let base = if self.hidden() {
            text[..offset].chars().count() * MASK.len_utf8()
        } else {
            drawn_len(&text[..offset], self.model.keeps_line_breaks())
        };
        match &self.marked {
            Some(marked) if offset >= self.model.caret() && !marked.is_empty() => {
                base + marked.len()
            }
            _ => base,
        }
    }

    /// The text offset of a position in the drawn line.
    fn text_offset(&self, display: usize) -> usize {
        let text = self.model.text();
        // The composition is not text yet: a point inside it is the caret.
        let caret_display = self.display_offset(self.model.caret());
        let marked = self.marked.as_ref().map_or(0, String::len);
        let display = if display >= caret_display.saturating_sub(marked) && display < caret_display
        {
            return self.model.caret();
        } else if display >= caret_display {
            display - marked
        } else {
            display
        };
        if self.hidden() {
            let characters = display / MASK.len_utf8();
            text.char_indices()
                .nth(characters)
                .map_or(text.len(), |(index, _)| index)
        } else {
            text_offset_in_drawn(text, self.model.keeps_line_breaks(), display)
        }
    }

    /// The text offset under a pointer position, from the last drawn line.
    fn offset_for_point(&self, position: Point<Pixels>) -> usize {
        let (Some(layout), Some(bounds)) = (self.last_layout.as_ref(), self.last_bounds) else {
            return self.model.text().len();
        };
        if self.model.text().is_empty() {
            return 0;
        }
        let x = position.x - bounds.left() + self.scroll;
        self.text_offset(layout.closest_index_for_x(x))
    }

    // -- Pointer --------------------------------------------------------------------

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus);
        self.menu = None;
        let offset = self.offset_for_point(event.position);
        match event.click_count {
            2 => self.model.select_word_at(offset),
            count if count >= 3 => self.model.select_all(),
            _ if event.modifiers.shift => self.model.select_to(offset),
            _ => self.model.move_to(offset),
        }
        self.selecting = event.click_count < 2;
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.selecting && event.pressed_button == Some(MouseButton::Left) {
            let offset = self.offset_for_point(event.position);
            if offset != self.model.caret() {
                self.model.select_to(offset);
                cx.notify();
            }
        }
    }

    fn on_mouse_up(&mut self, _event: &MouseUpEvent, _cx: &mut Context<Self>) {
        self.selecting = false;
    }

    fn open_menu(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus);
        // A right click outside the selection moves the caret there first, as other
        // text boxes do; inside it, the selection is what the menu acts on.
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

    /// The right-click menu: cut, copy, paste and select all.
    fn menu(&self, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let position = self.menu?;
        // The window's zoom, like every other control: a field's words, placeholder
        // included, grow with the text around it (T4 review P3).
        let metrics = theme::metrics();
        let strings = Locale::current().strings();
        let viewport = window.viewport_size();
        let has_selection = !self.model.selection().is_empty();
        let can_copy = has_selection && !self.hidden();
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

        // The shared menu card and entries: a field's menu is the same object as the
        // terminal's and the tab's (R6).
        let item = |label: &'static str, shortcut: String, enabled: bool, id: &'static str| {
            components::menu_entry(label, id, None, enabled, false, metrics).child(
                components::menu_shortcut(SharedString::from(shortcut), metrics),
            )
        };
        let menu = components::menu_card("field.menu", metrics)
            .min_w(metrics.scale(FIELD_MENU_MIN_WIDTH))
            .child(
                item(strings.field_cut, key("X"), can_copy, "field.menu.cut").when(
                    can_copy,
                    |item| {
                        item.on_click(cx.listener(|this, _event, _window, cx| {
                            this.cut(cx);
                            this.close_menu(cx);
                        }))
                    },
                ),
            )
            .child(
                item(strings.field_copy, key("C"), can_copy, "field.menu.copy").when(
                    can_copy,
                    |item| {
                        item.on_click(cx.listener(|this, _event, _window, cx| {
                            this.copy(cx);
                            this.close_menu(cx);
                        }))
                    },
                ),
            )
            .child(
                item(strings.field_paste, key("V"), can_paste, "field.menu.paste").when(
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
                    "field.menu.select_all",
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
                                .id("field.menu.backdrop")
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
                                        .child(components::menu_enter(menu, "field.menu.enter")),
                                ),
                        ),
                ),
            )
            .with_priority(3),
        )
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The window's zoom, like every other control: a field's words, placeholder
        // included, grow with the text around it (T4 review P3).
        let metrics = theme::metrics();
        let focused = self.focus.is_focused(window);
        let accent = theme::swatch(palette::ACCENT);
        let strings = Locale::current().strings();
        // The eye is offered only when there is something to show: an empty field
        // would toggle a flag nobody can see, and a saved password is never read back
        // into the field, so its eye would be a promise the field cannot keep.
        let reveal = self.reveal_handle().is_some();
        let revealed = self.revealed;
        let clear = self.clearable && !self.model.text().is_empty() && self.marked.is_none();
        let trailing = clear || reveal || self.browse.is_some();
        let bare = self.bare;
        let invalid = self.invalid;
        let danger = theme::swatch(palette::DANGER);
        let search = !bare && self.leading.is_some();
        let state = components::field_state(focused, invalid);
        let inset = spacing::SNUG - spacing::HALF;

        div()
            .id(self.id.clone())
            .relative()
            .flex()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .flex_1()
            .min_w_0()
            .when(bare, |field| field.h_full())
            // A search box draws the surface `components::search_field` draws, so the two
            // kinds look the same wherever they stand.
            .when(search, |field| {
                components::field_surface(
                    field
                        .h(metrics.control_height())
                        .pl(components::field_inset(state, metrics.scale(inset))),
                    state,
                    metrics,
                )
                // A rejected search that has the keyboard still glows, in the colour of
                // the rejection.
                .when(focused && invalid, |field| {
                    field.shadow(components::focus_glow(palette::DANGER))
                })
            })
            .when(!bare && !search, |field| {
                let field = field
                    .h(metrics.control_height())
                    .pl(metrics.scale(inset))
                    .rounded(px(radius::MEDIUM))
                    .bg(theme::swatch(palette::CANVAS));
                if invalid {
                    field.border_2().border_color(danger)
                } else {
                    field.border_1().border_color(if focused {
                        accent
                    } else {
                        theme::swatch(palette::BORDER_STRONG)
                    })
                }
            })
            .pr({
                let end = metrics.scale(if trailing || bare {
                    spacing::HAIRLINE
                } else {
                    inset
                });
                if search {
                    components::field_inset(state, end)
                } else {
                    end
                }
            })
            // A soft ring outside the border marks the field that has the keyboard,
            // so it reads at a glance without the border alone carrying it.
            .when(focused && !bare && !search, |field| {
                let halo = if invalid { danger } else { accent };
                field.shadow(vec![BoxShadow {
                    color: theme::faded(halo, 0.22).into(),
                    offset: point(px(0.0), px(0.0)),
                    blur_radius: px(0.0),
                    spread_radius: px(FOCUS_HALO),
                }])
            })
            .when(!focused && !invalid && !bare && !search, |field| {
                let hover = theme::swatch(palette::TEXT_MUTED);
                field.hover(move |style| style.border_color(hover))
            })
            .text_size(metrics.label_size())
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .track_focus(&self.focus)
            .when(self.is_composing(), |field| field.key_context(IME_CONTEXT))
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
                cx.listener(|this, event: &MouseUpEvent, _window, cx| {
                    this.on_mouse_up(event, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _window, cx| {
                    this.on_mouse_up(event, cx);
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_key(event, window, cx);
            }))
            .children(self.leading.filter(|_| !bare).map(|icon| {
                icons::icon(
                    icon,
                    metrics.small_icon_size(),
                    theme::swatch(palette::TEXT_MUTED),
                )
                .flex_none()
                .mr(metrics.scale(spacing::HALF))
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(LineElement { field: cx.entity() }),
            )
            .when(clear, |field| {
                let hover = theme::swatch(palette::SURFACE_HOVER);
                let hover_text = theme::swatch(palette::TEXT_PRIMARY);
                field.child(
                    div()
                        .id("field.clear")
                        .debug_selector(|| "field.clear".to_owned())
                        .group("field-clear")
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(metrics.hit_target())
                        .rounded(metrics.radius_small())
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .tooltip(crate::app::components::tooltip(
                            crate::app::copy::ux().field_clear,
                        ))
                        .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.marked = None;
                            this.model.set_text("");
                            this.scroll = px(0.0);
                            window.focus(&this.focus);
                            cx.notify();
                        }))
                        .child(
                            icons::icon(
                                Icon::Close,
                                metrics.small_icon_size(),
                                theme::swatch(palette::TEXT_MUTED),
                            )
                            .group_hover("field-clear", move |style| style.text_color(hover_text)),
                        ),
                )
            })
            .when(reveal, |field| {
                let hover = theme::swatch(palette::SURFACE_HOVER);
                let hover_text = theme::swatch(palette::TEXT_PRIMARY);
                let reveal_focused = self.reveal_focus.is_focused(window);
                field.child(
                    div()
                        .id("field.reveal")
                        .debug_selector(|| "field.reveal".to_owned())
                        .group("field-reveal")
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(metrics.hit_target())
                        .rounded(metrics.radius_small())
                        .when(reveal_focused, |btn| btn.border_1().border_color(accent))
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .track_focus(&self.reveal_focus)
                        .tooltip(crate::app::components::tooltip(if revealed {
                            strings.field_conceal
                        } else {
                            strings.field_reveal
                        }))
                        // The toggle happens on the press itself, not on a click
                        // synthesized from the release: a press whose release never
                        // reaches the button (a tiny drag, or an ancestor taking it)
                        // still has to show the password. Stopping the press here also
                        // keeps the field under it from moving its caret, and restores
                        // keyboard focus to the field so typing can continue right away.
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.toggle_reveal(cx);
                                window.focus(&this.focus);
                                cx.notify();
                            }),
                        )
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                            let modifiers = &event.keystroke.modifiers;
                            if modifiers.control || modifiers.alt || modifiers.platform {
                                return;
                            }
                            match event.keystroke.key.as_str() {
                                "enter" | "space" => {
                                    this.toggle_reveal(cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                                "tab" if modifiers.shift => {
                                    window.focus(&this.focus);
                                    cx.stop_propagation();
                                }
                                "tab" => {
                                    if let Some(tab) = &this.tab
                                        && tab(false, window, cx)
                                    {
                                        cx.stop_propagation();
                                    }
                                }
                                _ => {}
                            }
                        }))
                        .child(
                            icons::icon(
                                if revealed { Icon::EyeOff } else { Icon::Eye },
                                metrics.small_icon_size(),
                                theme::swatch(palette::TEXT_MUTED),
                            )
                            .group_hover("field-reveal", move |style| style.text_color(hover_text)),
                        ),
                )
            })
            .when_some(self.browse, |field, kind| {
                let hover = theme::swatch(palette::SURFACE_HOVER);
                let hover_text = theme::swatch(palette::TEXT_PRIMARY);
                field.child(
                    div()
                        .id("field.browse")
                        .debug_selector(|| "field.browse".to_owned())
                        .group("field-browse")
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(metrics.hit_target())
                        .rounded(metrics.radius_small())
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .tooltip(crate::app::components::tooltip(strings.field_browse))
                        .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.browse(window, cx);
                        }))
                        .child(
                            icons::icon(
                                match kind {
                                    Browse::File => Icon::FolderOpen,
                                    Browse::Directory => Icon::Folder,
                                },
                                metrics.small_icon_size(),
                                theme::swatch(palette::TEXT_MUTED),
                            )
                            .group_hover("field-browse", move |style| style.text_color(hover_text)),
                        ),
                )
            })
            .children(self.menu(window, cx))
    }
}

// ---------------------------------------------------------------------------
// Drawing the line
// ---------------------------------------------------------------------------

/// The text, the selection and the caret, drawn from the field's model.
struct LineElement {
    field: Entity<TextField>,
}

struct LinePrepaint {
    line: ShapedLine,
    origin: Point<Pixels>,
    selection: Option<PaintQuad>,
    caret: Option<PaintQuad>,
}

impl IntoElement for LineElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for LineElement {
    type RequestLayoutState = ();
    type PrepaintState = LinePrepaint;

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
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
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
        let field = self.field.read(cx);
        let style = window.text_style();
        let empty = field.model.text().is_empty() && field.marked.is_none();
        let (shown, color) = if empty {
            (
                field.placeholder.to_string(),
                theme::swatch(palette::TEXT_PLACEHOLDER).into(),
            )
        } else {
            (field.display_text(), style.color)
        };
        let run = TextRun {
            len: shown.len(),
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        // The composition is underlined, so it reads as not yet typed.
        let runs = match &field.marked {
            Some(marked) if !empty && !marked.is_empty() => {
                let start = field.display_offset(field.model.caret()) - marked.len();
                let end = start + marked.len();
                [
                    TextRun {
                        len: start,
                        ..run.clone()
                    },
                    TextRun {
                        len: end - start,
                        underline: Some(UnderlineStyle {
                            color: Some(run.color),
                            thickness: px(COMPOSITION_UNDERLINE),
                            wavy: false,
                        }),
                        ..run.clone()
                    },
                    TextRun {
                        len: shown.len() - end,
                        ..run
                    },
                ]
                .into_iter()
                .filter(|run| run.len > 0)
                .collect::<Vec<_>>()
            }
            _ => vec![run],
        };
        let font_size = style.font_size.to_pixels(window.rem_size());
        let mut runs = runs;
        let shown = SharedString::from(shown);
        // A placeholder wider than the field ends in an ellipsis rather than a cut
        // letter (R1); typed text scrolls instead, so the caret can reach all of it.
        let shown = if empty {
            cx.text_system()
                .line_wrapper(style.font(), font_size)
                .truncate_line(shown, bounds.size.width, "…", &mut runs)
        } else {
            shown
        };
        let line = window
            .text_system()
            .shape_line(shown, font_size, &runs, None);

        let caret_x = if empty {
            px(0.0)
        } else {
            line.x_for_index(field.display_offset(field.model.caret()))
        };
        // Keep the caret inside the visible width, scrolling no further than needed,
        // and never past the end of the text.
        let width = bounds.size.width;
        let focused = field.focus.is_focused(window);
        let mut scroll = field.scroll;
        if caret_x - scroll > width - px(CARET_WIDTH) {
            scroll = caret_x - width + px(CARET_WIDTH);
        }
        if caret_x < scroll {
            scroll = caret_x;
        }
        let overflow = (line.width + px(CARET_WIDTH) - width).max(px(0.0));
        // A saved address or command should show its beginning at rest. Keep selections
        // and editing positions intact so refocusing still reveals the original caret.
        scroll = if focused || field.has_selection() || field.selecting || field.marked.is_some() {
            scroll.min(overflow).max(px(0.0))
        } else {
            px(0.0)
        };

        let origin = point(bounds.left() - scroll, bounds.top());
        let selection_range = field.model.selection();
        // A field without the keyboard keeps its selection, dimmed, so the field that
        // has the keyboard is the one whose selection stands out.
        let selection_alpha = if focused { 0.32 } else { 0.14 };
        let selection = (!empty && !selection_range.is_empty()).then(|| {
            let start = line.x_for_index(field.display_offset(selection_range.start));
            let end = line.x_for_index(field.display_offset(selection_range.end));
            fill(
                Bounds::from_corners(
                    point(origin.x + start, bounds.top() + px(CARET_INSET)),
                    point(origin.x + end, bounds.bottom() - px(CARET_INSET)),
                ),
                theme::faded(theme::swatch(palette::ACCENT), selection_alpha),
            )
        });
        let caret = (focused && selection.is_none()).then(|| {
            fill(
                Bounds::new(
                    point(origin.x + caret_x, bounds.top() + px(CARET_INSET)),
                    size(px(CARET_WIDTH), bounds.size.height - px(CARET_INSET * 2.0)),
                ),
                theme::swatch(palette::ACCENT),
            )
        });
        self.field.update(cx, |field, _cx| field.scroll = scroll);
        LinePrepaint {
            line,
            origin,
            selection,
            caret,
        }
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
        let focus = self.field.read(cx).focus.clone();
        window.handle_input(
            &focus,
            ElementInputHandler::new(bounds, self.field.clone()),
            cx,
        );
        let line_height = window.line_height();
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            if let Some(selection) = prepaint.selection.take() {
                window.paint_quad(selection);
            }
            let _ = prepaint
                .line
                .paint(prepaint.origin, line_height, window, cx);
            if let Some(caret) = prepaint.caret.take() {
                window.paint_quad(caret);
            }
        });
        let line = prepaint.line.clone();
        self.field.update(cx, |field, _cx| {
            field.last_layout = Some(line);
            field.last_bounds = Some(bounds);
        });
    }
}

// ---------------------------------------------------------------------------
// Input methods
// ---------------------------------------------------------------------------

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The byte offset of a UTF-16 offset in `text`.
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

impl EntityInputHandler for TextField {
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
        // A composition was never inserted, so committing it only inserts the final
        // text once. An explicit range outside a composition (an input method
        // correcting earlier text) replaces exactly that range.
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
        // The composition is shown at the caret but is only added to the text when the
        // input method commits it; a selection it replaces goes as it starts.
        if !self.model.selection().is_empty() {
            self.model.insert("");
        }
        self.marked = if new_text.is_empty() {
            None
        } else {
            Some(new_text.to_owned())
        };
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // The candidate window opens under the caret, not under the whole field.
        let Some(layout) = self.last_layout.as_ref() else {
            return Some(element_bounds);
        };
        let text = self.model.text();
        let start = self.display_offset(offset_from_utf16(text, range_utf16.start));
        let x = element_bounds.left() - self.scroll + layout.x_for_index(start);
        Some(Bounds::from_corners(
            point(x, element_bounds.top()),
            point(x + px(components::HAIRLINE_WIDTH), element_bounds.bottom()),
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
    fn typing_replaces_the_selection() {
        let mut model = LineModel::new("hello world");
        model.select_word_at(8);
        assert_eq!(model.selected_text(), Some("world"));
        model.insert("there");
        assert_eq!(model.text(), "hello there");
        assert_eq!(model.caret(), "hello there".len());
    }

    #[test]
    fn shift_arrows_extend_from_the_caret_and_shrink_back() {
        let mut model = LineModel::new("abcd");
        model.home(false);
        model.right(false, true);
        model.right(false, true);
        assert_eq!(model.selected_text(), Some("ab"));
        model.left(false, true);
        assert_eq!(model.selected_text(), Some("a"));
        model.left(false, true);
        model.left(false, true);
        assert_eq!(model.selection(), 0..0, "the caret cannot pass the start");
        model.end(true);
        assert_eq!(model.selected_text(), Some("abcd"));
    }

    #[test]
    fn a_leftward_selection_keeps_the_caret_at_its_start() {
        let mut model = LineModel::new("abcd");
        model.left(false, true);
        model.left(false, true);
        assert_eq!(model.selected_text(), Some("cd"));
        assert_eq!(model.caret(), 2);
        // An arrow without Shift collapses to the side it points at.
        model.left(false, false);
        assert_eq!(model.selection(), 2..2);
    }

    #[test]
    fn word_moves_skip_spaces_and_stop_at_punctuation() {
        let mut model = LineModel::new("cd /srv/app  && ls");
        model.left(true, false);
        assert_eq!(model.caret(), "cd /srv/app  && ".len());
        model.left(true, false);
        assert_eq!(model.caret(), "cd /srv/app  ".len(), "&& is its own word");
        model.left(true, false);
        assert_eq!(model.caret(), "cd /srv/".len());
        model.home(false);
        model.right(true, false);
        assert_eq!(model.caret(), 2);
    }

    #[test]
    fn word_deletes_remove_one_word() {
        let mut model = LineModel::new("ssh deploy@web");
        model.backspace(true);
        assert_eq!(model.text(), "ssh deploy@");
        model.home(false);
        model.delete(true);
        assert_eq!(model.text(), " deploy@");
    }

    #[test]
    fn a_double_click_selects_the_word_under_it_or_just_before_it() {
        let mut model = LineModel::new("root@10.0.0.5");
        model.select_word_at(1);
        assert_eq!(model.selected_text(), Some("root"));
        model.select_word_at("root@10.0.0.5".len());
        assert_eq!(model.selected_text(), Some("5"));
    }

    #[test]
    fn pasted_line_breaks_become_spaces() {
        let mut model = LineModel::new("");
        model.insert("cd /srv\r\nls -la\n");
        assert_eq!(model.text(), "cd /srv ls -la ");
    }

    #[test]
    fn a_field_that_keeps_line_breaks_stores_them_as_bare_breaks() {
        let mut model = LineModel::new("");
        model.set_keeps_line_breaks(true);
        model.insert("cd /srv\r\nls -la\r\n");
        assert_eq!(
            model.text(),
            "cd /srv\nls -la\n",
            "a copied block stays a block, with the platform's breaks normalised"
        );
        model.insert("\n");
        assert_eq!(
            model.text(),
            "cd /srv\nls -la\n\n",
            "Shift+Enter adds a break"
        );
        // A new value keeps the field's rule: what it does with breaks is its own.
        model.set_text("one\ntwo");
        assert!(model.keeps_line_breaks());
        assert_eq!(model.text(), "one\ntwo");
        model.set_keeps_line_breaks(false);
        model.insert("\n");
        assert_eq!(
            model.text(),
            "one\ntwo ",
            "a field that does not keep breaks still flattens them"
        );
    }

    #[test]
    fn a_kept_break_is_drawn_as_its_marker_and_mapped_back() {
        // The three characters of "a\nb" are drawn as the four of "a\\nb".
        let text = "a\nb";
        assert_eq!(drawn_len(text, true), 4);
        assert_eq!(drawn_len(text, false), 3);
        assert_eq!(text_offset_in_drawn(text, true, 0), 0, "before the a");
        assert_eq!(text_offset_in_drawn(text, true, 1), 1, "on the break");
        assert_eq!(
            text_offset_in_drawn(text, true, 2),
            1,
            "inside the marker is the break it stands for"
        );
        assert_eq!(text_offset_in_drawn(text, true, 3), 2, "on the b");
        assert_eq!(
            text_offset_in_drawn(text, true, 99),
            text.len(),
            "past the end is the end"
        );
        assert_eq!(text_offset_in_drawn(text, false, 99), text.len());
    }

    #[test]
    fn cut_takes_exactly_the_selection() {
        let mut model = LineModel::new("abcdef");
        model.move_to(1);
        model.select_to(4);
        assert_eq!(model.take_selection().as_deref(), Some("bcd"));
        assert_eq!(model.text(), "aef");
        assert_eq!(model.caret(), 1);
        assert_eq!(
            model.take_selection(),
            None,
            "nothing selected, nothing taken"
        );
    }

    #[test]
    fn edits_stay_on_character_boundaries() {
        let mut model = LineModel::new("你好世界");
        model.left(false, false);
        assert_eq!(model.caret(), "你好世".len());
        model.backspace(false);
        assert_eq!(model.text(), "你好界");
        model.move_to(1);
        assert_eq!(
            model.caret(),
            0,
            "an offset inside a character is clamped to its start"
        );
        model.select_word_at(0);
        assert_eq!(model.selected_text(), Some("你好界"));
    }

    /// A field of a fixed width, for the placeholder tests, drawn at a zoom the
    /// way the window sets it before every draw.
    struct Holder {
        width: f32,
        zoom: theme::Zoom,
        field: Entity<TextField>,
    }

    impl Render for Holder {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            theme::set_zoom(self.zoom);
            div().flex().w(px(self.width)).child(self.field.clone())
        }
    }

    /// The placeholder as it was shaped in a field `width` wide at `zoom`: its words
    /// and how wide they were drawn.
    fn shaped_placeholder(
        cx: &mut gpui::TestAppContext,
        width: f32,
        zoom: theme::Zoom,
        words: &'static str,
    ) -> (String, Pixels) {
        let (view, cx) = cx.add_window_view(move |_window, cx| Holder {
            width,
            zoom,
            field: cx.new(|cx| TextField::new(words, cx)),
        });
        cx.run_until_parked();
        let shaped = cx.read(|cx| {
            view.read(cx)
                .field
                .read(cx)
                .last_layout
                .as_ref()
                .map(|line| (line.text.to_string(), line.width))
                .expect("the field is drawn")
        });
        theme::set_zoom(theme::Zoom::default());
        shaped
    }

    /// The placeholder as it was shaped in a field `width` wide.
    fn drawn_placeholder(cx: &mut gpui::TestAppContext, width: f32, words: &'static str) -> String {
        shaped_placeholder(cx, width, theme::Zoom::default(), words).0
    }

    #[gpui::test]
    fn a_saved_address_shows_the_server_until_the_field_has_focus(cx: &mut gpui::TestAppContext) {
        let url = "https://files.example.com/team/storage/accounts/webdav/projects/";
        let (view, cx) = cx.add_window_view(move |_, cx| Holder {
            width: 240.0,
            zoom: theme::Zoom::Regular,
            field: cx.new(|cx| TextField::with_text("", url.to_owned(), cx)),
        });
        cx.run_until_parked();
        let field = cx.read(|app| view.read(app).field.clone());
        assert_eq!(cx.read(|app| field.read(app).scroll), px(0.0));
        for _ in 0..2 {
            cx.update(|window, app| window.focus(field.read(app).focus_handle()));
            cx.run_until_parked();
            assert!(cx.read(|app| field.read(app).scroll) > px(0.0));
            cx.update(|window, _| window.blur());
            cx.run_until_parked();
            cx.read(|app| {
                let field = field.read(app);
                assert_eq!(field.text(), url);
                assert_eq!(field.model.caret(), url.len());
                assert_eq!(field.scroll, px(0.0));
            });
        }
    }

    #[gpui::test]
    fn a_search_box_keeps_its_content_in_place_when_its_ring_is_drawn(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(move |_, cx| Holder {
            width: 240.0,
            zoom: theme::Zoom::Regular,
            field: cx.new(|cx| {
                let mut field = TextField::with_text("", "build".to_owned(), cx);
                field.set_leading_icon(Icon::Search, cx);
                field.set_clearable(true, cx);
                field
            }),
        });
        cx.run_until_parked();
        let field = cx.read(|app| view.read(app).field.clone());
        let resting = cx.debug_bounds("field.clear").expect("the clear button");
        cx.update(|window, app| window.focus(field.read(app).focus_handle()));
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("field.clear"), Some(resting), "focused");
        field.update(cx, |field, cx| field.set_invalid(true, cx));
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("field.clear"), Some(resting), "rejected");
    }

    #[gpui::test]
    fn a_placeholder_grows_with_the_window_zoom(cx: &mut gpui::TestAppContext) {
        let (regular_words, regular) =
            shaped_placeholder(cx, 1200.0, theme::Zoom::Regular, "Search");
        let (compact_words, compact) =
            shaped_placeholder(cx, 1200.0, theme::Zoom::Compact, "Search");
        assert_eq!(regular_words, "Search");
        assert_eq!(compact_words, regular_words);
        let ratio = compact / regular;
        assert!(
            (0.8..0.99).contains(&ratio),
            "compact to regular width: {ratio}"
        );
    }

    #[gpui::test]
    fn a_placeholder_wider_than_its_field_ends_in_an_ellipsis(cx: &mut gpui::TestAppContext) {
        // A search box narrower than its hint drew "Search hosts or u" (R1).
        let words = "Search hosts or user@host:port";
        let shown = drawn_placeholder(cx, 140.0, words);
        let kept = shown
            .strip_suffix('…')
            .unwrap_or_else(|| panic!("{shown:?} has no ellipsis"));
        assert!(!kept.is_empty() && words.starts_with(kept), "{shown:?}");
    }

    #[gpui::test]
    fn a_placeholder_that_fits_is_drawn_whole(cx: &mut gpui::TestAppContext) {
        assert_eq!(drawn_placeholder(cx, 600.0, "Search"), "Search");
    }

    #[test]
    fn utf16_offsets_map_to_bytes() {
        assert_eq!(offset_from_utf16("a你b", 2), "a你".len());
        assert_eq!(offset_from_utf16("a😀b", 3), "a😀".len());
        assert_eq!(offset_from_utf16("ab", 9), 2);
    }

    #[gpui::test]
    fn masked_field_allows_copy_and_cut_only_when_revealed(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_window, cx| {
            let field = cx.new(|cx| {
                let mut f = TextField::with_text("Password", "secret123", cx);
                f.set_masked(true, cx);
                f.set_revealable(true, cx);
                f
            });
            Holder {
                width: 300.0,
                zoom: theme::Zoom::default(),
                field,
            }
        });
        cx.run_until_parked();

        // While hidden, copy and cut are refused.
        cx.update(|_window, app| {
            let field = view.read(app).field.clone();
            field.update(app, |f, cx| {
                f.model.select_all();
                f.copy(cx);
                f.cut(cx);
            });
            assert_eq!(app.read_from_clipboard(), None);
            assert_eq!(field.read(app).text(), "secret123");
        });

        // Click field.reveal to show plaintext; focus returns to the input field.
        let bounds = cx
            .debug_bounds("field.reveal")
            .expect("reveal button is drawn");
        cx.simulate_mouse_down(bounds.center(), MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();

        cx.update(|window, app| {
            let field = view.read(app).field.clone();
            assert!(field.read(app).is_revealed());
            assert!(
                field.read(app).focus_handle().is_focused(window),
                "clicking field.reveal restores focus to the text field"
            );
            field.update(app, |f, cx| {
                f.model.select_all();
                f.copy(cx);
            });
            assert_eq!(
                app.read_from_clipboard().and_then(|item| item.text()),
                Some("secret123".to_owned())
            );
            field.update(app, |f, cx| {
                f.cut(cx);
            });
            assert_eq!(field.read(app).text(), "");
            assert!(
                !field.read(app).is_revealed(),
                "empty field re-veils after cut"
            );
        });
    }

    #[gpui::test]
    fn reveal_hides_after_thirty_seconds_and_old_timers_cannot_hide_a_new_reveal(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_window, cx| {
            let field = cx.new(|cx| {
                let mut field = TextField::with_text("Password", "secret", cx);
                field.set_masked(true, cx);
                field.set_revealable(true, cx);
                field
            });
            Holder {
                width: 300.0,
                zoom: theme::Zoom::default(),
                field,
            }
        });
        cx.run_until_parked();
        let revealed = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_window, app| view.read(app).field.read(app).is_revealed())
        };
        cx.update(|_window, app| {
            view.read(app)
                .field
                .clone()
                .update(app, |field, cx| field.toggle_reveal(cx));
        });
        assert!(revealed(cx));
        cx.executor().advance_clock(Duration::from_secs(15));
        cx.run_until_parked();
        cx.update(|_window, app| {
            view.read(app)
                .field
                .clone()
                .update(app, |field, cx| field.toggle_reveal(cx));
        });
        assert!(!revealed(cx), "manual Hide is immediate");
        cx.update(|_window, app| {
            view.read(app)
                .field
                .clone()
                .update(app, |field, cx| field.toggle_reveal(cx));
        });
        cx.executor().advance_clock(Duration::from_secs(15));
        cx.run_until_parked();
        assert!(revealed(cx), "the first reveal's timer is stale");
        cx.executor().advance_clock(Duration::from_secs(15));
        cx.run_until_parked();
        assert!(!revealed(cx), "the second reveal expires at 30 seconds");

        cx.update(|_window, app| {
            view.read(app).field.clone().update(app, |field, cx| {
                field.toggle_reveal(cx);
                field.set_text("changed", cx);
            });
        });
        assert!(
            revealed(cx),
            "editing a non-empty field does not hide it early"
        );
        cx.executor().advance_clock(Duration::from_secs(30));
        cx.run_until_parked();
        assert!(!revealed(cx), "editing must not cancel the reveal timer");

        cx.update(|_window, app| {
            view.read(app).field.clone().update(app, |field, cx| {
                field.toggle_reveal(cx);
                field.set_text("", cx);
                field.set_text("next", cx);
            });
        });
        assert!(!revealed(cx), "clearing immediately masks and invalidates");
        cx.executor().advance_clock(Duration::from_secs(30));
        cx.run_until_parked();
        assert!(!revealed(cx));
    }

    #[gpui::test]
    fn reveal_button_is_reachable_by_tab_and_toggled_by_keyboard(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_window, cx| {
            let field = cx.new(|cx| {
                let mut f = TextField::with_text("Password", "pass", cx);
                f.set_masked(true, cx);
                f.set_revealable(true, cx);
                f
            });
            Holder {
                width: 300.0,
                zoom: theme::Zoom::default(),
                field,
            }
        });
        cx.run_until_parked();

        cx.update(|window, app| {
            let focus = view.read(app).field.read(app).focus_handle().clone();
            window.focus(&focus);
        });
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        cx.update(|window, app| {
            let field = view.read(app).field.read(app);
            assert!(
                field.reveal_focus.is_focused(window),
                "Tab from non-empty revealable field focuses field.reveal"
            );
        });

        cx.simulate_keystrokes("space");
        cx.run_until_parked();
        cx.update(|_window, app| {
            assert!(view.read(app).field.read(app).is_revealed());
        });

        cx.simulate_keystrokes("shift-tab");
        cx.run_until_parked();
        cx.update(|window, app| {
            let field = view.read(app).field.read(app);
            assert!(
                field.focus_handle().is_focused(window),
                "Shift+Tab from field.reveal returns to the input"
            );
        });
    }

    #[test]
    fn t5_line_model_undo_redo_coalescing_boundaries_and_bound() {
        let mut model = LineModel::new("");
        assert!(!model.can_undo());
        assert!(!model.can_redo());

        // Contiguous single-character typing within 500ms coalesces into one undo frame.
        model.insert("h");
        model.insert("i");
        assert_eq!(model.text(), "hi");
        assert_eq!(model.undo_len(), 1);

        // Paste (`insert_boundary`) creates a distinct boundary.
        model.insert_boundary(" world");
        assert_eq!(model.text(), "hi world");
        assert_eq!(model.undo_len(), 2);

        // Selecting and cutting creates another boundary and restores selection on undo.
        model.move_to(3);
        model.select_to(8);
        assert_eq!(model.take_selection().as_deref(), Some("world"));
        assert_eq!(model.text(), "hi ");
        assert_eq!(model.undo_len(), 3);

        assert!(model.undo());
        assert_eq!(model.text(), "hi world");
        assert_eq!(model.selection(), 3..8);
        assert!(model.can_redo());
        assert_eq!(model.redo_len(), 1);

        assert!(model.undo());
        assert_eq!(model.text(), "hi");
        assert_eq!(model.caret(), 2);

        assert!(model.undo());
        assert_eq!(model.text(), "");
        assert!(!model.can_undo());

        // Redo replays forward in order.
        assert!(model.redo());
        assert_eq!(model.text(), "hi");
        assert!(model.redo());
        assert_eq!(model.text(), "hi world");

        // A new edit clears redo history.
        model.break_undo_group();
        model.insert("!");
        assert!(!model.can_redo());
        assert_eq!(model.redo_len(), 0);

        // History length is strictly bounded by MAX_UNDO_FRAMES (200).
        for i in 0..(MAX_UNDO_FRAMES + 50) {
            model.break_undo_group();
            model.insert(&format!("-{i}"));
        }
        assert_eq!(model.undo_len(), MAX_UNDO_FRAMES);
    }

    #[test]
    fn t5_masked_line_model_zeroizes_undo_history_on_clear_and_empty() {
        let mut model = LineModel::new("");
        model.set_sensitive(true);
        model.insert_boundary("s3cr3t");
        model.insert_boundary("-pass");
        assert!(model.can_undo());
        assert!(model.undo());
        assert!(model.can_redo());

        model.zeroize_and_clear();
        assert_eq!(model.text(), "");
        assert!(!model.can_undo());
        assert!(!model.can_redo());
        assert_eq!(model.undo_len(), 0);
        assert_eq!(model.redo_len(), 0);
    }
}
