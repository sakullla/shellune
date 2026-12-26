//! The terminal core: grid, parser, colours, selection, scrollback (R2, R8).
//!
//! One instance owns the state for one terminal, whether the bytes come from a
//! local PTY or, later, a remote SSH channel. It knows nothing about windows: it
//! turns bytes into grid state and grid state into a snapshot a view can draw.
//! That separation is what lets the parser, colours, cursor placement, selection
//! and scrollback be tested without a display.
//!
//! Three rules hold here:
//!
//! * bytes in, effects out — a parser can ask the application to write something
//!   back (a device-attribute reply), and that request is returned rather than
//!   silently dropped, because otherwise an application waiting for the reply
//!   appears to hang;
//! * the display offset never changes what input means — scrolling moves the
//!   viewport, it does not replay or rewrite anything;
//! * a snapshot is a faithful picture of the grid: hidden cells stay hidden, wide
//!   characters occupy two columns, and a selection is reported per cell.

mod history_scan;
pub use history_scan::{HistoryCursor, HistoryPattern, SearchAnchor, SearchLine};

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hasher};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionRange, SelectionType};
use alacritty_terminal::term::cell::{Flags, LineLength};
use alacritty_terminal::term::color::COUNT as COLOR_COUNT;
use alacritty_terminal::term::{Config, Term, TermMode, point_to_viewport, viewport_to_point};
use alacritty_terminal::vte::ansi::{
    CursorShape, CursorStyle, NamedColor, Processor, Rgb, StdSyncHandler,
};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use shellune_core::TerminalMode;
use smol_str::SmolStr;

use crate::blocks::{
    BlockBook, BlockFilter, CommandBlock, CommandBlockId, CommandBlockMeta, GridAnchor,
    HistoryCompletionBounds, IntegrationEvent, IntegrationSplitter, OutputTail, RerunCheck,
    Segment, WorkingDirectory,
};
use crate::highlight::CompiledCustomRules;
use crate::metrics::GridSize;
use crate::palette;

/// Lines of history kept above the screen by default.
pub const DEFAULT_SCROLLBACK: usize = 10_000;

/// Smallest user-configured scrollback line limit.
pub const MIN_SCROLLBACK: usize = 1_000;

/// Largest scrollback line limit allowed to keep terminal memory bounded.
pub const MAX_SCROLLBACK: usize = 100_000;

/// Brings a user-configured scrollback line limit into `MIN_SCROLLBACK..=MAX_SCROLLBACK`.
#[must_use]
pub const fn sanitize_scrollback(lines: usize) -> usize {
    if lines < MIN_SCROLLBACK {
        MIN_SCROLLBACK
    } else if lines > MAX_SCROLLBACK {
        MAX_SCROLLBACK
    } else {
        lines
    }
}

/// Parses a persisted cursor shape preference (`"block"`, `"beam"`, `"underline"`).
///
/// Unrecognized values fall back to [`CursorShape::Block`].
#[must_use]
pub fn parse_cursor_shape(name: &str) -> CursorShape {
    let trimmed = name.trim();
    if trimmed.eq_ignore_ascii_case("beam") {
        CursorShape::Beam
    } else if trimmed.eq_ignore_ascii_case("underline") {
        CursorShape::Underline
    } else {
        CursorShape::Block
    }
}

/// Something the terminal needs the application to do after parsing bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalEffects {
    /// Bytes the terminal wants written back to the session.
    ///
    /// Device attribute queries and window size reports arrive here; dropping them
    /// leaves a program that asked for an answer waiting forever.
    pub writes: Vec<u8>,
    /// The window title the program set or reset during this chunk, if it did.
    ///
    /// Only the last change of the chunk is kept, because each one replaces the
    /// previous. The text is the program's own and untrusted: a caller sanitises it
    /// before showing it anywhere.
    pub title: Option<TitleUpdate>,
    /// Text the program asked to place on the clipboard (OSC 52).
    pub clipboard: Option<String>,
    /// Whether the program rang the bell.
    pub bell: bool,
    /// How many command blocks ended because the shell said so, during this chunk.
    ///
    /// Only an explicit `D` marker in the shell integration counts: a prompt that
    /// arrived without one, a process that exited, or a block closed by an
    /// integration failure is not a reported end. The count is all that crosses this
    /// boundary — no command line and no output — so a caller that marks a background
    /// tab cannot repeat what ran (R7).
    pub commands_finished: usize,
    /// The working directory the shell last stated with OSC 7 during this chunk (R15).
    ///
    /// It is the shell's own report and nothing guessed from output: a chunk that
    /// printed a path without an OSC 7 leaves this empty. Only the last report of the
    /// chunk is kept, because each one replaces the previous state of the same shell.
    pub directory: Option<String>,
    /// Desktop notifications the program asked for with OSC 9 / OSC 777 (R2).
    ///
    /// Unlike the counts above these carry text, so they are kept apart from the
    /// tab marks (which must never repeat what ran) and only reach the system
    /// notification path, which the user can switch off.
    pub notices: Vec<crate::blocks::ProgramNotice>,
    /// A command that ran at least the long-command threshold ended in this chunk
    /// (R2). Only set when a threshold was given with
    /// [`TerminalCore::set_long_command_threshold`].
    pub finished_command: Option<FinishedCommand>,
}

/// How a program changed its window title (OSC 0/2, CSI 22/23 t, RIS).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TitleUpdate {
    /// The program named the window. Never empty: an empty title is a [`Reset`].
    ///
    /// [`Reset`]: TitleUpdate::Reset
    Set(String),
    /// The program took its title back, so the window goes back to its own name.
    Reset,
}

impl TitleUpdate {
    /// The title the program set, or `None` when it reset it.
    #[must_use]
    pub fn as_set(&self) -> Option<&str> {
        match self {
            Self::Set(title) => Some(title),
            Self::Reset => None,
        }
    }
}

/// A command the shell reported as ended after running for a long time (R2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinishedCommand {
    /// The command line, cut to [`MAX_FINISHED_COMMAND`] characters.
    pub command: String,
    /// How it ended, as the shell reported it.
    pub status: crate::blocks::BlockStatus,
    /// From output start to the end marker.
    pub duration: std::time::Duration,
}

/// Longest command text a finished-command notice carries, in characters.
pub const MAX_FINISHED_COMMAND: usize = 256;

impl TerminalEffects {
    /// Whether nothing was requested.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.writes.is_empty()
            && self.title.is_none()
            && self.clipboard.is_none()
            && !self.bell
            && self.commands_finished == 0
            && self.notices.is_empty()
            && self.finished_command.is_none()
    }

    /// Whether a background event happened that a tab may mark, without any of its text.
    #[must_use]
    pub fn has_background_notice(&self) -> bool {
        self.bell || self.commands_finished > 0
    }
}

/// The default palette exactly as one terminal window shows it.
///
/// Colour queries are answered from this snapshot rather than by asking the window
/// at parse time: a query can arrive before the first frame, and two panes drawn in
/// different schemes must still answer for themselves. Entries 0-255 are the indexed
/// palette; entries 256, 257 and 258 are foreground, background and cursor, matching
/// the indices the escape parser reports for OSC 10, 11 and 12.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownPalette {
    colors: [Rgb; 259],
}

impl Default for ShownPalette {
    fn default() -> Self {
        let mut colors = [Rgb::default(); 259];
        for (index, color) in colors.iter_mut().take(256).enumerate() {
            *color = palette::indexed(index as u8);
        }
        use alacritty_terminal::vte::ansi::NamedColor;
        colors[NamedColor::Foreground as usize] = palette::FOREGROUND;
        colors[NamedColor::Background as usize] = palette::BACKGROUND;
        colors[NamedColor::Cursor as usize] = palette::CURSOR;
        Self { colors }
    }
}

impl ShownPalette {
    /// Builds a shown palette from explicit foreground, background, cursor, and
    /// 16 ANSI colours while keeping the standard xterm 16-255 indexed colours.
    #[must_use]
    pub fn from_theme(foreground: Rgb, background: Rgb, cursor: Rgb, ansi: [Rgb; 16]) -> Self {
        let mut colors = [Rgb::default(); 259];
        colors[..16].copy_from_slice(&ansi);
        for (index, color) in colors.iter_mut().enumerate().take(256).skip(16) {
            *color = palette::indexed(index as u8);
        }
        colors[NamedColor::Foreground as usize] = foreground;
        colors[NamedColor::Background as usize] = background;
        colors[NamedColor::Cursor as usize] = cursor;
        Self { colors }
    }

    /// The default palette with every entry passed through `map`.
    ///
    /// This is how a light terminal carries the app's light mapping into the core:
    /// the snapshot is concrete before any program can ask, and setting a colour is
    /// independent of whatever palette another window or a later frame is using.
    #[must_use]
    pub fn mapped(mut map: impl FnMut(Rgb) -> Rgb) -> Self {
        let mut palette = Self::default();
        for color in &mut palette.colors {
            *color = map(*color);
        }
        palette
    }

    /// The shown colour of one queryable slot.
    #[must_use]
    pub fn color(&self, index: usize) -> Option<Rgb> {
        self.colors.get(index).copied()
    }

    /// Default foreground colour carried by this palette.
    #[must_use]
    pub fn foreground(&self) -> Rgb {
        self.colors[NamedColor::Foreground as usize]
    }

    /// Default background colour carried by this palette.
    #[must_use]
    pub fn background(&self) -> Rgb {
        self.colors[NamedColor::Background as usize]
    }

    /// Default cursor colour carried by this palette.
    #[must_use]
    pub fn cursor(&self) -> Rgb {
        self.colors[NamedColor::Cursor as usize]
    }

    /// The 16 ANSI palette slots (`0..16`).
    #[must_use]
    pub fn ansi(&self) -> &[Rgb; 16] {
        self.colors[..16]
            .try_into()
            .expect("shown palette always carries 16 ANSI slots")
    }

    /// Maps a colour resolved from the default dark palette into this palette,
    /// leaving explicit TrueColor and xterm 16-255 colours unchanged.
    #[must_use]
    pub fn map_default_color(&self, color: Rgb) -> Rgb {
        if color == palette::FOREGROUND {
            return self.foreground();
        }
        if color == palette::BACKGROUND {
            return self.background();
        }
        if color == palette::CURSOR {
            return self.cursor();
        }
        if let Some(index) = palette::ANSI.iter().position(|entry| *entry == color) {
            return self.colors[index];
        }
        for index in 0..8 {
            if color == palette::dim(palette::ANSI[index]) {
                return palette::dim(self.colors[index]);
            }
        }
        color
    }
}

/// A colour query (OSC 4, 10, 11 or 12) a program asked during one chunk.
///
/// The answer is written in place, among the chunk's other replies: a program that
/// sends OSC 11 and then a device-attributes query uses the second answer to know the
/// first will never come, so the order the questions were asked in is kept.
struct ColorQuery {
    /// Where in the chunk's replies the answer goes.
    offset: usize,
    /// The palette slot asked about: 0-255, or 256+ for the named colours.
    index: usize,
    /// Turns the colour into the escape sequence the program expects.
    format: Arc<dyn Fn(Rgb) -> String + Send + Sync>,
}

#[derive(Default)]
struct SinkState {
    effects: TerminalEffects,
    queries: Vec<ColorQuery>,
    /// What `CSI 14 t` reports (R10).
    text_area: TextArea,
}

/// The grid and cell size a text-area size query is answered from (R10).
#[derive(Clone, Copy, Debug, Default)]
struct TextArea {
    rows: usize,
    cols: usize,
    /// One cell, in the pixels images are measured in.
    cell: (f32, f32),
}

impl TextArea {
    /// `CSI 4 ; height ; width t`: the text area in pixels.
    fn report(self) -> String {
        let height = (self.rows as f32 * self.cell.1).round() as u32;
        let width = (self.cols as f32 * self.cell.0).round() as u32;
        format!("\x1b[4;{height};{width}t")
    }
}

/// Event sink that records what the terminal asked for.
#[derive(Clone, Default)]
struct EffectSink {
    state: Arc<Mutex<SinkState>>,
}

impl EffectSink {
    /// Drops a title change reported so far, and nothing else.
    fn forget_title(&self) {
        let mut state = self.state.lock().expect("the effect sink is not poisoned");
        state.effects.title = None;
    }

    fn take_effects(&self) -> (TerminalEffects, Vec<ColorQuery>) {
        let mut state = self.state.lock().expect("the effect sink is not poisoned");
        (
            std::mem::take(&mut state.effects),
            std::mem::take(&mut state.queries),
        )
    }
}

impl EventListener for EffectSink {
    fn send_event(&self, event: Event) {
        let mut state = self.state.lock().expect("the effect sink is not poisoned");
        match event {
            Event::PtyWrite(text) => state.effects.writes.extend_from_slice(text.as_bytes()),
            Event::Title(title) => state.effects.title = Some(TitleUpdate::Set(title)),
            Event::ResetTitle => state.effects.title = Some(TitleUpdate::Reset),
            Event::ClipboardStore(_, text) => state.effects.clipboard = Some(text),
            Event::Bell => state.effects.bell = true,
            // `CSI 14 t`: answered in place from the size the core keeps here, so a
            // program that sizes an image by it gets the area it is drawn in (R10).
            Event::TextAreaSizeRequest(_) => {
                let report = state.text_area.report();
                state.effects.writes.extend_from_slice(report.as_bytes());
            }
            // Answered once the chunk is parsed, from the colours really on screen;
            // a program left without an answer guesses a dark background (R8).
            Event::ColorRequest(index, format) => {
                let offset = state.effects.writes.len();
                state.queries.push(ColorQuery {
                    offset,
                    index,
                    format,
                });
            }
            // Everything else is either a hint for the windowing layer (cursor
            // blinking, mouse shape) or an exit notice the PTY supervisor reports
            // with a real exit status, which is more accurate than this event.
            _ => {}
        }
    }
}

/// Visual attributes of one cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CellAttributes {
    /// Bold.
    pub bold: bool,
    /// Dim.
    pub dim: bool,
    /// Italic.
    pub italic: bool,
    /// Underlined.
    pub underline: bool,
    /// Struck through.
    pub strikethrough: bool,
}

/// One drawn cell.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderedCell {
    /// The character, with any combining characters appended.
    pub text: SmolStr,
    /// Resolved foreground.
    pub foreground: Rgb,
    /// Resolved background.
    pub background: Rgb,
    /// Bold, dim, italic, underline, strike.
    pub attributes: CellAttributes,
    /// Whether the cell is part of the current selection.
    pub selected: bool,
    /// Columns the cell occupies: 2 for a wide character, 1 otherwise.
    ///
    /// The row deliberately contains no entry for the trailing spacer of a wide
    /// character, so a renderer must use this width to keep the columns aligned.
    pub width: usize,
}

/// One drawn row of cells.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RenderedRow {
    /// Cells from left to right.
    pub cells: Vec<RenderedCell>,
    /// OSC 8 hyperlinks a program attached to cells of this row, left to right (R1).
    ///
    /// Kept per row as column spans rather than on every cell: most rows carry none,
    /// and a span is what both hovering and opening need.
    pub links: Vec<RowLink>,
}

/// Total decoded image memory one terminal keeps, in bytes (R4). Past it the
/// oldest images are dropped first.
pub const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// Most images one terminal keeps, however small (R4). Each costs work on every
/// read, so a flood of tiny images is bounded too; past it the oldest go first.
pub const MAX_IMAGES: usize = 256;

/// What a clearing sequence takes away (R4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageClear {
    /// ED 2: the screen.
    Screen,
    /// ED 3: the history.
    History,
    /// RIS: everything, on both screens.
    Reset,
}

/// The clearing sequences in `bytes`, each with the screen it was sent to,
/// following the alternate-screen switches in between.
fn screen_clears(bytes: &[u8], mut alternate: bool) -> Vec<(bool, ImageClear)> {
    const ENTER: [&[u8]; 3] = [b"\x1b[?1049h", b"\x1b[?1047h", b"\x1b[?47h"];
    const LEAVE: [&[u8]; 3] = [b"\x1b[?1049l", b"\x1b[?1047l", b"\x1b[?47l"];
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(offset) = bytes[at..].iter().position(|byte| *byte == 0x1b) {
        let rest = &bytes[at + offset..];
        if ENTER.iter().any(|seq| rest.starts_with(seq)) {
            alternate = true;
        } else if LEAVE.iter().any(|seq| rest.starts_with(seq)) {
            alternate = false;
        } else if rest.starts_with(b"\x1b[2J") {
            found.push((alternate, ImageClear::Screen));
        } else if rest.starts_with(b"\x1b[3J") {
            found.push((alternate, ImageClear::History));
        } else if rest.starts_with(b"\x1bc") {
            found.push((alternate, ImageClear::Reset));
        }
        at += offset + 1;
    }
    found
}

/// An image on screen, for the view to draw (R4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisibleImage {
    /// Stable for the image's life, so a renderer can keep what it made of it.
    pub id: u64,
    /// Viewport row of the image's top edge. Negative when the top has scrolled
    /// above the viewport and only the lower part shows.
    pub row: i32,
    /// Grid column of its left edge.
    pub column: usize,
    /// The pixels.
    pub image: Arc<crate::sixel::SixelImage>,
    /// The size to draw it at, in the pixels a cell is measured in. A Sixel image
    /// and a Kitty image placed without `c`/`r` are drawn at their own size; a Kitty
    /// image placed over a number of cells is scaled to them (R10).
    pub display_size: (u32, u32),
    /// Where inside its first cell the image starts, in pixels (Kitty `X`/`Y`).
    pub cell_offset: (u32, u32),
    /// Drawn under the text when negative, over it otherwise (Kitty `z`). Images
    /// with a larger value are drawn over those with a smaller one.
    pub z_index: i32,
}

/// An image a program placed on the grid (R4).
#[derive(Debug)]
struct PlacedImage {
    id: u64,
    /// Stable line of the image's top row; see [`TerminalCore::stable_line`].
    stable: i64,
    column: usize,
    /// Rows it covered when it was placed.
    rows: usize,
    image: Arc<crate::sixel::SixelImage>,
    /// Placed on the alternate screen, which it is shown on and dies with.
    alternate: bool,
    /// The text of each covered row when it was placed: a row that changes means
    /// text was written over the image, which then goes, as in other terminals.
    /// Empty for a Kitty image, which shares its cells with text by design.
    covered: Vec<u64>,
    /// Columns it covers.
    cols: usize,
    /// See [`VisibleImage::display_size`].
    display: (u32, u32),
    /// See [`VisibleImage::cell_offset`].
    offset: (u32, u32),
    /// See [`VisibleImage::z_index`].
    z: i32,
    /// The Kitty image id and placement id, for a Kitty placement (R10).
    kitty: Option<(u32, u32)>,
}

#[cfg(test)]
impl PlacedImage {
    fn bytes(&self) -> usize {
        self.image.rgba.len()
    }
}

fn text_hash(text: &str) -> u64 {
    let mut hash = DefaultHasher::new();
    hash.write(text.trim_end().as_bytes());
    hash.finish()
}

/// A run of cells on one row that a program linked with OSC 8 (R1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowLink {
    /// Grid column span `[start..end)` covered by the link on this row.
    pub columns: Range<usize>,
    /// The link's identity: its OSC 8 `id`, or one the parser gave it.
    ///
    /// Two spans with the same identity and target are the same link, even on
    /// different rows, so a link wrapped over two lines is hovered as one.
    pub id: Arc<str>,
    /// The target exactly as the program stated it.
    pub uri: Arc<str>,
}

/// Where a link under the pointer came from (R1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    /// Text that looks like an `http(s)://` address.
    Text,
    /// A link the program attached to the cells with OSC 8.
    Osc8,
}

/// Where the cursor is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderedCursor {
    /// Row from the top of the visible grid.
    pub row: usize,
    /// Column from the left.
    pub column: usize,
    /// Shape the program asked for.
    pub shape: CursorShape,
}

/// One line of real scrollback that contains a search query.
///
/// The line index is the grid's own index, including negative history lines, and
/// `text` is that line with its trailing line break removed. A line that holds the
/// query twice is two matches, so the number a find bar shows is the number of
/// places a person can step through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryMatch {
    /// Grid line. Negative values are above the live screen.
    pub line: i32,
    /// Byte index of the query inside [`HistoryMatch::text`].
    pub column: usize,
    /// Length of this match in bytes, so repeated matches in one line stay apart.
    pub length: usize,
    /// The line as the grid stores it.
    pub text: String,
}

/// A non-empty scrollback match used for navigation and painting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryPosition {
    /// Grid line, negative above the live screen.
    pub line: i32,
    /// Byte offset within the line.
    pub column: usize,
    /// Length in UTF-8 bytes.
    pub length: usize,
}

/// Bounded plain-text tail sampled from the terminal scrollback and screen (R6, R8).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundedTerminalText {
    /// Captured plain-text lines joined by `\n`, bounded by the requested line and byte caps.
    pub text: String,
    /// Number of lines included in [`Self::text`].
    pub lines_returned: usize,
    /// Total logical lines available in the terminal buffer (excluding trailing blank rows).
    pub total_lines: usize,
    /// Whether any lines or bytes were omitted to stay within the requested caps.
    pub truncated: bool,
}

/// A grid row that still names the same content after lines scroll into history.
///
/// `stable` is `history_size + line + lines_dropped`, the same quantity a command
/// block stores. A raw line number is not that quantity: while the viewport is
/// parked in history, new output moves every existing row further up the grid.
/// Once the scrollback is full, that move no longer changes `history_size`;
/// `lines_dropped` counts the rows rotated out instead, so the sum still names
/// the same row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineAnchor {
    stable: i64,
    /// Byte column of a search hit. A viewport row leaves this at zero.
    column: usize,
    /// The resize epoch the anchor was taken in. While it is still current,
    /// `stable` is read as it is; after a resize that moved rows, the anchor is
    /// read through its logical line instead (see [`LineTable`]).
    epoch: u64,
    /// The logical line the row belongs to, named as the terminal names it.
    line: LineKey,
    /// The row's first cell, counted from the line's first cell, so a row
    /// inside a re-wrapped line still finds its cells.
    cell: usize,
}

/// A logical line as anchors name it: the epoch it was first named in and the
/// stable line it started on in that epoch.
///
/// Within one epoch a line's start does not move: output only scrolls rows,
/// which keeps their stable lines, and a line only grows at its end. The start
/// of a line whose first rows rotated out is still its old row, below the
/// oldest kept one ([`TerminalCore::top_start`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct LineKey {
    epoch: u64,
    start: i64,
}

/// Where a logical line of the primary grid at the last resize is now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TrackedLine {
    /// Stable line of the row that holds cell `skip` of the line at column 0:
    /// the line's first row at the last resize. Rows rotated out since may
    /// leave it below the oldest kept row.
    first: i64,
    /// Rows the line took at the last resize.
    rows: i64,
    /// Width of those rows.
    cols: usize,
    /// Cells at the start of the line that left the scrollback before or in a
    /// resize; the rows from `first` hold the line from this cell on.
    skip: usize,
}

/// Every logical line of the primary grid at the last resize, by the key its
/// anchors hold.
///
/// The table is rebuilt at each resize from the lines of the grid before it:
/// each line keeps the key it already had, or is named by the epoch that ends
/// and its start then, and is carried to the line it became after the resize.
/// Lines the resize did not keep are dropped, so the table holds at most one
/// entry per line of the grid after the resize, and so never more than the
/// rows the grid keeps. A line written after the last resize
/// has no entry: its anchors are still in the current epoch and read their
/// stable line as it is.
#[derive(Debug, Default)]
struct LineTable {
    lines: HashMap<LineKey, TrackedLine>,
    /// The key of the line whose `first` row this is.
    by_first: HashMap<i64, LineKey>,
}

impl LineTable {
    /// The key and the first cell of row `stable` of the line starting at
    /// `start`: an entry when the line was there at the last resize, otherwise
    /// a key of the current epoch at `cols` columns.
    fn name(&self, start: i64, stable: i64, epoch: u64, cols: usize) -> (LineKey, usize) {
        let rows_in = |from: i64| usize::try_from(stable - from).unwrap_or(0);
        if let Some(&key) = self.by_first.get(&start)
            && let Some(line) = self.lines.get(&key)
        {
            return (key, line.skip + rows_in(line.first) * line.cols.max(1));
        }
        (LineKey { epoch, start }, rows_in(start) * cols.max(1))
    }

    fn insert(&mut self, key: LineKey, line: TrackedLine) {
        self.by_first.insert(line.first, key);
        self.lines.insert(key, line);
    }
}

/// The matched lines of one resize: the index before, the index after and the
/// cells the resize cut from the start of the line before.
type LineMatch = (usize, usize, usize);

/// Where the rows of the primary grid went in one resize.
///
/// A new width re-wraps logical lines, so rows move by different amounts and one
/// offset cannot keep every anchor on its text. The lines are matched by their
/// text from the bottom up and every kept row is mapped to its new place. The
/// runs cover every stable line: the first and last stretch to the ends of the
/// range, so rows above or below every matched line still move by the distance
/// of their neighbour.
#[derive(Debug)]
struct Reflow {
    /// Matched rows, sorted by `old` (and so by `new`).
    runs: Vec<ReflowRun>,
}

/// Rows `old..old + old_rows` became rows `new..new + new_rows` (stable lines).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReflowRun {
    old: i64,
    old_rows: i64,
    new: i64,
    new_rows: i64,
    /// `None` when the rows move one for one and keep their columns; otherwise
    /// one logical line whose cells were re-wrapped from `.0` to `.1` columns.
    wrap: Option<(usize, usize)>,
    /// Cells at the start of a re-wrapped line that left the scrollback: the new
    /// rows hold the line from this cell on. Zero for a run that holds it whole.
    skip: usize,
}

/// The ends of the stable-line range a [`Reflow`] covers, far from any real row
/// and far from overflow.
const REFLOW_TOP: i64 = i64::MIN / 4;
const REFLOW_BOTTOM: i64 = i64::MAX / 4;

impl ReflowRun {
    fn shift(old: i64, new: i64, rows: i64) -> Self {
        Self {
            old,
            old_rows: rows,
            new,
            new_rows: rows,
            wrap: None,
            skip: 0,
        }
    }

    fn old_end(self) -> i64 {
        self.old + self.old_rows
    }

    fn new_end(self) -> i64 {
        self.new + self.new_rows
    }

    /// How far a row-for-row run moves its rows.
    fn delta(self) -> i64 {
        self.new - self.old
    }

    /// Where the cell at `offset` rows into the run and `column` lands.
    ///
    /// A cell among the `skip` cells that left the scrollback lands on the row
    /// above the run, which is above the oldest row kept.
    fn forward(self, offset: i64, column: usize) -> (i64, usize) {
        let Some((old_cols, new_cols)) = self.wrap else {
            return (self.new + offset, column);
        };
        let cell = line_cell(offset, column, old_cols);
        let Some(cell) = cell.checked_sub(self.skip) else {
            return (self.new - 1, 0);
        };
        let (row, column) = rewrap(cell, new_cols, self.new_rows);
        (self.new + row, column)
    }
}

/// The cell of a logical line `offset` rows into it at `cols` columns.
fn line_cell(offset: i64, column: usize, cols: usize) -> usize {
    usize::try_from(offset).unwrap_or(0) * cols.max(1) + column
}

/// The row and column `cell` of one logical line takes at `to` columns, the
/// line holding `rows` rows there. A cell past the last row clamps to it.
fn rewrap(cell: usize, to: usize, rows: i64) -> (i64, usize) {
    let cols = to.max(1);
    let last = usize::try_from(rows - 1).unwrap_or(0);
    let (row, column) = if cell / cols > last {
        (last, cols - 1)
    } else {
        (cell / cols, cell % cols)
    };
    (i64::try_from(row).unwrap_or(0), column)
}

/// One logical line of the grid: rows joined by soft wraps.
struct LogicalLine {
    /// Stable line of its first row.
    start: i64,
    rows: i64,
    /// Cells up to the last one that is not blank, counted row by row.
    cells: usize,
    hash: u64,
    blank: bool,
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

impl Reflow {
    /// The map that moves no row.
    fn identity() -> Self {
        Self {
            runs: vec![ReflowRun::shift(
                REFLOW_TOP,
                REFLOW_TOP,
                REFLOW_BOTTOM - REFLOW_TOP,
            )],
        }
    }

    /// Matches the logical lines before and after a resize, from the bottom up.
    ///
    /// Blank lines may appear or disappear at either end and are skipped; the
    /// first line whose text differs ends the match, and rows above it are
    /// treated as gone. That line is still matched when it is the oldest line
    /// with text after the resize and holds fewer cells than the line before:
    /// a full scrollback drops the oldest rows a resize cannot keep, and the
    /// re-wrap fills new rows from the line's end, so the cut can fall on any
    /// cell. What is left is always the end of the old line, from cell
    /// `cells before - cells after` on.
    ///
    /// The matches come bottom-up: the last line with text first.
    fn match_lines(before: &[LogicalLine], after: &[LogicalLine]) -> Vec<LineMatch> {
        // Blank rows below the last text (the cursor's line, the rest of the
        // screen) follow it row for row: the bottom run starts where it ends.
        // Matched from the bottom instead, the cursor's row could pair with the
        // last blank row, leaving the rows between with no run when output
        // lands on them.
        let text = |lines: &[LogicalLine]| {
            lines.len() - lines.iter().rev().take_while(|line| line.blank).count()
        };
        let (mut old, mut new) = (text(before), text(after));
        let mut matched = Vec::new();
        while old > 0 && new > 0 {
            let (was, is) = (&before[old - 1], &after[new - 1]);
            if was.hash == is.hash && was.blank == is.blank {
                matched.push((old - 1, new - 1, 0));
                old -= 1;
                new -= 1;
            } else if was.blank {
                old -= 1;
            } else if is.blank {
                new -= 1;
            } else {
                let oldest = after[..new - 1].iter().all(|line| line.blank);
                if oldest && is.cells > 0 && was.cells > is.cells {
                    matched.push((old - 1, new - 1, was.cells - is.cells));
                }
                break;
            }
        }
        matched
    }

    /// The map of a resize from `old_cols` to `new_cols` columns, from the
    /// lines [`match_lines`](Self::match_lines) matched.
    #[cfg(test)]
    fn between(
        before: &[LogicalLine],
        after: &[LogicalLine],
        old_cols: usize,
        new_cols: usize,
    ) -> Self {
        let matched = Self::match_lines(before, after);
        Self::from_matches(before, after, &matched, old_cols, new_cols)
    }

    /// The map of a resize from `old_cols` to `new_cols` columns that moved
    /// the `matched` lines.
    fn from_matches(
        before: &[LogicalLine],
        after: &[LogicalLine],
        matched: &[LineMatch],
        old_cols: usize,
        new_cols: usize,
    ) -> Self {
        let mut runs: Vec<ReflowRun> = Vec::new();
        for &(old, new, lost) in matched {
            let (was, is) = (&before[old], &after[new]);
            // A line keeps its cells row for row when it is whole, still takes
            // the same rows and is one row or the width did not change.
            let kept = lost == 0 && was.rows == is.rows && (was.rows == 1 || old_cols == new_cols);
            let run = ReflowRun {
                old: was.start,
                old_rows: was.rows,
                new: is.start,
                new_rows: is.rows,
                wrap: (!kept).then_some((old_cols, new_cols)),
                skip: lost,
            };
            match runs.last_mut() {
                // Collected bottom-up: merge with the run below when both move
                // row for row by the same distance.
                Some(below)
                    if run.wrap.is_none()
                        && below.wrap.is_none()
                        && run.old_end() == below.old
                        && run.new_end() == below.new =>
                {
                    below.old = run.old;
                    below.new = run.new;
                    below.old_rows += run.old_rows;
                    below.new_rows += run.new_rows;
                }
                _ => runs.push(run),
            }
        }
        runs.reverse();
        let (Some(&first), Some(&last)) = (runs.first(), runs.last()) else {
            return Self::identity();
        };
        // A row above every matched row stays above them by the same distance,
        // so it reads as gone from the scrollback; a row below the last moves
        // with that line's end.
        let mut ends = Self {
            runs: Vec::with_capacity(runs.len() + 2),
        };
        ends.push(ReflowRun::shift(
            REFLOW_TOP,
            REFLOW_TOP + first.delta(),
            first.old - REFLOW_TOP,
        ));
        for run in runs {
            ends.push(run);
        }
        let below = last.new_end() - last.old_end();
        ends.push(ReflowRun::shift(
            last.old_end(),
            last.old_end() + below,
            REFLOW_BOTTOM - last.old_end(),
        ));
        ends
    }

    /// Appends a run, merging it into the one before when both move row for row
    /// by the same distance and touch.
    fn push(&mut self, run: ReflowRun) {
        if run.old_rows <= 0 && run.new_rows <= 0 {
            return;
        }
        if let Some(before) = self.runs.last_mut()
            && before.wrap.is_none()
            && run.wrap.is_none()
            && before.old_end() == run.old
            && before.new_end() == run.new
        {
            before.old_rows += run.old_rows;
            before.new_rows += run.new_rows;
            return;
        }
        self.runs.push(run);
    }

    /// Whether every row kept its stable line and its columns.
    fn is_identity(&self) -> bool {
        self.runs
            .iter()
            .all(|run| run.wrap.is_none() && run.old == run.new)
    }

    /// The stable line and column a cell moved to.
    ///
    /// A row that disappeared between matched rows (a blank that was folded
    /// away) lands on the next kept row.
    fn map(&self, stable: i64, column: usize) -> (i64, usize) {
        let index = self.runs.partition_point(|run| run.old_end() <= stable);
        let Some(&run) = self.runs.get(index) else {
            return (stable, column);
        };
        if stable < run.old {
            return (run.new, 0);
        }
        run.forward(stable - run.old, column)
    }
}

impl LineAnchor {
    /// Byte column captured with the row.
    #[must_use]
    pub fn column(self) -> usize {
        self.column
    }
}

/// How a query is compared with the terminal's text (R1).
///
/// The scrollback and the command blocks read the same options, so one query means
/// the same thing in both places. Literal text is the default; the two switches
/// only narrow or widen that same comparison.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    /// Whether letters must also match in case.
    ///
    /// Off by default: a search usually starts from text the user half remembers,
    /// and prompts and output do not agree on case.
    pub case_sensitive: bool,
    /// Whether the query is a regular expression instead of literal text.
    pub regex: bool,
}

impl SearchOptions {
    /// Literal, case-insensitive matching: what a query means before any switch.
    #[must_use]
    pub const fn literal() -> Self {
        Self {
            case_sensitive: false,
            regex: false,
        }
    }
}

/// Why a search could not run at all.
///
/// An invalid expression is not an empty result: the caller has to be able to say
/// "this pattern is wrong" instead of "nothing matched", and neither may be
/// reported as success.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchFailure {
    /// The query that could not be compiled.
    pub query: String,
    /// What the expression engine said about it, in one line.
    pub reason: String,
}

impl std::fmt::Display for SearchFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.query, self.reason)
    }
}

impl std::error::Error for SearchFailure {}

/// One query, compiled once and then run over every line or block of a search.
///
/// A literal query is escaped rather than special-cased, so the escaping rules and
/// the case folding are the engine's, not a second implementation's that could
/// disagree with it.
pub(crate) struct Matcher {
    pattern: Regex,
}

impl Matcher {
    pub(crate) fn compile(query: &str, options: SearchOptions) -> Result<Self, SearchFailure> {
        let source = if options.regex {
            query.to_owned()
        } else {
            regex::escape(query)
        };
        RegexBuilder::new(&source)
            .case_insensitive(!options.case_sensitive)
            .build()
            .map(|pattern| Self { pattern })
            .map_err(|error| SearchFailure {
                query: query.to_owned(),
                reason: one_line(&error),
            })
    }

    /// Every non-empty match in `text`, as byte ranges.
    ///
    /// An empty match is dropped: a pattern such as `a*` matches the gap before
    /// every character, and counting those would report places with nothing in
    /// them as results.
    fn find_all<'a>(&'a self, text: &'a str) -> impl Iterator<Item = (usize, usize)> + 'a {
        self.pattern
            .find_iter(text)
            .filter(|found| !found.is_empty())
            .map(|found| (found.start(), found.end()))
    }

    /// Whether `text` holds at least one non-empty match.
    pub(crate) fn is_match(&self, text: &str) -> bool {
        self.pattern.find_iter(text).any(|found| !found.is_empty())
    }
}

/// The engine's complaint, as the one line an overlay can draw.
///
/// A syntax error is drawn with the offending pattern and a caret above it; the
/// useful sentence is the last line, not the banner.
fn one_line(error: &regex::Error) -> String {
    let text = error.to_string();
    text.lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .map_or_else(
            || text.clone(),
            |line| line.strip_prefix("error: ").unwrap_or(line).to_owned(),
        )
}

/// A complete picture of what the terminal shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// Visible rows, top first.
    pub rows: Vec<RenderedRow>,
    /// Cursor position, when it is inside the visible area.
    pub cursor: Option<RenderedCursor>,
    /// Grid size the snapshot was taken at.
    pub grid: GridSize,
    /// Lines the viewport is scrolled back by.
    pub display_offset: usize,
    /// Lines of history available.
    pub history: usize,
    /// Terminal modes currently active.
    pub mode: TermMode,
    /// Images that reach into the viewport, oldest first (R4).
    pub images: Vec<VisibleImage>,
}

/// A file path in output, found at one visible position (R6).
///
/// The path is as written: a relative one is resolved, and its existence checked,
/// by whoever opens it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathLink {
    /// The path, without any `:line[:col]` after it.
    pub path: String,
    /// The 1-based line the output points at, if any.
    pub line: Option<u32>,
    /// The 1-based column the output points at, if any.
    pub col: Option<u32>,
    /// Viewport row index from the top.
    pub row: usize,
    /// Grid columns `[start..end)` the path and its location cover on that row.
    pub span: Range<usize>,
}

/// A link found at one visible position: recognized `http(s)://` text, or an
/// OSC 8 hyperlink.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedLink {
    /// Viewport row index from the top.
    pub row: usize,
    /// Grid column span `[start..end)` covered by the link on that row.
    pub columns: Range<usize>,
    /// The target: matched URL text with trailing sentence punctuation stripped, or
    /// the OSC 8 target as stated.
    pub url: String,
    /// Text or OSC 8.
    pub kind: LinkKind,
    /// Every visible `(row, columns)` span of the same link, the found one included.
    ///
    /// An OSC 8 link can wrap over several rows; recognized text is one span.
    pub spans: Vec<(usize, Range<usize>)>,
}

impl Snapshot {
    /// The text of one row, trailing blanks removed.
    #[must_use]
    pub fn row_text(&self, row: usize) -> Option<String> {
        let row = self.rows.get(row)?;
        let mut text: String = row.cells.iter().map(|cell| cell.text.as_str()).collect();
        while text.ends_with(' ') {
            text.pop();
        }
        Some(text)
    }

    /// Every row as text, used by tests to assert what the user would read.
    #[must_use]
    pub fn text(&self) -> Vec<String> {
        (0..self.rows.len())
            .filter_map(|row| self.row_text(row))
            .collect()
    }

    /// The OSC 8 hyperlink covering `(row, column)`, with every visible span of it.
    ///
    /// The program declared it, so unlike recognized text it is offered on the
    /// alternate screen too. Whether the target may be opened is not decided here.
    #[must_use]
    pub fn hyperlink_at(&self, row: usize, column: usize) -> Option<DetectedLink> {
        let found = self
            .rows
            .get(row)?
            .links
            .iter()
            .find(|link| link.columns.contains(&column))?;
        let spans = self
            .rows
            .iter()
            .enumerate()
            .flat_map(|(index, rendered)| {
                rendered
                    .links
                    .iter()
                    .filter(|link| link.id == found.id && link.uri == found.uri)
                    .map(move |link| (index, link.columns.clone()))
            })
            .collect();
        Some(DetectedLink {
            row,
            columns: found.columns.clone(),
            url: found.uri.to_string(),
            kind: LinkKind::Osc8,
            spans,
        })
    }

    /// The link at `(row, column)`: an OSC 8 hyperlink first, then recognized
    /// `http(s)://` text on the primary screen.
    #[must_use]
    pub fn link_at(&self, row: usize, column: usize) -> Option<DetectedLink> {
        self.hyperlink_at(row, column)
            .or_else(|| self.http_link_at(row, column))
    }

    /// Returns the openable `http(s)://` link covering `(row, column)` when not on the
    /// alternate screen.
    #[must_use]
    pub fn http_link_at(&self, row: usize, column: usize) -> Option<DetectedLink> {
        if self.mode.contains(TermMode::ALT_SCREEN) {
            return None;
        }
        let rendered = self.rows.get(row)?;
        http_link_in_cells(row, column, &rendered.cells)
    }
}

/// Adds one linked cell to a row's spans, extending the last span when the cell
/// continues it.
fn push_link_span(
    links: &mut Vec<RowLink>,
    column: usize,
    width: usize,
    link: &alacritty_terminal::term::cell::Hyperlink,
) {
    if let Some(last) = links.last_mut()
        && last.columns.end == column
        && &*last.id == link.id()
        && &*last.uri == link.uri()
    {
        last.columns.end = column + width;
        return;
    }
    links.push(RowLink {
        columns: column..column + width,
        id: Arc::from(link.id()),
        uri: Arc::from(link.uri()),
    });
}

fn http_link_in_cells(row: usize, column: usize, cells: &[RenderedCell]) -> Option<DetectedLink> {
    let mut line = String::new();
    let mut byte_to_cell = Vec::new();
    let mut cell_columns = Vec::with_capacity(cells.len());
    let mut col = 0usize;
    for (index, cell) in cells.iter().enumerate() {
        let width = cell.width.max(1);
        cell_columns.push((col, col + width));
        byte_to_cell.extend(std::iter::repeat_n(index, cell.text.len()));
        line.push_str(&cell.text);
        col += width;
    }
    for (range, kind) in crate::highlight::spans(&line) {
        if kind != crate::highlight::Kind::Link || range.is_empty() {
            continue;
        }
        let candidate = &line[range.clone()];
        if !crate::highlight::is_openable_http_url(candidate) {
            continue;
        }
        let Some(&first_cell) = byte_to_cell.get(range.start) else {
            continue;
        };
        let Some(&last_cell) = byte_to_cell.get(range.end - 1) else {
            continue;
        };
        let start_col = cell_columns[first_cell].0;
        let end_col = cell_columns[last_cell].1;
        if (start_col..end_col).contains(&column) {
            return Some(DetectedLink {
                row,
                columns: start_col..end_col,
                url: candidate.to_owned(),
                kind: LinkKind::Text,
                spans: vec![(row, start_col..end_col)],
            });
        }
    }
    None
}

// The shell echoes edits asynchronously, especially over SSH. Only fingerprints
// are kept while waiting: completion never records a stream of user keystrokes.
#[derive(Default)]
enum CompletionEcho {
    #[default]
    Ready,
    Appended(DefaultHasher),
    Changed(u64),
    NextPrompt,
}

fn prefix_hash(text: &str) -> DefaultHasher {
    let mut hash = DefaultHasher::new();
    for byte in text.bytes() {
        hash.write_u8(byte);
    }
    hash
}

/// Minimum interval between background refreshes of a running block's preview
/// during streaming output. Explicit block queries and lifecycle markers still
/// sync immediately when dirty.
const RUNNING_OUTPUT_REFRESH_INTERVAL: Duration = Duration::from_millis(50);

/// Mirror of `vte 0.15.0`'s parser state machine (collapsing the four CSI states,
/// which share identical exit/reset transitions). Kept strictly in sync across
/// every `self.parser.advance()` call when scrollback tracking is active so
/// alternate-screen bulk scanning never swallows primary output after a split or
/// mid-sequence leave-alternate-screen escape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ParserState {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    Csi,
    OscString,
    DcsEntry,
    DcsParam,
    DcsIntermediate,
    DcsIgnore,
    DcsPassthrough,
    SosPmApcString,
}

impl ParserState {
    #[inline]
    fn step(self, byte: u8) -> Self {
        match self {
            Self::Ground => match byte {
                0x1b => Self::Escape,
                _ => Self::Ground,
            },
            Self::Escape => match byte {
                0x18 | 0x1a => Self::Ground,
                0x1b => Self::Escape,
                0x20..=0x2f => Self::EscapeIntermediate,
                0x50 => Self::DcsEntry,
                0x58 | 0x5e..=0x5f => Self::SosPmApcString,
                0x5b => Self::Csi,
                0x5d => Self::OscString,
                0x30..=0x4f | 0x51..=0x57 | 0x59..=0x5a | 0x5c | 0x60..=0x7e => Self::Ground,
                _ => Self::Escape,
            },
            Self::EscapeIntermediate => match byte {
                0x18 | 0x1a => Self::Ground,
                0x1b => Self::Escape,
                0x30..=0x7e => Self::Ground,
                _ => Self::EscapeIntermediate,
            },
            Self::Csi => match byte {
                0x18 | 0x1a | 0x40..=0x7e => Self::Ground,
                0x1b => Self::Escape,
                _ => Self::Csi,
            },
            Self::OscString => match byte {
                0x07 | 0x18 | 0x1a => Self::Ground,
                0x1b => Self::Escape,
                _ => Self::OscString,
            },
            Self::DcsEntry => match byte {
                0x18 | 0x1a => Self::Ground,
                0x1b => Self::Escape,
                0x20..=0x2f => Self::DcsIntermediate,
                0x30..=0x3f => Self::DcsParam,
                0x40..=0x7e => Self::DcsPassthrough,
                _ => Self::DcsEntry,
            },
            Self::DcsParam => match byte {
                0x18 | 0x1a => Self::Ground,
                0x1b => Self::Escape,
                0x20..=0x2f => Self::DcsIntermediate,
                0x3c..=0x3f => Self::DcsIgnore,
                0x40..=0x7e => Self::DcsPassthrough,
                _ => Self::DcsParam,
            },
            Self::DcsIntermediate => match byte {
                0x18 | 0x1a => Self::Ground,
                0x1b => Self::Escape,
                0x30..=0x3f => Self::DcsIgnore,
                0x40..=0x7e => Self::DcsPassthrough,
                _ => Self::DcsIntermediate,
            },
            Self::DcsIgnore => match byte {
                0x18 | 0x1a => Self::Ground,
                0x1b => Self::Escape,
                _ => Self::DcsIgnore,
            },
            Self::DcsPassthrough => match byte {
                0x18 | 0x1a | 0x9c => Self::Ground,
                0x1b => Self::Escape,
                _ => Self::DcsPassthrough,
            },
            Self::SosPmApcString => match byte {
                0x18 | 0x1a => Self::Ground,
                0x1b => Self::Escape,
                _ => Self::SosPmApcString,
            },
        }
    }

    fn advance(mut self, mut bytes: &[u8]) -> Self {
        while !bytes.is_empty() {
            if self == Self::Ground {
                match bytes.iter().position(|&byte| byte == 0x1b) {
                    Some(esc) => {
                        self = Self::Escape;
                        bytes = &bytes[esc + 1..];
                    }
                    None => return Self::Ground,
                }
                continue;
            }
            let byte = bytes[0];
            bytes = &bytes[1..];
            self = self.step(byte);
        }
        self
    }
}

/// Quoting context of a path completion token on the live shell input line (R5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathTokenQuote {
    /// Unquoted token (spaces and shell metacharacters are backslash-escaped).
    None,
    /// Inside an unclosed single-quoted string (`'...'`).
    Single,
    /// Inside an unclosed double-quoted string (`"..."`).
    Double,
}

/// Extracted path completion context at the live shell cursor (R5).
///
/// Only produced when the terminal is on the primary screen, scrolled to the
/// live bottom, at the end of the active shell-integration input line, not in
/// an IME composition, and backed by a trusted [`WorkingDirectory`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathCompletionToken {
    /// Trusted working directory reported by the shell via OSC 7.
    pub directory: WorkingDirectory,
    /// Unescaped path prefix currently being typed (e.g. `"/var/lo"`, `"./src/"`, `"~/.ssh/co"`, `"doc"`).
    pub prefix: String,
    /// Directory portion of [`Self::prefix`] up to and including the last `/`
    /// (empty when completing a bare name inside [`Self::directory`]).
    pub dir_prefix: String,
    /// Entry name prefix after the last `/` (empty when [`Self::prefix`] ends with `/`).
    pub entry_prefix: String,
    /// Raw slice on the input line that [`Self::prefix`] came from (including any
    /// backslash escapes, excluding any opening quote).
    pub raw_prefix: String,
    /// Quoting context surrounding the token at the cursor.
    pub quote: PathTokenQuote,
    /// Whether the active command primarily expects directories (e.g. `cd`, `pushd`, `rmdir`).
    pub directories_only: bool,
}

/// Terminal state for one session.
pub struct TerminalCore {
    term: Term<EffectSink>,
    parser: Processor<StdSyncHandler>,
    sink: EffectSink,
    grid: GridSize,
    title: Option<String>,
    /// Whether the last byte the grid parser was given is ESC, so a `c` that starts
    /// the next read completes a full reset (RIS) split across two reads.
    escape_pending: bool,
    /// OSC 133 / 633 markers, held when a chunk splits one.
    splitter: IntegrationSplitter,
    /// The working directory the shell last stated with OSC 7 (R15).
    ///
    /// Kept beside the blocks because it is the same kind of fact: something the
    /// shell said about itself, not something read off the grid. A new terminal
    /// starts without one, which is what a reconnect gets.
    directory: Option<WorkingDirectory>,
    /// Whether [`Self::directory`] can still be trusted for path completion (R5).
    ///
    /// Set to `true` whenever a fresh OSC 7 arrives and cleared when a command
    /// that enters a nested shell or remote host (such as `sudo` or `ssh`) starts
    /// running, staying `false` until a new OSC 7 confirms the active directory.
    directory_trusted: bool,
    /// Command blocks built from those markers. Not from prompt text.
    blocks: BlockBook,
    /// Character-length bounds for commands eligible for inline history suggestions (R5).
    history_completion_bounds: HistoryCompletionBounds,
    /// Whether primary-screen output arrived while a command block is running
    /// and has not yet been scraped into `blocks`.
    running_output_dirty: AtomicBool,
    /// When the running block preview was last refreshed.
    running_output_refreshed_at: Mutex<Option<Instant>>,
    /// Exact mirror of `self.parser`'s `vte` state while scrollback tracking is active.
    parser_state: ParserState,
    completion_echo: CompletionEcho,
    /// Classic, or command blocks when the shell actually reports them.
    presentation: TerminalMode,
    /// Whether plain output has its addresses, links and failures coloured
    /// (see [`crate::highlight`]).
    highlight: bool,
    /// Precompiled global custom keyword highlight rules (R5).
    global_custom_highlights: Arc<CompiledCustomRules>,
    /// Precompiled session-scoped custom keyword highlight rules (R5).
    session_custom_highlights: Arc<CompiledCustomRules>,
    /// The highlights the user's triggers ask for (R3).
    user_highlights: Vec<crate::highlight::UserHighlight>,
    /// Lines dropped from the front of history, so anchors survive a full scrollback.
    ///
    /// A shrink of `history_size` is one way lines leave. A full ring also rotates
    /// a row out on every extra scroll without `history_size` changing; both add
    /// here, or a parked row's anchor slips one line per new row.
    lines_dropped: i64,
    /// History size after the previous chunk, to see how many lines were dropped.
    last_history: usize,
    /// Configured `scrolling_history` limit. The grid stops growing at this size
    /// and then rotates.
    scrollback: usize,
    /// Default cursor style applied when the program has not overridden it.
    default_cursor_style: CursorStyle,
    /// The default palette exactly as this pane shows it, for colour queries.
    ///
    /// The window may draw the grid in another palette than the one cells are
    /// resolved in (a light terminal maps every default slot); a program asking
    /// for the background must hear the colour the user sees.
    shown: ShownPalette,
    /// How long a command must run for its end to be reported with its text (R2).
    long_command: Option<std::time::Duration>,
    /// Images programs placed, oldest first (R4, R10).
    images: Vec<PlacedImage>,
    /// Kitty images programs transmitted, and a transfer in progress (R10).
    kitty: crate::kitty::KittyImages,
    /// Whether a Kitty image may come from a local file or shared memory (R10).
    allow_local_media: bool,
    next_image: u64,
    /// The size of one cell in the pixels images are measured in (R4).
    cell_pixels: (f32, f32),
    /// Which screen the grid showed after the last output, to see it switch (R4).
    last_alternate: bool,
    /// Where the logical lines of the last resize are now, for [`LineAnchor`]s
    /// taken before it.
    tracked: LineTable,
    /// The stable line the logical line holding the oldest kept row starts on.
    ///
    /// Below `lines_dropped` when that row continues a wrapped row that rotated
    /// out: the line's start does not move when its first rows leave, so an
    /// anchor on its rows still names it by that start.
    top_start: i64,
    /// Whether each row a slice can rotate out wrapped into the next, so the rows
    /// that rotate out still say whether the new oldest row continues them.
    row_wraps: Vec<bool>,
    /// The epoch new anchors are taken in: bumped by each such resize and clear.
    anchor_epoch: u64,
    /// The epoch of the last clear: anchors from before it were taken on rows
    /// that the clear removed and are read as they were taken.
    origin_epoch: u64,
    /// Every resize map since the last clear, one by one, with the epoch it
    /// started: the reference the line table is tested against.
    #[cfg(test)]
    resizes: Vec<(u64, Reflow)>,
    #[cfg(test)]
    alt_advance_calls: usize,
    #[cfg(test)]
    running_output_refreshes: std::sync::atomic::AtomicUsize,
}

impl TerminalCore {
    /// An empty terminal of the given size.
    ///
    /// `scrollback` is capped at [`MAX_SCROLLBACK`] to prevent unbounded memory
    /// growth; callers applying user preferences should normalize through
    /// [`sanitize_scrollback`] or [`Self::set_scrollback`].
    #[must_use]
    pub fn new(cols: usize, rows: usize, scrollback: usize) -> Self {
        let grid = GridSize::new(cols, rows);
        let scrollback = scrollback.min(MAX_SCROLLBACK);
        let default_cursor_style = CursorStyle::default();
        let sink = EffectSink::default();
        let config = Config {
            scrolling_history: scrollback,
            default_cursor_style,
            ..Config::default()
        };
        let term = Term::new(config, &grid, sink.clone());
        let core = Self {
            term,
            parser: Processor::new(),
            sink,
            grid,
            title: None,
            escape_pending: false,
            splitter: IntegrationSplitter::new(),
            directory: None,
            directory_trusted: false,
            blocks: BlockBook::new(),
            history_completion_bounds: HistoryCompletionBounds::default(),
            running_output_dirty: AtomicBool::new(false),
            running_output_refreshed_at: Mutex::new(None),
            parser_state: ParserState::Ground,
            completion_echo: CompletionEcho::Ready,
            presentation: TerminalMode::Classic,
            highlight: true,
            global_custom_highlights: Arc::new(CompiledCustomRules::empty()),
            session_custom_highlights: Arc::new(CompiledCustomRules::empty()),
            user_highlights: Vec::new(),
            lines_dropped: 0,
            last_history: 0,
            scrollback,
            default_cursor_style,
            shown: ShownPalette::default(),
            long_command: None,
            images: Vec::new(),
            kitty: crate::kitty::KittyImages::default(),
            allow_local_media: false,
            next_image: 1,
            cell_pixels: (8.0, 16.0),
            last_alternate: false,
            tracked: LineTable::default(),
            top_start: 0,
            row_wraps: Vec::new(),
            anchor_epoch: 0,
            origin_epoch: 0,
            #[cfg(test)]
            resizes: Vec::new(),
            #[cfg(test)]
            alt_advance_calls: 0,
            #[cfg(test)]
            running_output_refreshes: std::sync::atomic::AtomicUsize::new(0),
        };
        core.sync_text_area();
        core
    }

    fn current_config(&self) -> Config {
        Config {
            scrolling_history: self.scrollback,
            default_cursor_style: self.default_cursor_style,
            ..Config::default()
        }
    }

    /// Configured scrollback line limit.
    #[must_use]
    pub fn scrollback_limit(&self) -> usize {
        self.scrollback
    }

    /// Updates the scrollback line limit, clamped to `MIN_SCROLLBACK..=MAX_SCROLLBACK`.
    ///
    /// Currently visible screen contents are always preserved. Shrinking the limit
    /// below retained history trims only the oldest scrollback rows while keeping
    /// viewport offsets, anchors, and placed images consistent.
    pub fn set_scrollback(&mut self, scrollback: usize) {
        let scrollback = sanitize_scrollback(scrollback);
        if scrollback == self.scrollback {
            return;
        }
        let on_alt = self.on_alternate_screen();
        let before_history = if on_alt { 0 } else { self.history() };
        let mut wraps = Vec::new();
        if !on_alt && before_history > scrollback {
            let dropped = before_history - scrollback;
            self.line_wraps(dropped, &mut wraps);
        }
        self.scrollback = scrollback;
        self.term.set_options(self.current_config());
        // `Term::set_options` emits a synthetic title event; discard it so it
        // never leaks into the next `feed` call's `TerminalEffects`.
        let _ = self.sink.take_effects();
        if !on_alt {
            let after_history = self.history();
            let dropped = before_history.saturating_sub(after_history);
            if dropped > 0 {
                self.note_top(dropped, &wraps);
                self.lines_dropped += dropped as i64;
            }
            self.last_history = after_history;
            if !self.images.is_empty() {
                self.drop_stale_images();
            }
        }
    }

    /// Default cursor style applied when the running program has not set one.
    #[must_use]
    pub fn default_cursor_style(&self) -> CursorStyle {
        self.default_cursor_style
    }

    /// Updates the default cursor shape and blinking preference without
    /// clobbering an active program override (such as DECSCUSR).
    pub fn set_default_cursor_style(&mut self, style: CursorStyle) {
        if style == self.default_cursor_style {
            return;
        }
        self.default_cursor_style = style;
        self.term.set_options(self.current_config());
        let _ = self.sink.take_effects();
    }

    /// Effective cursor style, combining program overrides (DECSCUSR / DECSET 12)
    /// with [`Self::default_cursor_style`].
    #[must_use]
    pub fn cursor_style(&self) -> CursorStyle {
        self.term.cursor_style()
    }

    /// The palette this pane shows, used when answering OSC 4/10/11/12 queries.
    #[must_use]
    pub fn shown_palette(&self) -> &ShownPalette {
        &self.shown
    }

    /// Sets the palette this pane shows, so colour queries are answered with what
    /// is on screen rather than the dark defaults.
    pub fn set_shown_palette(&mut self, shown: ShownPalette) {
        self.shown = shown;
    }

    /// The colour a program asking about palette slot `index` is told.
    ///
    /// A colour the program set itself (OSC 4/10/11/12) is returned as set; any other
    /// is the default as the window draws it.
    fn queried_color(&self, index: usize) -> Option<Rgb> {
        let colors = self.term.colors();
        if index < COLOR_COUNT
            && let Some(set) = colors[index]
        {
            return Some(set);
        }
        self.shown.color(index)
    }

    /// Parses a chunk of output and returns what the application must do about it.
    ///
    /// OSC 133 and OSC 633 command markers are taken out of the stream and turned
    /// into command blocks. Every other byte, including other OSC sequences, is
    /// parsed into the grid as before. The grid is never cleared because a marker
    /// was missing or the presentation changed.
    pub fn feed(&mut self, bytes: &[u8]) -> TerminalEffects {
        if bytes.is_empty() {
            return TerminalEffects::default();
        }
        let effects = self.feed_segments(bytes);
        if !self.images.is_empty() {
            self.drop_stale_images();
        }
        effects
    }

    /// Output for the grid, with what it does to images (R4).
    ///
    /// Clearing the screen or resetting the terminal takes the images with it.
    /// Erasing blank rows leaves no trace in the text, so the sequences are found
    /// in the bytes, each with the screen it was sent to: a program that switches
    /// to the alternate screen and clears it in one write clears that screen, not
    /// the one it left.
    fn feed_output(&mut self, bytes: &[u8], plain_ascii: bool) -> TerminalEffects {
        if !self.images.is_empty() && !plain_ascii {
            for (alternate, clear) in screen_clears(bytes, self.on_alternate_screen()) {
                self.clear_images(alternate, clear);
            }
        }
        let effects = self.feed_grid(bytes, plain_ascii);
        self.note_screen();
        effects
    }

    /// Entering or leaving the alternate screen starts it fresh, so its images go;
    /// the primary screen's stay for when it is shown again.
    fn note_screen(&mut self) {
        let alternate = self.on_alternate_screen();
        if alternate != self.last_alternate {
            self.last_alternate = alternate;
            self.images.retain(|image| !image.alternate);
        }
    }

    fn feed_segments(&mut self, bytes: &[u8]) -> TerminalEffects {
        if self.splitter.can_pass_through(bytes) {
            let plain_ascii = bytes.len() >= 256 && bytes.is_ascii() && !bytes.contains(&0x1b);
            return self.feed_output(bytes, plain_ascii);
        }
        let segments = self.splitter.push(bytes);
        let mut effects = TerminalEffects::default();
        for segment in segments {
            match segment {
                Segment::Bytes(chunk) => {
                    merge_effects(&mut effects, self.feed_output(&chunk, false));
                }
                Segment::Event(event) => {
                    self.note_history();
                    // A block can only finish because the shell said it did; the
                    // count is a background notice, never a command line (R7).
                    if self.apply_integration(event) {
                        effects.commands_finished += 1;
                        if let Some(finished) = self.long_command_finished() {
                            effects.finished_command = Some(finished);
                        }
                    }
                }
                Segment::Notice(notice) => {
                    // Taken out of the stream like a directory report: the grid has
                    // received nothing for these bytes (R2).
                    effects.notices.push(notice);
                }
                Segment::Sixel { params, data } => {
                    self.note_history();
                    merge_effects(&mut effects, self.place_sixel(&params, &data));
                }
                // Too large to keep: nothing is drawn and the grid is untouched (R4).
                Segment::SixelDropped => {}
                Segment::Kitty(command) => {
                    self.note_history();
                    merge_effects(&mut effects, self.kitty_command(&command));
                }
                Segment::KittyDropped { control } => {
                    merge_effects(&mut effects, self.kitty_dropped(&control));
                }
                Segment::CellSizeQuery => {
                    effects.writes.extend(self.cell_size_report());
                }
                Segment::Directory(directory) => {
                    // The shell stated where it is. The report replaces the previous
                    // one and is never drawn: the grid has already received nothing
                    // for these bytes (R15).
                    self.note_history();
                    let path = directory.path().to_owned();
                    self.blocks.set_directory(&path);
                    effects.directory = Some(path);
                    self.directory = Some(directory);
                    self.directory_trusted = true;
                }
            }
        }
        effects
    }

    fn feed_grid(&mut self, bytes: &[u8], plain_ascii: bool) -> TerminalEffects {
        // An ESC that ended the previous read turns a leading `c` into a full reset,
        // so this read is not escape-free for the parser.
        let plain_ascii = plain_ascii && !self.escape_pending;
        let reset_end = if plain_ascii {
            None
        } else {
            last_full_reset_end(bytes, self.escape_pending)
        };
        if let Some(last) = bytes.last() {
            self.escape_pending = *last == 0x1b;
        }
        match reset_end {
            Some(end) => {
                // A full reset (RIS) forgets the title without telling anyone: a
                // title named before the last reset of this read is forgotten with
                // it, and only one named after it is still reported.
                self.advance_bytes(&bytes[..end], plain_ascii);
                self.sink.forget_title();
                self.advance_bytes(&bytes[end..], plain_ascii);
            }
            None => self.advance_bytes(bytes, plain_ascii),
        }
        let (mut effects, queries) = self.sink.take_effects();
        // Later answers first, so each earlier offset still points where it did.
        for query in queries.into_iter().rev() {
            if let Some(color) = self.queried_color(query.index) {
                let answer = (query.format)(color);
                let at = query.offset.min(effects.writes.len());
                effects.writes.splice(at..at, answer.into_bytes());
            }
        }
        // Report the reset unless the same read named the window again after it.
        if effects.title.is_none() && reset_end.is_some() {
            effects.title = Some(TitleUpdate::Reset);
        }
        // An empty title (`OSC 0 ; BEL`) hands the window back like a reset.
        if matches!(&effects.title, Some(TitleUpdate::Set(title)) if title.is_empty()) {
            effects.title = Some(TitleUpdate::Reset);
        }
        match &effects.title {
            Some(TitleUpdate::Set(title)) => self.title = Some(title.clone()),
            Some(TitleUpdate::Reset) => self.title = None,
            None => {}
        }
        // The grid parser answers primary device attributes as a VT102; this
        // terminal also draws Sixel images, which programs only send to a terminal
        // that says so (R4).
        if !effects.writes.is_empty() {
            replace_all(&mut effects.writes, PARSER_DA1, SIXEL_DA1);
        }
        self.note_history();
        if !self.on_alternate_screen() && self.blocks.in_output() {
            self.running_output_dirty.store(true, Ordering::Release);
            self.refresh_running_output_throttled();
        }
        effects
    }

    /// Tells the terminal how large one cell is, in the pixels images are measured
    /// in, so an image covers the right number of rows and columns (R4).
    ///
    /// The same size answers `CSI 14 t` and `CSI 16 t` (R10).
    pub fn set_cell_pixels(&mut self, width: f32, height: f32) {
        if width.is_finite() && height.is_finite() && width >= 1.0 && height >= 1.0 {
            self.cell_pixels = (width, height);
            self.sync_text_area();
        }
    }

    /// Decodes and places one Sixel image at the cursor, then moves the cursor to
    /// the row under it, as xterm does with Sixel scrolling on (R4).
    fn place_sixel(&mut self, params: &[u8], data: &[u8]) -> TerminalEffects {
        let background = self
            .queried_color(NamedColor::Background as usize)
            .unwrap_or(palette::BACKGROUND);
        let Ok(image) =
            crate::sixel::decode(params, data, [background.r, background.g, background.b])
        else {
            // Malformed or too large: dropped, and the grid is as it was.
            return TerminalEffects::default();
        };
        let (_, cell_height) = self.cell_pixels;
        let rows = ((image.height as f32) / cell_height).ceil().max(1.0) as usize;
        let cursor = self.term.grid().cursor.point;
        let column = cursor.column.0;
        let alternate = self.on_alternate_screen();
        // Make room first: the line feeds scroll the screen when the image is
        // taller than the rows below the cursor, and the image's top row goes with
        // them, so its anchor is taken from where the cursor ends up.
        let effects = self.feed_grid(&vec![b'\n'; rows], false);
        let bottom = self.term.grid().cursor.point.line.0;
        let top = bottom - i32::try_from(rows).unwrap_or(i32::MAX);
        let stable = self.stable_line(top);
        let covered = (0..rows)
            .map(|offset| {
                let line = top + i32::try_from(offset).unwrap_or(0);
                self.line_from_stable(self.stable_line(line))
                    .map_or(0, |line| text_hash(&self.line_text(Line(line))))
            })
            .collect();
        let id = self.next_image;
        self.next_image += 1;
        let (cell_width, _) = self.cell_pixels;
        let cols = ((image.width as f32) / cell_width).ceil().max(1.0) as usize;
        let display = (
            u32::try_from(image.width).unwrap_or(u32::MAX),
            u32::try_from(image.height).unwrap_or(u32::MAX),
        );
        self.images.push(PlacedImage {
            id,
            stable,
            column,
            rows,
            image: Arc::new(image),
            alternate,
            covered,
            cols,
            display,
            offset: (0, 0),
            z: 0,
            kitty: None,
        });
        self.enforce_image_limits();
        effects
    }

    /// Drops the oldest images until what is kept fits [`MAX_IMAGE_BYTES`] and
    /// [`MAX_IMAGES`] (R4, R10).
    ///
    /// Sixel images, Kitty placements and Kitty images a program transmitted
    /// without placing share the limits. Pixels shared by several placements are
    /// counted once. Whatever arrived first goes first: a placement, or a
    /// transmitted image nothing shows; an image whose last placement went is then
    /// the next candidate.
    fn enforce_image_limits(&mut self) {
        loop {
            let mut seen = std::collections::HashSet::new();
            let mut bytes = 0usize;
            for image in &self.images {
                if seen.insert(Arc::as_ptr(&image.image)) {
                    bytes += image.image.rgba.len();
                }
            }
            let placed: std::collections::HashSet<u32> = self
                .images
                .iter()
                .filter_map(|image| image.kitty.map(|(id, _)| id))
                .collect();
            let mut oldest_unplaced: Option<(u64, u32)> = None;
            let mut unplaced = 0usize;
            for (id, stored) in self.kitty.iter() {
                if seen.insert(Arc::as_ptr(&stored.image)) {
                    bytes += stored.image.rgba.len();
                }
                if !placed.contains(&id) {
                    unplaced += 1;
                    if oldest_unplaced.is_none_or(|(seq, _)| stored.seq < seq) {
                        oldest_unplaced = Some((stored.seq, id));
                    }
                }
            }
            if bytes <= MAX_IMAGE_BYTES && self.images.len() + unplaced <= MAX_IMAGES {
                return;
            }
            match (self.images.first().map(|image| image.id), oldest_unplaced) {
                (Some(placement), Some((seq, id))) if seq < placement => {
                    self.kitty.remove(id);
                }
                (Some(_), _) => {
                    self.images.remove(0);
                }
                (None, Some((_, id))) => {
                    self.kitty.remove(id);
                }
                (None, None) => return,
            }
        }
    }

    /// Tells the terminal whether the session runs on this machine, so a Kitty image
    /// may be sent as a local file or shared memory (R10).
    ///
    /// Off by default: a remote program naming a file is answered `EBADF` and the
    /// file is never read. Only a local shell turns it on.
    ///
    /// The terminal cannot tell which program wrote the bytes: a remote program
    /// reached by typing `ssh` in a local shell can also name a local path. The
    /// image is only drawn, never sent back, and `/proc`, `/sys` and `/dev` are
    /// refused, but the answer (`OK`, `ENOENT`, `EPERM`) says whether the path
    /// exists, and a `t=t` name may delete a `*tty-graphics-protocol*` file in the
    /// temporary directory. Kitty itself behaves the same way; a caller that knows a
    /// local shell only relays a remote session should leave this off.
    pub fn set_allow_local_media(&mut self, allow: bool) {
        self.allow_local_media = allow;
    }

    /// Whether Kitty images may be read from local files and shared memory.
    #[must_use]
    pub fn allows_local_media(&self) -> bool {
        self.allow_local_media
    }

    /// How many Kitty images programs transmitted and the terminal still keeps,
    /// placed or not (R10).
    #[must_use]
    pub fn kitty_image_count(&self) -> usize {
        self.kitty.len()
    }

    /// Carries out one Kitty graphics command and returns its answer (R10).
    fn kitty_command(&mut self, bytes: &[u8]) -> TerminalEffects {
        use crate::kitty::{Chunk, KittyError, answer};
        let Ok(command) = crate::kitty::parse(bytes) else {
            // Without readable keys there is no id to answer to.
            return TerminalEffects::default();
        };
        if command.is_answer() {
            // An answer echoed back by the remote end; answering it would echo
            // again, forever. It is not part of any transfer either.
            return TerminalEffects::default();
        }
        let command = match self.kitty.chunk(command) {
            Chunk::Incomplete => return TerminalEffects::default(),
            Chunk::Refused(command, error) => {
                let mut effects = TerminalEffects::default();
                if let Some(reply) = answer(command.answer_ids(), command.quiet, &Err(error)) {
                    effects.writes = reply;
                }
                return effects;
            }
            Chunk::Complete(command) => command,
        };
        let mut effects = TerminalEffects::default();
        let mut ids = command.answer_ids();
        let result = match command.action {
            b't' | b'T' | b'q' => self.kitty_transmit(&command, &mut ids, &mut effects),
            b'p' => self.kitty_put(&command, &mut ids, &mut effects),
            b'd' => {
                // A delete is not answered.
                self.kitty_delete(&command);
                return effects;
            }
            b'f' | b'a' | b'c' => Err(KittyError::new(
                "ENOTSUPPORTED",
                "animation is not supported",
            )),
            other => Err(KittyError::new(
                "EINVAL",
                format!("unknown action {}", other as char),
            )),
        };
        if let Some(reply) = answer(ids, command.quiet, &result) {
            effects.writes.extend(reply);
        }
        effects
    }

    /// Answers a Kitty command that was too long to keep (R10).
    fn kitty_dropped(&mut self, control: &[u8]) -> TerminalEffects {
        use crate::kitty::{KittyError, MAX_KITTY_TRANSFER_BYTES, answer, answer_dropped};
        let pending = self.kitty.abandon();
        let continues = crate::kitty::parse(control).is_ok_and(|command| command.continues());
        let reply = match pending {
            Some(first) if continues => answer(
                first.answer_ids(),
                first.quiet,
                &Err(KittyError::new(
                    "EFBIG",
                    format!("a transfer may carry at most {MAX_KITTY_TRANSFER_BYTES} bytes"),
                )),
            ),
            _ => answer_dropped(control),
        };
        TerminalEffects {
            writes: reply.unwrap_or_default(),
            ..TerminalEffects::default()
        }
    }

    /// `a=t`, `a=T` and `a=q`: reads the image; keeps it unless it was a query, and
    /// places it for `a=T`.
    fn kitty_transmit(
        &mut self,
        command: &crate::kitty::Command,
        ids: &mut crate::kitty::AnswerIds,
        effects: &mut TerminalEffects,
    ) -> Result<(), crate::kitty::KittyError> {
        use crate::kitty::KittyError;
        if command.action == b'T' && command.virtual_placement {
            return Err(KittyError::new(
                "ENOTSUPPORTED",
                "Unicode placeholders are not supported",
            ));
        }
        let image = crate::kitty::load(command, self.allow_local_media)?;
        if command.action == b'q' {
            return Ok(());
        }
        let image = Arc::new(image);
        if command.id != 0 {
            // A new image under an id replaces the old one, and what showed it.
            self.images
                .retain(|placed| placed.kitty.is_none_or(|(id, _)| id != command.id));
        }
        let seq = self.next_image;
        self.next_image += 1;
        let id = self.kitty.store(command, image.clone(), seq);
        // An image sent with neither an id nor a number is never answered; one
        // sent with a number learns the id it was given.
        if command.number != 0 {
            ids.id = id;
        }
        let placed = if command.action == b'T' {
            self.kitty_place(id, &image, command, effects)
        } else {
            Ok(())
        };
        self.enforce_image_limits();
        placed
    }

    /// `a=p`: places an image transmitted before.
    fn kitty_put(
        &mut self,
        command: &crate::kitty::Command,
        ids: &mut crate::kitty::AnswerIds,
        effects: &mut TerminalEffects,
    ) -> Result<(), crate::kitty::KittyError> {
        use crate::kitty::KittyError;
        if command.virtual_placement {
            return Err(KittyError::new(
                "ENOTSUPPORTED",
                "Unicode placeholders are not supported",
            ));
        }
        let id = if command.id != 0 {
            command.id
        } else if command.number != 0 {
            self.kitty
                .newest_with_number(command.number)
                .ok_or_else(|| {
                    KittyError::new("ENOENT", format!("no image with number {}", command.number))
                })?
        } else {
            return Err(KittyError::new("EINVAL", "no image id or number"));
        };
        ids.id = id;
        let image = self
            .kitty
            .get(id)
            .ok_or_else(|| KittyError::new("ENOENT", format!("no image with id {id}")))?
            .image
            .clone();
        self.kitty_place(id, &image, command, effects)?;
        self.enforce_image_limits();
        Ok(())
    }

    /// Places a Kitty image at the cursor and, unless `C=1`, moves the cursor to the
    /// cell after the image's last column on its last row, as Kitty does (R10).
    fn kitty_place(
        &mut self,
        image_id: u32,
        image: &Arc<crate::sixel::SixelImage>,
        command: &crate::kitty::Command,
        effects: &mut TerminalEffects,
    ) -> Result<(), crate::kitty::KittyError> {
        /// Most rows or columns one placement may cover.
        const MAX_CELLS: usize = 1000;
        let shown = crate::kitty::crop(image, command.crop)?;
        let (cell_width, cell_height) = self.cell_pixels;
        let offset_x = (command.cell_offset[0] as f32)
            .min(cell_width - 1.0)
            .max(0.0);
        let offset_y = (command.cell_offset[1] as f32)
            .min(cell_height - 1.0)
            .max(0.0);
        let (source_width, source_height) = (shown.width as f32, shown.height as f32);
        let cells =
            |pixels: f32, cell: f32| ((pixels / cell).ceil().max(1.0) as usize).min(MAX_CELLS);
        let (width, height, cols, rows) = match (command.cols as usize, command.rows as usize) {
            (0, 0) => (
                source_width,
                source_height,
                cells(source_width + offset_x, cell_width),
                cells(source_height + offset_y, cell_height),
            ),
            (cols, 0) => {
                let cols = cols.min(MAX_CELLS);
                let width = (cols as f32 * cell_width - offset_x).max(1.0);
                let height = width * source_height / source_width;
                (width, height, cols, cells(height + offset_y, cell_height))
            }
            (0, rows) => {
                let rows = rows.min(MAX_CELLS);
                let height = (rows as f32 * cell_height - offset_y).max(1.0);
                let width = height * source_width / source_height;
                (width, height, cells(width + offset_x, cell_width), rows)
            }
            (cols, rows) => {
                let (cols, rows) = (cols.min(MAX_CELLS), rows.min(MAX_CELLS));
                (
                    (cols as f32 * cell_width - offset_x).max(1.0),
                    (rows as f32 * cell_height - offset_y).max(1.0),
                    cols,
                    rows,
                )
            }
        };
        if command.placement != 0 {
            // The same placement id moves the placement rather than adding one.
            self.images
                .retain(|placed| placed.kitty != Some((image_id, command.placement)));
        }
        let alternate = self.on_alternate_screen();
        let cursor = self.term.grid().cursor.point;
        let column = cursor.column.0;
        let (top, kept_rows) = if command.keep_cursor {
            // Nothing scrolls; the rows below the screen's bottom are not kept.
            let below = (self.grid.rows as i32 - cursor.line.0).max(1) as usize;
            (cursor.line.0, rows.min(below))
        } else {
            if rows > 1 {
                merge_effects(effects, self.feed_grid(&vec![b'\n'; rows - 1], false));
            }
            let bottom = self.term.grid().cursor.point.line.0;
            (bottom - i32::try_from(rows - 1).unwrap_or(i32::MAX), rows)
        };
        let stable = self.stable_line(top);
        if !command.keep_cursor {
            let next = column + cols;
            let movement = if next >= self.grid.cols {
                b"\r\n".to_vec()
            } else {
                format!("\x1b[{}G", next + 1).into_bytes()
            };
            merge_effects(effects, self.feed_grid(&movement, false));
        }
        let id = self.next_image;
        self.next_image += 1;
        self.images.push(PlacedImage {
            id,
            stable,
            column,
            rows: kept_rows,
            image: shown,
            alternate,
            covered: Vec::new(),
            cols,
            display: (width.round() as u32, height.round() as u32),
            offset: (offset_x as u32, offset_y as u32),
            z: command.z,
            kitty: Some((image_id, command.placement)),
        });
        Ok(())
    }

    /// `a=d`: deletes Kitty placements, and with an upper-case `d` the images that
    /// are no longer shown (R10).
    fn kitty_delete(&mut self, command: &crate::kitty::Command) {
        let free = command.delete.is_ascii_uppercase();
        let which = command.delete.to_ascii_lowercase();
        let alternate = self.on_alternate_screen();
        let history = self.term.grid().history_size() as i64;
        let first_on_screen = history + self.lines_dropped;
        let screen_rows = self.grid.rows as i64;
        let cursor = self.term.grid().cursor.point;
        let cursor_cell = (cursor.column.0 as i64, i64::from(cursor.line.0));
        // Cells are 1-based in the protocol.
        let asked_cell = (
            i64::from(command.crop[0]) - 1,
            i64::from(command.crop[1]) - 1,
        );
        let mut affected: Vec<u32> = Vec::new();
        let numbered = match which {
            b'n' => self.kitty.newest_with_number(command.number),
            _ => None,
        };
        match which {
            b'i' => affected.push(command.id),
            b'n' => affected.extend(numbered),
            _ => {}
        }
        let placement_matches =
            |placement: u32| command.placement == 0 || placement == command.placement;
        self.images.retain(|image| {
            let Some((image_id, placement)) = image.kitty else {
                return true;
            };
            if image.alternate != alternate {
                return true;
            }
            let top = image.stable - first_on_screen;
            let bottom = top + image.rows as i64;
            let left = image.column as i64;
            let right = left + image.cols as i64;
            let covers =
                |(x, y): (i64, i64)| (left..right).contains(&x) && (top..bottom).contains(&y);
            let delete = match which {
                b'a' => bottom > 0 && top < screen_rows,
                b'i' => image_id == command.id && placement_matches(placement),
                b'n' => Some(image_id) == numbered && placement_matches(placement),
                b'c' => covers(cursor_cell),
                b'p' => covers(asked_cell),
                b'q' => covers(asked_cell) && image.z == command.z,
                b'x' => (left..right).contains(&asked_cell.0),
                b'y' => (top..bottom).contains(&asked_cell.1),
                b'z' => image.z == command.z,
                b'r' => (command.crop[0]..=command.crop[1]).contains(&image_id),
                _ => false,
            };
            if delete {
                affected.push(image_id);
            }
            !delete
        });
        if free {
            for id in affected {
                let shown = self
                    .images
                    .iter()
                    .any(|image| image.kitty.is_some_and(|(image_id, _)| image_id == id));
                if !shown {
                    self.kitty.remove(id);
                }
            }
        }
    }

    /// The answer to `CSI 16 t`: one cell's size in pixels (R10).
    fn cell_size_report(&self) -> Vec<u8> {
        let (width, height) = self.cell_pixels;
        format!("\x1b[6;{};{}t", height.round() as u32, width.round() as u32).into_bytes()
    }

    /// Tells the effect sink the size `CSI 14 t` reports (R10).
    fn sync_text_area(&self) {
        if let Ok(mut state) = self.sink.state.lock() {
            state.text_area = TextArea {
                rows: self.grid.rows,
                cols: self.grid.cols,
                cell: self.cell_pixels,
            };
        }
    }

    /// Drops the images on the current screen (and, with `scrollback`, in its
    /// history too).
    fn clear_images(&mut self, alternate: bool, clear: ImageClear) {
        if clear == ImageClear::Reset {
            self.images.clear();
            // A reset forgets the transmitted Kitty images too, as Kitty does.
            self.kitty.clear();
            return;
        }
        if alternate != self.on_alternate_screen() {
            // A clear sent to the screen that is not the one the grid shows yet
            // (it was switched to earlier in the same write): that screen's images
            // go, all of them, as its history cannot be told apart from here.
            self.images.retain(|image| image.alternate != alternate);
            return;
        }
        let history = self.term.grid().history_size() as i64;
        let first_on_screen = history + self.lines_dropped;
        self.images.retain(|image| {
            if image.alternate != alternate {
                return true;
            }
            let in_history = image.stable + image.rows as i64 <= first_on_screen;
            match clear {
                // ED 2 erases the screen; images wholly in history stay.
                ImageClear::Screen => in_history,
                // ED 3 erases the history; images on screen stay.
                ImageClear::History => !in_history,
                ImageClear::Reset => false,
            }
        });
    }

    /// Drops images whose rows left the scrollback or had text written over them.
    fn drop_stale_images(&mut self) {
        let alternate = self.on_alternate_screen();
        let images = std::mem::take(&mut self.images);
        self.images = images
            .into_iter()
            .filter(|image| {
                // The other screen's images are judged when it is shown: its rows
                // are not the grid's rows now.
                if image.alternate != alternate {
                    return true;
                }
                // Its bottom row rotated out of the kept history: so did the rest.
                let last = image.stable + image.rows as i64 - 1;
                if self.line_from_stable(last).is_none() {
                    return false;
                }
                image.covered.iter().enumerate().all(|(offset, hash)| {
                    match self.line_from_stable(image.stable + offset as i64) {
                        Some(line) => text_hash(&self.line_text(Line(line))) == *hash,
                        // Rotated out of history at the top: still the same image.
                        None => true,
                    }
                })
            })
            .collect();
    }

    /// How many images this terminal keeps, on either screen.
    #[must_use]
    pub fn image_count(&self) -> usize {
        self.images.len()
    }

    /// Sets how long a command must run before its end is reported as a
    /// [`FinishedCommand`] (R2); `None` reports none.
    pub fn set_long_command_threshold(&mut self, threshold: Option<std::time::Duration>) {
        self.long_command = threshold;
    }

    /// The block that just ended, when it ran at least the threshold.
    fn long_command_finished(&self) -> Option<FinishedCommand> {
        let threshold = self.long_command?;
        let block = self.blocks.last_finished()?;
        let duration = block.duration?;
        if duration < threshold {
            return None;
        }
        Some(FinishedCommand {
            command: block.command.chars().take(MAX_FINISHED_COMMAND).collect(),
            status: block.status,
            duration,
        })
    }

    /// Resizes the grid, keeping the history.
    ///
    /// A new width re-wraps lines and a new height moves rows between the screen
    /// and the history; neither is a row leaving the scrollback. Anchors taken
    /// before the resize ([`LineAnchor`], command-block marks, images) keep naming
    /// the same text afterwards, as long as that text is still kept.
    pub fn resize(&mut self, grid: GridSize) {
        let grid = grid.clamped();
        if grid == self.grid {
            return;
        }
        if grid.cols == self.grid.cols && grid.rows == self.grid.rows {
            self.grid = grid;
            return;
        }
        let rewrapped = grid.cols != self.grid.cols;
        let old_cols = self.grid.cols;
        // The alternate grid is the one readable while it shows; the primary grid
        // behind it cannot be matched, so its anchors are left as they were.
        let before = (!self.on_alternate_screen()).then(|| self.logical_lines());
        self.term.resize(grid);
        self.grid = grid;
        self.sync_text_area();
        match before {
            Some(before) => {
                self.last_history = self.history();
                let after = self.logical_lines();
                self.record_reflow(&before, &after, old_cols);
            }
            None => self.note_history(),
        }
        // A new width re-wraps lines, so an image's rows no longer stand where its
        // anchor says: it goes rather than being drawn over other text (R4). A new
        // height keeps them; any row that changed still takes its image with it.
        if rewrapped {
            self.images.clear();
        } else if !self.images.is_empty() {
            self.drop_stale_images();
        }
    }

    /// Logical lines of the active grid from the top of the history down, with
    /// the stable line of each first row and a hash of the text.
    fn logical_lines(&self) -> Vec<LogicalLine> {
        let grid = self.term.grid();
        let top = grid.topmost_line().0;
        let bottom = grid.bottommost_line().0;
        let last = grid.last_column();
        let mut lines = Vec::new();
        // An FNV-style hash of the text without trailing blanks: spaces are only
        // mixed in once something follows them.
        let mut hash = FNV_OFFSET;
        let mut spaces = 0usize;
        let mut blank = true;
        let mut start = top;
        // Cells so far and up to the last one that is not blank; the padding a
        // wide character leaves at the end of a row is not a cell of the text.
        let (mut count, mut cells) = (0usize, 0usize);
        for line in top..=bottom {
            let row = &grid[Line(line)];
            // `for_each` takes the cells a scrollback row left out in one go.
            row.into_iter().for_each(|cell| {
                if cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                    return;
                }
                count += 1;
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    cells = count;
                    return;
                }
                if cell.c == ' ' || cell.c == '\0' {
                    spaces += 1;
                    return;
                }
                cells = count;
                for _ in 0..spaces {
                    hash = (hash ^ u64::from(b' ')).wrapping_mul(FNV_PRIME);
                }
                spaces = 0;
                blank = false;
                hash = (hash ^ u64::from(u32::from(cell.c))).wrapping_mul(FNV_PRIME);
            });
            if line < bottom && row[last].flags.contains(Flags::WRAPLINE) {
                continue;
            }
            lines.push(LogicalLine {
                start: self.stable_line(start),
                rows: i64::from(line - start + 1),
                cells,
                hash,
                blank,
            });
            (count, cells) = (0, 0);
            hash = FNV_OFFSET;
            spaces = 0;
            blank = true;
            start = line + 1;
        }
        lines
    }

    /// Moves the anchors this terminal holds through a resize, and keeps the map
    /// for [`LineAnchor`]s held elsewhere.
    fn record_reflow(&mut self, before: &[LogicalLine], after: &[LogicalLine], old_cols: usize) {
        let matched = Reflow::match_lines(before, after);
        let reflow = Reflow::from_matches(before, after, &matched, old_cols, self.grid.cols);
        if reflow.is_identity() {
            // No row moved, so every line keeps its rows; a new width only
            // changes how many cells a later row holds.
            for line in self.tracked.lines.values_mut() {
                line.cols = self.grid.cols;
            }
            return;
        }
        self.blocks
            .remap_anchors(|stable, column| reflow.map(stable, column));
        for image in &mut self.images {
            image.stable = reflow.map(image.stable, image.column).0;
        }
        self.tracked = self.carry_lines(before, after, &matched, old_cols);
        // The oldest row kept is the top of the grid now, the first row of its
        // line after the re-wrap.
        self.top_start = self.lines_dropped;
        self.anchor_epoch += 1;
        #[cfg(test)]
        self.resizes.push((self.anchor_epoch, reflow));
    }

    /// The line table after a resize that moved the `matched` lines.
    ///
    /// Each line before the resize is named as an anchor on it names it
    /// ([`LineTable::name`], with the epoch that ends now) and carried to the
    /// line it became, with the cells the resize cut from its start. Blank
    /// lines below the last text follow it row for row, as in [`Reflow`]; any
    /// other line the match did not keep is not carried, and anchors on it
    /// read as gone.
    fn carry_lines(
        &self,
        before: &[LogicalLine],
        after: &[LogicalLine],
        matched: &[LineMatch],
        old_cols: usize,
    ) -> LineTable {
        let mut table = LineTable::default();
        let mut carry = |old: usize, new: usize, lost: usize| {
            let (was, is) = (&before[old], &after[new]);
            // The oldest line may have lost its first rows to the scrollback;
            // it still starts where it did.
            let start = if old == 0 {
                self.top_start.min(was.start)
            } else {
                was.start
            };
            let (key, cell) = self
                .tracked
                .name(start, was.start, self.anchor_epoch, old_cols);
            table.insert(
                key,
                TrackedLine {
                    first: is.start,
                    rows: is.rows,
                    cols: self.grid.cols,
                    skip: cell + lost,
                },
            );
        };
        for &(old, new, lost) in matched {
            carry(old, new, lost);
        }
        if let Some(&(old, new, _)) = matched.first() {
            let below = after[new].start + after[new].rows - before[old].start - before[old].rows;
            let mut next = new + 1;
            for (index, was) in before.iter().enumerate().skip(old + 1) {
                let target = was.start + below;
                while next < after.len() && after[next].start < target {
                    next += 1;
                }
                if next < after.len() && after[next].start == target {
                    carry(index, next, 0);
                    next += 1;
                }
            }
        }
        table
    }

    /// The stable line an anchor names now, after the resizes since it was taken.
    ///
    /// An anchor from before the last resize is read through its logical line:
    /// the row that holds its cell now, the line's last row for a cell past the
    /// line's end, and a row above the oldest kept one when the cell or the
    /// whole line left the scrollback.
    fn anchor_stable(&self, anchor: LineAnchor) -> i64 {
        if anchor.epoch == self.anchor_epoch || anchor.epoch < self.origin_epoch {
            return anchor.stable;
        }
        let gone = self.lines_dropped - 1;
        let Some(line) = self.tracked.lines.get(&anchor.line) else {
            return gone;
        };
        let Some(cell) = anchor.cell.checked_sub(line.skip) else {
            return gone;
        };
        let row = i64::try_from(cell / line.cols.max(1)).unwrap_or(i64::MAX);
        line.first + row.min(line.rows - 1).max(0)
    }

    /// The grid line of `anchor` read through every resize since it was taken,
    /// one by one: what [`line_of`](Self::line_of) must agree with.
    #[cfg(test)]
    fn line_of_one_by_one(&self, anchor: LineAnchor) -> Option<i32> {
        let mut at = (anchor.stable, 0);
        if anchor.epoch >= self.origin_epoch {
            for (epoch, reflow) in &self.resizes {
                if *epoch > anchor.epoch {
                    at = reflow.map(at.0, at.1);
                }
            }
        }
        self.line_from_stable(at.0)
    }

    /// The working directory the shell last reported with OSC 7 (R15).
    ///
    /// `None` means this shell has not said where it is, which is not the login
    /// directory and not a guess: the file view says so instead of showing a path
    /// nobody stated.
    #[must_use]
    pub fn directory(&self) -> Option<&str> {
        self.directory.as_ref().map(WorkingDirectory::path)
    }

    /// The full OSC 7 report, including the host, for local launch validation.
    #[must_use]
    pub fn directory_report(&self) -> Option<&WorkingDirectory> {
        self.directory.as_ref()
    }

    /// Current grid size.
    #[must_use]
    pub fn grid(&self) -> GridSize {
        self.grid
    }

    /// Active terminal modes.
    #[must_use]
    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    /// The title the program last set.
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Lines the viewport is scrolled back by.
    #[must_use]
    pub fn display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }

    /// Lines of history above the screen.
    #[must_use]
    pub fn history(&self) -> usize {
        self.term.grid().history_size()
    }

    /// Moves the viewport through the history.
    ///
    /// Only the viewport moves: input, the cursor and the shell's own scroll
    /// position are untouched, which is what makes looking back safe.
    pub fn scroll(&mut self, lines: i32) {
        if lines == 0 {
            return;
        }
        self.term.scroll_display(Scroll::Delta(lines));
    }

    /// Jumps back to the live output.
    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    /// Clears the visible primary screen and scrollback history without writing to the PTY.
    ///
    /// Full-screen alternate programs own their screen and are left untouched.
    pub fn clear_screen_and_scrollback(&mut self) {
        // The primary screen's images go with its text (R4).
        self.images.retain(|image| image.alternate);
        if self.on_alternate_screen() {
            return;
        }
        self.parser.advance(&mut self.term, b"\x1b[H\x1b[2J\x1b[3J");
        // These bytes bypass `feed_grid`, so its note of an ESC that ended the last
        // read has to be cleared here: the parser has since consumed a whole
        // sequence, and a `c` that comes next is text, not a full reset.
        self.escape_pending = false;
        self.term.scroll_display(Scroll::Bottom);
        self.term.selection = None;
        self.blocks = self.blocks.cleared();
        self.running_output_dirty.store(false, Ordering::Release);
        self.parser_state = ParserState::Ground;
        self.completion_echo = CompletionEcho::Ready;
        self.lines_dropped = 0;
        self.last_history = 0;
        // Earlier anchors named rows that are gone; they are no longer carried.
        self.tracked = LineTable::default();
        self.top_start = 0;
        #[cfg(test)]
        self.resizes.clear();
        self.anchor_epoch += 1;
        self.origin_epoch = self.anchor_epoch;
    }

    /// Returns the openable `http(s)://` link at viewport `(row, column)` when on the
    /// primary screen.
    #[must_use]
    pub fn http_link_at(&self, row: usize, column: usize) -> Option<DetectedLink> {
        if self.on_alternate_screen() || row >= self.grid.rows || column >= self.grid.cols {
            return None;
        }
        self.snapshot().http_link_at(row, column)
    }

    /// The declared OSC 8 link under the pointer. Ordinary hover probes only
    /// the cell under the pointer before collecting a linked target's visible spans.
    #[must_use]
    pub fn hyperlink_at(&self, row: usize, column: usize) -> Option<DetectedLink> {
        if row >= self.grid.rows || column >= self.grid.cols {
            return None;
        }
        let mut point = self.grid_point(row, column);
        let grid = self.term.grid();
        if grid[point].flags.contains(Flags::WIDE_CHAR_SPACER) {
            point.column.0 = point.column.0.checked_sub(1)?;
        }
        grid[point].hyperlink()?;
        self.snapshot().hyperlink_at(row, column)
    }

    /// The link at viewport `(row, column)`: an OSC 8 hyperlink on either screen,
    /// else recognized `http(s)://` text on the primary screen (R1).
    #[must_use]
    pub fn link_at(&self, row: usize, column: usize) -> Option<DetectedLink> {
        if row >= self.grid.rows || column >= self.grid.cols {
            return None;
        }
        self.snapshot().link_at(row, column)
    }

    /// The file path at viewport `(row, column)` on the primary screen (R6).
    ///
    /// Only the hovered row is read, not the whole screen, so it is cheap enough to
    /// call on every pointer move. A cell carrying an OSC 8 link belongs to that
    /// link, and the alternate screen's layout belongs to its program, so neither
    /// yields a path.
    #[must_use]
    pub fn path_link_at(&self, row: usize, column: usize) -> Option<PathLink> {
        if self.on_alternate_screen() || row >= self.grid.rows || column >= self.grid.cols {
            return None;
        }
        let point = self.grid_point(row, column);
        let grid = self.term.grid();
        let cells = &grid[point.line];
        let mut line = String::new();
        // For each byte of `line`, the grid columns of the cell it came from.
        let mut byte_columns: Vec<Range<usize>> = Vec::new();
        let mut hovered_byte = None;
        for index in 0..self.grid.cols {
            let cell = &cells[Column(index)];
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let width = if cell.flags.contains(Flags::WIDE_CHAR) {
                2
            } else {
                1
            };
            let columns = index..index + width;
            if columns.contains(&column) {
                if cell.hyperlink().is_some() {
                    return None;
                }
                hovered_byte = Some(line.len());
            }
            let start = line.len();
            if cell.flags.contains(Flags::HIDDEN) || cell.c == '\t' || cell.c == '\0' {
                line.push(' ');
            } else {
                line.push(cell.c);
                if let Some(marks) = cell.zerowidth() {
                    line.extend(marks.iter());
                }
            }
            byte_columns.extend(std::iter::repeat_n(columns, line.len() - start));
        }
        let found = crate::highlight::path_at(&line, hovered_byte?)?;
        let start = byte_columns.get(found.range.start)?.start;
        let end = byte_columns.get(found.range.end.checked_sub(1)?)?.end;
        Some(PathLink {
            path: found.path,
            line: found.line,
            col: found.col,
            row,
            span: start..end,
        })
    }

    /// Starts a mouse selection at a viewport row and column.
    ///
    /// `side` is the half of the cell the pointer is in. A selection's edges are
    /// between cells, as in other terminals: a drag that starts on the left half of
    /// a character takes it, one that starts on its right half leaves it out, in
    /// whichever direction the drag then goes.
    pub fn begin_selection(&mut self, row: usize, column: usize, side: Side, kind: SelectionType) {
        let point = self.grid_point(row, column);
        self.term.selection = Some(Selection::new(kind, point, side));
    }

    /// Starts a mouse selection at a grid line and column.
    ///
    /// Out-of-range lines clamp to the oldest scrollback row or the live bottom.
    pub fn begin_selection_at_line(
        &mut self,
        line: i32,
        column: usize,
        side: Side,
        kind: SelectionType,
    ) {
        let history = self.history() as i64;
        let top = -history;
        let bottom = self.term.grid().screen_lines().saturating_sub(1) as i64;
        let clamped = i32::try_from(i64::from(line).clamp(top, bottom)).unwrap_or(0);
        let column = column.min(self.grid.cols.saturating_sub(1));
        let point = Point::new(Line(clamped), Column(column));
        self.term.selection = Some(Selection::new(kind, point, side));
    }

    /// Starts a mouse selection at an anchored grid line and column.
    ///
    /// If the anchored row has rotated out of scrollback or past the live bottom,
    /// it clamps to the nearest row still in the grid.
    pub fn begin_selection_at_anchor(
        &mut self,
        anchor: LineAnchor,
        column: usize,
        side: Side,
        kind: SelectionType,
    ) {
        let line = self.line_of(anchor).unwrap_or_else(|| {
            let history = self.history() as i64;
            let top = -history;
            let bottom = self.term.grid().screen_lines().saturating_sub(1) as i64;
            let raw = self.anchor_stable(anchor) - self.lines_dropped - history;
            i32::try_from(raw.clamp(top, bottom)).unwrap_or(0)
        });
        self.begin_selection_at_line(line, column, side, kind);
    }

    /// Starts a selection at the cursor's cell, on its left edge.
    ///
    /// It is what Shift+click extends when nothing is selected yet: the text
    /// between the cursor and the click.
    pub fn begin_selection_at_cursor(&mut self) {
        let point = self.term.grid().cursor.point;
        self.term.selection = Some(Selection::new(SelectionType::Simple, point, Side::Left));
    }

    /// Moves the free end of the selection to a viewport row and column, on the
    /// `side` half of that cell.
    pub fn extend_selection(&mut self, row: usize, column: usize, side: Side) {
        let point = self.grid_point(row, column);
        if let Some(selection) = self.term.selection.as_mut() {
            selection.update(point, side);
        }
    }

    /// The kind of the selection being kept, even one that covers nothing yet.
    #[must_use]
    pub fn selection_kind(&self) -> Option<SelectionType> {
        self.term.selection.as_ref().map(|selection| selection.ty)
    }

    /// Removes the selection.
    pub fn clear_selection(&mut self) {
        self.term.selection = None;
    }

    /// Whether a non-empty selection exists.
    #[must_use]
    pub fn has_selection(&self) -> bool {
        self.selection_range().is_some()
    }

    /// The grid range of the current selection.
    #[must_use]
    pub fn selection_range(&self) -> Option<SelectionRange> {
        self.term
            .selection
            .as_ref()
            .and_then(|s| s.to_range(&self.term))
    }

    /// The selected text, ready for the clipboard.
    #[must_use]
    pub fn selection_text(&self) -> Option<String> {
        self.term.selection_to_string()
    }

    /// Samples up to `max_lines` and `max_bytes` from the tail of the terminal
    /// scrollback and screen without mutating selection or viewport state (R6, R8).
    ///
    /// Trailing blank screen rows below the last visible line are omitted, while
    /// soft-wrapped rows are rejoined into logical lines. When the newest line
    /// alone exceeds `max_bytes`, its tail is sliced at a valid UTF-8 character
    /// boundary.
    #[must_use]
    pub fn tail_text(&self, max_lines: usize, max_bytes: usize) -> BoundedTerminalText {
        let grid = self.term.grid();
        if grid.columns() == 0 {
            return BoundedTerminalText::default();
        }
        let top = grid.topmost_line().0;
        let bottom = grid.bottommost_line().0;
        if top > bottom {
            return BoundedTerminalText::default();
        }
        let last_col = grid.last_column();

        let mut last_content_row = None;
        for row in (top..=bottom).rev() {
            if Self::row_has_visible_content(&grid[Line(row)]) {
                last_content_row = Some(row);
                break;
            }
        }
        let Some(last_content_row) = last_content_row else {
            return BoundedTerminalText::default();
        };

        let mut total_lines = 0usize;
        for row in top..=last_content_row {
            if row == last_content_row || !grid[Line(row)][last_col].flags.contains(Flags::WRAPLINE)
            {
                total_lines += 1;
            }
        }

        if max_lines == 0 || max_bytes == 0 {
            return BoundedTerminalText {
                text: String::new(),
                lines_returned: 0,
                total_lines,
                truncated: true,
            };
        }

        let mut kept_lines: Vec<String> = Vec::new();
        let mut used_bytes = 0usize;
        let mut truncated_by_bytes = false;
        let mut end_row = last_content_row;

        while kept_lines.len() < max_lines {
            let mut start_row = end_row;
            while start_row > top
                && grid[Line(start_row - 1)][last_col]
                    .flags
                    .contains(Flags::WRAPLINE)
            {
                start_row -= 1;
            }

            let mut line = String::new();
            for row in start_row..=end_row {
                line.push_str(&self.line_text(Line(row)));
            }
            line.truncate(line.trim_end_matches(' ').len());

            if kept_lines.is_empty() {
                if line.len() <= max_bytes {
                    used_bytes = line.len();
                    kept_lines.push(line);
                } else {
                    truncated_by_bytes = true;
                    let mut start = line.len() - max_bytes;
                    while !line.is_char_boundary(start) {
                        start += 1;
                    }
                    let slice = &line[start..];
                    if !slice.is_empty() {
                        kept_lines.push(slice.to_owned());
                    }
                    break;
                }
            } else {
                let needed = line.len().saturating_add(1);
                if used_bytes.saturating_add(needed) > max_bytes {
                    truncated_by_bytes = true;
                    break;
                }
                used_bytes += needed;
                kept_lines.push(line);
            }

            if start_row == top {
                break;
            }
            end_row = start_row - 1;
        }

        kept_lines.reverse();
        let lines_returned = kept_lines.len();
        let truncated = lines_returned < total_lines || truncated_by_bytes;
        BoundedTerminalText {
            text: kept_lines.join("\n"),
            lines_returned,
            total_lines,
            truncated,
        }
    }

    fn row_has_visible_content(
        row: &alacritty_terminal::grid::Row<alacritty_terminal::term::cell::Cell>,
    ) -> bool {
        let len = row.line_length().0;
        for column in 0..len {
            let cell = &row[Column(column)];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            if (cell.c != ' ' && cell.c != '\0') || cell.zerowidth().is_some() {
                return true;
            }
        }
        false
    }

    /// Selects a whole row, which is what a triple click does in other terminals.
    pub fn select_row(&mut self, row: usize) {
        let start = self.grid_point(row, 0);
        let end = self.grid_point(row, self.grid.cols.saturating_sub(1));
        let mut selection = Selection::new(SelectionType::Lines, start, Side::Left);
        selection.update(end, Side::Left);
        self.term.selection = Some(selection);
    }

    /// Selects every line from the top of scrollback through the bottom of the screen.
    pub fn select_all(&mut self) {
        let grid = self.term.grid();
        let cols = grid.columns();
        if cols == 0 {
            return;
        }
        let start = Point::new(grid.topmost_line(), Column(0));
        let end = Point::new(grid.bottommost_line(), Column(cols - 1));
        let mut selection = Selection::new(SelectionType::Lines, start, Side::Left);
        selection.update(end, Side::Right);
        self.term.selection = Some(selection);
    }

    /// A picture of the visible grid.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        let content = self.term.renderable_content();
        let display_offset = content.display_offset;
        let selection = content.selection;
        let mut rows: Vec<_> = (0..self.grid.rows)
            .map(|_| RenderedRow {
                cells: Vec::with_capacity(self.grid.cols),
                links: Vec::new(),
            })
            .collect();
        // Which cells the program left in the default ink: only those may be
        // highlighted, so a program's own colours always win.
        let alternate = content.mode.contains(TermMode::ALT_SCREEN);
        let builtin = self.highlight && !alternate;
        // Custom keyword rules (R5) and trigger highlights (R3) do not follow the
        // built-in output-highlight switch, and like built-in highlights they
        // never recolour a full-screen alternate-screen program.
        let global_custom = (!alternate && !self.global_custom_highlights.is_empty())
            .then_some(self.global_custom_highlights.as_ref());
        let session_custom = (!alternate && !self.session_custom_highlights.is_empty())
            .then_some(self.session_custom_highlights.as_ref());
        let user: &[crate::highlight::UserHighlight] = if alternate {
            &[]
        } else {
            &self.user_highlights
        };
        let highlight =
            builtin || global_custom.is_some() || session_custom.is_some() || !user.is_empty();
        let mut ink = RowHighlighter::default();
        let mut current_row = 0;

        // Row by row: looking every cell up in the grid takes longer, most of all for
        // the blank cells a scrollback row does not hold.
        let grid = self.term.grid();
        for viewport in 0..rows.len().min(grid.screen_lines()) {
            let line = viewport_to_point(display_offset, Point::new(viewport, Column(0))).line;
            for (column, cell) in grid[line].into_iter().enumerate() {
                let point = Point::new(line, Column(column));
                if highlight && viewport != current_row {
                    ink.finish(
                        &mut rows[current_row],
                        builtin,
                        global_custom,
                        session_custom,
                        user,
                    );
                    current_row = viewport;
                }
                let row = &mut rows[viewport];
                // A wide character already covers the next column, so its spacer is
                // not drawn: drawing it would push the rest of the row one cell right.
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }

                if let Some(link) = cell.hyperlink() {
                    let width = if cell.flags.contains(Flags::WIDE_CHAR) {
                        2
                    } else {
                        1
                    };
                    push_link_span(&mut row.links, point.column.0, width, &link);
                }

                let hidden = cell.flags.contains(Flags::HIDDEN);
                if highlight {
                    let is_plain = matches!(
                        cell.fg,
                        alacritty_terminal::vte::ansi::Color::Named(NamedColor::Foreground)
                    ) && !cell.flags.contains(Flags::INVERSE);
                    ink.plain.push(is_plain);
                    ink.has_plain |= is_plain;
                    if !hidden && ((cell.c != ' ' && cell.c != '\t') || cell.zerowidth().is_some())
                    {
                        ink.text_cells = row.cells.len() + 1;
                    }
                }
                let mut foreground = palette::resolve(cell.fg, content.colors);
                let mut background = palette::resolve(cell.bg, content.colors);
                if cell.flags.contains(Flags::INVERSE) {
                    std::mem::swap(&mut foreground, &mut background);
                }

                let text = if hidden {
                    SmolStr::new_inline(" ")
                } else {
                    // A tab is the marker the grid keeps for the stop it covers: the
                    // cells after it are already blank, so it is drawn as the blank it
                    // stands for. Drawn as a tab, its width is not a cell's — a tab
                    // inside a run of text is not one advance wide — and every column
                    // after it in the line drifts. "ls" pads its columns with tabs.
                    let base = if cell.c == '\t' { ' ' } else { cell.c };
                    match cell.zerowidth() {
                        Some(marks) => std::iter::once(base).chain(marks.iter().copied()).collect(),
                        None => SmolStr::new_inline(base.encode_utf8(&mut [0; 4])),
                    }
                };

                row.cells.push(RenderedCell {
                    text,
                    foreground,
                    background,
                    attributes: CellAttributes {
                        bold: cell.flags.contains(Flags::BOLD),
                        dim: cell.flags.contains(Flags::DIM),
                        italic: cell.flags.contains(Flags::ITALIC),
                        underline: cell.flags.contains(Flags::UNDERLINE),
                        strikethrough: cell.flags.contains(Flags::STRIKEOUT),
                    },
                    width: if cell.flags.contains(Flags::WIDE_CHAR) {
                        2
                    } else {
                        1
                    },
                    selected: selection.is_some_and(|range| {
                        range.contains(point)
                            || (cell.flags.contains(Flags::WIDE_CHAR)
                                && range.contains(Point::new(point.line, point.column + 1)))
                    }),
                });
            }
        }

        if highlight {
            ink.finish(
                &mut rows[current_row],
                builtin,
                global_custom,
                session_custom,
                user,
            );
        }

        let images = self.visible_images(display_offset);
        Snapshot {
            rows,
            cursor: self.viewport_cursor(display_offset, content.cursor),
            grid: self.grid,
            display_offset,
            history: self.term.grid().history_size(),
            mode: content.mode,
            images,
        }
    }

    /// The images of the screen on show that reach into the viewport (R4).
    fn visible_images(&self, display_offset: usize) -> Vec<VisibleImage> {
        if self.images.is_empty() {
            return Vec::new();
        }
        let alternate = self.on_alternate_screen();
        let viewport_rows = self.grid.rows as i64;
        let history = self.term.grid().history_size() as i64;
        self.images
            .iter()
            .filter(|image| image.alternate == alternate)
            .filter_map(|image| {
                // Stable line -> grid line -> viewport row.
                let line = image.stable - self.lines_dropped - history;
                let row = line + display_offset as i64;
                let bottom = row + image.rows as i64;
                if bottom <= 0 || row >= viewport_rows {
                    return None;
                }
                Some(VisibleImage {
                    id: image.id,
                    row: i32::try_from(row).ok()?,
                    column: image.column,
                    image: image.image.clone(),
                    display_size: image.display,
                    cell_offset: image.offset,
                    z_index: image.z,
                })
            })
            .collect()
    }

    /// Cursor geometry for input methods that only need its screen position.
    #[must_use]
    pub fn visible_cursor(&self) -> Option<RenderedCursor> {
        let content = self.term.renderable_content();
        self.viewport_cursor(content.display_offset, content.cursor)
    }

    fn viewport_cursor(
        &self,
        display_offset: usize,
        cursor: alacritty_terminal::term::RenderableCursor,
    ) -> Option<RenderedCursor> {
        point_to_viewport(display_offset, cursor.point)
            .filter(|point| point.line < self.grid.rows)
            .map(|point| RenderedCursor {
                row: point.line,
                column: point.column.0,
                shape: cursor.shape,
            })
    }

    /// Turns the colouring of addresses, links and failures in plain output on or off.
    pub fn set_highlight(&mut self, on: bool) {
        self.highlight = on;
    }

    /// Sets the highlights the user's triggers ask for (R3), replacing the previous
    /// ones. They are drawn whatever [`Self::set_highlight`] says, never on the
    /// alternate screen, and win over the built-in colours where both match.
    pub fn set_user_highlights(&mut self, highlights: Vec<crate::highlight::UserHighlight>) {
        self.user_highlights = highlights;
    }

    /// Replaces the precompiled global custom keyword highlight rules (R5).
    ///
    /// Accepts either a [`CompiledCustomRules`] value or a shared
    /// `Arc<CompiledCustomRules>` so broadcasting updated global rules across
    /// open terminal panes performs zero regex compilation.
    pub fn set_global_custom_highlights(&mut self, rules: impl Into<Arc<CompiledCustomRules>>) {
        self.global_custom_highlights = rules.into();
    }

    /// Currently attached global custom keyword highlight rules (R5).
    #[must_use]
    pub fn global_custom_highlights(&self) -> &CompiledCustomRules {
        &self.global_custom_highlights
    }

    /// Replaces the precompiled session-scoped custom keyword highlight rules (R5).
    ///
    /// Session-scoped rules paint after global custom rules so they override
    /// global rules where both match the same span.
    pub fn set_session_custom_highlights(&mut self, rules: impl Into<Arc<CompiledCustomRules>>) {
        self.session_custom_highlights = rules.into();
    }

    /// Currently attached session-scoped custom keyword highlight rules (R5).
    #[must_use]
    pub fn session_custom_highlights(&self) -> &CompiledCustomRules {
        &self.session_custom_highlights
    }

    /// Configured minimum and maximum command lengths eligible for inline
    /// history suggestions (R5).
    #[must_use]
    pub fn history_completion_bounds(&self) -> HistoryCompletionBounds {
        self.history_completion_bounds
    }

    /// Updates the minimum and maximum command length bounds for inline history
    /// suggestions, clamping into supported limits (R5).
    pub fn set_history_completion_bounds(&mut self, min_len: usize, max_len: usize) {
        self.history_completion_bounds = HistoryCompletionBounds::new(min_len, max_len);
    }

    /// Chooses classic or command-block presentation.
    ///
    /// Switching does not clear the grid, the scrollback, or blocks already
    /// recorded. Choosing command blocks again clears an integration-failure flag
    /// so a later real marker can be shown; it does not replay or rewrite output.
    pub fn set_presentation(&mut self, mode: TerminalMode) {
        self.presentation = mode;
        if mode == TerminalMode::Integrated {
            self.blocks.clear_failure();
        }
    }

    /// The presentation the user asked for, not the one on screen.
    ///
    /// The screen falls back to the classic grid while the alternate screen is
    /// active, while no shell integration has been seen, or after integration fails.
    #[must_use]
    pub fn presentation(&self) -> TerminalMode {
        self.presentation
    }

    /// Whether command blocks may be drawn over this terminal.
    ///
    /// False on the alternate screen, in classic mode, when the shell has not
    /// reported a block, and after integration has failed. The grid is unaffected.
    #[must_use]
    pub fn shows_command_blocks(&self) -> bool {
        self.presentation == TerminalMode::Integrated
            && !self.mode().contains(TermMode::ALT_SCREEN)
            && !self.blocks.failed()
            && self.blocks.has_blocks()
    }

    /// Whether the screen is the classic grid rather than command blocks.
    #[must_use]
    pub fn shows_classic_grid(&self) -> bool {
        !self.shows_command_blocks()
    }

    /// Whether shell integration was seen and then stopped being trustworthy.
    ///
    /// A missing exit code is not a failure of the integration: the block stays
    /// unknown. An unreadable exit field, or [`TerminalCore::invalidate_integration`],
    /// is.
    #[must_use]
    pub fn integration_failed(&self) -> bool {
        self.blocks.failed()
    }

    /// Drops back to the classic grid because integration can no longer be trusted.
    ///
    /// The grid and the recorded blocks stay. A running command becomes unknown,
    /// never success.
    pub fn invalidate_integration(&mut self) {
        if self.blocks.in_output() {
            self.sync_running_output();
        }
        self.running_output_dirty.store(false, Ordering::Release);
        self.blocks.fail();
    }

    /// Finished commands, plus the one still running once input or output started.
    ///
    /// A prompt marker alone is not a block. The order is the order the shell
    /// started them.
    #[must_use]
    pub fn command_blocks(&self) -> Vec<CommandBlock> {
        self.recent_command_blocks(usize::MAX)
            .1
            .map(Cow::into_owned)
            .collect()
    }

    /// Returns the retained count and up to `limit` newest blocks, oldest first.
    pub fn recent_command_blocks(
        &self,
        limit: usize,
    ) -> (
        usize,
        impl DoubleEndedIterator<Item = Cow<'_, CommandBlock>>,
    ) {
        self.sync_running_output();
        self.blocks.recent(limit)
    }

    /// A shell may also populate its input buffer without a local key event.
    /// If an input marker exists, never append Enter to an ambiguous editor.
    ///
    /// Note: checking the live input line must not depend on `display_offset()`,
    /// otherwise scrolling up in scrollback would falsely claim the prompt has
    /// unsubmitted input and block reviewed command execution.
    #[must_use]
    pub fn has_unsubmitted_input(&self) -> bool {
        self.blocks.in_input()
            && (matches!(self.completion_echo, CompletionEcho::NextPrompt)
                || self
                    .live_input_line_prefix()
                    .is_none_or(|line| !line.is_empty()))
    }

    /// An explicit empty input marker confirms that a previously submitted
    /// line is no longer awaiting continuation.
    #[must_use]
    pub fn at_empty_shell_prompt(&self) -> bool {
        self.blocks.in_input() && !self.has_unsubmitted_input()
    }

    /// An existing foreground program may consume input as data.
    #[must_use]
    pub fn in_command_output(&self) -> bool {
        self.blocks.in_output()
    }

    /// The first command block that can belong to a new submission.
    /// Supply the previous reservation to keep adjacent submissions distinct
    /// while their shell integration markers are still in flight.
    #[must_use]
    pub fn submission_block_id(&self, previous: Option<CommandBlockId>) -> CommandBlockId {
        self.blocks.submission_id(
            matches!(self.completion_echo, CompletionEcho::NextPrompt),
            previous,
        )
    }

    /// A number that differs after every block add, update or eviction (R5).
    ///
    /// A list of ids from [`TerminalCore::search_block_ids`] stays valid while
    /// this number and the query, filter and options it was built for are the same.
    #[must_use]
    pub fn block_generation(&self) -> u64 {
        self.sync_running_output();
        self.blocks.generation()
    }

    /// Ids of the blocks whose command or output matches `query`, limited by
    /// `filter`, in display order: oldest first, the running block last (R5).
    ///
    /// The same blocks as [`TerminalCore::search_blocks`], without copying any of
    /// them. An unusable expression is the same [`SearchFailure`].
    pub fn search_block_ids(
        &self,
        query: &str,
        filter: BlockFilter,
        options: SearchOptions,
    ) -> Result<Vec<CommandBlockId>, SearchFailure> {
        self.sync_running_output();
        self.blocks.search_ids(query, filter, options)
    }

    /// One block by id, finished or running; `None` once it has been evicted.
    ///
    /// This clones the retained output as well as the command. Use it only where
    /// that output is really consumed - the open details or a copy action - and use
    /// [`TerminalCore::command_block_meta`] or [`TerminalCore::command_block_command`]
    /// for list rows (R5).
    #[must_use]
    pub fn command_block(&self, id: CommandBlockId) -> Option<CommandBlock> {
        if self.blocks.is_open_id(id) {
            self.sync_running_output();
        }
        self.blocks.get(id)
    }

    /// Locate this execution, even if another one used exactly the same text.
    /// The input marker is preferred. Shells that omit it can still report the
    /// start of the output. Positions expire independently of the retained copy.
    #[must_use]
    pub fn command_block_line(&self, id: CommandBlockId) -> Option<i32> {
        if self.on_alternate_screen() {
            return None;
        }
        let anchor = self.blocks.command_anchor(id)?;
        self.line_from_stable(anchor.stable)
    }

    /// Lightweight list metadata of one block, without copying its text (R5).
    #[must_use]
    pub fn command_block_meta(&self, id: CommandBlockId) -> Option<CommandBlockMeta> {
        self.blocks.meta(id)
    }

    /// The command text of one block, without touching its retained output (R5).
    #[must_use]
    pub fn command_block_command(&self, id: CommandBlockId) -> Option<String> {
        self.blocks.command(id)
    }

    /// Blocks whose command or output matches `query`, limited by `filter`.
    ///
    /// An empty query matches every block the filter allows: the block list is the
    /// record of what ran, so it is shown whole until a query narrows it. The
    /// matching itself is the same one the scrollback uses, so a query means the
    /// same thing in both places.
    pub fn search_blocks(
        &self,
        query: &str,
        filter: BlockFilter,
        options: SearchOptions,
    ) -> Result<Vec<CommandBlock>, SearchFailure> {
        self.sync_running_output();
        self.blocks.search(query, filter, options)
    }

    /// Whether a block's command can be sent again, and why not (R2).
    ///
    /// Reading it does not change the block. A finished block with a command is
    /// [`RerunCheck::Ready`]; a running one, one without command text and one that
    /// is no longer kept each say so. Whether the session can take input is the
    /// caller's to add.
    #[must_use]
    pub fn rerun_check(&self, id: CommandBlockId) -> RerunCheck {
        self.blocks.rerun_check(id)
    }

    /// Lines of the real grid, including scrollback, that match `query`.
    ///
    /// The search does not consult a side log: every match carries the grid line,
    /// the byte column inside that line and the line's text, so a match is also the
    /// place to scroll to. Every occurrence in a line is its own match.
    ///
    /// An empty query matches nothing: there is no "everything" to step through,
    /// and the caller keeps its panel open for typing. An unusable expression is an
    /// error rather than an empty list, so the two are never confused.
    pub fn search_history(
        &self,
        query: &str,
        options: SearchOptions,
    ) -> Result<Vec<HistoryMatch>, SearchFailure> {
        self.collect_history_matches(query, options, |hit, text| HistoryMatch {
            line: hit.line,
            column: hit.column,
            length: hit.length,
            text: text.to_owned(),
        })
    }

    /// Searches in grid order and retains only coordinates, even for repeated hits on a line.
    pub fn search_history_positions(
        &self,
        query: &str,
        options: SearchOptions,
    ) -> Result<Vec<HistoryPosition>, SearchFailure> {
        self.collect_history_matches(query, options, |hit, _| hit)
    }

    fn collect_history_matches<T>(
        &self,
        query: &str,
        options: SearchOptions,
        mut matched: impl FnMut(HistoryPosition, &str) -> T,
    ) -> Result<Vec<T>, SearchFailure> {
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let matcher = Matcher::compile(query, options)?;
        let top = self.term.grid().topmost_line().0;
        let bottom = self.term.grid().bottommost_line().0;
        let mut matches = Vec::new();
        for line in top..=bottom {
            let text = self.line_text(Line(line));
            for (column, end) in matcher.find_all(&text) {
                matches.push(matched(
                    HistoryPosition {
                        line,
                        column,
                        length: end - column,
                    },
                    &text,
                ));
            }
        }
        Ok(matches)
    }

    /// Scrolls so `line` is the top of the viewport, without moving the cursor.
    pub fn reveal_history(&mut self, line: i32) {
        let offset = usize::try_from(-line).unwrap_or(0).min(self.history());
        let current = i32::try_from(self.display_offset()).unwrap_or(i32::MAX);
        let target = i32::try_from(offset).unwrap_or(i32::MAX);
        self.scroll(target.saturating_sub(current));
    }

    /// Anchors `line` so it can be found again after the grid scrolls.
    #[must_use]
    pub fn anchor_line(&self, line: i32, column: usize) -> LineAnchor {
        let stable = self.stable_line(line);
        let start = self.line_start(line).unwrap_or(stable);
        let (line, cell) = self
            .tracked
            .name(start, stable, self.anchor_epoch, self.grid.cols);
        LineAnchor {
            stable,
            column,
            epoch: self.anchor_epoch,
            line,
            cell,
        }
    }

    /// The stable line the logical line holding grid `line` starts on, if the
    /// line is in the grid.
    ///
    /// The oldest kept row may continue a row that rotated out; its line then
    /// starts on that row ([`Self::top_start`]).
    fn line_start(&self, line: i32) -> Option<i64> {
        let grid = self.term.grid();
        let top = grid.topmost_line().0;
        if !(top..=grid.bottommost_line().0).contains(&line) {
            return None;
        }
        let last = grid.last_column();
        let mut start = line;
        while start > top && grid[Line(start - 1)][last].flags.contains(Flags::WRAPLINE) {
            start -= 1;
        }
        if start == top && !self.on_alternate_screen() {
            return Some(self.top_start.min(self.stable_line(top)));
        }
        Some(self.stable_line(start))
    }

    /// Anchors a viewport row so it can be found again after streaming output
    /// scrolls the grid.
    #[must_use]
    pub fn anchor_viewport_row(&self, row: usize) -> LineAnchor {
        let point = self.grid_point(row, 0);
        self.anchor_line(point.line.0, 0)
    }

    /// Top row of a viewport parked in history.
    ///
    /// `None` means the viewport is pinned to the live bottom. That pin is not a
    /// row: new output leaves it there, and anchoring line 0 would later scroll
    /// back to an old row.
    #[must_use]
    pub fn parked_viewport(&self) -> Option<LineAnchor> {
        let offset = self.display_offset();
        if offset == 0 {
            return None;
        }
        let line = -i32::try_from(offset).unwrap_or(i32::MAX);
        Some(self.anchor_line(line, 0))
    }

    /// Grid line of `anchor`, if that row is still in the grid.
    #[must_use]
    pub fn line_of(&self, anchor: LineAnchor) -> Option<i32> {
        self.line_from_stable(self.anchor_stable(anchor))
    }

    /// Display offset that puts `anchor` at the top of the viewport.
    ///
    /// A row that has fallen out of the scrollback clamps to the oldest row still
    /// kept. A row on the live screen clamps to the bottom.
    #[must_use]
    pub fn offset_of(&self, anchor: LineAnchor) -> usize {
        let history = self.history();
        let history_i = i64::try_from(history).unwrap_or(i64::MAX);
        let line = self.anchor_stable(anchor) - self.lines_dropped - history_i;
        if line >= 0 {
            return 0;
        }
        usize::try_from(-line).unwrap_or(history).min(history)
    }

    fn grid_point(&self, row: usize, column: usize) -> Point {
        let column = column.min(self.grid.cols.saturating_sub(1));
        let row = row.min(self.grid.rows.saturating_sub(1));
        viewport_to_point(self.display_offset(), Point::new(row, Column(column)))
    }

    /// Applies one shell-integration marker.
    ///
    /// Returns whether the marker ended a command block, which is the only case the
    /// caller reports as a background notice (R7). An end marker with no block open,
    /// a prompt, and an input or output start all return `false`.
    fn apply_integration(&mut self, event: IntegrationEvent) -> bool {
        let now = Instant::now();
        match event {
            IntegrationEvent::PromptStart => {
                // The alternate grid is a different screen. Scraping it would store
                // that screen as the command that was running on the primary grid.
                if !self.on_alternate_screen() {
                    if self.blocks.in_input() {
                        let scraped = self
                            .blocks
                            .input_anchor()
                            .and_then(|anchor| self.command_between(anchor, self.anchor_now()));
                        self.blocks.set_scraped_command(scraped);
                    }
                    if self.blocks.in_output() {
                        self.sync_running_output();
                    }
                }
                self.running_output_dirty.store(false, Ordering::Release);
                let cwd = self.directory.as_ref().map(WorkingDirectory::path);
                self.blocks.prompt_start(cwd);
                false
            }
            IntegrationEvent::InputStart => {
                let anchor = self.anchor_now();
                let cwd = self.directory.as_ref().map(WorkingDirectory::path);
                self.blocks.input_start(anchor, cwd);
                self.completion_echo = CompletionEcho::Ready;
                false
            }
            IntegrationEvent::CommandText(command) => {
                let cwd = self.directory.as_ref().map(WorkingDirectory::path);
                self.blocks.set_explicit_command(command, cwd);
                false
            }
            IntegrationEvent::OutputStart => {
                let scraped = if self.on_alternate_screen() {
                    None
                } else {
                    self.blocks
                        .input_anchor()
                        .and_then(|anchor| self.command_between(anchor, self.anchor_now()))
                };
                self.running_output_dirty.store(false, Ordering::Release);
                if let Ok(mut last) = self.running_output_refreshed_at.lock() {
                    *last = Some(now);
                }
                let anchor = self.anchor_now();
                let cwd = self.directory.as_ref().map(WorkingDirectory::path);
                self.blocks.output_start(scraped, anchor, now, cwd);
                if self
                    .blocks
                    .open_command()
                    .is_some_and(is_nested_session_command)
                {
                    self.directory_trusted = false;
                }
                false
            }
            IntegrationEvent::CommandFinished { exit } => {
                let output = if self.on_alternate_screen() {
                    None
                } else {
                    self.blocks
                        .output_anchor()
                        .and_then(|anchor| self.output_between(anchor, self.anchor_now()))
                };
                self.running_output_dirty.store(false, Ordering::Release);
                let cwd = self.directory.as_ref().map(WorkingDirectory::path);
                self.blocks.finish(output, exit, now, cwd)
            }
        }
    }

    fn on_alternate_screen(&self) -> bool {
        self.mode().contains(TermMode::ALT_SCREEN)
    }

    fn refresh_running_output_throttled(&self) {
        if !self.running_output_dirty.load(Ordering::Acquire) || self.on_alternate_screen() {
            return;
        }
        if self.presentation != TerminalMode::Integrated {
            return;
        }
        let due = self
            .running_output_refreshed_at
            .lock()
            .ok()
            .is_some_and(|last| {
                last.is_none_or(|instant| instant.elapsed() >= RUNNING_OUTPUT_REFRESH_INTERVAL)
            });
        if due {
            self.sync_running_output();
        }
    }

    fn sync_running_output(&self) {
        if !self.running_output_dirty.load(Ordering::Acquire) {
            return;
        }
        if self.on_alternate_screen() {
            return;
        }
        let Some(anchor) = self.blocks.output_anchor() else {
            self.running_output_dirty.store(false, Ordering::Release);
            return;
        };
        let text = self.output_between(anchor, self.anchor_now());
        self.blocks.set_running_output_shared(text);
        self.running_output_dirty.store(false, Ordering::Release);
        if let Ok(mut last) = self.running_output_refreshed_at.lock() {
            *last = Some(Instant::now());
        }
        #[cfg(test)]
        self.running_output_refreshes
            .fetch_add(1, Ordering::Relaxed);
    }

    fn anchor_now(&self) -> GridAnchor {
        let point = self.term.grid().cursor.point;
        GridAnchor {
            stable: self.stable_line(point.line.0),
            column: point.column.0,
        }
    }

    /// Visible, echoed text from the shell's explicit input marker to the end
    /// of the edited line. Leave multiline editors and ambiguous grids alone.
    fn completion_prefix(&self) -> Option<String> {
        if self.display_offset() != 0 {
            return None;
        }
        self.live_input_line_prefix()
    }

    fn live_input_line_prefix(&self) -> Option<String> {
        if !self.blocks.in_input()
            || self.blocks.failed()
            || self.on_alternate_screen()
            || !self.mode().contains(TermMode::SHOW_CURSOR)
        {
            return None;
        }
        let anchor = self.blocks.input_anchor()?;
        let grid = self.term.grid();
        let cursor = &grid.cursor;
        let point = cursor.point;
        if anchor.stable != self.stable_line(point.line.0)
            || anchor.column > point.column.0
            || cursor.input_needs_wrap
        {
            return None;
        }
        let row = &grid[point.line];
        // An arrow key in the middle of a command belongs to the line editor.
        if (point.column.0..self.grid.cols).any(|column| {
            let cell = &row[Column(column)];
            cell.c != ' ' || cell.zerowidth().is_some()
        }) {
            return None;
        }
        let mut prefix = String::new();
        for column in anchor.column..point.column.0 {
            let cell = &row[Column(column)];
            if cell.flags.contains(Flags::HIDDEN) || cell.c.is_control() {
                return None;
            }
            if !cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                prefix.push(cell.c);
                if let Some(combining) = cell.zerowidth() {
                    prefix.extend(combining.iter());
                }
            }
        }
        Some(prefix)
    }

    /// Whether the last OSC 7 working directory is currently trusted for path
    /// completion (R5).
    #[must_use]
    pub fn directory_trusted(&self) -> bool {
        self.directory.is_some() && self.directory_trusted
    }

    /// Echoed, visible text on the active shell input line when it is safe to
    /// offer inline completions (primary screen, live bottom, cursor at end of
    /// single-line input, echo caught up, no concealed cells) (R5).
    #[must_use]
    pub fn live_input_prefix(&self) -> Option<String> {
        let prefix = self.completion_prefix()?;
        let seen = prefix_hash(&prefix).finish();
        match &self.completion_echo {
            CompletionEcho::Appended(expected) if expected.finish() != seen => None,
            CompletionEcho::Changed(previous) if *previous == seen => None,
            CompletionEcho::NextPrompt => None,
            _ => Some(prefix),
        }
    }

    /// Printable suffix the user can accept at the current shell prompt.
    #[must_use]
    pub fn history_completion(&self) -> Option<&str> {
        let prefix = self.live_input_prefix()?;
        if prefix.trim().is_empty() {
            return None;
        }
        self.blocks
            .history_suffix(&prefix, self.history_completion_bounds)
    }

    /// Extracts the active path completion token when the cursor is on the
    /// primary screen at the end of a single-line prompt input, no IME
    /// composition is active, and a trusted [`WorkingDirectory`] is available (R5).
    #[must_use]
    pub fn path_completion_token(&self, ime_composing: bool) -> Option<PathCompletionToken> {
        if ime_composing || !self.directory_trusted {
            return None;
        }
        let directory = self.directory.clone()?;
        let input = self.live_input_prefix()?;
        extract_path_completion_token(&input, directory)
    }

    /// Hold a hint until the PTY echoes this edit. A submission closes the
    /// input period immediately even if an SSH round trip is still pending.
    pub fn note_command_input(&mut self, bytes: &[u8]) {
        if !self.blocks.in_input() || matches!(self.completion_echo, CompletionEcho::NextPrompt) {
            return;
        }
        if bytes.iter().any(|byte| matches!(byte, b'\r' | b'\n' | 3)) {
            self.completion_echo = CompletionEcho::NextPrompt;
            return;
        }
        let Some(prefix) = self.completion_prefix() else {
            return;
        };
        if std::str::from_utf8(bytes).is_ok_and(|text| !text.chars().any(char::is_control)) {
            let mut hash = match std::mem::take(&mut self.completion_echo) {
                CompletionEcho::Appended(previous) => previous,
                _ => prefix_hash(&prefix),
            };
            for &byte in bytes {
                hash.write_u8(byte);
            }
            self.completion_echo = CompletionEcho::Appended(hash);
        } else {
            self.completion_echo = CompletionEcho::Changed(prefix_hash(&prefix).finish());
        }
    }

    /// Dismiss the current suggestion without sending Escape to the shell.
    pub fn dismiss_history_completion(&mut self) {
        if let Some(prefix) = self.completion_prefix() {
            self.completion_echo = CompletionEcho::Changed(prefix_hash(&prefix).finish());
        }
    }

    /// `history_size + line + lines_dropped`. Command blocks and search anchors
    /// both use this, so a row that scrolled into history stays the same row.
    fn stable_line(&self, line: i32) -> i64 {
        let history = self.term.grid().history_size() as i64;
        history + i64::from(line) + self.lines_dropped
    }

    fn line_from_stable(&self, stable: i64) -> Option<i32> {
        let history = self.term.grid().history_size() as i64;
        let line = stable - self.lines_dropped - history;
        let top = -history;
        let bottom = self.term.grid().screen_lines() as i64 - 1;
        if !(top..=bottom).contains(&line) {
            return None;
        }
        i32::try_from(line).ok()
    }

    fn point_of(&self, anchor: GridAnchor) -> Option<Point> {
        let line = self.line_from_stable(anchor.stable)?;
        let column = anchor.column.min(self.grid.cols.saturating_sub(1));
        Some(Point::new(Line(line), Column(column)))
    }

    // Block previews retain a bounded tail. The classic grid keeps its configured
    // scrollback independently. Avoid rescanning the entire command on every read.
    fn output_between(&self, from: GridAnchor, to: GridAnchor) -> Option<OutputTail> {
        let top = self.stable_line(-(self.history() as i32));
        let earliest = top.max(to.stable.saturating_sub(128));
        let clipped = from.stable < earliest;
        let start = if clipped {
            GridAnchor {
                stable: earliest,
                column: 0,
            }
        } else {
            from
        };
        let text = self.text_between(start, to)?;
        Some(OutputTail {
            text,
            omitted: clipped,
        })
    }

    fn command_between(&self, from: GridAnchor, to: GridAnchor) -> Option<String> {
        let start = self.point_of(from)?;
        let end = self.point_of(to)?;
        let grid = self.term.grid();
        for line in start.line.0..=end.line.0 {
            let left = if line == start.line.0 {
                start.column.0
            } else {
                0
            };
            let right = if line == end.line.0 {
                end.column.0
            } else {
                grid.last_column().0
            };
            if (left..=right).any(|column| {
                grid[Line(line)][Column(column)]
                    .flags
                    .contains(Flags::HIDDEN)
            }) {
                return None;
            }
        }
        self.text_between(from, to)
    }

    fn text_between(&self, from: GridAnchor, to: GridAnchor) -> Option<String> {
        let start = self.point_of(from)?;
        let mut end = self.point_of(to)?;
        if (end.line, end.column) < (start.line, start.column) {
            return Some(String::new());
        }
        // As in `line_text`: ending on a leading-wide spacer in the last column
        // makes alacritty read the row above, which the oldest row has not.
        // The spacer writes nothing, so ending one column short is the same text.
        let grid = self.term.grid();
        if end.column == grid.last_column()
            && end.column.0 > 0
            && grid[end.line][end.column]
                .flags
                .contains(Flags::LEADING_WIDE_CHAR_SPACER)
        {
            end.column -= 1;
        }
        Some(self.term.bounds_to_string(start, end))
    }

    fn line_text(&self, line: Line) -> String {
        let grid = self.term.grid();
        let start = Point::new(line, Column(0));
        let mut last = grid.last_column();
        // A row ending in a leading-wide spacer is a wide character that
        // wrapped. For such a row alacritty's `line_to_string` appends column 0
        // of the row *above* (`line - 1`), which is another row's character, and
        // panics on the oldest row, where there is no row above. The spacer
        // itself writes nothing, so stopping one column short gives the row's
        // own text.
        if last.0 > 0
            && grid[line][last]
                .flags
                .contains(Flags::LEADING_WIDE_CHAR_SPACER)
        {
            last -= 1;
        }
        let end = Point::new(line, last);
        let mut text = self.term.bounds_to_string(start, end);
        text.truncate(text.trim_end_matches(['\n', '\r']).len());
        text
    }

    /// Per grid column of `line`, the byte range it contributes to that line's
    /// search text (the same text [`TerminalCore::search_history_positions`]
    /// matches). Empty for tab-fill blanks and wide/leading-wide spacers.
    ///
    /// `line` is the grid line a [`HistoryPosition`] carries: 0 is the top row of
    /// the live screen and negative lines are scrollback. The search text is one
    /// grid row; a wrapped row is not joined to the next, so a hit never spans two
    /// rows and its `column..column + length` indexes these ranges directly. The
    /// vector has one entry per grid column; a line outside the grid gives an
    /// empty vector.
    ///
    /// The ranges are contiguous from byte 0. A cell holding a tab is the one byte
    /// `'\t'`; the blanks a tab skipped over until the next tab stop, or the next
    /// non-blank cell, contribute nothing; a hidden (SGR 8) cell contributes its
    /// real character and its zero-width characters, as the search text does.
    /// Columns past the end of the row's content are empty at the end offset, so
    /// the ranges always end at the text's length. A hit can start or end inside
    /// a cell's range when the pattern stops before that cell's zero-width
    /// characters; map a byte to the cell whose range contains it.
    #[must_use]
    pub fn line_cell_offsets(&self, line: i32) -> Vec<Range<usize>> {
        let grid = self.term.grid();
        if !(grid.topmost_line().0..=grid.bottommost_line().0).contains(&line) {
            return Vec::new();
        }
        let line = Line(line);
        let row = &grid[line];
        let columns = grid.columns();
        let length = row.line_length().0.min(columns);
        let blank = |column: usize| {
            let cell = &row[Column(column)];
            cell.c == ' '
                && !cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        };
        let mut offsets = Vec::with_capacity(columns);
        let mut offset = 0;
        let mut tab_mode = false;
        let mut column = 0;
        // The walk is alacritty's `line_to_string`, which builds the search text.
        while column < length {
            if tab_mode && blank(column) {
                // The blanks after a tab are skipped up to the first tab stop.
                // The stops are private to `Term`, and programs move them with
                // HTS and TBC, so ask the text itself: the prefix through a
                // skipped blank is no longer than the bytes already emitted, and
                // the first stop is the first column whose prefix grows.
                let run_end = (column..length)
                    .find(|&next| !blank(next))
                    .unwrap_or(length);
                let (mut low, mut high) = (column, run_end);
                while low < high {
                    let middle = low + (high - low) / 2;
                    if self.prefix_text_len(line, middle) > offset {
                        high = middle;
                    } else {
                        low = middle + 1;
                    }
                }
                offsets.extend((column..low).map(|_| offset..offset));
                column = low;
                if column < run_end {
                    tab_mode = false;
                }
                continue;
            }
            let cell = &row[Column(column)];
            // A spacer with tab mode still on can only be the row's last cell
            // (a leading-wide spacer); it emits nothing whichever way the stop
            // goes, so the mode it leaves behind is never read.
            if tab_mode && cell.c != ' ' {
                tab_mode = false;
            }
            if cell.c == '\t' {
                tab_mode = true;
            }
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                offsets.push(offset..offset);
            } else {
                let width = cell.c.len_utf8()
                    + cell
                        .zerowidth()
                        .into_iter()
                        .flatten()
                        .map(|c| c.len_utf8())
                        .sum::<usize>();
                offsets.push(offset..offset + width);
                offset += width;
            }
            column += 1;
        }
        offsets.resize(columns, offset..offset);
        offsets
    }

    /// Whether the cell at `column` of `line` is the trailing spacer of a wide
    /// character.
    ///
    /// [`line_cell_offsets`](Self::line_cell_offsets) gives such a column the same
    /// empty range as a tab-fill blank, but the two are not interchangeable: a
    /// selection starting on the spacer still holds the wide character (alacritty
    /// grows the selection text onto it), while a blank stands for no character at
    /// all. Callers mapping a selected column to a byte offset need this to tell
    /// them apart.
    #[must_use]
    pub fn wide_char_spacer_at(&self, line: i32, column: usize) -> bool {
        let grid = self.term.grid();
        if !(grid.topmost_line().0..=grid.bottommost_line().0).contains(&line)
            || column >= grid.columns()
        {
            return false;
        }
        grid[Line(line)][Column(column)]
            .flags
            .contains(Flags::WIDE_CHAR_SPACER)
    }

    /// Bytes of the search text of `line` through `column`, as alacritty writes it.
    fn prefix_text_len(&self, line: Line, column: usize) -> usize {
        self.term
            .bounds_to_string(
                Point::new(line, Column(0)),
                Point::new(line, Column(column)),
            )
            .len()
    }

    fn screen_rows(&self) -> usize {
        self.grid.rows.max(1)
    }

    /// Parses `bytes`, counting rows rotated out of a full scrollback.
    ///
    /// Below the limit the grid grows and line numbers move with `history_size`,
    /// so anchors stay put without touching `lines_dropped`. At the limit the
    /// ring rotates instead: the row now at the top is the row that used to sit
    /// `dropped` lines below it, and that distance is what `lines_dropped` gains.
    fn advance_bytes(&mut self, mut bytes: &[u8], plain_ascii: bool) {
        if bytes.is_empty() {
            return;
        }
        if self.scrollback == 0 {
            self.parser.advance(&mut self.term, bytes);
            return;
        }
        // An escape-free ASCII read cannot introduce a new VT sequence. Its
        // scroll bound can be counted in bulk instead of testing it per byte.
        // The whole-read bound also covers every remaining suffix of the read.
        let ascii_depth = plain_ascii.then(|| self.scroll_bound(bytes));
        while !bytes.is_empty() {
            if self.on_alternate_screen() {
                // Bulk-advance plain text up to the next hazard byte while keeping
                // escape sequences isolated to the exact byte `vte` returns to Ground,
                // so leaving the alternate grid never swallows primary output.
                let (n, next_state) = if self.parser_state == ParserState::Ground {
                    if bytes[0] == 0x1b {
                        Self::alt_control_step(ParserState::Ground, bytes)
                    } else {
                        let step = Self::alt_step(bytes).clamp(1, bytes.len());
                        (step, ParserState::Ground)
                    }
                } else {
                    Self::alt_control_step(self.parser_state, bytes)
                };
                self.parser.advance(&mut self.term, &bytes[..n]);
                self.parser_state = next_state;
                #[cfg(test)]
                {
                    self.alt_advance_calls += 1;
                }
                bytes = &bytes[n..];
                if !self.on_alternate_screen() {
                    self.note_history();
                }
                continue;
            }
            let history = self.history();
            let rows = self.screen_rows();
            if history < self.scrollback {
                let room = self.scrollback - history;
                // One byte scrolls at most one screen, so this many bytes cannot
                // rotate anything out yet.
                if room >= rows {
                    let n = (room / rows).min(bytes.len()).max(1);
                    self.advance_parser(&bytes[..n]);
                    bytes = &bytes[n..];
                    self.note_history();
                    continue;
                }
            }
            let (n, depth) = match ascii_depth {
                Some(depth) if depth < history.saturating_add(rows) => (bytes.len(), depth),
                _ => self.measured_step(bytes),
            };
            self.advance_measured(&mut bytes, n, depth);
        }
    }

    #[inline]
    fn advance_parser(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
        self.parser_state = self.parser_state.advance(bytes);
    }

    /// Bytes that can start a control sequence, as opposed to plain text.
    fn is_hazard(byte: u8) -> bool {
        byte == 0x1b || (0x80..=0x9f).contains(&byte)
    }

    /// Keep continuation bytes of a complete printable UTF-8 character together.
    /// An isolated C1 byte or a partial character still takes the control-aware path.
    fn text_unit_len(bytes: &[u8]) -> usize {
        match bytes[0] {
            0xc2..=0xf4 => {
                let width = bytes[0].leading_ones() as usize;
                if let Some(unit) = bytes.get(..width)
                    && !(unit[0] == 0xc2 && unit[1] < 0xa0)
                    && std::str::from_utf8(unit).is_ok()
                {
                    return width;
                }
                1
            }
            _ => 1,
        }
    }

    /// How many leading bytes to parse while the alternate grid is showing and
    /// `vte` is in `Ground`.
    ///
    /// A hazard byte (`0x1b` or `0x80..=0x9f`) takes one control sequence (or one
    /// byte); plain bytes advance in bulk up to the next hazard byte.
    fn alt_step(bytes: &[u8]) -> usize {
        if bytes.is_empty() {
            return 0;
        }
        if Self::is_hazard(bytes[0]) {
            return sequence_len(bytes);
        }
        bytes
            .iter()
            .position(|&byte| Self::is_hazard(byte))
            .unwrap_or(bytes.len())
    }

    /// Advances through an in-flight or newly started `0x1b` escape sequence on
    /// the alternate screen using the exact `vte 0.15.0` state machine, stopping
    /// at the first byte that returns `vte` to `Ground`.
    fn alt_control_step(mut state: ParserState, bytes: &[u8]) -> (usize, ParserState) {
        for (index, &byte) in bytes.iter().enumerate() {
            state = state.step(byte);
            if state == ParserState::Ground {
                return (index + 1, ParserState::Ground);
            }
        }
        (bytes.len(), state)
    }

    /// A slice whose scroll is bounded, and how many rows that bound covers.
    ///
    /// The depth stays inside the active grid so the top row after the slice is
    /// still one of the rows snapshotted before it. A larger scroll would wrap
    /// the ring and the same address would name a different row.
    fn measured_step(&self, bytes: &[u8]) -> (usize, usize) {
        let rows = self.screen_rows();
        let active = self.history().saturating_add(rows).max(1);
        // No more rows than the scrollback holds, so every row that rotates out
        // in the slice was already in the history when it was snapshotted
        // ([`Self::note_top`]). A scrollback shorter than the screen still
        // takes a screen of rows at a time.
        let limit = (active - 1).min(self.scrollback.max(rows));
        let cols = self.grid.cols.max(1);
        let mut n = 0;
        let mut newlines = 0usize;
        while n < bytes.len() {
            let rest = &bytes[n..];
            let width = if !Self::is_hazard(rest[0]) {
                Self::text_unit_len(rest)
            } else if let Some(len) = sgr_len(rest) {
                // A complete rendition change cannot scroll or switch grids.
                // Include it in the same history measurement as the text it styles.
                len
            } else if n == 0 {
                let len = sequence_len(rest).clamp(1, rest.len());
                let depth = self.scroll_bound(&rest[..len]).min(limit).max(1);
                return (len, depth);
            } else {
                break;
            };
            let mut next_newlines = newlines;
            if matches!(bytes[n], b'\n' | 0x0b | 0x0c) {
                next_newlines += 1;
            }
            let next = n + width;
            // `rows` covers one control action already in progress at the start
            // of this slice. After that, only newlines and wraps scroll.
            let bound = rows + next_newlines + next / cols;
            if n > 0 && bound > limit {
                break;
            }
            n = next;
            newlines = next_newlines;
            if bound > limit {
                break;
            }
        }
        let n = n.clamp(1, bytes.len());
        let depth = (rows + newlines + n / cols).min(limit).max(1);
        (n, depth)
    }

    /// Upper bound on how many rows `bytes` can scroll into history.
    fn scroll_bound(&self, bytes: &[u8]) -> usize {
        let rows = self.screen_rows();
        let cols = self.grid.cols.max(1);
        let newlines = bytes
            .iter()
            .filter(|byte| matches!(byte, b'\n' | 0x0b | 0x0c))
            .count();
        rows.saturating_add(newlines)
            .saturating_add(bytes.len() / cols)
            .max(1)
    }

    fn advance_measured(&mut self, bytes: &mut &[u8], n: usize, depth: usize) {
        let n = n.clamp(1, bytes.len());
        let before_history = self.history();
        let before_alt = self.on_alternate_screen();
        let mut wraps = std::mem::take(&mut self.row_wraps);
        self.line_wraps(depth, &mut wraps);
        let scrolled_out = self.term.grid().lines_scrolled_out();
        self.advance_parser(&bytes[..n]);
        *bytes = &bytes[n..];
        if self.on_alternate_screen() || self.on_alternate_screen() != before_alt {
            self.row_wraps = wraps;
            if !self.on_alternate_screen() {
                self.note_history();
            }
            return;
        }
        let history = self.history();
        let dropped = if history < before_history {
            before_history - history
        } else if before_history == self.scrollback || history == self.scrollback {
            // Growing into free history drops nothing; a full ring counts each row
            // that rotates out.
            let out = self.term.grid().lines_scrolled_out() - scrolled_out;
            usize::try_from(out).unwrap_or(usize::MAX)
        } else {
            0
        };
        self.note_top(dropped, &wraps);
        self.lines_dropped += dropped as i64;
        self.last_history = history;
        self.row_wraps = wraps;
    }

    /// Moves [`Self::top_start`] past `dropped` rows that left the top of the
    /// grid, from whether each snapshotted row wrapped into the next.
    ///
    /// A row that rotates out was in the history when the snapshot was taken
    /// (a slice scrolls no more rows than the scrollback holds), and history
    /// rows do not change, so its flag is the one it left with. A row past the
    /// snapshot is taken not to wrap.
    fn note_top(&mut self, dropped: usize, wraps: &[bool]) {
        if dropped == 0 {
            return;
        }
        let mut start = dropped;
        while start > 0 && wraps.get(start - 1).copied().unwrap_or(false) {
            start -= 1;
        }
        // Every row up to the new oldest one wrapped into the next: it is still
        // the line the old oldest row was on.
        if start > 0 {
            self.top_start = self.lines_dropped + start as i64;
        }
    }

    /// Whether each of the rows a scroll of at most `depth` can move out of the top
    /// wraps into the next.
    fn line_wraps(&self, depth: usize, wraps: &mut Vec<bool>) {
        wraps.clear();
        let top = -i32::try_from(self.history()).unwrap_or(i32::MAX);
        let bottom = self.term.grid().bottommost_line().0;
        let depth = i32::try_from(depth).unwrap_or(i32::MAX);
        let end = top.saturating_add(depth).min(bottom);
        let grid = self.term.grid();
        wraps.extend((top..=end).map(|line| {
            let last = grid[Line(line)].last();
            last.is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE))
        }));
    }

    fn note_history(&mut self) {
        // The alternate grid reports no scrollback. That zero is not the primary
        // grid losing lines, so it must not move anchors that still point at it.
        if self.on_alternate_screen() {
            return;
        }
        let history = self.term.grid().history_size();
        if history < self.last_history {
            self.lines_dropped += (self.last_history - history) as i64;
            // Which rows left is not known here: the oldest row kept is taken
            // to start its line.
            self.top_start = self.lines_dropped;
        }
        self.last_history = history;
    }
}

/// Only complete, numeric SGRs can share a measurement with printable text.
/// Leave partial sequences, private modes and embedded controls to the VT parser
/// in a separate step: those may scroll, clear history or switch screens.
fn sgr_len(bytes: &[u8]) -> Option<usize> {
    let params = bytes.strip_prefix(b"\x1b[")?;
    for (index, byte) in params.iter().take(65).enumerate() {
        match byte {
            b'0'..=b'9' | b';' | b':' => continue,
            b'm' => return Some(index + 3),
            _ => break,
        }
    }
    None
}

/// Leading control sequence, or one byte when `bytes` does not start one.
///
/// A CSI or OSC is one terminal action (one scroll, one clear, one mode change),
/// so it is parsed in one step. The scan stops at the final byte; it does not
/// interpret the sequence.
fn sequence_len(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    if bytes[0] == 0x9b {
        return csi_len(&bytes[1..]).saturating_add(1).min(bytes.len());
    }
    if bytes[0] != 0x1b {
        return 1;
    }
    if bytes.len() == 1 {
        return 1;
    }
    match bytes[1] {
        b'[' => csi_len(&bytes[2..]).saturating_add(2).min(bytes.len()),
        b']' => osc_len(&bytes[2..]).saturating_add(2).min(bytes.len()),
        _ => 2,
    }
}

/// Bytes of a CSI body, including its final byte when one is present.
fn csi_len(bytes: &[u8]) -> usize {
    for (index, byte) in bytes.iter().copied().enumerate() {
        if (0x40..=0x7e).contains(&byte) {
            return index + 1;
        }
        // A new introducer or a C0 control aborts the sequence. Leave that byte
        // for the next step. Parameter bytes are bounded so a broken sequence
        // cannot swallow the rest of the chunk.
        if byte == 0x1b || byte < 0x20 || index >= 64 {
            return index;
        }
    }
    bytes.len()
}

/// Bytes of an OSC body, including its BEL or ST terminator when present.
fn osc_len(bytes: &[u8]) -> usize {
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == 0x07 {
            return index + 1;
        }
        if bytes[index] == 0x1b && index + 1 < bytes.len() && bytes[index + 1] == b'\\' {
            return index + 2;
        }
        if bytes[index] == 0x1b {
            return index;
        }
        index += 1;
    }
    bytes.len()
}

/// What the grid parser answers to primary device attributes.
const PARSER_DA1: &[u8] = b"\x1b[?6c";
/// What this terminal answers instead: VT220 class, with Sixel (4) and ANSI
/// colour (22) (R4).
pub const SIXEL_DA1: &[u8] = b"\x1b[?62;4;22c";

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn replace_all(bytes: &mut Vec<u8>, from: &[u8], to: &[u8]) {
    if !contains(bytes, from) {
        return;
    }
    let mut out = Vec::with_capacity(bytes.len() + to.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at..].starts_with(from) {
            out.extend_from_slice(to);
            at += from.len();
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    *bytes = out;
}

/// Whether `bytes` carry a full terminal reset (`ESC c`).
/// Where the last full reset (`ESC c`, RIS) in `bytes` ends: the offset just past
/// its `c`. With `escape_pending` the previous read ended with ESC, so a `c` that
/// starts this read is a reset too.
fn last_full_reset_end(bytes: &[u8], escape_pending: bool) -> Option<usize> {
    bytes
        .windows(2)
        .rposition(|pair| pair == [0x1b, b'c'])
        .map(|at| at + 2)
        .or_else(|| (escape_pending && bytes.first() == Some(&b'c')).then_some(1))
}

fn merge_effects(into: &mut TerminalEffects, next: TerminalEffects) {
    into.writes.extend(next.writes);
    if next.title.is_some() {
        into.title = next.title;
    }
    if next.clipboard.is_some() {
        into.clipboard = next.clipboard;
    }
    into.bell |= next.bell;
    into.commands_finished += next.commands_finished;
    into.notices.extend(next.notices);
    if next.finished_command.is_some() {
        into.finished_command = next.finished_command;
    }
}

/// Scratch space for one display row, reused across the viewport.
#[derive(Default)]
struct RowHighlighter {
    plain: Vec<bool>,
    has_plain: bool,
    text_cells: usize,
    line: String,
    spans: Vec<(Range<usize>, crate::highlight::Kind)>,
}

/// The cells `[first..=last]` that hold the bytes `range` of a row's text, walking
/// on from `at` (a cell index and the byte it starts at), which moves with it.
fn cells_of_range(
    cells: &[RenderedCell],
    range: &Range<usize>,
    at: &mut (usize, usize),
) -> Option<(usize, usize)> {
    let (col, byte) = at;
    while *col < cells.len() && *byte + cells[*col].text.len() <= range.start {
        *byte += cells[*col].text.len();
        *col += 1;
    }
    let first = *col;
    while *col < cells.len() && *byte + cells[*col].text.len() < range.end {
        *byte += cells[*col].text.len();
        *col += 1;
    }
    (*col < cells.len()).then_some((first, *col))
}

fn paint_regex_matches(
    row: &mut RenderedRow,
    text_cells: usize,
    line: &str,
    regex: &Regex,
    colour: Rgb,
) {
    let mut at = (0, 0);
    for hit in regex.find_iter(line) {
        let range = hit.range();
        if range.is_empty() {
            continue;
        }
        if let Some((first, last)) = cells_of_range(&row.cells[..text_cells], &range, &mut at) {
            for cell in &mut row.cells[first..=last] {
                cell.foreground = colour;
            }
        }
    }
}

impl RowHighlighter {
    /// Paints one finished row: the built-in highlights on text in the default ink
    /// when `builtin`, then global and session custom keyword rules (R5), then
    /// trigger user highlights (R3).
    fn finish(
        &mut self,
        row: &mut RenderedRow,
        builtin: bool,
        global_custom: Option<&CompiledCustomRules>,
        session_custom: Option<&CompiledCustomRules>,
        user: &[crate::highlight::UserHighlight],
    ) {
        let builtin = builtin && self.has_plain;
        let has_custom = global_custom.is_some() || session_custom.is_some();
        if self.text_cells > 0 && (builtin || has_custom || !user.is_empty()) {
            self.line.clear();
            for cell in &row.cells[..self.text_cells] {
                self.line.push_str(&cell.text);
            }
        }
        if builtin && self.text_cells > 0 {
            crate::highlight::spans_into(&self.line, &mut self.spans);
            // Walk the ordered UTF-8 spans and rendered cells together. Keep the
            // last cell available in case two matches touch the same grapheme.
            let mut col = 0;
            let mut byte = 0;
            for (range, kind) in &self.spans {
                while byte + row.cells[col].text.len() <= range.start {
                    byte += row.cells[col].text.len();
                    col += 1;
                }
                let first = col;
                while byte + row.cells[col].text.len() < range.end {
                    byte += row.cells[col].text.len();
                    col += 1;
                }
                if self.plain[first..=col].iter().all(|plain| *plain) {
                    for cell in &mut row.cells[first..=col] {
                        cell.foreground = kind.colour();
                    }
                }
            }
        }
        if self.text_cells > 0 {
            let cells = self.text_cells;
            if let Some(rules) = global_custom {
                rules.for_each_rule_match(&self.line, |colour, regex| {
                    paint_regex_matches(row, cells, &self.line, regex, colour);
                });
            }
            if let Some(rules) = session_custom {
                rules.for_each_rule_match(&self.line, |colour, regex| {
                    paint_regex_matches(row, cells, &self.line, regex, colour);
                });
            }
            for rule in user {
                let mut at = (0, 0);
                for range in rule.matches(&self.line) {
                    if let Some((first, last)) =
                        cells_of_range(&row.cells[..cells], &range, &mut at)
                    {
                        for cell in &mut row.cells[first..=last] {
                            cell.foreground = rule.colour();
                        }
                    }
                }
            }
        }
        self.plain.clear();
        self.text_cells = 0;
        self.has_plain = false;
    }
}

/// Whether a submitted command enters a nested shell, privilege context, or remote
/// session where the previously reported OSC 7 directory can no longer be trusted
/// until a fresh OSC 7 arrives (R5).
fn is_nested_session_command(command: &str) -> bool {
    for segment in command.split([';', '|', '&']) {
        let mut words = segment.split_whitespace().peekable();
        while let Some(&word) = words.peek() {
            let is_env = word.contains('=')
                && !word.starts_with('=')
                && word.split_once('=').is_some_and(|(key, _)| {
                    !key.is_empty()
                        && key
                            .chars()
                            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                });
            if is_env
                || matches!(
                    word,
                    "env" | "command" | "builtin" | "exec" | "nohup" | "time"
                )
            {
                words.next();
            } else {
                break;
            }
        }
        let Some(first) = words.next() else {
            continue;
        };
        let cmd = first.rsplit('/').next().unwrap_or(first);
        if matches!(
            cmd,
            "sudo"
                | "su"
                | "doas"
                | "pkexec"
                | "runuser"
                | "ssh"
                | "slogin"
                | "mosh"
                | "telnet"
                | "chroot"
                | "nsenter"
                | "tmux"
                | "screen"
        ) {
            return true;
        }
        if matches!(
            cmd,
            "docker" | "podman" | "nerdctl" | "kubectl" | "oc" | "crictl"
        ) && let Some(sub) = words.find(|w| !w.starts_with('-'))
            && matches!(sub, "exec" | "run" | "attach" | "debug")
        {
            return true;
        }
    }
    false
}

/// Whether `command` commonly accepts bare relative path arguments (without `/`).
fn is_path_argument_command(command: &str) -> bool {
    matches!(
        command,
        "cd" | "pushd"
            | "rmdir"
            | "mkdir"
            | "ls"
            | "ll"
            | "la"
            | "dir"
            | "tree"
            | "cat"
            | "bat"
            | "less"
            | "more"
            | "head"
            | "tail"
            | "vim"
            | "vi"
            | "nvim"
            | "nano"
            | "emacs"
            | "code"
            | "open"
            | "xdg-open"
            | "cp"
            | "mv"
            | "rm"
            | "ln"
            | "touch"
            | "stat"
            | "file"
            | "chmod"
            | "chown"
            | "du"
            | "df"
            | "tar"
            | "zip"
            | "unzip"
            | "gzip"
            | "gunzip"
            | "source"
            | "."
            | "find"
            | "fd"
            | "rg"
            | "grep"
            | "diff"
            | "wc"
            | "sort"
            | "uniq"
            | "sed"
            | "awk"
            | "realpath"
            | "readlink"
            | "dirname"
            | "basename"
            | "scp"
            | "rsync"
            | "python"
            | "python3"
            | "node"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
    )
}

fn starts_with_windows_drive_str(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

fn has_explicit_path_prefix(text: &str) -> bool {
    text.starts_with('/')
        || text.starts_with("./")
        || text.starts_with("../")
        || text.starts_with("~/")
}

struct ParsedShellToken {
    raw_start: usize,
    raw_end: usize,
    unescaped: String,
    quote: PathTokenQuote,
    ended_with_close_quote: bool,
    mixed_quote: bool,
    is_redirection_arg: bool,
}

fn extract_path_completion_token(
    input: &str,
    directory: WorkingDirectory,
) -> Option<PathCompletionToken> {
    if input.is_empty() {
        return None;
    }

    let mut in_quote = PathTokenQuote::None;
    let mut escaped = false;
    let mut tokens: Vec<ParsedShellToken> = Vec::new();
    let mut current: Option<ParsedShellToken> = None;
    let mut after_redirect = false;

    for (idx, ch) in input.char_indices() {
        if escaped {
            escaped = false;
            let token = current.get_or_insert_with(|| ParsedShellToken {
                raw_start: idx.saturating_sub(1),
                raw_end: idx,
                unescaped: String::new(),
                quote: PathTokenQuote::None,
                ended_with_close_quote: false,
                mixed_quote: false,
                is_redirection_arg: after_redirect,
            });
            after_redirect = false;
            if token.ended_with_close_quote {
                token.mixed_quote = true;
            }
            token.unescaped.push(ch);
            token.raw_end = idx + ch.len_utf8();
            continue;
        }

        match in_quote {
            PathTokenQuote::Single => {
                if ch == '\'' {
                    in_quote = PathTokenQuote::None;
                    if let Some(token) = current.as_mut() {
                        token.ended_with_close_quote = true;
                    }
                } else if let Some(token) = current.as_mut() {
                    token.unescaped.push(ch);
                    token.raw_end = idx + ch.len_utf8();
                }
            }
            PathTokenQuote::Double => {
                if ch == '"' {
                    in_quote = PathTokenQuote::None;
                    if let Some(token) = current.as_mut() {
                        token.ended_with_close_quote = true;
                    }
                } else if ch == '\\' {
                    escaped = true;
                    if let Some(token) = current.as_mut() {
                        token.raw_end = idx + 1;
                    }
                } else if let Some(token) = current.as_mut() {
                    token.unescaped.push(ch);
                    token.raw_end = idx + ch.len_utf8();
                }
            }
            PathTokenQuote::None => {
                if ch == '\\' {
                    let token = current.get_or_insert_with(|| ParsedShellToken {
                        raw_start: idx,
                        raw_end: idx + 1,
                        unescaped: String::new(),
                        quote: PathTokenQuote::None,
                        ended_with_close_quote: false,
                        mixed_quote: false,
                        is_redirection_arg: after_redirect,
                    });
                    after_redirect = false;
                    if token.ended_with_close_quote {
                        token.mixed_quote = true;
                    }
                    token.raw_end = idx + 1;
                    escaped = true;
                } else if ch == '\'' || ch == '"' {
                    let next_quote = if ch == '\'' {
                        PathTokenQuote::Single
                    } else {
                        PathTokenQuote::Double
                    };
                    if let Some(token) = current.as_mut() {
                        token.mixed_quote = true;
                    } else {
                        current = Some(ParsedShellToken {
                            raw_start: idx + 1,
                            raw_end: idx + 1,
                            unescaped: String::new(),
                            quote: next_quote,
                            ended_with_close_quote: false,
                            mixed_quote: false,
                            is_redirection_arg: after_redirect,
                        });
                        after_redirect = false;
                    }
                    in_quote = next_quote;
                } else if ch.is_whitespace() {
                    if let Some(token) = current.take() {
                        tokens.push(token);
                    }
                } else if matches!(ch, ';' | '|' | '&' | '(' | ')') {
                    current = None;
                    tokens.clear();
                    after_redirect = false;
                } else if matches!(ch, '<' | '>') {
                    if let Some(token) = current.take()
                        && !token.unescaped.chars().all(|c| c.is_ascii_digit())
                    {
                        tokens.push(token);
                    }
                    after_redirect = true;
                } else {
                    let token = current.get_or_insert_with(|| ParsedShellToken {
                        raw_start: idx,
                        raw_end: idx,
                        unescaped: String::new(),
                        quote: PathTokenQuote::None,
                        ended_with_close_quote: false,
                        mixed_quote: false,
                        is_redirection_arg: after_redirect,
                    });
                    after_redirect = false;
                    if token.ended_with_close_quote {
                        token.mixed_quote = true;
                    }
                    token.unescaped.push(ch);
                    token.raw_end = idx + ch.len_utf8();
                }
            }
        }
    }

    if escaped {
        return None;
    }
    let last = current?;
    if last.mixed_quote || last.ended_with_close_quote || last.unescaped.is_empty() {
        return None;
    }

    let full_raw = input.get(last.raw_start..last.raw_end)?;
    let (prefix, raw_prefix) = if last.quote == PathTokenQuote::None
        && !has_explicit_path_prefix(&last.unescaped)
        && let Some(eq_idx) = last.unescaped.find('=')
        && !last.unescaped[..eq_idx].contains('/')
    {
        let rhs = &last.unescaped[eq_idx + 1..];
        if has_explicit_path_prefix(rhs) {
            let raw_eq = full_raw.find('=')?;
            (rhs, &full_raw[raw_eq + 1..])
        } else {
            return None;
        }
    } else {
        (last.unescaped.as_str(), full_raw)
    };

    if prefix.is_empty()
        || prefix.len() > 4096
        || prefix.starts_with('-')
        || prefix.contains("://")
        || prefix.contains(['$', '*', '?', '[', ']', '`'])
        || prefix == "~"
        || (prefix.starts_with('~') && !prefix.starts_with("~/"))
        || (prefix.contains(':') && !starts_with_windows_drive_str(prefix))
    {
        return None;
    }

    let command_name = tokens
        .iter()
        .map(|token| token.unescaped.as_str())
        .find(|word| {
            let is_env = word.contains('=')
                && !word.starts_with('=')
                && word.split_once('=').is_some_and(|(key, _)| {
                    !key.is_empty()
                        && key
                            .chars()
                            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                });
            !is_env && !matches!(*word, "env" | "command" | "builtin" | "time" | "nohup")
        })
        .map(|word| word.rsplit('/').next().unwrap_or(word));

    let is_command_position = tokens.is_empty() && !last.is_redirection_arg;
    let explicit_path_syntax = prefix.starts_with('/')
        || prefix.starts_with("./")
        || prefix.starts_with("../")
        || prefix.starts_with("~/")
        || prefix.contains('/');
    let directories_only = command_name.is_some_and(|cmd| matches!(cmd, "cd" | "pushd" | "rmdir"))
        && !last.is_redirection_arg;

    let eligible = explicit_path_syntax
        || last.is_redirection_arg
        || (!is_command_position && command_name.is_some_and(is_path_argument_command));
    if !eligible {
        return None;
    }

    let (dir_prefix, entry_prefix) = match prefix.rfind('/') {
        Some(slash) => (&prefix[..=slash], &prefix[slash + 1..]),
        None => ("", prefix),
    };

    Some(PathCompletionToken {
        directory,
        prefix: prefix.to_owned(),
        dir_prefix: dir_prefix.to_owned(),
        entry_prefix: entry_prefix.to_owned(),
        raw_prefix: raw_prefix.to_owned(),
        quote: last.quote,
        directories_only,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::{BlockStatus, CommandBlockId};

    fn core() -> TerminalCore {
        TerminalCore::new(40, 10, 100)
    }

    /// The foreground of each drawn cell of row 0 whose text is in `word`.
    fn colours_of(core: &TerminalCore, word: &str) -> Vec<Rgb> {
        let snapshot = core.snapshot();
        let row = &snapshot.rows[0];
        let line: String = row.cells.iter().map(|cell| cell.text.as_str()).collect();
        let start = line.find(word).expect("the word is on the row");
        row.cells[start..start + word.len()]
            .iter()
            .map(|cell| cell.foreground)
            .collect()
    }

    #[test]
    fn an_address_in_plain_output_is_drawn_in_the_address_colour() {
        let mut core = core();
        core.feed(b"from 10.0.0.5 ok");
        assert!(
            colours_of(&core, "10.0.0.5")
                .iter()
                .all(|colour| *colour == crate::highlight::Kind::Address.colour())
        );
        assert!(
            colours_of(&core, "from")
                .iter()
                .all(|colour| *colour == palette::FOREGROUND),
            "the words around it keep the default ink"
        );
    }

    #[test]
    fn a_program_that_coloured_its_own_output_keeps_its_colours() {
        let mut core = core();
        core.feed(b"\x1b[32m10.0.0.5\x1b[0m");
        assert!(
            colours_of(&core, "10.0.0.5")
                .iter()
                .all(|colour| *colour == palette::ANSI[2])
        );
    }

    #[test]
    fn highlighting_can_be_turned_off_and_skips_the_alternate_screen() {
        let mut core = core();
        core.set_highlight(false);
        core.feed(b"10.0.0.5");
        assert!(
            colours_of(&core, "10.0.0.5")
                .iter()
                .all(|colour| *colour == palette::FOREGROUND)
        );
        let mut full_screen = self::core();
        full_screen.feed(b"\x1b[?1049h10.0.0.5");
        assert!(
            colours_of(&full_screen, "10.0.0.5")
                .iter()
                .all(|colour| *colour == palette::FOREGROUND),
            "an editor's or a pager's screen is the program's"
        );
    }

    fn user_highlight(pattern: &str, color: shellune_core::TriggerColor) -> UserHighlightRule {
        UserHighlightRule::new(pattern, color).expect("a valid pattern")
    }

    type UserHighlightRule = crate::highlight::UserHighlight;

    #[test]
    fn a_user_highlight_is_drawn_and_wins_over_the_built_in_colours() {
        use shellune_core::TriggerColor;
        let mut core = core();
        core.set_user_highlights(vec![
            user_highlight("ERROR", TriggerColor::Magenta),
            user_highlight(r"10\.0\.\d+\.\d+", TriggerColor::Yellow),
        ]);
        core.feed(b"ERROR \x1b[32mERROR\x1b[0m 10.0.0.5 ok \xe4\xb8\xad ERROR");
        let colours = colours_of(&core, "ERROR");
        assert!(
            colours.iter().all(|c| *c == palette::ANSI[5]),
            "{colours:?}"
        );
        let snapshot = core.snapshot();
        let row = &snapshot.rows[0];
        // The second ERROR was coloured by the program and is painted anyway: the
        // user named this pattern on purpose.
        assert!(
            row.cells[6..11]
                .iter()
                .all(|cell| cell.foreground == palette::ANSI[5])
        );
        // After a wide character the bytes and the cells part ways; the match is
        // still painted on its own cells.
        assert_eq!(row.cells[24].text.as_str(), "中");
        assert_eq!(row.cells[25].foreground, palette::FOREGROUND);
        assert!(
            row.cells[26..31]
                .iter()
                .all(|cell| cell.foreground == palette::ANSI[5]),
            "{:?}",
            &row.cells[24..31]
        );
        assert!(
            colours_of(&core, "10.0.0.5")
                .iter()
                .all(|c| *c == palette::ANSI[3]),
            "the user's colour wins over the address colour"
        );
        assert!(
            colours_of(&core, "ok")
                .iter()
                .all(|c| *c == crate::highlight::Kind::Success.colour()),
            "the built-in highlights still apply elsewhere"
        );
    }

    #[test]
    fn user_highlights_ignore_the_switch_but_skip_the_alternate_screen() {
        use shellune_core::TriggerColor;
        let mut core = core();
        core.set_highlight(false);
        core.set_user_highlights(vec![user_highlight("fail", TriggerColor::Red)]);
        core.feed(b"it did fail");
        assert!(
            colours_of(&core, "fail")
                .iter()
                .all(|c| *c == palette::ANSI[1])
        );
        let mut full_screen = self::core();
        full_screen.set_user_highlights(vec![user_highlight("fail", TriggerColor::Red)]);
        full_screen.feed(b"\x1b[?1049hit did fail");
        assert!(
            colours_of(&full_screen, "fail")
                .iter()
                .all(|c| *c == palette::FOREGROUND)
        );
        core.set_user_highlights(Vec::new());
        assert!(
            colours_of(&core, "fail")
                .iter()
                .all(|c| *c == palette::FOREGROUND),
            "removing the rules removes the colour"
        );
    }

    #[test]
    fn only_enabled_highlight_triggers_become_highlights_and_bad_patterns_are_named() {
        use shellune_core::{Trigger, TriggerAction, TriggerColor};
        let paint = Trigger::new(
            "errors",
            "ERROR",
            TriggerAction::Highlight {
                color: TriggerColor::Red,
            },
        )
        .expect("valid");
        let mut off = paint.clone();
        off.set_enabled(false);
        let notify = Trigger::new("notify", "done", TriggerAction::Notify).expect("valid");
        let broken = Trigger::new(
            "broken",
            "(unclosed",
            TriggerAction::Highlight {
                color: TriggerColor::Blue,
            },
        )
        .expect("valid");
        let (highlights, failed) =
            UserHighlightRule::from_triggers([&paint, &off, &notify, &broken]);
        assert_eq!(highlights.len(), 1);
        assert_eq!(highlights[0].colour(), palette::ANSI[1]);
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, broken.id());
    }

    #[test]
    fn a_shell_directory_report_never_reaches_the_grid_and_survives_a_split_chunk() {
        let mut terminal = core();
        let first = terminal.feed(b"\x1b]7;file://host/var");
        assert_eq!(
            first.directory, None,
            "an unfinished report states nothing yet"
        );
        assert_eq!(terminal.directory(), None);

        let second = terminal.feed(b"/log\x07$ ");
        assert_eq!(second.directory.as_deref(), Some("/var/log"));
        assert_eq!(terminal.directory(), Some("/var/log"));
        // Only the prompt the shell printed after the report is on the grid.
        let text = terminal.snapshot().text();
        assert_eq!(text[0].trim_end(), "$");
        assert!(
            !text
                .iter()
                .any(|row| row.contains("file://") || row.contains("7;")),
            "the report is not terminal text: {text:?}"
        );
    }

    #[test]
    fn the_last_osc_7_directory_updates_both_the_effect_and_the_terminal() {
        let mut terminal = core();
        for (reports, path) in [
            (
                &b"\x1b]7;file://host/home/dev\x07\x1b]7;file://host/home/dev/project\x1b\\"[..],
                "/home/dev/project",
            ),
            (b"\x1b]7;file:///C:/Users/demo\x07", "C:/Users/demo"),
        ] {
            let effects = terminal.feed(reports);
            assert_eq!(effects.directory.as_deref(), Some(path));
            assert_eq!(terminal.directory(), Some(path));
        }
    }

    #[test]
    fn a_rejected_report_leaves_the_previous_directory_and_the_grid_alone() {
        let mut terminal = core();
        terminal.feed(b"\x1b]7;file://host/var/log\x07");
        // A relative path says nothing about where the shell is.
        let effects = terminal.feed(b"\x1b]7;file://hostrelative\x07ok");
        assert_eq!(effects.directory, None);
        assert_eq!(terminal.directory(), Some("/var/log"));
        assert_eq!(terminal.snapshot().row_text(0).as_deref(), Some("ok"));
    }

    #[test]
    fn plain_text_lands_on_the_grid() {
        let mut terminal = core();
        terminal.feed(b"hello");
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.rows.len(), 10);
        assert_eq!(snapshot.row_text(0).as_deref(), Some("hello"));
        assert_eq!(snapshot.cursor.expect("cursor is visible").column, 5);
    }

    #[test]
    fn a_tab_is_drawn_as_the_blanks_it_stands_for() {
        // "ls -C" pads its columns with tabs, so each row writes a different number
        // of them; the grid keeps the tab as a marker on the first cell of the stop
        // and leaves the rest blank. Drawn as a character, every column after it in
        // that row would drift by its own width, and the columns would not line up.
        let mut terminal = core();
        terminal.feed(b"ab\t--\t\t::\r\nabcde\t--\t\t::");
        let snapshot = terminal.snapshot();
        let short = snapshot.row_text(0).expect("row 0");
        let long = snapshot.row_text(1).expect("row 1");

        assert!(
            !short.contains('\t'),
            "a tab is drawn as a blank: {short:?}"
        );
        assert_eq!(
            short.find("--"),
            long.find("--"),
            "the column after the tabs lines up: {short:?} / {long:?}"
        );
        assert_eq!(
            short.find("::"),
            long.find("::"),
            "the second column lines up too: {short:?} / {long:?}"
        );
        assert_eq!(
            long.find("--"),
            Some(8),
            "a tab stops at the next multiple of 8"
        );
    }

    #[test]
    fn colours_are_resolved_including_rgb_and_indexed() {
        let mut terminal = core();
        // SGR 31 = red, SGR 38;5;196 = indexed red, SGR 38;2;1;2;3 = direct RGB.
        terminal.feed(b"\x1b[31mred\x1b[38;5;196mindexed\x1b[38;2;1;2;3mrgb\x1b[0m");
        let snapshot = terminal.snapshot();
        let cells = &snapshot.rows[0].cells;

        assert_eq!(cells[0].foreground, palette::ANSI[1]);
        assert_eq!(cells[3].foreground, palette::indexed(196));
        assert_eq!(cells[10].foreground, Rgb { r: 1, g: 2, b: 3 });
    }

    #[test]
    fn inverse_and_hidden_cells_are_reported_truthfully() {
        let mut terminal = core();
        terminal.feed(b"\x1b[7minv\x1b[0m\x1b[8mhid\x1b[0m");
        let snapshot = terminal.snapshot();
        let cells = &snapshot.rows[0].cells;

        // Inverse swaps the colours rather than inventing a third one.
        assert_eq!(cells[0].foreground, palette::BACKGROUND);
        assert_eq!(cells[0].background, palette::FOREGROUND);
        // A hidden cell shows a space, not its character.
        assert_eq!(cells[3].text, " ");
        assert_eq!(cells[4].text, " ");
    }

    #[test]
    fn caret_control_moves_the_cursor() {
        let mut terminal = core();
        terminal.feed(b"abc\r\x1b[K");
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.row_text(0).as_deref(), Some(""));
        assert_eq!(snapshot.cursor.expect("cursor").column, 0);
    }

    #[test]
    fn a_wide_character_takes_two_columns() {
        let mut terminal = core();
        terminal.feed("中文".as_bytes());
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.row_text(0).as_deref(), Some("中文"));
        // Two characters occupy four columns, and the trailing spacer of each is
        // not drawn, so the row holds 38 entries for a 40 column grid.
        assert_eq!(snapshot.rows[0].cells.len(), 38);
        assert_eq!(snapshot.rows[0].cells[0].width, 2);
        assert_eq!(snapshot.rows[0].cells[1].text, "文");
        assert_eq!(snapshot.rows[0].cells[2].width, 1);
        assert_eq!(snapshot.cursor.expect("cursor").column, 4);
    }

    #[test]
    fn snapshots_keep_a_grapheme_that_exceeds_inline_storage() {
        let mut terminal = core();
        let text = format!("x{}", "\u{301}".repeat(16));
        terminal.feed(text.as_bytes());
        assert_eq!(terminal.snapshot().rows[0].cells[0].text.as_str(), text);
    }

    #[test]
    fn a_chinese_character_split_across_reads_stays_one_character() {
        // A read can end anywhere, including in the middle of a three byte
        // character. The bytes that arrive later must complete it, and the half
        // character must not be shown in the meantime (R15).
        let bytes = "中文".as_bytes();
        for split in 1..bytes.len() {
            let mut terminal = core();
            terminal.feed(&bytes[..split]);
            assert!(
                !terminal
                    .snapshot()
                    .row_text(0)
                    .is_some_and(|text| text.contains('\u{fffd}')),
                "a half character was shown as a replacement before the rest arrived \
                 (split at {split})"
            );
            terminal.feed(&bytes[split..]);
            let snapshot = terminal.snapshot();
            assert_eq!(
                snapshot.row_text(0).as_deref(),
                Some("中文"),
                "the character did not survive a read boundary at {split}"
            );
            assert_eq!(
                snapshot.cursor.expect("cursor").column,
                4,
                "the cursor lost the two columns of a wide character (split at {split})"
            );
        }
    }

    #[test]
    fn a_chinese_character_arriving_one_byte_at_a_time_is_still_whole() {
        let mut terminal = core();
        for byte in "中文测试".as_bytes() {
            terminal.feed(&[*byte]);
        }
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.row_text(0).as_deref(), Some("中文测试"));
        assert_eq!(snapshot.cursor.expect("cursor").column, 8);
    }

    #[test]
    fn invalid_bytes_show_a_replacement_character_and_the_grid_keeps_working() {
        // A remote program can send bytes that are not UTF-8 at all. The terminal
        // shows a replacement and keeps parsing; nothing is dropped silently and
        // nothing panics (R15).
        let mut terminal = core();
        terminal.feed(b"before\xff\xfeafter");
        let text = terminal.snapshot().row_text(0).expect("the row holds text");
        assert!(
            text.starts_with("before") && text.ends_with("after"),
            "the readable text around an invalid byte was lost: {text:?}"
        );
        assert!(
            text.contains('\u{fffd}'),
            "an invalid byte must be visible as a replacement: {text:?}"
        );
    }

    #[test]
    fn the_alternate_screen_is_separate_from_the_history() {
        let mut terminal = core();
        terminal.feed(b"before\r\n");
        assert!(!terminal.mode().contains(TermMode::ALT_SCREEN));

        terminal.feed(b"\x1b[?1049h\x1b[H");
        assert!(terminal.mode().contains(TermMode::ALT_SCREEN));
        terminal.feed(b"inside");
        assert_eq!(terminal.snapshot().row_text(0).as_deref(), Some("inside"));

        terminal.feed(b"\x1b[?1049l");
        assert!(!terminal.mode().contains(TermMode::ALT_SCREEN));
        assert_eq!(terminal.snapshot().row_text(0).as_deref(), Some("before"));
    }

    /// Someone reading the history keeps their place while the program scrolls. Lines that
    /// scroll below fixed ones do not go into history, but used to move the view as if they
    /// did, past the oldest line in the end, where drawing panicked.
    #[test]
    fn scrolling_part_of_the_screen_leaves_a_view_of_the_history_alone() {
        let region_lines = format!("\x1b[2;24r\x1b[24;1H{}", "x\r\n".repeat(36));
        let below_fixed_lines = [
            region_lines.as_str(),
            "\x1b[5;1H\x1b[M",
            "\x1b[5;1H\x1b[200M",
            "\x1b[2;24r\x1b[S",
            "\x1b[2;24r\x1b[200S",
            "\x1b[5;1H\x1b[3L",
            "\x1b[1;1H\x1b[3L",
            "\x1b[2;24r\x1b[3T",
        ];
        let into_history = ["\x1b[24;1H\r\n\r\n", "\x1b[2S", "\x1b[1;1H\x1b[2M"];
        // The history has room, or is full with 100 lines.
        for lines in [30, 60, 400] {
            for resized in [false, true] {
                for back in [3, i32::MAX / 2] {
                    let mut terminal = TerminalCore::new(80, 24, 100);
                    for line in 0..lines {
                        terminal.feed(format!("line {line}\r\n").as_bytes());
                    }
                    if resized {
                        terminal.resize(GridSize::new(90, 24));
                    }
                    terminal.scroll(back);
                    let offset = terminal.display_offset();
                    assert!(offset > 0);
                    let history_shown = |terminal: &TerminalCore| {
                        terminal.snapshot().text()[..offset.min(24)].to_vec()
                    };
                    let shown = history_shown(&terminal);
                    for output in below_fixed_lines {
                        for _ in 0..40 {
                            terminal.feed(output.as_bytes());
                            terminal.feed(b"\x1b[r");
                            assert_eq!(terminal.display_offset(), offset, "{output:?}");
                            assert_eq!(history_shown(&terminal), shown, "{output:?}");
                        }
                    }
                    if offset == 100 {
                        // The oldest lines are dropped, and with them what is shown.
                        continue;
                    }
                    for output in into_history {
                        let before = terminal.display_offset();
                        terminal.feed(output.as_bytes());
                        assert_eq!(terminal.display_offset(), before + 2, "{output:?}");
                        assert_eq!(history_shown(&terminal), shown, "{output:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn scrolling_back_shows_history_without_moving_the_cursor() {
        let mut terminal = TerminalCore::new(20, 5, 100);
        for line in 0..12 {
            terminal.feed(format!("line {line}\r\n").as_bytes());
        }
        let live = terminal.snapshot();
        // Twelve lines plus the newline after the last one, minus the five rows
        // on screen.
        assert_eq!(terminal.history(), 8);
        assert_eq!(terminal.display_offset(), 0);
        assert_eq!(live.row_text(0).as_deref(), Some("line 8"));
        assert_eq!(live.row_text(3).as_deref(), Some("line 11"));

        terminal.scroll(5);
        let scrolled = terminal.snapshot();
        assert_eq!(scrolled.display_offset, 5);
        assert_eq!(scrolled.row_text(0).as_deref(), Some("line 3"));
        assert_eq!(scrolled.row_text(4).as_deref(), Some("line 7"));
        assert_eq!(
            scrolled.cursor, None,
            "the cursor is below the scrolled viewport, so it is not drawn"
        );

        terminal.scroll_to_bottom();
        assert_eq!(terminal.display_offset(), 0);
        assert_eq!(
            terminal.snapshot().row_text(0).as_deref(),
            Some("line 8"),
            "returning to the bottom restores the live output"
        );
    }

    #[test]
    fn a_parked_viewport_and_a_match_keep_their_rows_when_output_arrives() {
        let mut terminal = TerminalCore::new(20, 5, 100);
        for line in 0..12 {
            terminal.feed(format!("line {line}\r\n").as_bytes());
        }
        assert!(terminal.parked_viewport().is_none());
        terminal.scroll(5);
        let shown = terminal.snapshot().text();
        let parked = terminal
            .parked_viewport()
            .expect("the viewport is in history");
        let hits = terminal
            .search_history("line 3", SearchOptions::literal())
            .expect("a literal query compiles");
        let mark = terminal.anchor_line(hits[0].line, hits[0].column);
        let saved_offset = terminal.display_offset();

        terminal.feed(b"extra\r\n");
        assert!(
            terminal.display_offset() > saved_offset,
            "a parked viewport's raw offset grows so the same rows stay put"
        );
        assert_eq!(terminal.offset_of(parked), terminal.display_offset());
        assert_eq!(
            terminal.snapshot().text(),
            shown,
            "the rows on screen are the ones that were parked"
        );
        let line = terminal
            .line_of(mark)
            .expect("the match is still in the grid");
        let again = terminal
            .search_history("line 3", SearchOptions::literal())
            .expect("a literal query compiles");
        assert_eq!(again[0].line, line);
        assert!(
            again[0].line < hits[0].line,
            "the raw line number moved, the anchor did not"
        );

        // Restoring the number captured before the new row lands lower.
        terminal.scroll_to_bottom();
        let current = i32::try_from(terminal.display_offset()).unwrap_or(0);
        terminal.scroll(i32::try_from(saved_offset).unwrap_or(0) - current);
        assert_ne!(terminal.snapshot().text(), shown);
        let restored = i32::try_from(terminal.offset_of(parked)).unwrap_or(0);
        let current = i32::try_from(terminal.display_offset()).unwrap_or(0);
        terminal.scroll(restored - current);
        assert_eq!(terminal.snapshot().text(), shown);
    }

    /// The review probe: scrollback 8, screen 5, viewport parked at offset 4.
    #[test]
    fn a_full_scrollback_keeps_the_parked_row_and_the_match_when_output_arrives() {
        let mut terminal = TerminalCore::new(40, 5, 8);
        for line in 0..24 {
            terminal.feed(format!("mark-{line:04}\r\n").as_bytes());
        }
        assert_eq!(terminal.history(), 8, "the scrollback is full");
        terminal.scroll(4);
        assert_eq!(terminal.display_offset(), 4);
        let shown = terminal.snapshot().text();
        let top = shown[0].clone();
        assert!(
            top.starts_with("mark-"),
            "the parked row is one of the retained marks, not a blank, got {top:?}"
        );
        let parked = terminal
            .parked_viewport()
            .expect("the viewport is in history");
        let hits = terminal
            .search_history(&top, SearchOptions::literal())
            .expect("a literal query compiles");
        let hit = hits
            .iter()
            .find(|hit| hit.text == top)
            .expect("the visible row is a match");
        let mark = terminal.anchor_line(hit.line, hit.column);
        let saved_line = hit.line;

        terminal.feed(b"extra\r\n");
        assert_eq!(
            terminal.display_offset(),
            5,
            "a parked viewport's raw offset grows so the same rows stay put"
        );
        assert_eq!(terminal.offset_of(parked), terminal.display_offset());
        assert_eq!(
            terminal.snapshot().text(),
            shown,
            "the rows on screen are the ones that were parked"
        );
        let line = terminal
            .line_of(mark)
            .expect("the match is still in the grid");
        assert!(
            line < saved_line,
            "the raw line number moved up, the anchor did not"
        );
        let again = terminal
            .search_history(&top, SearchOptions::literal())
            .expect("a literal query compiles");
        let again = again
            .iter()
            .find(|hit| hit.text == top)
            .expect("the same mark is still a match");
        assert_eq!(again.line, line);
        assert_eq!(again.column, mark.column());
        assert_eq!(again.text, top);

        // Closing uses the anchor, not the offset captured when search opened.
        terminal.scroll_to_bottom();
        let stale = 4i32;
        let current = i32::try_from(terminal.display_offset()).unwrap_or(0);
        terminal.scroll(stale - current);
        assert_ne!(
            terminal.snapshot().text(),
            shown,
            "the offset from before the new row now shows a later screen"
        );
        let restored = i32::try_from(terminal.offset_of(parked)).unwrap_or(0);
        let current = i32::try_from(terminal.display_offset()).unwrap_or(0);
        terminal.scroll(restored - current);
        assert_eq!(terminal.snapshot().text(), shown);
    }

    #[test]
    fn a_parked_row_that_scrolls_out_of_a_full_history_clamps_to_the_oldest_line() {
        let mut terminal = TerminalCore::new(40, 5, 8);
        for line in 0..24 {
            terminal.feed(format!("mark-{line:04}\r\n").as_bytes());
        }
        assert_eq!(terminal.history(), 8);
        terminal.scroll(4);
        let shown = terminal.snapshot().text();
        let parked_text = shown[0].clone();
        let parked = terminal.parked_viewport().expect("parked");

        // One chunk both keeps the row (the first lines) and then rotates it out.
        terminal.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n");
        assert!(
            terminal.line_of(parked).is_none(),
            "the parked row is no longer in the grid"
        );
        assert_eq!(
            terminal.offset_of(parked),
            terminal.history(),
            "closing clamps to the oldest retained row, not the offset from open"
        );
        assert_ne!(terminal.offset_of(parked), 4);

        terminal.scroll_to_bottom();
        let stale = 4i32;
        let current = i32::try_from(terminal.display_offset()).unwrap_or(0);
        terminal.scroll(stale - current);
        assert_ne!(
            terminal.snapshot().text(),
            shown,
            "the offset saved at open now shows a later screen"
        );
        let target = i32::try_from(terminal.offset_of(parked)).unwrap_or(0);
        let current = i32::try_from(terminal.display_offset()).unwrap_or(0);
        terminal.scroll(target - current);
        assert_eq!(terminal.display_offset(), terminal.history());
        let oldest = terminal.snapshot().row_text(0).expect("oldest row");
        assert_ne!(oldest, parked_text);
        assert!(
            oldest.starts_with("mark-") || oldest == "one" || oldest == "two" || oldest == "three",
            "the oldest retained row is real output, got {oldest:?}"
        );
    }

    #[test]
    fn a_control_scroll_in_a_full_history_moves_the_anchor_with_the_rows() {
        let mut terminal = TerminalCore::new(40, 5, 8);
        for line in 0..24 {
            terminal.feed(format!("mark-{line:04}\r\n").as_bytes());
        }
        terminal.scroll(4);
        let shown = terminal.snapshot().text();
        let parked = terminal.parked_viewport().expect("parked");
        // SU scrolls the whole screen up by two rows and into the full history.
        terminal.feed(b"\x1b[2S");
        assert_eq!(terminal.offset_of(parked), terminal.display_offset());
        assert_eq!(terminal.snapshot().text(), shown);
    }

    #[test]
    fn identical_rows_in_a_full_scrollback_stay_parked_when_another_arrives() {
        let mut terminal = TerminalCore::new(20, 5, 8);
        for _ in 0..30 {
            terminal.feed(b"same\r\n");
        }
        assert_eq!(terminal.history(), 8);
        terminal.scroll(4);
        let shown = terminal.snapshot().text();
        let parked = terminal.parked_viewport().expect("parked");
        terminal.feed(b"same\r\n");
        assert_eq!(terminal.offset_of(parked), terminal.display_offset());
        assert_eq!(terminal.snapshot().text(), shown);
    }

    #[test]
    fn mixed_utf8_keeps_the_same_history_anchors_across_read_boundaries() {
        let mut data = "中한あ🙂e\u{301}\r\n".repeat(200).into_bytes();
        data.extend_from_slice(b"\x1b[32m\xe4\x9b\x1b[0m\r\n\x85\x9b");
        data.extend_from_slice("★終端🙂\r\n".repeat(30).as_bytes());
        let mut reference = TerminalCore::new(9, 4, 20);
        for byte in data.chunks(1) {
            reference.feed(byte);
        }
        for batch in [2, 7, 64, data.len()] {
            let mut terminal = TerminalCore::new(9, 4, 20);
            for chunk in data.chunks(batch) {
                terminal.feed(chunk);
            }
            assert_eq!(terminal.anchor_line(0, 0), reference.anchor_line(0, 0));
            terminal.scroll(20);
            reference.scroll(20);
            assert_eq!(terminal.snapshot().text(), reference.snapshot().text());
        }
    }

    #[test]
    fn large_ascii_reads_keep_history_anchors_across_wraps_and_line_controls() {
        let text = b"abcdefghijklmnopqrst\r\n123456\x0b789\x0cend\r\n".repeat(16);
        for history in [3, 128] {
            let mut reference = TerminalCore::new(9, 5, history);
            let mut batched = TerminalCore::new(9, 5, history);
            let preload = b"same\r\n".repeat(history + 5);
            for term in [&mut reference, &mut batched] {
                term.feed(&preload);
                term.scroll(2);
            }
            for byte in text.chunks(1) {
                reference.feed(byte);
            }
            batched.feed(&text);
            assert_eq!(batched.anchor_line(0, 0), reference.anchor_line(0, 0));
            assert_eq!(batched.snapshot(), reference.snapshot());
            assert_eq!(batched.visible_cursor(), reference.snapshot().cursor);
            batched.scroll_to_bottom();
            reference.scroll_to_bottom();
            assert_eq!(batched.snapshot(), reference.snapshot());
            assert_eq!(batched.visible_cursor(), reference.snapshot().cursor);
        }
    }

    #[test]
    fn batched_rendition_changes_preserve_scrollback_styles_and_control_replies() {
        let colored = b"\x1b[38;5;172mred\x1b[48;2;1;2;3m green\x1b[m!\r\n".repeat(30);
        for batch in [2, 7, 64, colored.len()] {
            let mut terminal = TerminalCore::new(8, 4, 9);
            let mut reference = TerminalCore::new(8, 4, 9);
            for phase in [
                colored.as_slice(),
                b"\x1b[32m\x1b[3S\x1b[1mB\x1b[6n",
                b"\x1b[?1049h\x1b[4:1malt\x1b[6n",
                b"\x1b[?1049l\x1b[0mhome\x1b[6n",
                b"\x1b[3J\x1b[38;5;11mend",
            ] {
                let expected: Vec<_> = phase
                    .chunks(1)
                    .flat_map(|b| reference.feed(b).writes)
                    .collect();
                let actual: Vec<_> = phase
                    .chunks(batch)
                    .flat_map(|b| terminal.feed(b).writes)
                    .collect();
                assert_eq!(actual, expected);
                assert_eq!(terminal.snapshot(), reference.snapshot());
                assert_eq!(terminal.anchor_line(0, 0), reference.anchor_line(0, 0));
            }
        }
    }

    #[test]
    fn the_last_free_history_slot_does_not_count_as_a_dropped_row() {
        let mut terminal = TerminalCore::new(40, 5, 8);
        let mut n = 0;
        while terminal.history() < 7 {
            terminal.feed(format!("row-{n:04}\r\n").as_bytes());
            n += 1;
            assert!(n < 100, "history never reached one below the limit");
        }
        terminal.scroll(3);
        let shown = terminal.snapshot().text();
        let parked = terminal.parked_viewport().expect("parked");
        let saved = terminal.display_offset();
        terminal.feed(b"last-free\r\n");
        assert!(terminal.history() <= 8);
        assert_eq!(terminal.offset_of(parked), terminal.display_offset());
        assert_eq!(terminal.snapshot().text(), shown);
        assert!(terminal.display_offset() > saved);
    }

    #[test]
    fn crossing_the_scrollback_limit_in_one_chunk_keeps_the_anchor() {
        let mut terminal = TerminalCore::new(40, 5, 8);
        let mut n = 0;
        while terminal.history() < 7 {
            terminal.feed(format!("row-{n:04}\r\n").as_bytes());
            n += 1;
            assert!(n < 100, "history never reached one below the limit");
        }
        terminal.scroll(3);
        let shown = terminal.snapshot().text();
        let parked = terminal.parked_viewport().expect("parked");
        // One newline fills the last free slot and the next rotates a row out.
        terminal.feed(b"cross-a\r\ncross-b\r\n");
        assert_eq!(terminal.history(), 8);
        assert_eq!(terminal.offset_of(parked), terminal.display_offset());
        assert_eq!(
            terminal.snapshot().text(),
            shown,
            "the parked rows stay put across the limit"
        );
    }

    #[test]
    fn resizing_keeps_the_empty_cells_in_step_with_the_grid() {
        let mut terminal = core();
        terminal.feed(b"hello");
        terminal.resize(GridSize::new(100, 30));
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.grid, GridSize::new(100, 30));
        assert_eq!(snapshot.rows.len(), 30);
        assert_eq!(snapshot.rows[0].cells.len(), 100);
        assert_eq!(snapshot.row_text(0).as_deref(), Some("hello"));
    }

    #[test]
    fn widening_the_terminal_reflows_a_wrapped_line() {
        let mut terminal = TerminalCore::new(4, 5, 100);
        terminal.feed(b"abcdefgh");
        assert_eq!(terminal.snapshot().text()[0], "abcd");
        assert_eq!(terminal.snapshot().text()[1], "efgh");

        terminal.resize(GridSize::new(8, 5));
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.text()[0], "abcdefgh");
        assert_eq!(
            snapshot.text()[1],
            "",
            "the reflowed line no longer needs two rows"
        );
    }

    #[test]
    fn narrowing_the_terminal_keeps_the_end_of_a_too_long_line_visible() {
        let mut terminal = TerminalCore::new(20, 5, 100);
        terminal.feed(b"abcdefghij");
        terminal.resize(GridSize::new(4, 5));
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.rows.len(), 5);
        assert_eq!(snapshot.rows[0].cells.len(), 4);
        // The cursor end of the line is what stays visible, so the user keeps
        // seeing the prompt they are typing at instead of the far left of it.
        assert_eq!(snapshot.text()[0], "ij");
    }

    #[test]
    fn a_selection_returns_the_text_under_it() {
        let mut terminal = core();
        terminal.feed(b"one\r\ntwo\r\nthree");
        terminal.begin_selection(0, 0, Side::Left, SelectionType::Simple);
        terminal.extend_selection(2, 2, Side::Right);
        let text = terminal.selection_text().expect("a selection exists");
        assert_eq!(text.trim_end(), "one\ntwo\nthr");
        assert!(terminal.has_selection());
        assert_eq!(
            terminal.selection_range().map(|range| range.start.line.0),
            Some(0)
        );

        terminal.clear_selection();
        assert!(!terminal.has_selection());
        assert_eq!(terminal.selection_text(), None);
    }

    #[test]
    fn a_selection_is_drawn_as_selected_cells() {
        let mut terminal = core();
        terminal.feed(b"abc");
        terminal.begin_selection(0, 0, Side::Left, SelectionType::Simple);
        terminal.extend_selection(0, 2, Side::Right);
        let snapshot = terminal.snapshot();
        assert!(snapshot.rows[0].cells[0].selected);
        assert!(snapshot.rows[0].cells[2].selected);
        assert!(!snapshot.rows[0].cells[3].selected);
    }

    /// The edges of a selection are the halves of cells the pointer was in, in
    /// either direction (R4).
    #[test]
    fn a_selection_takes_the_cells_between_its_edges() {
        let mut terminal = core();
        terminal.feed(b"cd test-c9685ba2 now");

        // Leftwards from the left half of the space after `2` to the left half of `t`.
        terminal.begin_selection(0, 16, Side::Left, SelectionType::Simple);
        terminal.extend_selection(0, 3, Side::Left);
        assert_eq!(terminal.selection_text().as_deref(), Some("test-c9685ba2"));

        // From the right half of `t`: the `t` is left out.
        terminal.begin_selection(0, 3, Side::Right, SelectionType::Simple);
        terminal.extend_selection(0, 15, Side::Right);
        assert_eq!(terminal.selection_text().as_deref(), Some("est-c9685ba2"));

        // From the right half of one cell to the left half of the next covers nothing.
        terminal.begin_selection(0, 3, Side::Right, SelectionType::Simple);
        terminal.extend_selection(0, 4, Side::Left);
        assert!(!terminal.has_selection());
        assert_eq!(terminal.selection_kind(), Some(SelectionType::Simple));
    }

    /// A block selection takes the same columns from every row it spans.
    #[test]
    fn a_block_selection_takes_a_rectangle() {
        let mut terminal = core();
        terminal.feed(b"abcd\r\nefgh\r\nijkl");
        terminal.begin_selection(0, 1, Side::Left, SelectionType::Block);
        terminal.extend_selection(2, 2, Side::Right);
        assert_eq!(terminal.selection_text().as_deref(), Some("bc\nfg\njk"));
    }

    /// A block dragged within the halves of one column covers no cell. In the last column
    /// it used to start past the line, and reading its text panicked.
    #[test]
    fn a_block_within_one_column_selects_nothing_or_that_column() {
        for cols in [2, 3, 80] {
            let mut terminal = TerminalCore::new(cols, 5, 100);
            for row in 1..=3 {
                terminal.feed(format!("\x1b[{row};1H{}", "x".repeat(cols)).as_bytes());
            }
            for column in [0, cols - 1] {
                let ends = [(0, Side::Right), (2, Side::Left)];
                for [from, to] in [ends, [ends[1], ends[0]]] {
                    terminal.begin_selection(from.0, column, from.1, SelectionType::Block);
                    terminal.extend_selection(to.0, column, to.1);
                    assert_eq!(terminal.selection_text(), None, "{cols} columns, {column}");
                    assert!(!terminal.has_selection());
                    let snapshot = terminal.snapshot();
                    assert!(
                        snapshot
                            .rows
                            .iter()
                            .all(|row| row.cells.iter().all(|cell| !cell.selected))
                    );
                }
                // From the outer half to the outer half the column is covered.
                let ends = [(0, Side::Left), (2, Side::Right)];
                for [from, to] in [ends, [ends[1], ends[0]]] {
                    terminal.begin_selection(from.0, column, from.1, SelectionType::Block);
                    terminal.extend_selection(to.0, column, to.1);
                    assert_eq!(terminal.selection_text().as_deref(), Some("x\nx\nx"));
                }
            }
        }
    }

    /// With nothing selected, a selection can start at the cursor (Shift+click).
    #[test]
    fn a_selection_can_start_at_the_cursor() {
        let mut terminal = core();
        terminal.feed(b"hello world");
        terminal.begin_selection_at_cursor();
        terminal.extend_selection(0, 6, Side::Left);
        assert_eq!(terminal.selection_text().as_deref(), Some("world"));
    }

    #[test]
    fn a_row_selection_takes_the_whole_line() {
        let mut terminal = core();
        terminal.feed(b"first\r\nsecond");
        terminal.select_row(1);
        let text = terminal.selection_text().expect("a selection exists");
        assert_eq!(text.trim_end(), "second");
    }

    #[test]
    fn the_program_can_set_the_title() {
        let mut terminal = core();
        let effects = terminal.feed(b"\x1b]0;my title\x07");
        assert_eq!(effects.title, Some(TitleUpdate::Set("my title".into())));
        assert_eq!(terminal.title(), Some("my title"));
    }

    #[test]
    fn an_empty_or_reset_title_clears_the_program_title() {
        let mut terminal = core();
        terminal.feed(b"\x1b]0;a\x07");
        let effects = terminal.feed(b"\x1b]0;\x07");
        assert_eq!(effects.title, Some(TitleUpdate::Reset));
        assert_eq!(terminal.title(), None);
        terminal.feed(b"\x1b]2;b\x07");
        assert_eq!(terminal.title(), Some("b"));
        // Blank after trimming is empty too.
        assert_eq!(
            terminal.feed(b"\x1b]2;   \x07").title,
            Some(TitleUpdate::Reset)
        );
        assert_eq!(terminal.title(), None);
    }

    #[test]
    fn popping_an_empty_title_stack_resets() {
        let mut terminal = core();
        let effects = terminal.feed(b"\x1b[22;0t\x1b]0;x\x07\x1b[23;0t");
        assert_eq!(effects.title, Some(TitleUpdate::Reset));
        assert_eq!(terminal.title(), None);
    }

    #[test]
    fn a_full_reset_resets_the_title() {
        let mut terminal = core();
        terminal.feed(b"\x1b]0;before\x07");
        let effects = terminal.feed(b"\x1bc");
        assert_eq!(effects.title, Some(TitleUpdate::Reset));
        assert_eq!(terminal.title(), None);
        // A title set after the reset in the same chunk is kept.
        let effects = terminal.feed(b"\x1bc\x1b]0;after\x07");
        assert_eq!(effects.title, Some(TitleUpdate::Set("after".into())));
        assert_eq!(terminal.title(), Some("after"));
        // Plain output reports nothing.
        assert_eq!(terminal.feed(b"plain").title, None);
    }

    #[test]
    fn a_full_reset_after_a_title_in_the_same_chunk_resets_it() {
        let mut terminal = core();
        let effects = terminal.feed(b"\x1b]0;x\x07\x1bc");
        assert_eq!(effects.title, Some(TitleUpdate::Reset));
        assert_eq!(terminal.title(), None);
        // Only what comes after the last reset counts.
        let effects = terminal.feed(b"\x1b]0;a\x07\x1bc\x1b]0;b\x07\x1bc");
        assert_eq!(effects.title, Some(TitleUpdate::Reset));
        assert_eq!(terminal.title(), None);
        let effects = terminal.feed(b"\x1b]0;a\x07\x1bc\x1b]0;b\x07");
        assert_eq!(effects.title, Some(TitleUpdate::Set("b".into())));
        assert_eq!(terminal.title(), Some("b"));
    }

    #[test]
    fn a_full_reset_split_across_two_chunks_resets_the_title() {
        let mut terminal = core();
        let effects = terminal.feed(b"\x1b]0;x\x07\x1b");
        assert_eq!(effects.title, Some(TitleUpdate::Set("x".into())));
        assert_eq!(terminal.title(), Some("x"));
        let effects = terminal.feed(b"c");
        assert_eq!(effects.title, Some(TitleUpdate::Reset));
        assert_eq!(terminal.title(), None);

        // A long plain read that starts with the `c` of a split reset is still one.
        terminal.feed(b"\x1b]0;y\x07\x1b");
        let mut long = vec![b'c'];
        long.extend(std::iter::repeat_n(b'a', 400));
        let effects = terminal.feed(&long);
        assert_eq!(effects.title, Some(TitleUpdate::Reset));
        assert_eq!(terminal.title(), None);

        // A `c` after a read that did not end with ESC is only text.
        terminal.feed(b"\x1b]0;z\x07");
        assert_eq!(terminal.feed(b"c").title, None);
        assert_eq!(terminal.title(), Some("z"));
        // A split reset followed by a new title in the second read keeps the title.
        terminal.feed(b"\x1b");
        let effects = terminal.feed(b"c\x1b]0;w\x07");
        assert_eq!(effects.title, Some(TitleUpdate::Set("w".into())));
        assert_eq!(terminal.title(), Some("w"));
    }

    #[test]
    fn a_c_after_clearing_the_screen_is_text_even_when_the_last_read_ended_with_esc() {
        let mut terminal = core();
        // The grid parser took a read that ended with ESC, which leaves the note
        // that a leading `c` of the next read would complete a full reset.
        terminal.feed_grid(b"\x1b]0;kept\x07\x1b", false);
        assert_eq!(terminal.title(), Some("kept"));
        assert!(terminal.escape_pending);
        // The clear feeds a whole sequence to the parser behind `feed_grid`'s back,
        // so the ESC no longer waits for its final byte.
        terminal.clear_screen_and_scrollback();
        assert!(!terminal.escape_pending);
        let effects = terminal.feed(b"cat");
        assert_eq!(effects.title, None, "no reset is reported");
        assert_eq!(terminal.title(), Some("kept"));
        // A long plain read that starts with `c` is text as well.
        terminal.feed_grid(b"\x1b", false);
        terminal.clear_screen_and_scrollback();
        let mut long = vec![b'c'];
        long.extend(std::iter::repeat_n(b'a', 400));
        assert_eq!(terminal.feed(&long).title, None);
        assert_eq!(terminal.title(), Some("kept"));
    }

    #[test]
    fn the_last_title_of_a_chunk_wins() {
        let mut terminal = core();
        let effects = terminal.feed(b"\x1b]0;one\x07\x1b]2;two\x07\x1b]0;three\x07");
        assert_eq!(effects.title, Some(TitleUpdate::Set("three".into())));
        assert_eq!(terminal.title(), Some("three"));
        let effects = terminal.feed(b"\x1b]0;one\x07\x1b]0;\x07");
        assert_eq!(effects.title, Some(TitleUpdate::Reset));
    }

    #[test]
    fn a_device_attribute_query_asks_for_a_reply() {
        let mut terminal = core();
        let effects = terminal.feed(b"\x1b[c");
        assert!(
            !effects.writes.is_empty(),
            "a primary device attribute query must produce a reply"
        );
        assert!(
            effects.writes.starts_with(b"\x1b[?"),
            "the reply is a device attribute response, got {:?}",
            String::from_utf8_lossy(&effects.writes)
        );
        assert!(terminal.feed(b"x").is_empty(), "no reply for plain text");
    }

    #[test]
    fn a_background_query_is_answered_with_the_colour_on_screen() {
        let mut terminal = core();
        let effects = terminal.feed(b"\x1b]11;?\x1b\\");
        assert_eq!(
            String::from_utf8_lossy(&effects.writes),
            "\x1b]11;rgb:0e0e/1010/1414\x1b\\",
            "the dark default background is reported"
        );

        terminal.set_shown_palette(ShownPalette::mapped(|_| Rgb {
            r: 0xfa,
            g: 0xfb,
            b: 0xfc,
        }));
        let effects = terminal.feed(b"\x1b]11;?\x07");
        assert_eq!(
            String::from_utf8_lossy(&effects.writes),
            "\x1b]11;rgb:fafa/fbfb/fcfc\x07",
            "a light window reports its light background"
        );
    }

    #[test]
    fn colour_answers_keep_their_place_among_other_replies() {
        let mut terminal = core();
        let effects = terminal.feed(b"\x1b]10;?\x07\x1b[c\x1b]4;1;?\x07");
        let reply = String::from_utf8_lossy(&effects.writes).into_owned();
        let foreground = reply.find("\x1b]10;").expect("foreground answered");
        let attributes = reply.find("\x1b[?").expect("attributes answered");
        let slot = reply.find("\x1b]4;1;").expect("palette slot answered");
        assert!(
            foreground < attributes && attributes < slot,
            "answers follow the order of the questions: {reply:?}"
        );
    }

    #[test]
    fn a_colour_the_program_set_is_reported_as_set() {
        let mut terminal = core();
        terminal.set_shown_palette(ShownPalette::mapped(|_| Rgb { r: 1, g: 1, b: 1 }));
        let effects = terminal.feed(b"\x1b]11;rgb:12/34/56\x07\x1b]11;?\x07");
        assert_eq!(
            String::from_utf8_lossy(&effects.writes),
            "\x1b]11;rgb:1212/3434/5656\x07"
        );
    }

    #[test]
    fn every_default_colour_query_is_answered_from_the_snapshot() {
        let mut terminal = core();
        terminal.set_shown_palette(ShownPalette::mapped(|color| {
            if color == palette::FOREGROUND {
                Rgb {
                    r: 0x27,
                    g: 0x2b,
                    b: 0x34,
                }
            } else if color == palette::BACKGROUND {
                Rgb {
                    r: 0xfa,
                    g: 0xfb,
                    b: 0xfc,
                }
            } else if color == palette::CURSOR {
                Rgb {
                    r: 0x27,
                    g: 0x56,
                    b: 0xcf,
                }
            } else if color == palette::ANSI[1] {
                Rgb {
                    r: 0xba,
                    g: 0x35,
                    b: 0x38,
                }
            } else {
                color
            }
        }));

        let effects = terminal.feed(b"\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07\x1b]4;1;?\x07");
        assert_eq!(
            String::from_utf8_lossy(&effects.writes),
            "\x1b]10;rgb:2727/2b2b/3434\x07\
             \x1b]11;rgb:fafa/fbfb/fcfc\x07\
             \x1b]12;rgb:2727/5656/cfcf\x07\
             \x1b]4;1;rgb:baba/3535/3838\x07"
                .replace(' ', "")
        );
    }

    #[test]
    fn the_default_snapshot_is_the_dark_palette() {
        let mut terminal = core();
        let effects = terminal.feed(b"\x1b]10;?\x07\x1b]12;?\x07\x1b]4;2;?\x07");
        let reply = String::from_utf8_lossy(&effects.writes);
        assert!(
            reply.contains("\x1b]10;rgb:dddd/e0e0/e5e5\x07"),
            "{reply:?}"
        );
        assert!(
            reply.contains("\x1b]12;rgb:8e8e/b8b8/fefe\x07"),
            "{reply:?}"
        );
        assert!(
            reply.contains("\x1b]4;2;rgb:6b6b/c9c9/8787\x07"),
            "{reply:?}"
        );
    }

    #[test]
    fn a_colour_query_split_across_output_chunks_is_still_answered() {
        let mut terminal = core();
        assert!(terminal.feed(b"\x1b]11").writes.is_empty());
        assert!(terminal.feed(b";?").writes.is_empty());
        let effects = terminal.feed(b"\x07");
        assert_eq!(
            String::from_utf8_lossy(&effects.writes),
            "\x1b]11;rgb:0e0e/1010/1414\x07"
        );
    }

    #[test]
    fn explicit_indexed_and_named_colours_are_not_mapped_through_the_snapshot() {
        let mut terminal = core();
        terminal.set_shown_palette(ShownPalette::mapped(|_| Rgb { r: 1, g: 1, b: 1 }));
        let effects = terminal.feed(
            b"\x1b]4;9;rgb:aa/bb/cc\x07\x1b]10;rgb:01/02/03\x07\
              \x1b]4;9;?\x07\x1b]10;?\x07",
        );
        let reply = String::from_utf8_lossy(&effects.writes);
        assert!(
            reply.contains("\x1b]4;9;rgb:aaaa/bbbb/cccc\x07"),
            "{reply:?}"
        );
        assert!(
            reply.contains("\x1b]10;rgb:0101/0202/0303\x07"),
            "{reply:?}"
        );
    }

    #[test]
    fn a_colour_query_outside_the_parser_palette_is_ignored_not_fatal() {
        let mut terminal = core();
        let effects = terminal.feed(b"\x1b]4;999;?\x07");
        assert!(effects.writes.is_empty());
    }

    #[test]
    fn clipboard_requests_are_reported_not_swallowed() {
        let mut terminal = core();
        let effects = terminal.feed(b"\x1b]52;c;SGVsbG8=\x07");
        assert_eq!(effects.clipboard.as_deref(), Some("Hello"));
    }

    #[test]
    fn a_ring_and_a_reported_command_end_are_the_only_background_notices() {
        let mut terminal = core();

        // A bell is a real bell byte, and it is not also a command end.
        let effects = terminal.feed(b"\x07");
        assert!(effects.bell);
        assert_eq!(effects.commands_finished, 0);
        assert!(effects.has_background_notice());

        // Plain output says nothing about a command ending.
        let effects = terminal.feed(b"just output\r\n");
        assert!(!effects.has_background_notice());

        // The chunk that carries the end marker reports the finished command.
        terminal.feed(&osc("133;A"));
        terminal.feed(&osc("133;B"));
        terminal.feed(&osc("133;C"));
        let effects = terminal.feed(&osc("133;D;0"));
        assert_eq!(effects.commands_finished, 1);
        assert!(!effects.bell, "an end marker is not a bell byte");

        // An end marker without an exit code is still a reported end, not success.
        terminal.feed(&osc("133;A"));
        terminal.feed(&osc("133;B"));
        terminal.feed(&osc("133;C"));
        let effects = terminal.feed(&osc("133;D"));
        assert_eq!(effects.commands_finished, 1);
        assert_eq!(
            terminal.command_blocks().last().map(|block| block.status),
            Some(BlockStatus::Unknown)
        );
    }

    #[test]
    fn a_prompt_without_an_end_marker_is_not_a_finished_command() {
        let mut terminal = core();
        terminal.feed(&osc("133;A"));
        terminal.feed(&osc("133;B"));
        terminal.feed(&osc("133;C"));
        // No shell integration marker ended the command: a new prompt is not one.
        let effects = terminal.feed(&osc("133;A"));
        assert_eq!(
            effects.commands_finished, 0,
            "an end the shell never reported must not be invented"
        );
        assert!(!effects.has_background_notice());

        // An end marker with nothing running invents nothing either.
        let effects = terminal.feed(&osc("133;D;0"));
        assert_eq!(effects.commands_finished, 0);
    }

    #[test]
    fn a_snapshot_reports_the_modes_a_program_switched_on() {
        let mut terminal = core();
        terminal.feed(b"\x1b[?1049h\x1b[?2004h");
        let snapshot = terminal.snapshot();
        assert!(snapshot.mode.contains(TermMode::ALT_SCREEN));
        assert!(snapshot.mode.contains(TermMode::BRACKETED_PASTE));
    }

    #[test]
    fn the_cursor_shape_follows_the_program() {
        let mut terminal = core();
        terminal.feed(b"\x1b[5 q");
        assert_eq!(
            terminal.snapshot().cursor.map(|cursor| cursor.shape),
            Some(CursorShape::Beam)
        );
        terminal.feed(b"\x1b[?25l");
        assert_eq!(
            terminal.snapshot().cursor.map(|cursor| cursor.shape),
            Some(CursorShape::Hidden)
        );
    }

    #[test]
    fn a_shrunk_terminal_still_reports_a_usable_grid() {
        let mut terminal = core();
        terminal.resize(GridSize::new(0, 0));
        assert!(terminal.grid().cols >= crate::metrics::MIN_COLUMNS);
        assert!(terminal.grid().rows >= crate::metrics::MIN_ROWS);
        assert_eq!(terminal.snapshot().rows.len(), terminal.grid().rows);
    }

    #[test]
    fn history_is_bounded_by_the_configured_scrollback() {
        let mut terminal = TerminalCore::new(10, 5, 3);
        for line in 0..50 {
            terminal.feed(format!("{line}\r\n").as_bytes());
        }
        assert_eq!(terminal.history(), 3);
        terminal.scroll(10);
        assert_eq!(
            terminal.display_offset(),
            3,
            "scrolling stops at the oldest line"
        );
    }

    fn osc(payload: &str) -> Vec<u8> {
        let mut bytes = b"\x1b]".to_vec();
        bytes.extend_from_slice(payload.as_bytes());
        bytes.push(0x07);
        bytes
    }

    fn feed_block(terminal: &mut TerminalCore, command: &str, output: &str, end: &str) {
        terminal.feed(&osc("133;A"));
        terminal.feed(b"$ ");
        terminal.feed(&osc("133;B"));
        terminal.feed(command.as_bytes());
        terminal.feed(&osc("133;C"));
        terminal.feed(b"\r\n");
        terminal.feed(output.as_bytes());
        terminal.feed(b"\r\n");
        std::thread::sleep(std::time::Duration::from_millis(20));
        terminal.feed(&osc(end));
    }

    #[test]
    fn shell_integration_markers_record_command_output_exit_and_duration() {
        let mut terminal = core();
        terminal.set_presentation(TerminalMode::Integrated);
        let before = terminal.snapshot().text();
        feed_block(&mut terminal, "echo hello", "hello", "133;D;0");

        let blocks = terminal.command_blocks();
        assert_eq!(blocks.len(), 1, "one command, one block");
        let block = blocks[0].clone();
        assert_eq!(block.command, "echo hello");
        assert_eq!(block.output, "hello");
        assert_eq!(block.status, BlockStatus::Exited(0));
        assert!(block.status.is_success());
        let duration = block.duration.expect("the command has a measured duration");
        assert!(
            duration.as_millis() >= 1,
            "duration comes from the markers' timestamps, got {duration:?}"
        );
        assert!(terminal.shows_command_blocks());
        assert_ne!(
            terminal.snapshot().text(),
            before,
            "the grid keeps the real output"
        );

        let copied = terminal
            .command_block(block.id)
            .expect("the block can be copied")
            .copy_part(crate::CopyPart::Both);
        assert_eq!(copied, "echo hello\nhello");
        let found = terminal
            .search_blocks("hello", BlockFilter::ExitedZero, SearchOptions::literal())
            .expect("a literal query compiles");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, block.id);
        let history = terminal
            .search_history("hello", SearchOptions::literal())
            .expect("a literal query compiles");
        assert!(
            history.iter().any(|hit| hit.text.contains("hello")),
            "history search reads the grid, got {history:?}"
        );
        assert!(
            history.iter().any(|hit| hit.text == block.output),
            "the block output is the grid line, got {history:?}"
        );

        assert_eq!(
            terminal.rerun_check(block.id),
            RerunCheck::Ready("echo hello".to_owned()),
            "the command can be rerun"
        );
        assert_eq!(
            terminal.command_blocks()[0],
            block,
            "a rerun reads the command and does not change the recorded result"
        );
    }

    #[test]
    fn a_missing_exit_code_is_not_success_and_a_rerun_is_a_new_block() {
        let mut terminal = core();
        terminal.set_presentation(TerminalMode::Integrated);
        feed_block(&mut terminal, "false", "nope", "133;D");
        let first = terminal.command_blocks()[0].clone();
        assert_eq!(first.status, BlockStatus::Unknown);
        assert!(
            !first.status.is_success(),
            "an ended command with no exit code is not success"
        );
        assert!(
            first.duration.is_some(),
            "the end marker still has a duration"
        );
        assert!(
            terminal
                .search_blocks("false", BlockFilter::ExitedZero, SearchOptions::literal())
                .expect("a literal query compiles")
                .is_empty(),
            "the success filter does not keep an unknown exit"
        );
        assert_eq!(
            terminal
                .search_blocks("", BlockFilter::Unknown, SearchOptions::literal())
                .expect("an empty query compiles")
                .len(),
            1
        );

        assert_eq!(
            terminal.rerun_check(first.id),
            RerunCheck::Ready("false".to_owned())
        );
        feed_block(&mut terminal, "false", "again", "133;D;2");
        let blocks = terminal.command_blocks();
        assert_eq!(blocks.len(), 2, "the rerun is a second execution");
        assert_eq!(blocks[0], first, "the original result is unchanged");
        assert_eq!(blocks[1].status, BlockStatus::Exited(2));
        assert!(!blocks[1].status.is_success());
        assert_eq!(blocks[1].output, "again");
    }

    #[test]
    fn a_remote_draft_is_detected_even_when_the_cursor_is_at_the_start() {
        let mut terminal = TerminalCore::new(80, 8, 100);
        terminal.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        assert!(!terminal.has_unsubmitted_input());
        terminal.feed(b"echo \x1b[5D");
        assert!(terminal.has_unsubmitted_input());
        terminal.feed(b"\x1b[K");
        assert!(!terminal.has_unsubmitted_input());
        terminal.feed(b"echo ");
        assert!(terminal.has_unsubmitted_input());
        terminal.note_command_input(b"\r");
        assert!(
            terminal.has_unsubmitted_input(),
            "Return alone does not prove a new prompt"
        );
        terminal.feed(b"\r\n> ");
        assert!(terminal.has_unsubmitted_input());
        terminal.feed(b"\r\n\x1b]133;A\x07$ \x1b]133;B\x07");
        assert!(terminal.at_empty_shell_prompt());
    }

    #[test]
    fn history_completion_needs_a_live_prompt_and_echoed_input() {
        let mut terminal = TerminalCore::new(80, 8, 100);
        terminal.feed(
            b"\x1b]133;A\x07$ \x1b]133;B\x07echo hello\x1b]133;C\x07\r\nhello\r\n\x1b]133;D;0\x07",
        );
        terminal.feed(b"$ ech");
        assert_eq!(terminal.history_completion(), None);
        terminal.feed(b"\r\n\x1b]133;A\x07$ \x1b]133;B\x07");
        terminal.note_command_input(b"e");
        terminal.note_command_input(b"c");
        terminal.feed(b"e");
        assert_eq!(terminal.history_completion(), None);
        terminal.feed(b"c");
        assert_eq!(terminal.history_completion(), Some("ho hello"));
        terminal.dismiss_history_completion();
        assert_eq!(terminal.history_completion(), None);
        terminal.note_command_input(b"h");
        terminal.feed(b"h");
        assert_eq!(terminal.history_completion(), Some("o hello"));
        terminal.feed(b"\x1b[D");
        assert_eq!(terminal.history_completion(), None);
        terminal.feed(b"\x1b[C");
        terminal.note_command_input(b"o hello");
        assert_eq!(terminal.history_completion(), None);
        terminal.feed(b"o hello");
        assert_eq!(terminal.history_completion(), None);
        terminal.feed(b"\x08 \x08");
        assert_eq!(
            terminal.history_completion(),
            None,
            "unexpected edits invalidate the expected echo"
        );
        terminal.note_command_input(b"\r");
        terminal.feed(b"\x1b]133;C\x07\r\nPassword: ");
        assert_eq!(terminal.history_completion(), None);
        terminal.feed(b"\x1b]133;A\x07\r\n\x1b]133;B\x07ech");
        assert_eq!(terminal.history_completion(), Some("o hello"));
        terminal.feed(b"\x1b[?1049h");
        assert_eq!(terminal.history_completion(), None);
        let mut other = TerminalCore::new(80, 8, 100);
        other.feed(b"\x1b]133;B\x07ech");
        assert_eq!(other.history_completion(), None);
    }

    #[test]
    fn history_completion_excludes_concealed_and_multiline_commands() {
        let mut terminal = TerminalCore::new(80, 8, 100);
        terminal.feed(b"\x1b]133;B\x07echo \x1b[8msecret\x1b[0m\x1b]133;C\x07\x1b]133;D;0\x07\r\n");
        terminal.feed(
            b"\x1b]133;B\x07\x1b]633;E;echo first\\x0asecond\x07\x1b]133;C\x07\x1b]133;D;0\x07\r\n",
        );
        terminal.feed(b"\x1b]133;B\x07echo");
        assert_eq!(terminal.history_completion(), None);
    }

    #[test]
    fn custom_highlights_overlay_primary_screen_and_skip_alternate_screen() {
        use shellune_core::{CustomHighlightRule, HighlightColorSlot, HighlightScope};

        let global_rules = Arc::new(
            CompiledCustomRules::compile(&[
                CustomHighlightRule::new(
                    "Prod Tag",
                    "prod-db",
                    false,
                    HighlightColorSlot::Yellow,
                    HighlightScope::Global,
                )
                .expect("valid"),
                CustomHighlightRule::new(
                    "IP Override",
                    r"10\.0\.\d+\.\d+",
                    true,
                    HighlightColorSlot::Magenta,
                    HighlightScope::Global,
                )
                .expect("valid"),
            ])
            .expect("compiles global"),
        );
        let session_rules = CompiledCustomRules::compile(&[CustomHighlightRule::new(
            "Session Prod",
            "prod-db",
            false,
            HighlightColorSlot::Cyan,
            HighlightScope::Session,
        )
        .expect("valid")])
        .expect("compiles session");

        let mut pane_a = TerminalCore::new(80, 10, 100);
        let mut pane_b = TerminalCore::new(80, 10, 100);
        // Shared Arc global rules attach to multiple panes without recompiling.
        pane_a.set_global_custom_highlights(Arc::clone(&global_rules));
        pane_b.set_global_custom_highlights(Arc::clone(&global_rules));
        pane_a.set_session_custom_highlights(session_rules);

        // Built-in highlight switch off: custom highlights still apply on primary screen.
        pane_a.set_highlight(false);
        pane_a.feed("中文 prod-db 10.0.0.8 \x1b[32mprod-db\x1b[0m".as_bytes());
        assert_eq!(pane_a.global_custom_highlights().len(), 2);
        assert_eq!(pane_a.session_custom_highlights().len(), 1);

        let snap_a = pane_a.snapshot();
        let row_a = &snap_a.rows[0];
        // "中"(0) "文"(1) " "(2) "prod-db"(3..10): session rule (Cyan) wins over global (Yellow).
        assert_eq!(row_a.cells[0].text.as_str(), "中");
        assert!(
            row_a.cells[3..10]
                .iter()
                .all(|c| c.foreground == palette::ANSI[6]),
            "session custom rule overrides global custom rule"
        );
        // "10.0.0.8" (11..19): global custom regex rule (Magenta) applies even with builtin off.
        assert!(
            row_a.cells[11..19]
                .iter()
                .all(|c| c.foreground == palette::ANSI[5]),
            "global custom regex rule paints primary screen"
        );
        // Program-coloured "prod-db" (20..27) is also painted by explicit custom rule.
        assert!(
            row_a.cells[20..27]
                .iter()
                .all(|c| c.foreground == palette::ANSI[6]),
            "custom rule paints over program-coloured text"
        );

        // Pane B has only global rules, so "prod-db" gets Yellow, and built-in "ok" stays Green.
        pane_b.feed(b"prod-db 10.0.0.8 ok");
        assert!(
            colours_of(&pane_b, "prod-db")
                .iter()
                .all(|c| *c == palette::ANSI[3])
        );
        assert!(
            colours_of(&pane_b, "10.0.0.8")
                .iter()
                .all(|c| *c == palette::ANSI[5]),
            "global custom rule wins over built-in address colour"
        );
        assert!(
            colours_of(&pane_b, "ok")
                .iter()
                .all(|c| *c == crate::highlight::Kind::Success.colour())
        );

        // Alternate screen skips both global and session custom highlights.
        pane_a.feed(b"\x1b[?1049hprod-db 10.0.0.8");
        assert!(
            colours_of(&pane_a, "prod-db")
                .iter()
                .all(|c| *c == palette::FOREGROUND),
            "alternate screen must never be recoloured by session custom rules"
        );
        assert!(
            colours_of(&pane_a, "10.0.0.8")
                .iter()
                .all(|c| *c == palette::FOREGROUND),
            "alternate screen must never be recoloured by global custom rules"
        );

        // Leaving alternate screen restores custom highlights on primary screen.
        pane_a.feed(b"\x1b[?1049l");
        let restored = pane_a.snapshot();
        assert!(
            restored.rows[0].cells[3..10]
                .iter()
                .all(|c| c.foreground == palette::ANSI[6])
        );
    }

    #[test]
    fn history_completion_honors_configured_min_and_max_length_bounds() {
        let mut terminal = TerminalCore::new(120, 8, 100);
        let run_cmd = |term: &mut TerminalCore, cmd: &str| {
            term.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07");
            term.feed(format!("\x1b]633;E;{cmd}\x07").as_bytes());
            term.feed(cmd.as_bytes());
            term.feed(b"\x1b]133;C\x07\r\n\x1b]133;D;0\x07");
        };

        let long_cmd = format!("deploy {}", "a".repeat(270)); // 277 chars > default 256
        run_cmd(&mut terminal, "deploy ok"); // 9 chars
        run_cmd(&mut terminal, "deploy staging-eu"); // 17 chars
        run_cmd(&mut terminal, &long_cmd);

        terminal.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07dep");
        // Default bounds (2..=256) skip 277-char command and return "deploy staging-eu".
        assert_eq!(terminal.history_completion(), Some("loy staging-eu"));

        // Expanding max_len makes the long command eligible.
        terminal.set_history_completion_bounds(2, 512);
        assert_eq!(
            terminal.history_completion_bounds(),
            HistoryCompletionBounds {
                min_len: 2,
                max_len: 512,
            }
        );
        assert_eq!(terminal.history_completion(), Some(&long_cmd[3..]));

        // Raising min_len above 17 filters out both "deploy ok" and "deploy staging-eu".
        terminal.set_history_completion_bounds(20, 100);
        assert_eq!(terminal.history_completion(), None);

        // Character count (not UTF-8 byte count) is used for Unicode commands.
        run_cmd(&mut terminal, "echo 你好世界"); // 9 chars (17 bytes)
        terminal.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07ech");
        terminal.set_history_completion_bounds(10, 64);
        assert_eq!(terminal.history_completion(), None);
        terminal.set_history_completion_bounds(9, 64);
        assert_eq!(terminal.history_completion(), Some("o 你好世界"));
    }

    #[test]
    fn path_completion_token_extracts_prefixes_only_under_safe_conditions() {
        let mut terminal = TerminalCore::new(100, 10, 100);

        // Without OSC 7 working directory, token extraction is disabled.
        terminal.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07cd /var/lo");
        assert!(!terminal.directory_trusted());
        assert_eq!(terminal.path_completion_token(false), None);

        // Once OSC 7 arrives, extraction works on primary screen at line end without IME.
        terminal.feed(b"\x1b]7;file://localhost/home/ops\x07");
        assert!(terminal.directory_trusted());
        let token = terminal
            .path_completion_token(false)
            .expect("trusted cwd + path prefix");
        assert_eq!(token.directory.path(), "/home/ops");
        assert_eq!(token.prefix, "/var/lo");
        assert_eq!(token.dir_prefix, "/var/");
        assert_eq!(token.entry_prefix, "lo");
        assert_eq!(token.raw_prefix, "/var/lo");
        assert_eq!(token.quote, PathTokenQuote::None);
        assert!(token.directories_only);

        // IME composition suppresses extraction immediately.
        assert_eq!(terminal.path_completion_token(true), None);

        // Cursor left (not at line end) suppresses extraction; moving back restores it.
        terminal.feed(b"\x1b[D");
        assert_eq!(terminal.path_completion_token(false), None);
        terminal.feed(b"\x1b[C");
        assert!(terminal.path_completion_token(false).is_some());

        // Alternate screen suppresses extraction.
        terminal.feed(b"\x1b[?1049h");
        assert_eq!(terminal.path_completion_token(false), None);
        terminal.feed(b"\x1b[?1049l");
        assert!(terminal.path_completion_token(false).is_some());

        // Pending un-echoed input waits for PTY echo.
        terminal.note_command_input(b"g");
        assert_eq!(terminal.path_completion_token(false), None);
        terminal.feed(b"g");
        let after_echo = terminal
            .path_completion_token(false)
            .expect("echo caught up");
        assert_eq!(after_echo.prefix, "/var/log");

        // Scrollback offset > 0 suppresses extraction.
        for i in 0..15 {
            terminal.feed(format!("\r\nline {i}").as_bytes());
        }
        terminal.feed(
            b"\r\n\x1b]7;file://localhost/home/ops\x07\x1b]133;A\x07$ \x1b]133;B\x07cd ./src/",
        );
        terminal.scroll(3);
        assert_eq!(terminal.path_completion_token(false), None);
        terminal.scroll_to_bottom();
        let rel = terminal
            .path_completion_token(false)
            .expect("at live bottom");
        assert_eq!(rel.prefix, "./src/");
        assert_eq!(rel.dir_prefix, "./src/");
        assert_eq!(rel.entry_prefix, "");
        assert!(rel.directories_only);

        // Exercise diverse valid shell forms.
        let extract = |input: &str| {
            let mut t = TerminalCore::new(100, 6, 50);
            t.feed(b"\x1b]7;file://localhost/work\x07\x1b]133;A\x07$ \x1b]133;B\x07");
            t.feed(input.as_bytes());
            t.path_completion_token(false)
        };

        let home = extract("vim ~/.ssh/con").expect("tilde path");
        assert_eq!(home.dir_prefix, "~/.ssh/");
        assert_eq!(home.entry_prefix, "con");
        assert!(!home.directories_only);

        let home_root = extract("~/").expect("command-position tilde dir");
        assert_eq!(home_root.dir_prefix, "~/");
        assert_eq!(home_root.entry_prefix, "");

        let bare_cd = extract("cd doc").expect("bare relative arg for cd");
        assert_eq!(bare_cd.prefix, "doc");
        assert_eq!(bare_cd.dir_prefix, "");
        assert_eq!(bare_cd.entry_prefix, "doc");
        assert!(bare_cd.directories_only);

        let chained = extract("echo ok && cat ./logs/ap").expect("after &&");
        assert_eq!(chained.prefix, "./logs/ap");
        assert_eq!(chained.dir_prefix, "./logs/");
        assert_eq!(chained.entry_prefix, "ap");
        assert!(!chained.directories_only);

        let escaped_space = extract(r"ls my\ dir/re").expect("escaped space");
        assert_eq!(escaped_space.prefix, "my dir/re");
        assert_eq!(escaped_space.dir_prefix, "my dir/");
        assert_eq!(escaped_space.entry_prefix, "re");
        assert_eq!(escaped_space.raw_prefix, r"my\ dir/re");
        assert_eq!(escaped_space.quote, PathTokenQuote::None);

        let dquoted = extract("cat \"my dir/re").expect("double quoted");
        assert_eq!(dquoted.prefix, "my dir/re");
        assert_eq!(dquoted.quote, PathTokenQuote::Double);

        let squoted = extract("cat 'my dir/re").expect("single quoted");
        assert_eq!(squoted.prefix, "my dir/re");
        assert_eq!(squoted.quote, PathTokenQuote::Single);

        let flag_eq = extract("curl --config=/etc/cu").expect("flag=path");
        assert_eq!(flag_eq.prefix, "/etc/cu");
        assert_eq!(flag_eq.dir_prefix, "/etc/");
        assert_eq!(flag_eq.entry_prefix, "cu");
        assert_eq!(flag_eq.raw_prefix, "/etc/cu");

        let abs_with_eq = extract("cd /data/env=prod/lo").expect("absolute path containing '='");
        assert_eq!(abs_with_eq.prefix, "/data/env=prod/lo");
        assert_eq!(abs_with_eq.dir_prefix, "/data/env=prod/");
        assert_eq!(abs_with_eq.entry_prefix, "lo");
        assert_eq!(abs_with_eq.raw_prefix, "/data/env=prod/lo");
        assert!(abs_with_eq.directories_only);

        let rel_with_eq = extract("cat ./dt=2026/ap").expect("relative ./ path containing '='");
        assert_eq!(rel_with_eq.prefix, "./dt=2026/ap");
        assert_eq!(rel_with_eq.dir_prefix, "./dt=2026/");
        assert_eq!(rel_with_eq.entry_prefix, "ap");

        let parent_with_eq =
            extract("cat ../dt=2026/ap").expect("relative ../ path containing '='");
        assert_eq!(parent_with_eq.prefix, "../dt=2026/ap");
        assert_eq!(parent_with_eq.dir_prefix, "../dt=2026/");
        assert_eq!(parent_with_eq.entry_prefix, "ap");

        let tilde_with_eq = extract("cat ~/dt=2026/ap").expect("tilde path containing '='");
        assert_eq!(tilde_with_eq.prefix, "~/dt=2026/ap");
        assert_eq!(tilde_with_eq.dir_prefix, "~/dt=2026/");
        assert_eq!(tilde_with_eq.entry_prefix, "ap");

        let subdir_with_eq =
            extract("cd data/env=prod/lo").expect("relative subpath containing '=' after '/'");
        assert_eq!(subdir_with_eq.prefix, "data/env=prod/lo");
        assert_eq!(subdir_with_eq.dir_prefix, "data/env=prod/");
        assert_eq!(subdir_with_eq.entry_prefix, "lo");

        let flag_with_path_eq =
            extract("curl --config=/etc/app=1/cu").expect("flag=path where path contains '='");
        assert_eq!(flag_with_path_eq.prefix, "/etc/app=1/cu");
        assert_eq!(flag_with_path_eq.dir_prefix, "/etc/app=1/");
        assert_eq!(flag_with_path_eq.entry_prefix, "cu");
        assert_eq!(flag_with_path_eq.raw_prefix, "/etc/app=1/cu");

        let redir = extract("cat </etc/ho").expect("redirection target");
        assert_eq!(redir.prefix, "/etc/ho");

        // Negative cases: none of these should trigger path completion.
        for rejected in [
            "",
            "cd ",
            "cd /var/log ",
            "cd \"my dir\"",
            "echo hello",
            "git sta",
            "ls -la",
            "curl --config=foo",
            "FOO=bar",
            "curl https://example.com/api",
            "scp ops@10.0.0.1:/etc/ho",
            "ls $HOME/src",
            "ls src/*.rs",
            "cd ~",
            "cd ~root/bin",
            r"cd foo\",
        ] {
            assert_eq!(
                extract(rejected),
                None,
                "{rejected:?} must not yield a path completion token"
            );
        }

        // Hidden/concealed input (e.g. password prompt) yields None.
        let mut concealed = TerminalCore::new(80, 6, 50);
        concealed.feed(
            b"\x1b]7;file://localhost/work\x07\x1b]133;A\x07$ \x1b]133;B\x07cd \x1b[8m/etc/ho\x1b[0m",
        );
        assert_eq!(concealed.path_completion_token(false), None);

        // Entering sudo / nested ssh untrusts the previous OSC 7 until a new OSC 7 arrives.
        let mut nested = TerminalCore::new(80, 6, 50);
        nested.feed(b"\x1b]7;file://localhost/home/alice\x07\x1b]133;A\x07$ \x1b]133;B\x07");
        nested.feed(b"\x1b]633;E;sudo -i\x07sudo -i\x1b]133;C\x07\r\nPassword: ");
        assert!(!nested.directory_trusted());
        assert_eq!(nested.path_completion_token(false), None);
        // Even if the inner shell emits 133;A/B without a fresh OSC 7, stay disabled.
        nested.feed(b"\r\n\x1b]133;A\x07# \x1b]133;B\x07cd /etc/ng");
        assert!(!nested.directory_trusted());
        assert_eq!(nested.path_completion_token(false), None);
        // A fresh OSC 7 restores trust.
        nested.feed(b"\x1b]7;file://localhost/root\x07");
        assert!(nested.directory_trusted());
        let restored = nested
            .path_completion_token(false)
            .expect("fresh OSC 7 restores trust");
        assert_eq!(restored.directory.path(), "/root");
        assert_eq!(restored.prefix, "/etc/ng");
    }

    #[test]
    fn an_explicit_command_marker_is_the_command_text() {
        let mut terminal = core();
        terminal.feed(&osc("133;A"));
        terminal.feed(&osc("133;E;make test"));
        terminal.feed(&osc("133;C"));
        terminal.feed(b"\r\nok\r\n");
        terminal.feed(&osc("133;D;0"));
        let block = &terminal.command_blocks()[0];
        assert_eq!(block.command, "make test");
        assert_eq!(block.output, "ok");
        assert!(block.status.is_success());
    }

    #[test]
    fn a_running_command_is_not_success_and_scrollback_search_reveals_it() {
        let mut terminal = TerminalCore::new(20, 4, 100);
        terminal.set_presentation(TerminalMode::Integrated);
        terminal.feed(&osc("133;B"));
        terminal.feed(b"sleep 5");
        terminal.feed(&osc("133;C"));
        terminal.feed(b"\r\nstill going\r\n");
        let block = &terminal.command_blocks()[0];
        assert_eq!(block.status, BlockStatus::Running);
        assert!(!block.status.is_success());
        assert!(
            block.duration.is_none(),
            "a running command has no final duration"
        );
        assert_eq!(block.command, "sleep 5");
        assert_eq!(block.output, "still going");

        for line in 0..10 {
            terminal.feed(format!("older {line}\r\n").as_bytes());
        }
        let hits = terminal
            .search_history("older 0", SearchOptions::literal())
            .expect("a literal query compiles");
        assert!(!hits.is_empty(), "the scrolled line is still in history");
        terminal.reveal_history(hits[0].line);
        let shown = terminal.snapshot().text().join("\n");
        assert!(
            shown.contains("older 0"),
            "revealing a history match scrolls the real grid, got {shown}"
        );
    }

    #[test]
    fn every_occurrence_in_a_line_is_a_match_and_the_switches_narrow_it() {
        let mut terminal = core();
        terminal.feed("needle and Needle and needle\r\n".as_bytes());

        let folded = terminal
            .search_history("needle", SearchOptions::literal())
            .expect("a literal query compiles");
        assert_eq!(
            folded.iter().map(|hit| hit.column).collect::<Vec<_>>(),
            vec![0, "needle and ".len(), "needle and Needle and ".len()],
            "every occurrence counts and the capitals fold in: {folded:?}"
        );
        assert_eq!(folded[0].length, "needle".len());

        let exact = terminal
            .search_history(
                "needle",
                SearchOptions {
                    case_sensitive: true,
                    regex: false,
                },
            )
            .expect("a literal query compiles");
        assert_eq!(
            exact.iter().map(|hit| hit.column).collect::<Vec<_>>(),
            vec![0, "needle and Needle and ".len()],
            "the capitalised one is excluded: {exact:?}"
        );

        let expression = terminal
            .search_history(
                "N.edle",
                SearchOptions {
                    case_sensitive: true,
                    regex: true,
                },
            )
            .expect("a valid expression compiles");
        assert_eq!(expression.len(), 1, "only the capitalised one matches");
        assert_eq!(expression[0].column, "needle and ".len());

        let both = terminal
            .search_history(
                "(?i)needle",
                SearchOptions {
                    case_sensitive: true,
                    regex: true,
                },
            )
            .expect("a valid expression compiles");
        assert_eq!(
            both.len(),
            3,
            "the expression's own case flag is respected: {both:?}"
        );
    }

    #[test]
    fn an_empty_query_is_not_a_result_and_a_broken_expression_is_an_error() {
        let mut terminal = core();
        terminal.set_presentation(TerminalMode::Integrated);
        feed_block(&mut terminal, "echo Hello", "Hello there", "133;D;0");

        assert!(
            terminal
                .search_history("", SearchOptions::literal())
                .expect("an empty query compiles")
                .is_empty(),
            "an empty query steps through nothing"
        );
        assert!(
            terminal
                .search_history("absent", SearchOptions::literal())
                .expect("a literal query compiles")
                .is_empty(),
            "a query nothing matches is an empty list, not an error"
        );

        let failure = terminal
            .search_history(
                "Hel(lo",
                SearchOptions {
                    case_sensitive: false,
                    regex: true,
                },
            )
            .expect_err("an unclosed group cannot be compiled");
        assert_eq!(failure.query, "Hel(lo");
        assert!(
            !failure.reason.is_empty() && !failure.reason.contains('\n'),
            "the reason is one readable line, got {:?}",
            failure.reason
        );
        assert!(
            terminal
                .search_history("Hel(lo", SearchOptions::literal())
                .expect("the same text is literal when the switch is off")
                .is_empty(),
            "literal text is not parsed as an expression"
        );

        // The blocks read the same options as the scrollback.
        let insensitive = terminal
            .search_blocks("hello", BlockFilter::All, SearchOptions::literal())
            .expect("a literal query compiles");
        assert_eq!(insensitive.len(), 1, "case folds in the block search too");
        let sensitive = terminal
            .search_blocks(
                "hello",
                BlockFilter::All,
                SearchOptions {
                    case_sensitive: true,
                    regex: false,
                },
            )
            .expect("a literal query compiles");
        assert!(
            sensitive.is_empty(),
            "a case-sensitive query does not match Hello"
        );
        let expression = terminal
            .search_blocks(
                "H.llo there$",
                BlockFilter::All,
                SearchOptions {
                    case_sensitive: true,
                    regex: true,
                },
            )
            .expect("a valid expression compiles");
        assert_eq!(expression.len(), 1, "the output is searched as a line");
        assert!(
            terminal
                .search_blocks(
                    "Hel(lo",
                    BlockFilter::All,
                    SearchOptions {
                        case_sensitive: false,
                        regex: true,
                    },
                )
                .is_err(),
            "a broken expression is an error for the block list as well"
        );
    }

    #[test]
    fn a_pattern_that_matches_nothing_reports_no_places() {
        let mut terminal = core();
        terminal.feed(b"abc\r\n");
        let hits = terminal
            .search_history(
                "x*",
                SearchOptions {
                    case_sensitive: false,
                    regex: true,
                },
            )
            .expect("the expression compiles");
        assert!(
            hits.is_empty(),
            "zero-width matches are not places to step through: {hits:?}"
        );
    }

    #[test]
    fn alternate_screen_is_the_classic_grid_and_the_primary_screen_returns() {
        let mut terminal = core();
        terminal.set_presentation(TerminalMode::Integrated);
        feed_block(&mut terminal, "echo before", "before", "133;D;0");
        let primary = terminal.snapshot().text();
        let block = terminal.command_blocks()[0].clone();
        assert!(terminal.shows_command_blocks());

        terminal.feed(b"\x1b[?1049h\x1b[H");
        assert!(terminal.mode().contains(TermMode::ALT_SCREEN));
        assert!(
            terminal.shows_classic_grid(),
            "a full-screen program is the classic grid"
        );
        terminal.feed(b"inside");
        assert_eq!(terminal.snapshot().row_text(0).as_deref(), Some("inside"));

        terminal.feed(b"\x1b[?1049l");
        assert!(!terminal.mode().contains(TermMode::ALT_SCREEN));
        assert_eq!(
            terminal.snapshot().text(),
            primary,
            "leaving the alternate screen restores the previous grid"
        );
        assert_eq!(
            terminal.command_blocks()[0],
            block,
            "the full-screen program does not rewrite the recorded command"
        );
        assert!(terminal.shows_command_blocks());
    }

    #[test]
    fn classic_mode_an_unsupported_shell_and_a_failed_integration_keep_the_grid() {
        let mut terminal = core();
        terminal.feed(b"plain prompt\r\n");
        terminal.set_presentation(TerminalMode::Integrated);
        let text = terminal.snapshot().text();
        assert!(
            terminal.shows_classic_grid(),
            "no integration markers means the classic grid"
        );
        assert!(terminal.command_blocks().is_empty());
        assert_eq!(terminal.snapshot().text(), text);

        feed_block(&mut terminal, "echo kept", "kept", "133;D;0");
        let with_block = terminal.snapshot().text();
        terminal.set_presentation(TerminalMode::Classic);
        assert!(terminal.shows_classic_grid());
        assert_eq!(
            terminal.snapshot().text(),
            with_block,
            "turning command blocks off does not rewrite the grid"
        );
        assert_eq!(terminal.command_blocks()[0].command, "echo kept");

        terminal.set_presentation(TerminalMode::Integrated);
        let id: CommandBlockId = terminal.command_blocks()[0].id;
        terminal.feed(&osc("133;B"));
        terminal.feed(b"broken");
        terminal.feed(&osc("133;C"));
        terminal.feed(b"\r\nbad\r\n");
        terminal.feed(&osc("133;D;not-a-code"));
        assert!(terminal.integration_failed());
        assert!(
            terminal.shows_classic_grid(),
            "an unreadable exit field falls back to the classic grid"
        );
        let broken = terminal
            .command_blocks()
            .into_iter()
            .find(|block| block.id != id)
            .expect("the unreadable end is its own block");
        assert_eq!(broken.status, BlockStatus::Unknown);
        assert!(!broken.status.is_success());
        let again = terminal.snapshot().text();
        terminal.invalidate_integration();
        assert_eq!(
            terminal.snapshot().text(),
            again,
            "falling back does not rewrite the grid"
        );
        assert!(
            terminal
                .command_blocks()
                .iter()
                .all(|block| !block.status.is_success() || block.id == id)
        );
    }

    #[test]
    fn a_command_across_the_alternate_screen_does_not_copy_scrollback() {
        let mut terminal = TerminalCore::new(40, 8, 100);
        terminal.set_presentation(TerminalMode::Integrated);
        for line in 0..30 {
            terminal.feed(format!("older {line}\r\n").as_bytes());
        }
        assert_eq!(
            terminal.history(),
            23,
            "thirty lines on an eight-row grid leave a real scrollback"
        );

        terminal.feed(&osc("133;A"));
        terminal.feed(&osc("133;B"));
        terminal.feed(b"vim file");
        terminal.feed(&osc("133;C"));
        terminal.feed(b"\r\n");
        let primary = terminal.snapshot().text();

        terminal.feed(b"\x1b[?1049h");
        assert!(terminal.mode().contains(TermMode::ALT_SCREEN));
        assert!(
            terminal.shows_classic_grid(),
            "the full-screen program is the classic grid"
        );
        terminal.feed(b"fullscreen-not-output");
        let during = terminal.command_blocks();
        assert_eq!(during.len(), 1);
        assert_eq!(during[0].command, "vim file");
        assert!(
            !during[0].output.contains("older") && !during[0].output.contains("fullscreen"),
            "the alternate screen is not this command's output: {}",
            during[0].output
        );

        terminal.feed(b"\x1b[?1049l");
        assert!(!terminal.mode().contains(TermMode::ALT_SCREEN));
        assert_eq!(
            terminal.snapshot().text(),
            primary,
            "leaving the alternate screen restores the primary grid"
        );
        terminal.feed(&osc("133;D;0"));
        let finished = terminal.command_blocks();
        assert_eq!(finished[0].status, BlockStatus::Exited(0));
        assert!(finished[0].status.is_success());
        assert_eq!(finished[0].command, "vim file");
        assert!(
            !finished[0].output.contains("older") && !finished[0].output.contains("fullscreen"),
            "scrollback must not be copied into the command: {}",
            finished[0].output
        );
        let vim = finished[0].clone();

        terminal.feed(&osc("133;A"));
        terminal.feed(&osc("133;B"));
        terminal.feed(b"echo after");
        terminal.feed(&osc("133;C"));
        terminal.feed(b"\r\nafter-out\r\n");
        terminal.feed(&osc("133;D;0"));
        let blocks = terminal.command_blocks();
        assert_eq!(
            blocks[0], vim,
            "the earlier command stays as it was recorded"
        );
        assert_eq!(blocks[1].command, "echo after");
        assert_eq!(blocks[1].output, "after-out");
        assert!(blocks[1].status.is_success());
    }

    #[test]
    fn select_all_covers_scrollback_and_visible_rows() {
        let mut terminal = TerminalCore::new(32, 4, 100);
        for index in 0..10 {
            terminal.feed(format!("row-{index}\r\n").as_bytes());
        }
        terminal.feed(b"last-row");
        assert!(terminal.history() > 0, "earlier rows entered scrollback");
        assert!(!terminal.has_selection());

        terminal.select_all();
        assert!(terminal.has_selection());
        let selected = terminal.selection_text().expect("selection text");
        assert!(
            selected.contains("row-0") && selected.contains("last-row"),
            "select_all spans from oldest scrollback row to live bottom: {selected:?}"
        );
    }

    #[test]
    fn anchored_selection_survives_streaming_scroll_and_history_clamp() {
        let mut terminal = TerminalCore::new(32, 4, 6);
        for index in 0..4 {
            terminal.feed(format!("row-{index:02}\r\n").as_bytes());
        }
        // Viewport row 1 currently holds "row-02".
        let anchor = terminal.anchor_viewport_row(1);
        let before = terminal.snapshot();
        assert!(before.text().iter().any(|line| line.contains("row-02")));

        // Stream 3 more lines so "row-02" scrolls up into scrollback.
        for index in 4..7 {
            terminal.feed(format!("row-{index:02}\r\n").as_bytes());
        }
        terminal.begin_selection_at_anchor(anchor, 0, Side::Left, SelectionType::Simple);
        terminal.extend_selection(2, 5, Side::Right);
        let selected = terminal.selection_text().expect("anchored selection text");
        assert!(
            selected.starts_with("row-02"),
            "selection must stay anchored to row-02 after streaming scroll, got: {selected:?}"
        );

        // Stream enough lines to evict the anchor past scrollback and ensure clamping works.
        for index in 7..30 {
            terminal.feed(format!("row-{index:02}\r\n").as_bytes());
        }
        assert!(terminal.line_of(anchor).is_none());
        terminal.begin_selection_at_anchor(anchor, 0, Side::Left, SelectionType::Simple);
        terminal.extend_selection(0, 5, Side::Right);
        assert!(terminal.has_selection());
    }

    #[test]
    fn http_link_hit_testing_aligns_with_wide_cells_and_skips_alternate_or_non_http() {
        let mut terminal = TerminalCore::new(60, 6, 50);
        terminal.feed("访问 https://example.com/docs, or ssh://git@host/repo.".as_bytes());
        // "访问 " is 2 + 2 + 1 = 5 columns; "https://example.com/docs" spans columns 5..29.
        assert_eq!(terminal.http_link_at(0, 4), None);
        let link = terminal.http_link_at(0, 5).expect("http link at start col");
        assert_eq!(link.url, "https://example.com/docs");
        assert_eq!(link.columns, 5..29);
        assert_eq!(terminal.http_link_at(0, 28), Some(link));
        assert_eq!(
            terminal.http_link_at(0, 29),
            None,
            "trailing comma excluded"
        );
        // ssh:// is highlighted as text but never openable via external URL launch.
        for col in 30..59 {
            assert_eq!(terminal.http_link_at(0, col), None);
        }

        // Alternate screen never exposes clickable links.
        terminal.feed(b"\x1b[?1049h\x1b[Hhttps://example.com/alt");
        assert_eq!(terminal.http_link_at(0, 2), None);
    }

    #[test]
    fn clear_screen_and_scrollback_wipes_history_and_screen_only_on_primary_grid() {
        let mut terminal = TerminalCore::new(40, 4, 50);
        for index in 0..12 {
            terminal.feed(format!("line-{index}\r\n").as_bytes());
        }
        terminal.scroll(4);
        assert!(terminal.history() > 0);
        assert!(terminal.display_offset() > 0);

        terminal.clear_screen_and_scrollback();
        assert_eq!(terminal.history(), 0);
        assert_eq!(terminal.display_offset(), 0);
        let snap = terminal.snapshot();
        assert!(snap.text().iter().all(String::is_empty));
        assert_eq!(
            snap.cursor.map(|c| (c.row, c.column)),
            Some((0, 0)),
            "cursor returns to origin"
        );
    }

    fn osc8(id: Option<&str>, uri: &str, text: &str) -> Vec<u8> {
        let params = id.map_or(String::new(), |id| format!("id={id}"));
        format!("\x1b]8;{params};{uri}\x1b\\{text}\x1b]8;;\x1b\\").into_bytes()
    }

    #[test]
    fn an_osc8_link_covers_exactly_the_cells_it_was_attached_to() {
        let mut terminal = core();
        terminal.feed(b"see ");
        terminal.feed(&osc8(None, "https://example.com", "text"));
        terminal.feed(b" after");

        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.row_text(0).as_deref(), Some("see text after"));
        let links = &snapshot.rows[0].links;
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].columns, 4..8);
        assert_eq!(&*links[0].uri, "https://example.com");

        let link = terminal.link_at(0, 5).expect("the linked text has a link");
        assert_eq!(link.kind, LinkKind::Osc8);
        assert_eq!(link.url, "https://example.com");
        assert_eq!(link.columns, 4..8);
        assert_eq!(terminal.link_at(0, 3), None);
        assert_eq!(terminal.link_at(0, 8), None);
    }

    #[test]
    fn an_osc8_link_wins_over_text_that_looks_like_another_address() {
        let mut terminal = core();
        terminal.feed(&osc8(None, "https://real.example", "https://shown.example"));
        let link = terminal.link_at(0, 2).expect("a link");
        assert_eq!(link.kind, LinkKind::Osc8);
        assert_eq!(link.url, "https://real.example");
    }

    #[test]
    fn a_wrapped_osc8_link_is_one_link_on_every_row_it_covers() {
        let mut terminal = TerminalCore::new(10, 4, 100);
        terminal.feed(&osc8(
            Some("w"),
            "https://example.com/long",
            "abcdefghijklmn",
        ));

        let link = terminal.link_at(1, 1).expect("the second row is linked");
        assert_eq!(link.spans, vec![(0, 0..10), (1, 0..4)]);
        assert_eq!(link.row, 1);
        assert_eq!(link.columns, 0..4);
    }

    #[test]
    fn two_osc8_links_side_by_side_stay_two_links() {
        let mut terminal = core();
        terminal.feed(&osc8(None, "https://a.example", "aa"));
        terminal.feed(&osc8(None, "https://b.example", "bb"));
        let links = terminal.snapshot().rows[0].links.clone();
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].columns, 0..2);
        assert_eq!(links[1].columns, 2..4);
        assert_eq!(terminal.link_at(0, 3).expect("b").url, "https://b.example");
    }

    #[test]
    fn a_wide_character_inside_an_osc8_link_counts_two_columns() {
        let mut terminal = core();
        terminal.feed(&osc8(None, "https://example.com", "中a"));
        let links = terminal.snapshot().rows[0].links.clone();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].columns, 0..3);
        assert_eq!(terminal.hyperlink_at(0, 1), terminal.link_at(0, 0));
        assert_eq!(terminal.hyperlink_at(0, 3), None);
    }

    #[test]
    fn an_osc8_link_follows_its_text_into_history_and_back() {
        let mut terminal = TerminalCore::new(20, 3, 100);
        terminal.feed(&osc8(None, "https://example.com", "link"));
        terminal.feed(b"\r\n1\r\n2\r\n3\r\n4");
        // The linked row has scrolled into history: nothing on screen is linked.
        assert!(
            terminal
                .snapshot()
                .rows
                .iter()
                .all(|row| row.links.is_empty())
        );

        terminal.scroll(10);
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.row_text(0).as_deref(), Some("link"));
        assert_eq!(snapshot.rows[0].links[0].columns, 0..4);
        assert_eq!(
            terminal.link_at(0, 1).map(|link| link.url),
            Some("https://example.com".into())
        );
    }

    #[test]
    fn clearing_or_resizing_leaves_no_link_on_cells_without_one() {
        let mut terminal = core();
        terminal.feed(&osc8(None, "https://example.com", "link"));
        terminal.clear_screen_and_scrollback();
        terminal.feed(b"plain");
        assert!(
            terminal
                .snapshot()
                .rows
                .iter()
                .all(|row| row.links.is_empty())
        );

        let mut terminal = core();
        terminal.feed(b"\x1b[2;1H");
        terminal.feed(&osc8(None, "https://example.com", "link"));
        terminal.resize(GridSize::new(20, 5));
        let snapshot = terminal.snapshot();
        let linked: Vec<_> = snapshot
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| !row.links.is_empty())
            .map(|(index, row)| (index, row.links[0].columns.clone()))
            .collect();
        assert_eq!(linked.len(), 1);
        let (row, columns) = &linked[0];
        assert_eq!(
            &snapshot.row_text(*row).expect("row")[columns.clone()],
            "link"
        );
    }

    #[test]
    fn a_path_link_is_found_on_the_hovered_row_with_its_location_and_columns() {
        let mut terminal = TerminalCore::new(60, 6, 50);
        terminal.feed("错误 src/main.rs:3:5 here\r\nplain text\r\n".as_bytes());
        // "错误 " is 2 + 2 + 1 = 5 columns; "src/main.rs:3:5" spans columns 5..20.
        assert_eq!(terminal.path_link_at(0, 4), None);
        let link = terminal
            .path_link_at(0, 5)
            .expect("path at its first column");
        assert_eq!(
            link,
            PathLink {
                path: "src/main.rs".into(),
                line: Some(3),
                col: Some(5),
                row: 0,
                span: 5..20,
            }
        );
        assert_eq!(terminal.path_link_at(0, 19), Some(link));
        assert_eq!(terminal.path_link_at(0, 20), None);
        assert_eq!(terminal.path_link_at(1, 2), None);
        assert_eq!(terminal.path_link_at(99, 0), None);
        assert_eq!(terminal.path_link_at(0, 99), None);
    }

    #[test]
    fn a_path_link_follows_scrollback_and_is_not_offered_over_links_or_on_the_alternate_screen() {
        let mut terminal = TerminalCore::new(40, 4, 50);
        terminal.feed(b"see /etc/nginx/nginx.conf:12\r\n");
        for index in 0..6 {
            terminal.feed(format!("row-{index}\r\n").as_bytes());
        }
        assert_eq!(terminal.path_link_at(0, 6), None);
        terminal.scroll(10);
        let link = terminal.path_link_at(0, 6).expect("path in scrollback");
        assert_eq!(link.path, "/etc/nginx/nginx.conf");
        assert_eq!(link.line, Some(12));
        assert_eq!(link.span, 4..28);
        terminal.scroll(-10);

        terminal.feed(b"\x1b[H\x1b[2J");
        terminal.feed(&osc8(None, "https://example.com", "/srv/app/x.rs"));
        terminal.feed(b" https://example.com/a/b.rs");
        assert_eq!(terminal.path_link_at(0, 2), None, "the OSC 8 link wins");
        assert_eq!(terminal.path_link_at(0, 20), None, "a URL is not a path");

        terminal.feed(b"\x1b[?1049h\x1b[H/srv/app/main.rs:1:1");
        assert_eq!(terminal.path_link_at(0, 2), None);
        terminal.feed(b"\x1b[?1049l");
    }

    #[test]
    fn an_osc8_link_is_offered_on_the_alternate_screen_but_text_is_not() {
        let mut terminal = core();
        terminal.feed(b"\x1b[?1049h");
        terminal.feed(&osc8(None, "https://example.com", "link"));
        terminal.feed(b" https://text.example");
        assert_eq!(
            terminal.link_at(0, 1).map(|link| link.kind),
            Some(LinkKind::Osc8)
        );
        assert_eq!(terminal.link_at(0, 8), None);
    }

    /// Runs one integrated command that takes about 20 ms and returns the effects of
    /// the chunk that ended it.
    fn run_command(terminal: &mut TerminalCore, command: &str, end: &str) -> TerminalEffects {
        terminal.feed(&osc("133;A"));
        terminal.feed(b"$ ");
        terminal.feed(&osc("133;B"));
        terminal.feed(command.as_bytes());
        terminal.feed(&osc("133;C"));
        terminal.feed(b"\r\nout\r\n");
        std::thread::sleep(std::time::Duration::from_millis(20));
        terminal.feed(&osc(end))
    }

    #[test]
    fn a_command_over_the_threshold_reports_its_text_status_and_duration() {
        let mut terminal = core();
        terminal.set_long_command_threshold(Some(std::time::Duration::from_millis(10)));
        let effects = run_command(&mut terminal, "make build", "133;D;2");
        assert_eq!(
            effects.commands_finished, 1,
            "the count means the same as before"
        );
        let finished = effects
            .finished_command
            .clone()
            .expect("a command over the threshold is reported");
        assert_eq!(finished.command, "make build");
        assert_eq!(finished.status, BlockStatus::Exited(2));
        assert!(finished.duration >= std::time::Duration::from_millis(10));
        assert!(effects.has_background_notice());
    }

    #[test]
    fn a_short_command_or_no_threshold_reports_only_the_count() {
        let mut terminal = core();
        terminal.set_long_command_threshold(Some(std::time::Duration::from_secs(10)));
        let effects = run_command(&mut terminal, "ls", "133;D;0");
        assert_eq!(effects.commands_finished, 1);
        assert_eq!(effects.finished_command, None);

        let mut terminal = core();
        let effects = run_command(&mut terminal, "sleep 1", "133;D;0");
        assert_eq!(effects.commands_finished, 1);
        assert_eq!(effects.finished_command, None, "no threshold, no text");
    }

    #[test]
    fn a_reported_command_line_is_cut_to_its_limit() {
        let mut terminal = core();
        terminal.set_long_command_threshold(Some(std::time::Duration::from_millis(1)));
        let long = "e".repeat(MAX_FINISHED_COMMAND + 40);
        terminal.feed(&osc("133;A"));
        terminal.feed(&osc("133;B"));
        terminal.feed(&osc(&format!("633;E;{long}")));
        terminal.feed(&osc("133;C"));
        std::thread::sleep(std::time::Duration::from_millis(5));
        let effects = terminal.feed(&osc("133;D;0"));
        let finished = effects.finished_command.expect("reported");
        assert_eq!(finished.command.chars().count(), MAX_FINISHED_COMMAND);
    }

    #[test]
    fn a_program_notice_is_an_effect_and_leaves_the_grid_untouched() {
        let mut terminal = core();
        let effects = terminal.feed(b"before\x1b]9;done\x07after");
        assert_eq!(
            effects.notices,
            vec![crate::blocks::ProgramNotice {
                title: None,
                body: "done".into()
            }]
        );
        assert!(!effects.is_empty());
        assert!(
            !effects.has_background_notice(),
            "a notice is not a tab mark; the window decides about it separately"
        );
        assert_eq!(
            terminal.snapshot().row_text(0).as_deref(),
            Some("beforeafter")
        );
    }

    /// A Sixel image `width` x `height` pixels of one colour, as an encoder writes it.
    fn sixel(width: usize, height: usize) -> Vec<u8> {
        let mut out = format!("\x1bP0;1q\"1;1;{width};{height}#1;2;100;0;0#1").into_bytes();
        let bands = height.div_ceil(6);
        for band in 0..bands {
            out.extend_from_slice(format!("!{width}~").as_bytes());
            if band + 1 < bands {
                out.push(b'-');
            }
        }
        out.extend_from_slice(b"\x1b\\");
        out
    }

    fn core_with_cells() -> TerminalCore {
        let mut terminal = TerminalCore::new(40, 10, 100);
        terminal.set_cell_pixels(8.0, 16.0);
        terminal
    }

    #[test]
    fn an_image_sits_at_the_cursor_and_text_continues_below_it() {
        let mut terminal = core_with_cells();
        terminal.feed(b"top\r\n  ");
        // 32 px tall at 16 px a row: two rows.
        terminal.feed(&sixel(24, 32));
        terminal.feed(b"after");
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.images.len(), 1);
        let image = &snapshot.images[0];
        assert_eq!((image.row, image.column), (1, 2));
        assert_eq!((image.image.width, image.image.height), (24, 32));
        assert_eq!(snapshot.row_text(3).as_deref(), Some("  after"));
        assert!(
            snapshot.text().iter().all(|row| !row.contains('~')),
            "the image data never reaches the grid"
        );
    }

    #[test]
    fn an_image_cut_between_reads_is_one_image() {
        let mut terminal = core_with_cells();
        let bytes = sixel(16, 12);
        for chunk in bytes.chunks(3) {
            terminal.feed(chunk);
        }
        assert_eq!(terminal.snapshot().images.len(), 1);
        assert_eq!(terminal.snapshot().row_text(0).as_deref(), Some(""));
    }

    #[test]
    fn an_image_scrolls_with_its_rows_and_goes_when_they_leave_the_history() {
        let mut terminal = TerminalCore::new(20, 4, 5);
        terminal.set_cell_pixels(8.0, 16.0);
        terminal.feed(&sixel(8, 16));
        assert_eq!(terminal.snapshot().images[0].row, 0);
        terminal.feed(b"a\r\nb\r\nc\r\n");
        let images = terminal.snapshot().images;
        assert!(
            images.is_empty() || images[0].row < 0,
            "it moved up: {images:?}"
        );
        terminal.scroll(10);
        let images = terminal.snapshot().images;
        assert_eq!(images.len(), 1, "scrolled back, it is on screen again");
        assert!(images[0].row >= 0);
        terminal.scroll_to_bottom();
        for _ in 0..20 {
            terminal.feed(b"more\r\n");
        }
        assert_eq!(
            terminal.image_count(),
            0,
            "out of the history, it is released"
        );
    }

    #[test]
    fn clearing_resetting_or_switching_screens_takes_images_away() {
        let mut terminal = core_with_cells();
        terminal.feed(&sixel(8, 8));
        terminal.feed(b"\x1b[2J");
        assert_eq!(terminal.image_count(), 0, "ED 2");

        terminal.feed(&sixel(8, 8));
        terminal.feed(b"\x1bc");
        assert_eq!(terminal.image_count(), 0, "RIS");

        terminal.feed(&sixel(8, 8));
        terminal.clear_screen_and_scrollback();
        assert_eq!(terminal.image_count(), 0, "the clear command");

        // An image on the alternate screen is shown there and goes when it is left.
        terminal.feed(&sixel(8, 8));
        terminal.feed(b"\x1b[?1049h");
        assert!(
            terminal.snapshot().images.is_empty(),
            "the primary image is not on the alternate screen"
        );
        terminal.feed(&sixel(8, 8));
        assert_eq!(terminal.snapshot().images.len(), 1);
        terminal.feed(b"\x1b[?1049l");
        assert_eq!(
            terminal.snapshot().images.len(),
            1,
            "the primary image is back"
        );
        assert_eq!(terminal.image_count(), 1, "the alternate one is gone");
    }

    #[test]
    fn text_written_over_an_image_removes_it() {
        let mut terminal = core_with_cells();
        terminal.feed(&sixel(16, 32));
        assert_eq!(terminal.image_count(), 1);
        terminal.feed(b"\x1b[1;1Hover");
        assert_eq!(terminal.image_count(), 0);
    }

    #[test]
    fn a_new_width_removes_images_and_a_new_height_keeps_them() {
        let mut terminal = core_with_cells();
        terminal.feed(&sixel(8, 8));
        terminal.resize(GridSize::new(40, 12));
        assert_eq!(terminal.image_count(), 1);
        terminal.resize(GridSize::new(30, 12));
        assert_eq!(terminal.image_count(), 0);
    }

    #[test]
    fn broken_or_oversized_images_are_dropped_and_the_screen_stays_right() {
        let mut terminal = core_with_cells();
        terminal.feed(b"before ");
        terminal.feed(b"\x1bP0;1q\x01\x02garbage\x1b\\");
        terminal.feed(b"\x1bP0;1q\"1;1;9000;9000#1~\x1b\\");
        terminal.feed(b"after");
        assert_eq!(terminal.image_count(), 0);
        assert_eq!(
            terminal.snapshot().row_text(0).as_deref(),
            Some("before after")
        );
    }

    #[test]
    fn images_past_the_memory_limit_push_out_the_oldest() {
        let mut terminal = TerminalCore::new(40, 10, 10_000);
        terminal.set_cell_pixels(8.0, 16.0);
        // 2048 x 1024 RGBA is 8 MiB: nine of them exceed 64 MiB.
        for _ in 0..9 {
            terminal.feed(&sixel(2048, 1024));
        }
        let kept: usize = terminal.images.iter().map(PlacedImage::bytes).sum();
        assert!(kept <= MAX_IMAGE_BYTES, "{kept}");
        assert_eq!(terminal.image_count(), 8);
        assert_eq!(terminal.images[0].id, 2, "the first image went first");
    }

    /// `ESC _ G <control> ; <base64 of pixels> ESC \`.
    fn kitty(control: &str, pixels: &[u8]) -> Vec<u8> {
        use base64::Engine;
        let payload = base64::engine::general_purpose::STANDARD.encode(pixels);
        format!("\x1b_G{control};{payload}\x1b\\").into_bytes()
    }

    /// A `width` x `height` RGBA image sent with `a=T` and the extra keys.
    fn kitty_rgba(width: usize, height: usize, keys: &str) -> Vec<u8> {
        let control = if keys.is_empty() {
            format!("a=T,f=32,s={width},v={height}")
        } else {
            format!("a=T,f=32,s={width},v={height},{keys}")
        };
        kitty(&control, &vec![200; width * height * 4])
    }

    #[test]
    fn a_kitty_image_is_placed_at_the_cursor_and_the_cursor_moves_past_it() {
        let mut terminal = core_with_cells();
        terminal.feed(b"top\r\n  ");
        // 24 x 32 px at 8 x 16 px a cell: three columns, two rows.
        let effects = terminal.feed(&kitty_rgba(24, 32, "i=1"));
        assert_eq!(effects.writes, b"\x1b_Gi=1;OK\x1b\\");
        terminal.feed(b"after");
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.images.len(), 1);
        let image = &snapshot.images[0];
        assert_eq!((image.row, image.column), (1, 2));
        assert_eq!(image.display_size, (24, 32));
        assert_eq!(image.z_index, 0);
        // The cursor is on the image's last row, after its last column.
        assert_eq!(snapshot.row_text(2).as_deref(), Some("     after"));
        assert!(
            snapshot.text().iter().all(|row| !row.contains('G')),
            "the command never reaches the grid"
        );
    }

    #[test]
    fn a_kitty_image_with_c1_leaves_the_cursor_and_shares_its_cells_with_text() {
        let mut terminal = core_with_cells();
        terminal.feed(b"ab");
        terminal.feed(&kitty_rgba(16, 32, "C=1,z=-1"));
        terminal.feed(b"cd");
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.row_text(0).as_deref(), Some("abcd"));
        assert_eq!(snapshot.images.len(), 1);
        assert_eq!(snapshot.images[0].z_index, -1, "drawn under the text");
        // Text written over a Kitty image does not remove it, unlike Sixel.
        terminal.feed(b"\x1b[1;1Hover\x1b[2;1Hmore");
        assert_eq!(terminal.image_count(), 1);
    }

    #[test]
    fn a_kitty_image_scales_to_the_cells_asked_for_and_can_be_cropped() {
        let mut terminal = core_with_cells();
        terminal.feed(&kitty_rgba(100, 50, "c=10,C=1"));
        let image = terminal.snapshot().images[0].clone();
        assert_eq!(image.display_size, (80, 40), "10 columns wide, aspect kept");
        terminal.feed(b"\x1b_Ga=d,d=A\x1b\\");

        terminal.feed(&kitty_rgba(100, 50, "c=4,r=3,C=1"));
        assert_eq!(terminal.snapshot().images[0].display_size, (32, 48));
        terminal.feed(b"\x1b_Ga=d,d=A\x1b\\");

        terminal.feed(&kitty_rgba(100, 50, "x=10,y=5,w=20,h=10,X=2,Y=3,C=1"));
        let image = terminal.snapshot().images[0].clone();
        assert_eq!((image.image.width, image.image.height), (20, 10));
        assert_eq!(image.display_size, (20, 10));
        assert_eq!(image.cell_offset, (2, 3));
    }

    #[test]
    fn a_transmitted_kitty_image_is_placed_later_and_a_placement_id_moves_it() {
        let mut terminal = core_with_cells();
        let effects = terminal.feed(&kitty("a=t,f=32,s=1,v=1,i=7", &[1, 2, 3, 4]));
        assert_eq!(effects.writes, b"\x1b_Gi=7;OK\x1b\\");
        assert_eq!(terminal.image_count(), 0, "transmitting shows nothing");
        assert_eq!(terminal.kitty_image_count(), 1);

        let effects = terminal.feed(b"\x1b_Ga=p,i=7,p=1,C=1\x1b\\");
        assert_eq!(effects.writes, b"\x1b_Gi=7,p=1;OK\x1b\\");
        terminal.feed(b"\x1b[3;5H\x1b_Ga=p,i=7,p=1,C=1,q=1\x1b\\");
        let images = terminal.snapshot().images;
        assert_eq!(images.len(), 1, "the same placement id moves the placement");
        assert_eq!((images[0].row, images[0].column), (2, 4));
        terminal.feed(b"\x1b_Ga=p,i=7,p=2,C=1,q=2\x1b\\");
        assert_eq!(terminal.image_count(), 2, "another placement id adds one");

        let effects = terminal.feed(b"\x1b_Ga=p,i=99\x1b\\");
        assert!(
            String::from_utf8_lossy(&effects.writes).starts_with("\x1b_Gi=99;ENOENT:"),
            "{:?}",
            String::from_utf8_lossy(&effects.writes)
        );
    }

    #[test]
    fn a_kitty_image_sent_in_chunks_across_reads_is_one_image() {
        use base64::Engine;
        let mut terminal = core_with_cells();
        let payload = base64::engine::general_purpose::STANDARD.encode(vec![9u8; 4 * 4 * 4]);
        let (first, rest) = payload.split_at(32);
        let mut stream = format!("\x1b_Ga=T,f=32,s=4,v=4,i=3,m=1;{first}\x1b\\").into_bytes();
        stream.extend_from_slice(format!("\x1b_Gm=0;{rest}\x1b\\").as_bytes());
        let mut writes = Vec::new();
        for chunk in stream.chunks(5) {
            writes.extend(terminal.feed(chunk).writes);
        }
        assert_eq!(writes, b"\x1b_Gi=3;OK\x1b\\");
        assert_eq!(terminal.image_count(), 1);
        assert_eq!(
            terminal.snapshot().row_text(0).as_deref(),
            Some(""),
            "nothing of the command reaches the grid"
        );
    }

    #[test]
    fn a_remote_session_is_refused_local_files_and_a_local_one_reads_them() {
        let mut terminal = core_with_cells();
        let path =
            std::env::temp_dir().join(format!("shellune-core-kitty-{}.rgba", std::process::id()));
        std::fs::write(&path, [1, 2, 3, 4]).expect("written");
        let command = kitty(
            "a=T,t=f,f=32,s=1,v=1,i=4",
            path.to_string_lossy().as_bytes(),
        );
        assert!(!terminal.allows_local_media(), "off by default");
        let effects = terminal.feed(&command);
        assert!(
            String::from_utf8_lossy(&effects.writes).starts_with("\x1b_Gi=4;EBADF:"),
            "{:?}",
            String::from_utf8_lossy(&effects.writes)
        );
        assert_eq!(terminal.image_count(), 0);

        terminal.set_allow_local_media(true);
        let effects = terminal.feed(&command);
        assert_eq!(effects.writes, b"\x1b_Gi=4;OK\x1b\\");
        assert_eq!(terminal.image_count(), 1);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn kitty_queries_animation_and_quiet_levels_are_answered_as_asked() {
        let mut terminal = core_with_cells();
        // The probe programs send before drawing anything.
        let effects = terminal.feed(&kitty("a=q,i=31,s=1,v=1,t=d,f=24", &[0, 0, 0]));
        assert_eq!(effects.writes, b"\x1b_Gi=31;OK\x1b\\");
        assert_eq!(terminal.kitty_image_count(), 0, "a query keeps nothing");
        let effects = terminal.feed(b"\x1b_Ga=f,i=31\x1b\\");
        assert!(
            String::from_utf8_lossy(&effects.writes).contains("ENOTSUPPORTED"),
            "{:?}",
            String::from_utf8_lossy(&effects.writes)
        );
        let effects = terminal.feed(&kitty_rgba(1, 1, "i=2,q=1"));
        assert!(effects.writes.is_empty(), "q=1 suppresses OK");
        let effects = terminal.feed(b"\x1b_Ga=p,i=404,q=1\x1b\\");
        assert!(!effects.writes.is_empty(), "q=1 still reports errors");
        let effects = terminal.feed(b"\x1b_Ga=p,i=404,q=2\x1b\\");
        assert!(effects.writes.is_empty(), "q=2 suppresses errors");
        let effects = terminal.feed(&kitty_rgba(1, 1, "I=5"));
        let answer = String::from_utf8_lossy(&effects.writes).into_owned();
        assert!(
            answer.starts_with("\x1b_Gi=") && answer.ends_with(",I=5;OK\x1b\\"),
            "a numbered image learns the id it was given: {answer:?}"
        );
        let effects = terminal.feed(b"\x1b_Ga=p,I=5,C=1\x1b\\");
        assert!(String::from_utf8_lossy(&effects.writes).ends_with(",I=5;OK\x1b\\"));
        let effects = terminal.feed(&kitty_rgba(1, 1, ""));
        assert!(
            effects.writes.is_empty(),
            "no id, no answer: {:?}",
            String::from_utf8_lossy(&effects.writes)
        );
    }

    #[test]
    fn kitty_answers_echoed_back_by_the_remote_end_are_not_answered_again() {
        let mut terminal = core_with_cells();
        terminal.feed(&kitty_rgba(1, 1, "i=1,p=2,C=1"));
        let commands: Vec<Vec<u8>> = vec![
            kitty("a=q,i=31,s=1,v=1,t=d,f=24", &[0, 0, 0]),
            kitty_rgba(1, 1, "i=5,C=1"),
            kitty_rgba(1, 1, "I=6,C=1"),
            b"\x1b_Ga=p,i=1,p=3,C=1\x1b\\".to_vec(),
            b"\x1b_Ga=p,i=404\x1b\\".to_vec(),
            b"\x1b_Ga=f,i=31\x1b\\".to_vec(),
            b"\x1b_Ga=x,i=31\x1b\\".to_vec(),
            b"\x1b_Gi=8\x1b\\".to_vec(),
            kitty("a=T,t=f,f=32,s=1,v=1,i=4", b"/etc/passwd"),
        ];
        for command in commands {
            let first = terminal.feed(&command).writes;
            assert!(
                !first.is_empty(),
                "{:?} is answered",
                String::from_utf8_lossy(&command)
            );
            // A Telnet device at its login prompt echoes everything back.
            let mut echo = first.clone();
            let mut rounds = 0;
            while !echo.is_empty() {
                rounds += 1;
                assert!(
                    rounds <= 1,
                    "the answer {:?} keeps answering itself: {:?}",
                    String::from_utf8_lossy(&first),
                    String::from_utf8_lossy(&echo)
                );
                echo = terminal.feed(&echo).writes;
            }
        }
        assert!(
            terminal
                .snapshot()
                .text()
                .iter()
                .all(|row| !row.contains('G')),
            "an echoed answer never reaches the grid"
        );
    }

    #[test]
    fn an_echoed_kitty_answer_inside_a_chunked_transfer_leaves_it_whole() {
        use base64::Engine;
        let mut terminal = core_with_cells();
        let payload = base64::engine::general_purpose::STANDARD.encode(vec![9u8; 4 * 4 * 4]);
        let (first, rest) = payload.split_at(32);
        let mut writes = terminal
            .feed(format!("\x1b_Ga=T,f=32,s=4,v=4,i=3,m=1;{first}\x1b\\").as_bytes())
            .writes;
        writes.extend(terminal.feed(b"\x1b_Gi=9;OK\x1b\\").writes);
        writes.extend(
            terminal
                .feed(format!("\x1b_Gm=0;{rest}\x1b\\").as_bytes())
                .writes,
        );
        assert_eq!(writes, b"\x1b_Gi=3;OK\x1b\\");
        assert_eq!(terminal.image_count(), 1);
    }

    #[test]
    fn kitty_deletes_follow_the_selector_and_upper_case_frees_the_image() {
        let mut terminal = core_with_cells();
        terminal.feed(&kitty("a=t,f=32,s=8,v=16,i=1", &[0; 8 * 16 * 4]));
        terminal.feed(&kitty("a=t,f=32,s=8,v=16,i=2", &[0; 8 * 16 * 4]));
        // Image 1 at (1,1) and (3,5); image 2 at (1,10) with z=5.
        terminal.feed(b"\x1b[1;1H\x1b_Ga=p,i=1,p=1,C=1\x1b\\");
        terminal.feed(b"\x1b[5;3H\x1b_Ga=p,i=1,p=2,C=1\x1b\\");
        terminal.feed(b"\x1b[1;10H\x1b_Ga=p,i=2,C=1,z=5\x1b\\");
        assert_eq!(terminal.image_count(), 3);

        terminal.feed(b"\x1b_Ga=d,d=p,x=3,y=5\x1b\\");
        assert_eq!(terminal.image_count(), 2, "the placement under cell 3,5");
        terminal.feed(b"\x1b_Ga=d,d=z,z=5\x1b\\");
        assert_eq!(terminal.image_count(), 1, "the one at z=5");
        assert_eq!(terminal.kitty_image_count(), 2, "lower case keeps the data");
        terminal.feed(b"\x1b_Ga=d,d=I,i=1\x1b\\");
        assert_eq!(terminal.image_count(), 0);
        assert_eq!(terminal.kitty_image_count(), 1, "upper case frees image 1");
        terminal.feed(b"\x1b_Ga=p,i=2,C=1\x1b\\\x1b_Ga=d\x1b\\");
        assert_eq!(
            terminal.image_count(),
            0,
            "d=a, the default, clears the screen"
        );
        assert_eq!(terminal.kitty_image_count(), 1);
        terminal.feed(b"\x1b_Ga=d,d=I,i=2\x1b\\");
        assert_eq!(terminal.kitty_image_count(), 0);
    }

    #[test]
    fn kitty_images_are_cleared_like_sixel_and_live_beside_it() {
        let mut terminal = core_with_cells();
        terminal.feed(&sixel(8, 8));
        terminal.feed(&kitty_rgba(8, 8, "i=1"));
        assert_eq!(
            terminal.snapshot().images.len(),
            2,
            "Sixel and Kitty together"
        );
        terminal.feed(b"\x1b[2J");
        assert_eq!(terminal.image_count(), 0, "ED 2");
        assert_eq!(terminal.kitty_image_count(), 1, "the data outlives a clear");

        terminal.feed(b"\x1b_Ga=p,i=1\x1b\\");
        terminal.feed(b"\x1bc");
        assert_eq!(terminal.image_count(), 0, "RIS");
        assert_eq!(terminal.kitty_image_count(), 0, "a reset forgets the data");

        terminal.feed(&kitty_rgba(8, 8, "i=1"));
        terminal.feed(b"\x1b[?1049h");
        assert!(terminal.snapshot().images.is_empty());
        terminal.feed(&kitty_rgba(8, 8, "i=2"));
        assert_eq!(terminal.snapshot().images.len(), 1);
        terminal.feed(b"\x1b[?1049l");
        assert_eq!(terminal.image_count(), 1, "the alternate placement is gone");

        terminal.resize(GridSize::new(30, 10));
        assert_eq!(terminal.image_count(), 0, "a new width");
    }

    #[test]
    fn a_kitty_image_scrolls_away_with_its_rows() {
        let mut terminal = TerminalCore::new(20, 4, 5);
        terminal.set_cell_pixels(8.0, 16.0);
        terminal.feed(&kitty_rgba(8, 16, "i=1"));
        terminal.feed(b"\r\n");
        for _ in 0..20 {
            terminal.feed(b"more\r\n");
        }
        assert_eq!(terminal.image_count(), 0);
    }

    #[test]
    fn kitty_and_sixel_images_share_the_memory_limit_and_the_oldest_goes() {
        let mut terminal = TerminalCore::new(40, 10, 10_000);
        terminal.set_cell_pixels(8.0, 16.0);
        // 2048 x 1024 RGBA is 8 MiB: a stored Kitty image and eight more exceed 64 MiB.
        let big = vec![1u8; 2048 * 1024 * 4];
        terminal.feed(&kitty("a=t,f=32,s=2048,v=1024,i=1", &big));
        for _ in 0..4 {
            terminal.feed(&sixel(2048, 1024));
        }
        for id in 2..6 {
            terminal.feed(&kitty(&format!("a=T,f=32,s=2048,v=1024,i={id}"), &big));
        }
        assert_eq!(
            terminal.kitty.get(1).map(|stored| stored.seq),
            None,
            "the unplaced image that came first went first"
        );
        let placed = terminal.image_count();
        assert_eq!(placed, 8, "four Sixel and four Kitty images fit");
        assert_eq!(terminal.kitty_image_count(), 4);

        let mut terminal = TerminalCore::new(40, 10, 10_000);
        for id in 0..(MAX_IMAGES as u32 + 10) {
            terminal.feed(&kitty(&format!("a=t,f=32,s=1,v=1,i={}", id + 1), &[0; 4]));
        }
        assert_eq!(terminal.kitty_image_count(), MAX_IMAGES);
    }

    #[test]
    fn other_application_program_commands_still_reach_the_grid_parser() {
        let mut terminal = core();
        terminal.feed(b"a\x1b_not kitty\x1b\\b");
        assert_eq!(terminal.snapshot().row_text(0).as_deref(), Some("ab"));
    }

    #[test]
    fn text_area_and_cell_size_queries_are_answered_in_pixels() {
        let mut terminal = TerminalCore::new(80, 24, 100);
        terminal.set_cell_pixels(9.0, 18.0);
        let effects = terminal.feed(b"\x1b[14t");
        assert_eq!(effects.writes, b"\x1b[4;432;720t");
        let effects = terminal.feed(b"\x1b[16t");
        assert_eq!(effects.writes, b"\x1b[6;18;9t");
        // Cut between reads, and in order with other answers.
        terminal.feed(b"x\x1b[1");
        let effects = terminal.feed(b"6t\x1b[18t");
        assert_eq!(effects.writes, b"\x1b[6;18;9t\x1b[8;24;80t");
        terminal.resize(GridSize::new(40, 10));
        let effects = terminal.feed(b"\x1b[14t");
        assert_eq!(effects.writes, b"\x1b[4;180;360t");
        // A CSI that only starts like the query is ordinary output.
        terminal.feed(b"\x1b[2J\x1b[H\x1b[1mbold\x1b[0m");
        assert_eq!(terminal.snapshot().row_text(0).as_deref(), Some("bold"));
    }

    #[test]
    fn device_attributes_say_this_terminal_draws_sixel() {
        let mut terminal = core();
        let effects = terminal.feed(b"\x1b[c");
        assert_eq!(effects.writes, SIXEL_DA1);
        let effects = terminal.feed(b"\x1b[0c");
        assert_eq!(effects.writes, SIXEL_DA1);
    }

    #[test]
    fn other_device_control_strings_still_reach_the_grid_parser() {
        let mut terminal = core();
        // DECRQSS for the cursor style: answered by the parser as before.
        let effects = terminal.feed(b"\x1bP$q q\x1b\\");
        assert!(terminal.snapshot().text().iter().all(String::is_empty));
        let _ = effects;
        terminal.feed(b"x");
        assert_eq!(terminal.snapshot().row_text(0).as_deref(), Some("x"));
    }

    #[test]
    fn a_full_screen_program_leaves_the_primary_screen_images_in_place() {
        let mut terminal = core_with_cells();
        for index in 0..50 {
            terminal.feed(format!("line {index}\r\n").as_bytes());
        }
        terminal.feed(&sixel(16, 32));
        let before = terminal.snapshot().images;
        assert_eq!(before.len(), 1);
        // What vim and less send in one write: switch, home, clear.
        terminal.feed(b"\x1b[?1049h\x1b[H\x1b[2Jeditor");
        assert!(
            terminal.snapshot().images.is_empty(),
            "not on the alternate screen"
        );
        terminal.feed(b"\x1b[2J\x1b[Hmore editor");
        terminal.feed(b"\x1b[?1049l");
        assert_eq!(terminal.snapshot().images, before, "back where it was");
    }

    #[test]
    fn an_image_drawn_right_after_entering_the_alternate_screen_stays_there() {
        let mut terminal = core_with_cells();
        let mut bytes = b"\x1b[?1049h".to_vec();
        bytes.extend_from_slice(&sixel(8, 8));
        terminal.feed(&bytes);
        assert_eq!(terminal.snapshot().images.len(), 1);
    }

    #[test]
    fn erasing_the_history_keeps_the_image_on_screen() {
        let mut terminal = core_with_cells();
        terminal.feed(&sixel(8, 8));
        terminal.feed(b"\x1b[3J");
        assert_eq!(terminal.image_count(), 1);
    }

    #[test]
    fn a_flood_of_tiny_images_is_held_to_the_image_limit() {
        let mut terminal = TerminalCore::new(40, 10, 10_000);
        terminal.set_cell_pixels(8.0, 16.0);
        let tiny = sixel(1, 6);
        for _ in 0..(MAX_IMAGES + 50) {
            terminal.feed(&tiny);
        }
        assert!(terminal.image_count() <= MAX_IMAGES);
    }

    /// Every grid line from the top of the scrollback to the bottom of the screen,
    /// with its grid line number, read one viewport at a time through snapshots.
    /// This is the naive reference: it does not use the search's own line reader.
    fn grid_lines_by_viewport(terminal: &mut TerminalCore) -> Vec<(i32, String)> {
        let rows = terminal.grid().rows;
        let history = terminal.history();
        let mut lines = vec![None; history + rows];
        let mut offset = history;
        loop {
            let current = terminal.display_offset();
            terminal.scroll(offset as i32 - current as i32);
            assert_eq!(terminal.display_offset(), offset);
            for (row, rendered) in terminal.snapshot().rows.iter().enumerate() {
                let text: String = rendered
                    .cells
                    .iter()
                    .map(|cell| cell.text.as_str())
                    .collect();
                let line = row as i32 - offset as i32;
                lines[history - offset + row] = Some((line, text));
            }
            if offset == 0 {
                break;
            }
            offset = offset.saturating_sub(rows);
        }
        terminal.scroll_to_bottom();
        lines.into_iter().map(Option::unwrap).collect()
    }

    /// Literal, case-insensitive, non-overlapping matches of an ASCII query, line
    /// by line.
    fn naive_positions(lines: &[(i32, String)], query: &str) -> Vec<HistoryPosition> {
        let query = query.to_ascii_lowercase();
        lines
            .iter()
            .flat_map(|(line, text)| {
                let text = text.to_ascii_lowercase();
                text.match_indices(&query)
                    .map(|(column, found)| HistoryPosition {
                        line: *line,
                        column,
                        length: found.len(),
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[test]
    fn history_search_equals_a_naive_line_reader_before_and_after_eviction() {
        let mut terminal = TerminalCore::new(30, 5, 20);
        for index in 0..12 {
            let line = match index % 4 {
                0 => format!("Foo {index} foo FOO\r\n"),
                1 => format!("bar {index}\r\n"),
                2 => format!("{}foo\r\n", "x".repeat(27 + index % 3)),
                _ => "\r\n".to_owned(),
            };
            terminal.feed(line.as_bytes());
        }
        assert!(terminal.history() < 20, "nothing has been evicted yet");
        for query in ["foo", "bar 1", "x"] {
            let lines = grid_lines_by_viewport(&mut terminal);
            assert_eq!(
                terminal
                    .search_history_positions(query, SearchOptions::literal())
                    .unwrap(),
                naive_positions(&lines, query),
                "{query:?} on a small history"
            );
        }

        for index in 12..80 {
            let line = if index % 5 == 0 {
                format!("foo evicted {index} FOO\r\n")
            } else {
                format!("line {index}\r\n")
            };
            terminal.feed(line.as_bytes());
        }
        assert_eq!(
            terminal.history(),
            20,
            "the scrollback is full and rotating"
        );
        for query in ["foo", "line 7", "evicted 1"] {
            let lines = grid_lines_by_viewport(&mut terminal);
            let found = terminal
                .search_history_positions(query, SearchOptions::literal())
                .unwrap();
            assert_eq!(
                found,
                naive_positions(&lines, query),
                "{query:?} after eviction"
            );
        }
        assert!(
            terminal
                .search_history_positions("bar 1", SearchOptions::literal())
                .unwrap()
                .is_empty(),
            "evicted lines are not found"
        );
    }

    fn top_row(terminal: &TerminalCore) -> String {
        terminal.snapshot().row_text(0).unwrap_or_default()
    }

    #[test]
    fn a_parked_anchor_names_the_same_text_after_a_column_change() {
        let mut terminal = TerminalCore::new(20, 5, 100);
        for index in 0..40 {
            let line = if index % 3 == 0 {
                format!("long {index:02} {}\r\n", "-".repeat(24))
            } else {
                format!("row {index:02}\r\n")
            };
            terminal.feed(line.as_bytes());
        }
        let line = terminal
            .search_history_positions("row 10", SearchOptions::literal())
            .unwrap()[0]
            .line;
        terminal.reveal_history(line);
        assert!(top_row(&terminal).starts_with("row 10"));
        let anchor = terminal.parked_viewport().expect("the viewport is parked");

        for (cols, rows) in [(40, 5), (12, 8), (20, 3), (33, 5), (33, 9)] {
            terminal.resize(GridSize::new(cols, rows));
            let offset = terminal.offset_of(anchor);
            let current = terminal.display_offset();
            terminal.scroll(offset as i32 - current as i32);
            assert!(
                top_row(&terminal).starts_with("row 10"),
                "at {cols}x{rows} the anchor shows {:?}",
                top_row(&terminal)
            );
            let line = terminal.line_of(anchor).expect("the row is still kept");
            assert_eq!(
                terminal
                    .search_history_positions("row 10", SearchOptions::literal())
                    .unwrap()[0]
                    .line,
                line,
                "at {cols}x{rows}"
            );
        }
        // An anchor taken after the resizes is read without them.
        let fresh = terminal.parked_viewport().expect("still parked");
        assert_eq!(terminal.line_of(fresh), terminal.line_of(anchor));
    }

    #[test]
    fn an_anchor_older_than_the_kept_resizes_still_names_its_row() {
        let mut terminal = TerminalCore::new(20, 5, 4000);
        for length in 1..=120 {
            terminal.feed(format!("{}\r\n", "x".repeat(length)).as_bytes());
        }
        terminal.feed(b"row 10\r\n");
        for length in 1..=30 {
            terminal.feed(format!("{}\r\n", "y".repeat(length * 3)).as_bytes());
        }
        let line = terminal
            .search_history_positions("row 10", SearchOptions::literal())
            .unwrap()[0]
            .line;
        terminal.reveal_history(line);
        assert!(top_row(&terminal).starts_with("row 10"));
        let parked = terminal.parked_viewport().expect("the viewport is parked");
        let mark = terminal.anchor_line(line, 0);

        // Every step changes the width, so every one moves rows; far more of
        // them than the terminal keeps one by one.
        let steps = 160;
        for step in 0..steps {
            let cols = 12 + step % 20;
            terminal.resize(GridSize::new(cols, 5 + step % 3));
            let offset = terminal.offset_of(parked);
            let current = terminal.display_offset();
            terminal.scroll(offset as i32 - current as i32);
            assert!(
                top_row(&terminal).starts_with("row 10"),
                "step {step} at {cols} columns shows {:?}",
                top_row(&terminal)
            );
            let hit = terminal
                .search_history_positions("row 10", SearchOptions::literal())
                .unwrap()[0]
                .line;
            assert_eq!(terminal.line_of(mark), Some(hit), "step {step}");
            assert_eq!(terminal.line_of(parked), Some(hit), "step {step}");
        }
        assert!(
            terminal.tracked.lines.len() <= terminal.scrollback + terminal.grid.rows,
            "the line table keeps at most an entry per kept line"
        );
    }

    #[test]
    fn anchors_taken_between_many_resizes_and_output_keep_their_rows() {
        let mut terminal = TerminalCore::new(20, 6, 300);
        let mut next = 0usize;
        fn feed(terminal: &mut TerminalCore, next: &mut usize, count: usize) {
            for _ in 0..count {
                let filler = "z".repeat(1 + *next * 7 % 45);
                terminal.feed(format!("mark {next:03} {filler}\r\n").as_bytes());
                *next += 1;
            }
        }
        feed(&mut terminal, &mut next, 60);
        let mut anchors: Vec<(String, LineAnchor)> = Vec::new();
        for step in 0..200usize {
            let cols = 10 + step * 7 % 29;
            terminal.resize(GridSize::new(cols, 4 + step % 5));
            if step % 3 == 0 {
                feed(&mut terminal, &mut next, 1 + step % 4);
            }
            if step % 5 == 0 {
                // Take an anchor on a row still kept, at the start of its line.
                let label = format!("mark {:03} ", next - 1 - step % 17);
                if let Some(hit) = terminal
                    .search_history_positions(&label, SearchOptions::literal())
                    .unwrap()
                    .first()
                {
                    anchors.push((label, terminal.anchor_line(hit.line, 0)));
                }
            }
            for (label, anchor) in &anchors {
                let hit = terminal
                    .search_history_positions(label, SearchOptions::literal())
                    .unwrap()
                    .first()
                    .map(|hit| hit.line);
                match hit {
                    Some(line) => {
                        assert_eq!(terminal.line_of(*anchor), Some(line), "{label} at {step}");
                    }
                    // A line that left the scrollback is no longer found by its anchor.
                    None => assert_eq!(terminal.line_of(*anchor), None, "{label} at {step}"),
                }
            }
        }
        assert!(anchors.len() > 30);
        assert!(terminal.lines_dropped > 0, "the scrollback rotated");
        assert!(terminal.tracked.lines.len() <= terminal.scrollback + terminal.grid.rows);
    }

    #[test]
    fn a_line_that_grows_between_resizes_keeps_its_rows() {
        // Found in review: a line still being written (no newline yet) grows
        // after one resize, and an anchor on a row of the grown part is read
        // through the next resize.
        let mut terminal = TerminalCore::new(20, 8, 100);
        terminal.feed(b"line one\r\n");
        // 2 + 48 = 50 cells: three rows at 20 columns, two at 25.
        terminal.feed(format!("$ {}", "a".repeat(48)).as_bytes());
        terminal.resize(GridSize::new(25, 8));
        // 75 cells now: the `Q` is cell 50, the line's third row at 25 columns.
        terminal.feed(format!("Q{}", "c".repeat(24)).as_bytes());
        let start = terminal
            .search_history_positions("$ aaa", SearchOptions::literal())
            .unwrap()[0]
            .line;
        let q_row = start + 2;
        assert!(terminal.line_text(Line(q_row)).starts_with('Q'));
        let anchor = terminal.anchor_line(q_row, 0);
        assert_eq!(terminal.line_of(anchor), Some(q_row));

        // At 30 columns cell 50 is on the line's second row.
        terminal.resize(GridSize::new(30, 8));
        let start = terminal
            .search_history_positions("$ aaa", SearchOptions::literal())
            .unwrap()[0]
            .line;
        assert!(terminal.line_text(Line(start + 1)).contains('Q'));
        assert_eq!(terminal.line_of(anchor), Some(start + 1));
        assert_eq!(terminal.line_of_one_by_one(anchor), Some(start + 1));

        // And it keeps that cell through more widths.
        for cols in [7, 40, 13] {
            terminal.resize(GridSize::new(cols, 8));
            let start = terminal
                .search_history_positions("$ aaa", SearchOptions::literal())
                .unwrap()[0]
                .line;
            let row = start + 50 / cols as i32;
            assert_eq!(terminal.line_of(anchor), Some(row), "at {cols} columns");
        }
    }

    #[test]
    fn a_resize_that_cuts_the_oldest_line_at_any_cell_matches_what_is_left() {
        let line = |start, rows, cells, hash| LogicalLine {
            start,
            rows,
            cells,
            hash,
            blank: false,
        };
        // 63 cells at 10 columns; the shrink to 9 keeps 35 of them (from cell
        // 28, neither a multiple of 10 nor of 9) on four rows.
        let before = [line(0, 7, 63, 1), line(7, 1, 3, 2)];
        let after = [line(3, 4, 35, 9), line(7, 1, 3, 2)];
        assert_eq!(
            Reflow::match_lines(&before, &after),
            vec![(1, 1, 0), (0, 0, 28)]
        );
        let reflow = Reflow::between(&before, &after, 10, 9);
        // Old row 3 holds cells 30..40: cell 2 of what is left, row 3 at 9.
        assert_eq!(reflow.map(3, 0), (3, 2));
        // Old row 6 holds cells 60..63: cell 32, the fourth row.
        assert_eq!(reflow.map(6, 0), (6, 5));
        // The cells that went land above the oldest row.
        assert!(reflow.map(1, 0).0 < 3);
        // A changed line below the oldest one still ends the match.
        let after = [line(3, 4, 35, 9), line(7, 1, 2, 3)];
        assert!(Reflow::match_lines(&before, &after).is_empty());
    }

    #[test]
    fn rows_of_the_oldest_line_cut_by_a_resize_keep_their_text() {
        // The oldest line of a full scrollback, whole or with rows already
        // rotated out, loses more cells when the width shrinks by one; its
        // kept rows must still read the rows that hold their cells.
        let mut cuts = 0;
        let mut wrong = Vec::new();
        for len in 20..80usize {
            for cols in 9..16usize {
                for (rows, rotated, fill) in
                    [(3, 0, 1), (6, 0, 1), (3, 1, 1), (6, 2, 1), (6, 1, cols + 4)]
                {
                    let mut terminal = TerminalCore::new(cols, rows, 20);
                    let body: String = (0..len - 10)
                        .map(|index| (b'a' + (index % 25) as u8) as char)
                        .collect();
                    let full = format!("mark 0000 {body}");
                    terminal.feed(format!("{full}\r\n").as_bytes());
                    // Fill the scrollback; with `rotated`, until that many of
                    // the line's rows rotated out, so what is left starts on
                    // a multiple of the old width.
                    let top_text = |terminal: &TerminalCore| {
                        full_line_text(terminal, terminal.term.grid().topmost_line().0)
                    };
                    while terminal.history() < 20
                        || (full.len() - top_text(&terminal).len().min(full.len())) < rotated * cols
                    {
                        if !full.ends_with(&top_text(&terminal)) {
                            break;
                        }
                        terminal.feed(format!("{}\r\n", "x".repeat(fill)).as_bytes());
                    }
                    let kept_before = top_text(&terminal);
                    if !full.ends_with(&kept_before) {
                        continue;
                    }
                    let first = full.len() - kept_before.len();
                    let top = terminal.term.grid().topmost_line().0;
                    let anchors: Vec<(usize, LineAnchor)> = (0..kept_before.len().div_ceil(cols))
                        .map(|row| {
                            (
                                first + row * cols,
                                terminal.anchor_line(top + row as i32, 0),
                            )
                        })
                        .collect();
                    terminal.resize(GridSize::new(cols - 1, rows));
                    let top = terminal.term.grid().topmost_line().0;
                    let kept = top_text(&terminal);
                    if !full.ends_with(&kept) || kept.len() == kept_before.len() {
                        continue;
                    }
                    let cut = full.len() - kept.len();
                    cuts += 1;
                    for (cell, anchor) in anchors {
                        let expected =
                            (cell >= cut).then(|| top + ((cell - cut) / (cols - 1)) as i32);
                        let got = terminal.line_of(anchor);
                        if got != expected {
                            wrong.push(format!(
                                "{len} cells, {rotated} rows rotated, {cols} to {} columns, \
                                 {rows} rows, kept from {cut}: cell {cell} reads {got:?}, \
                                 expected {expected:?}",
                                cols - 1
                            ));
                        }
                    }
                }
            }
        }
        assert!(cuts > 100, "only {cuts} resizes cut the oldest line");
        assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
    }

    /// The text of the logical line starting at grid `line`, trailing blanks
    /// removed.
    fn full_line_text(terminal: &TerminalCore, line: i32) -> String {
        let grid = terminal.term.grid();
        let last = grid.last_column();
        let mut text = String::new();
        let mut row = line;
        loop {
            for column in 0..grid.columns() {
                let cell = &grid[Line(row)][Column(column)];
                if !cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    text.push(cell.c);
                }
            }
            if row >= grid.bottommost_line().0
                || !grid[Line(row)][last].flags.contains(Flags::WRAPLINE)
            {
                break;
            }
            row += 1;
        }
        text.truncate(text.trim_end_matches([' ', '\0']).len());
        text
    }

    #[test]
    fn a_scraped_command_ending_on_a_wrapped_wide_character_does_not_panic() {
        // Found in review: the command ends on the last column of the oldest
        // row, a leading-wide spacer, and reading it made alacritty index the
        // row above, which is not there.
        let mut terminal = TerminalCore::new(5, 3, 10);
        let mut bytes = osc("133;A");
        bytes.extend(osc("133;B"));
        bytes.extend_from_slice("abcd中x".as_bytes());
        bytes.extend_from_slice(b"\x1b[1;5H");
        bytes.extend(osc("133;C"));
        terminal.feed(&bytes);
        assert!(terminal.line_text(Line(0)).starts_with("abcd"));
    }

    /// A small xorshift generator, so a randomized run repeats from its seed.
    struct Xorshift(u64);

    impl Xorshift {
        fn below(&mut self, bound: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % bound
        }

        fn letters(&mut self, count: usize) -> String {
            (0..count)
                .map(|_| (b'a' + self.below(26) as u8) as char)
                .collect()
        }
    }

    /// Numbered lines of [`reflow_stress`] by number: first grid line, rows and
    /// the first cell still kept.
    type Located = HashMap<usize, (i32, i32, usize)>;

    /// Where the numbered lines of [`reflow_stress`] are, read off the grid's
    /// text: line number to its first grid line, its rows and the first of its
    /// cells still kept. The oldest line may have lost its start; it is found
    /// by its end. Also returns the number of the oldest line found.
    fn locate_lines(terminal: &TerminalCore, contents: &[String]) -> (Located, Option<usize>) {
        let grid = terminal.term.grid();
        let last = grid.last_column();
        let bottom = grid.bottommost_line().0;
        let mut found = HashMap::new();
        let mut oldest = None;
        let mut start = grid.topmost_line().0;
        let mut text = String::new();
        let mut above_blank = true;
        for line in grid.topmost_line().0..=bottom {
            for column in 0..grid.columns() {
                text.push(grid[Line(line)][Column(column)].c);
            }
            if line < bottom && grid[Line(line)][last].flags.contains(Flags::WRAPLINE) {
                continue;
            }
            let rows = line - start + 1;
            let trimmed = text.trim_end_matches([' ', '\0']);
            let number = trimmed
                .strip_prefix("mark ")
                .and_then(|rest| rest.get(..4))
                .and_then(|digits| digits.parse::<usize>().ok())
                .filter(|&number| contents.get(number).is_some_and(|text| text == trimmed));
            if let Some(number) = number {
                found.insert(number, (start, rows, 0));
                if above_blank {
                    oldest = Some(number);
                }
            } else if above_blank && trimmed.len() >= 8 {
                let hits: Vec<usize> = (0..contents.len())
                    .filter(|&number| {
                        contents[number].len() > trimmed.len()
                            && contents[number].ends_with(trimmed)
                    })
                    .collect();
                if let [number] = hits[..] {
                    found.insert(
                        number,
                        (start, rows, contents[number].len() - trimmed.len()),
                    );
                    oldest = Some(number);
                }
            }
            above_blank &= trimmed.is_empty();
            text.clear();
            start = line + 1;
        }
        (found, oldest)
    }

    /// One anchor of [`reflow_stress`]: the line's number and the first cell
    /// of the row it was taken on.
    struct StressAnchor {
        number: usize,
        cell: usize,
        step: usize,
        anchor: LineAnchor,
    }

    /// Interleaves output (complete lines, and with `growing` a line written
    /// a piece at a time with no newline yet), resizes and anchors on any row
    /// of a numbered line, so a full scrollback rotates and cuts lines at the
    /// top. After every step each anchor is checked against the line's text
    /// and against the resizes read one by one; right after every resize, so
    /// is every row of the three oldest lines anchored just before it.
    ///
    /// Returns what went wrong.
    fn reflow_stress(seed: u64, scrollback: usize, growing: bool, steps: usize) -> Vec<String> {
        let mut rng = Xorshift(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut terminal = TerminalCore::new(20, 6, scrollback);
        let mut contents: Vec<String> = Vec::new();
        let mut open = false;
        let mut anchors: Vec<StressAnchor> = Vec::new();
        let mut wrong = Vec::new();
        let mut oversize = Vec::new();
        // What `anchor` should read: its line's row holding `cell` now, `None`
        // when that cell left, unknown when the line cannot be found.
        let expect = |terminal: &TerminalCore,
                      found: &Located,
                      oldest: Option<usize>,
                      number: usize,
                      cell: usize| {
            let cols = terminal.grid.cols;
            match found.get(&number) {
                Some(&(start, rows, kept)) if cell >= kept => {
                    let row = ((cell - kept) / cols).min(rows as usize - 1);
                    Some(Some(start + row as i32))
                }
                Some(_) => Some(None),
                None if oldest.is_some_and(|oldest| number < oldest) => Some(None),
                None => None,
            }
        };
        let mut check = |terminal: &TerminalCore,
                         what: &str,
                         step: usize,
                         number: usize,
                         cell: usize,
                         anchor: LineAnchor,
                         found: &Located,
                         oldest: Option<usize>| {
            let got = terminal.line_of(anchor);
            let one_by_one = terminal.line_of_one_by_one(anchor);
            let text = expect(terminal, found, oldest, number, cell);
            if text.is_some_and(|text| text != got) || got != one_by_one {
                wrong.push(format!(
                    "seed {seed} scrollback {scrollback} step {step} {what}: line {number} \
                     cell {cell} at {} columns reads {got:?}, its text {text:?}, one by one \
                     {one_by_one:?}",
                    terminal.grid.cols
                ));
            }
        };
        for step in 0..steps {
            match rng.below(6) {
                0 | 1 => {
                    let (found, _) = locate_lines(&terminal, &contents);
                    let mut oldest: Vec<_> = found.iter().map(|(&n, &at)| (n, at)).collect();
                    oldest.sort_unstable();
                    let cols = terminal.grid.cols;
                    let probes: Vec<(usize, usize, LineAnchor)> = oldest
                        .into_iter()
                        .take(3)
                        .flat_map(|(number, (start, rows, kept))| {
                            (0..rows)
                                .map(move |row| (number, kept + row as usize * cols, start + row))
                        })
                        .filter(|&(number, cell, _)| cell < contents[number].len())
                        .map(|(number, cell, line)| (number, cell, terminal.anchor_line(line, 0)))
                        .collect();
                    let epoch = terminal.anchor_epoch;
                    let cols = 8 + rng.below(40) as usize;
                    terminal.resize(GridSize::new(cols, 3 + rng.below(8) as usize));
                    let (found, oldest) = locate_lines(&terminal, &contents);
                    for (number, cell, anchor) in probes {
                        check(
                            &terminal, "probe", step, number, cell, anchor, &found, oldest,
                        );
                    }
                    // A resize that moved rows rebuilds the table from the grid.
                    let lines = terminal.logical_lines().len();
                    if terminal.anchor_epoch != epoch
                        && (terminal.tracked.lines.len() > lines
                            || terminal.tracked.by_first.len() != terminal.tracked.lines.len())
                    {
                        oversize.push(format!(
                            "seed {seed} step {step}: {} tracked lines ({} by row) for {lines} \
                             after the resize",
                            terminal.tracked.lines.len(),
                            terminal.tracked.by_first.len()
                        ));
                    }
                }
                2 => {
                    for _ in 0..1 + rng.below(4) {
                        if std::mem::take(&mut open) {
                            terminal.feed(b"\r\n");
                        }
                        let fill = 1 + rng.below(70) as usize;
                        let text = format!("mark {:04} {}", contents.len(), rng.letters(fill));
                        terminal.feed(format!("{text}\r\n").as_bytes());
                        contents.push(text);
                        if rng.below(5) == 0 {
                            terminal.feed(b"\r\n");
                        }
                    }
                }
                3 if growing => {
                    let more = 1 + rng.below(40) as usize;
                    if open && rng.below(3) > 0 {
                        let more = rng.letters(more);
                        terminal.feed(more.as_bytes());
                        contents.last_mut().expect("a line is open").push_str(&more);
                    } else {
                        if open {
                            terminal.feed(b"\r\n");
                        }
                        let text = format!("mark {:04} {}", contents.len(), rng.letters(more));
                        terminal.feed(text.as_bytes());
                        contents.push(text);
                        open = true;
                    }
                }
                _ => {
                    let (found, _) = locate_lines(&terminal, &contents);
                    let mut numbers: Vec<usize> = found.keys().copied().collect();
                    numbers.sort_unstable();
                    if !numbers.is_empty() && anchors.len() < 30 {
                        let number = numbers[rng.below(numbers.len() as u64) as usize];
                        let (start, rows, kept) = found[&number];
                        let row = rng.below(rows as u64) as i32;
                        let cell = kept + row as usize * terminal.grid.cols;
                        if cell < contents[number].len() {
                            anchors.push(StressAnchor {
                                number,
                                cell,
                                step,
                                anchor: terminal.anchor_line(start + row, 0),
                            });
                        }
                    }
                }
            }
            let (found, oldest) = locate_lines(&terminal, &contents);
            for taken in &anchors {
                let what = format!("anchor of step {}", taken.step);
                check(
                    &terminal,
                    &what,
                    step,
                    taken.number,
                    taken.cell,
                    taken.anchor,
                    &found,
                    oldest,
                );
            }
            // Anchors on lines that are gone make room for new ones.
            anchors.retain(|taken| {
                expect(&terminal, &found, oldest, taken.number, taken.cell) != Some(None)
            });
            let lines = terminal.scrollback + terminal.grid.rows;
            if terminal.tracked.lines.len() > lines {
                oversize.push(format!(
                    "seed {seed} step {step}: {} tracked lines for {lines} rows",
                    terminal.tracked.lines.len()
                ));
            }
        }
        wrong.extend(oversize);
        wrong
    }

    #[test]
    fn a_wrapped_line_cut_by_the_scrollback_between_resizes_keeps_later_rows() {
        // Found by randomized runs: a full scrollback rotates the first rows
        // of a wrapped line away between two resizes, or a resize cuts the
        // oldest line part way into a row (seeds 17, 42 and 93 at 20 lines).
        let mut wrong = reflow_stress(10, 60, false, 80);
        for seed in [17, 42, 93] {
            wrong.extend(reflow_stress(seed, 20, false, 200));
        }
        assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
    }

    fn reflow_stress_seeds(seeds: std::ops::RangeInclusive<u64>, steps: usize) {
        let mut wrong = Vec::new();
        for seed in seeds {
            for scrollback in [20, 60, 150] {
                for growing in [false, true] {
                    wrong.extend(reflow_stress(seed, scrollback, growing, steps));
                }
            }
        }
        assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
    }

    #[test]
    fn anchors_keep_their_rows_under_random_output_rotation_and_resizes() {
        reflow_stress_seeds(1..=8, 200);
    }

    /// The same as the run above over more seeds, which takes a few minutes
    /// (about a minute with `--release`).
    #[test]
    #[ignore = "slow: run with --ignored"]
    fn anchors_keep_their_rows_under_many_random_runs() {
        reflow_stress_seeds(1..=200, 200);
    }

    /// One whole command without the pause [`feed_block`] takes for a duration.
    fn quick_block(terminal: &mut TerminalCore, command: &str, output: &str, end: Option<&str>) {
        let mut bytes = osc("133;A");
        bytes.extend_from_slice(b"$ ");
        bytes.extend(osc("133;B"));
        bytes.extend_from_slice(command.as_bytes());
        bytes.extend(osc("133;C"));
        bytes.extend_from_slice(b"\r\n");
        bytes.extend_from_slice(output.as_bytes());
        bytes.extend_from_slice(b"\r\n");
        if let Some(end) = end {
            bytes.extend(osc(end));
        }
        terminal.feed(&bytes);
    }

    #[test]
    fn command_block_line_follows_the_execution_through_reflow_and_duplicate_text() {
        let mut terminal = core();
        let command = "echo repeated";
        quick_block(&mut terminal, command, "first execution", Some("133;D;0"));
        terminal.feed(b"wrapping log output with several extra words and numbers 123456789\r\n");
        quick_block(&mut terminal, command, "second execution", None);
        let blocks = terminal.command_blocks();
        let (a, b) = (blocks[0].id, blocks[1].id);
        assert_ne!(
            terminal.command_block_line(a),
            terminal.command_block_line(b)
        );
        terminal.feed(&osc("133;D;0"));
        terminal.feed(&b"echo repeated\r\n".repeat(18));
        for cols in [40, 26, 55] {
            terminal.resize(GridSize::new(cols, 10));
            for (id, output) in [(a, "first execution"), (b, "second execution")] {
                let line = terminal
                    .command_block_line(id)
                    .expect("block still retained");
                assert!(line < 0);
                assert_eq!(terminal.line_text(Line(line)), "$ echo repeated");
                terminal.reveal_history(line);
                let view = terminal.snapshot().text();
                assert_eq!(view[1].trim(), output, "{view:?}");
            }
        }
        terminal.feed(b"\x1b[?1049h");
        assert!(terminal.command_block_line(a).is_none());
        terminal.feed(b"\x1b[?1049l");
        assert!(terminal.command_block_line(a).is_some());
        terminal.clear_screen_and_scrollback();
        assert!(terminal.command_block_line(b).is_none());
    }

    #[test]
    fn command_block_line_expires_before_the_block_instead_of_finding_a_later_copy() {
        let mut terminal = core();
        quick_block(&mut terminal, "echo same", "old", Some("133;D;0"));
        let old = terminal.command_blocks()[0].id;
        terminal.feed(&b"line\r\n".repeat(140));
        quick_block(&mut terminal, "echo same", "new", Some("133;D;0"));
        assert_eq!(terminal.command_block(old).unwrap().output, "old");
        assert_eq!(terminal.command_block_line(old), None);
        assert!(
            terminal
                .command_block_line(terminal.command_blocks()[1].id)
                .is_some()
        );
    }

    #[test]
    fn rerun_check_reports_ready_running_empty_and_an_evicted_block() {
        let mut terminal = core();
        terminal.set_presentation(TerminalMode::Integrated);
        quick_block(&mut terminal, "echo first", "first", Some("133;D;0"));
        let first = terminal.command_blocks()[0].id;
        assert_eq!(
            terminal.rerun_check(first),
            RerunCheck::Ready("echo first".to_owned())
        );
        quick_block(&mut terminal, "", "", Some("133;D;0"));
        let empty = terminal.command_blocks().last().unwrap().id;
        assert_eq!(terminal.rerun_check(empty), RerunCheck::Empty);
        let before = terminal.command_blocks();

        for index in 0..crate::blocks::MAX_FINISHED_BLOCKS {
            quick_block(&mut terminal, &format!("true {index}"), "", Some("133;D;0"));
        }
        assert!(
            terminal.command_block(first).is_none(),
            "the block was evicted"
        );
        assert_eq!(terminal.rerun_check(first), RerunCheck::Gone);

        quick_block(&mut terminal, "sleep 9", "zzz", None);
        let running = terminal.command_blocks().last().unwrap().id;
        assert_eq!(terminal.rerun_check(running), RerunCheck::Running);
        assert_eq!(
            terminal.command_block(running).map(|block| block.status),
            Some(BlockStatus::Running)
        );
        assert_ne!(terminal.command_blocks(), before);
    }

    #[test]
    fn omitted_output_is_a_flag_and_never_text_that_search_can_find() {
        use crate::blocks::CopyPart;
        let mut terminal = TerminalCore::new(80, 24, 10_000);
        terminal.set_presentation(TerminalMode::Integrated);
        let output: Vec<String> = (0..300).map(|line| format!("out {line}")).collect();
        quick_block(
            &mut terminal,
            "seq 300",
            &output.join("\r\n"),
            Some("133;D;0"),
        );
        quick_block(&mut terminal, "echo short", "short", Some("133;D;0"));

        let blocks = terminal.command_blocks();
        let long = &blocks[0];
        assert!(
            long.output_omitted,
            "the start of a long output was left out"
        );
        assert!(!long.output.contains('…'), "{:?}", &long.output[..20]);
        assert!(long.output.ends_with("out 299"));
        assert!(output.join("\n").ends_with(&long.output), "a real tail");
        assert_eq!(
            long.copy_part(CopyPart::Both),
            format!("seq 300\n{}", long.output)
        );
        assert_eq!(
            terminal
                .command_block(long.id)
                .map(|block| block.copy_part(CopyPart::Both)),
            Some(long.copy_part(CopyPart::Both))
        );
        assert!(!blocks[1].output_omitted);
        assert_eq!(blocks[1].output, "short");

        for query in ["[…]", "…"] {
            assert!(
                terminal
                    .search_block_ids(query, BlockFilter::All, SearchOptions::literal())
                    .unwrap()
                    .is_empty(),
                "{query:?} is not in any block"
            );
        }
        assert_eq!(
            terminal
                .search_block_ids("out 299", BlockFilter::All, SearchOptions::literal())
                .unwrap(),
            vec![long.id]
        );
    }

    #[test]
    fn the_block_generation_moves_with_output_and_survives_a_clear() {
        let mut terminal = core();
        terminal.set_presentation(TerminalMode::Integrated);
        let start = terminal.block_generation();
        quick_block(&mut terminal, "echo a", "a", None);
        let running = terminal.block_generation();
        assert_ne!(running, start);
        terminal.feed(b"more\r\n");
        let grown = terminal.block_generation();
        assert_ne!(grown, running, "running output changed the block");
        let _ = terminal.snapshot();
        assert_eq!(
            terminal.block_generation(),
            grown,
            "reading changes nothing"
        );
        terminal.feed(&osc("133;D;0"));
        let finished = terminal.block_generation();
        assert_ne!(finished, grown);
        let id = terminal.command_blocks()[0].id;

        terminal.clear_screen_and_scrollback();
        assert_ne!(terminal.block_generation(), finished);
        assert!(terminal.command_block(id).is_none());
        quick_block(&mut terminal, "echo b", "b", Some("133;D;0"));
        assert_ne!(
            terminal.command_blocks()[0].id,
            id,
            "a block after a clear never reuses an old id"
        );
    }

    /// Line 0's search text, its cell ranges, and the hits of `query` on it.
    fn offsets_and_hits(
        terminal: &TerminalCore,
        line: i32,
        query: &str,
    ) -> (String, Vec<Range<usize>>, Vec<usize>) {
        let text = terminal.line_text(Line(line));
        let offsets = terminal.line_cell_offsets(line);
        let hits = terminal
            .search_history_positions(query, SearchOptions::default())
            .expect("a literal query compiles")
            .into_iter()
            .filter(|hit| hit.line == line)
            .map(|hit| hit.column)
            .collect();
        (text, offsets, hits)
    }

    /// The grid column whose range starts at `byte` and is not empty.
    fn cell_at(offsets: &[Range<usize>], byte: usize) -> Option<usize> {
        offsets
            .iter()
            .position(|range| range.start == byte && !range.is_empty())
    }

    /// The ranges tile the text from 0 and each covers exactly its cell.
    fn assert_offsets_cover(terminal: &TerminalCore, line: i32) {
        let text = terminal.line_text(Line(line));
        let offsets = terminal.line_cell_offsets(line);
        assert_eq!(offsets.len(), terminal.term.grid().columns());
        let mut end = 0;
        let mut rebuilt = String::new();
        for (column, range) in offsets.iter().enumerate() {
            assert_eq!(range.start, end, "line {line} column {column} {text:?}");
            end = range.end;
            if !range.is_empty() {
                let cell = &terminal.term.grid()[Line(line)][Column(column)];
                let mut own = String::from(cell.c);
                own.extend(cell.zerowidth().into_iter().flatten());
                assert_eq!(&text[range.clone()], own, "line {line} column {column}");
            }
            rebuilt.push_str(&text[range.clone()]);
        }
        assert_eq!(rebuilt, text, "line {line}");
    }

    #[test]
    fn a_hit_after_a_tab_maps_to_the_cells_it_was_found_in() {
        let mut terminal = TerminalCore::new(20, 3, 10);
        terminal.feed(b"x\tab ab");
        let (text, offsets, hits) = offsets_and_hits(&terminal, 0, "ab");
        assert_eq!(text, "x\tab ab");
        assert_eq!(hits, vec![2, 5]);
        assert_eq!(cell_at(&offsets, 2), Some(8));
        assert_eq!(cell_at(&offsets, 5), Some(11));
        assert_eq!(offsets[1], 1..2, "the tab cell is the one byte '\\t'");
        assert!(offsets[2..8].iter().all(|range| range == &(2..2)));
        assert_offsets_cover(&terminal, 0);
    }

    #[test]
    fn a_real_space_at_a_tab_stop_after_a_tab_is_its_own_cell() {
        let mut terminal = TerminalCore::new(20, 3, 10);
        terminal.feed(b"x\t b\r\ny\t\x1b[2Cb");
        let (text, offsets, hits) = offsets_and_hits(&terminal, 0, "b");
        assert_eq!(text, "x\t b");
        assert_eq!(offsets[8], 2..3, "the space at the stop is emitted");
        assert_eq!(cell_at(&offsets, hits[0]), Some(9));
        let (text, offsets, hits) = offsets_and_hits(&terminal, 1, "b");
        assert_eq!(text, "y\t  b", "blanks after the stop are kept");
        assert_eq!(offsets[8], 2..3);
        assert_eq!(offsets[9], 3..4);
        assert_eq!(cell_at(&offsets, hits[0]), Some(10));
        assert_offsets_cover(&terminal, 0);
        assert_offsets_cover(&terminal, 1);
    }

    #[test]
    fn tab_stops_a_program_set_decide_which_blanks_are_skipped() {
        let mut terminal = TerminalCore::new(20, 3, 10);
        // Only column 3 is a stop: the tab at column 1 lands there and the two
        // blanks from the stop on are text; the default stops would skip them.
        terminal.feed(b"\x1b[3g\x1b[4G\x1bH\rx\t\x1b[2Cb");
        let (text, offsets, hits) = offsets_and_hits(&terminal, 0, "b");
        assert_eq!(text, "x\t  b");
        assert_eq!(offsets[2], 2..2);
        assert_eq!(offsets[3], 2..3);
        assert_eq!(cell_at(&offsets, hits[0]), Some(5));
        assert_offsets_cover(&terminal, 0);

        // Clearing the default stop at column 8 makes the tab skip past it.
        let mut terminal = TerminalCore::new(20, 3, 10);
        terminal.feed(b"\x1b[9G\x1b[g\rx\t\x1b[4Db");
        let (text, offsets, hits) = offsets_and_hits(&terminal, 0, "b");
        assert_eq!(text, "x\tb");
        assert!(offsets[2..12].iter().all(|range| range == &(2..2)));
        assert_eq!(cell_at(&offsets, hits[0]), Some(12));
        assert_offsets_cover(&terminal, 0);
    }

    #[test]
    fn a_wide_character_owns_its_first_cell_and_its_spacer_is_empty() {
        let mut terminal = TerminalCore::new(5, 3, 10);
        terminal.feed("a中b\r\nabcd中".as_bytes());
        let (text, offsets, hits) = offsets_and_hits(&terminal, 0, "b");
        assert_eq!(text, "a中b");
        assert_eq!(offsets[1], 1..4);
        assert_eq!(offsets[2], 4..4);
        assert_eq!(cell_at(&offsets, hits[0]), Some(3));
        assert_offsets_cover(&terminal, 0);

        // "abcd" fills four columns; the wide character wraps and leaves a
        // leading-wide spacer in the last column, which owns no bytes.
        let offsets = terminal.line_cell_offsets(1);
        assert_eq!(offsets[4], 4..4);
        assert_offsets_cover(&terminal, 1);
        assert_offsets_cover(&terminal, 2);
        let (_, offsets, hits) = offsets_and_hits(&terminal, 2, "中");
        assert_eq!(cell_at(&offsets, hits[0]), Some(0));
    }

    #[test]
    fn only_a_wide_characters_trailing_spacer_is_a_spacer() {
        let mut terminal = TerminalCore::new(20, 3, 10);
        terminal.feed("中x\tb".as_bytes());
        assert!(terminal.wide_char_spacer_at(0, 1), "the right half of 中");
        assert!(
            !terminal.wide_char_spacer_at(0, 0),
            "the wide character itself"
        );
        assert!(!terminal.wide_char_spacer_at(0, 3), "the tab cell");
        assert!(
            !(4..8).any(|column| terminal.wide_char_spacer_at(0, column)),
            "tab-fill blanks are empty in the offsets too, but are no spacers"
        );
        assert!(!terminal.wide_char_spacer_at(0, 19), "the row's end");
        assert!(!terminal.wide_char_spacer_at(0, 20), "outside the grid");
        assert!(!terminal.wide_char_spacer_at(3, 1), "outside the lines");
    }

    #[test]
    fn the_oldest_row_ending_in_a_wrapped_wide_character_is_searchable() {
        // alacritty appends column 0 of the row above such a row and panics on
        // the oldest row, which has none.
        let mut terminal = TerminalCore::new(5, 3, 10);
        terminal.feed("abcd中x".as_bytes());
        let (text, offsets, hits) = offsets_and_hits(&terminal, 0, "d");
        assert_eq!(text, "abcd");
        assert_eq!(offsets[4], 4..4);
        assert_eq!(cell_at(&offsets, hits[0]), Some(3));
        let (text, _, hits) = offsets_and_hits(&terminal, 1, "x");
        assert_eq!(text, "中x");
        assert_eq!(hits, vec![3]);
    }

    #[test]
    fn a_hidden_cell_keeps_its_real_multibyte_character() {
        let mut terminal = TerminalCore::new(20, 3, 10);
        terminal.feed("a\x1b[8mé中e\u{301}\x1b[0mb".as_bytes());
        let (text, offsets, hits) = offsets_and_hits(&terminal, 0, "b");
        assert_eq!(text, "aé中e\u{301}b");
        assert_eq!(offsets[1], 1..3);
        assert_eq!(offsets[2], 3..6);
        assert_eq!(offsets[3], 6..6);
        assert_eq!(offsets[4], 6..9, "a zero-width mark stays with its cell");
        assert_eq!(cell_at(&offsets, hits[0]), Some(5));
        assert_offsets_cover(&terminal, 0);
    }

    #[test]
    fn a_line_outside_the_grid_has_no_offsets() {
        let terminal = TerminalCore::new(20, 3, 10);
        assert!(terminal.line_cell_offsets(3).is_empty());
        assert!(terminal.line_cell_offsets(-1).is_empty());
        assert_eq!(terminal.line_cell_offsets(0), vec![0..0; 20]);
    }

    #[test]
    fn cell_ranges_reproduce_every_hit_offset_of_a_mixed_fixture() {
        let pieces: [&[u8]; 16] = [
            b"a",
            b"ab",
            b" ",
            b"\t",
            b"\t\t",
            "中".as_bytes(),
            "é".as_bytes(),
            "e\u{301}".as_bytes(),
            b"\x1b[8m",
            b"\x1b[0m",
            b"\x1bH",
            b"\x1b[g",
            b"\x1b[3g",
            b"\x1b[3C",
            b"\r\n",
            b"\x1b[2D",
        ];
        for seed in 1..=40_u64 {
            let mut terminal = TerminalCore::new(17, 6, 30);
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut bytes = Vec::new();
            for _ in 0..400 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                bytes.extend_from_slice(pieces[(state % 16) as usize]);
            }
            // A full reset on every eighth seed restores the default stops.
            if seed % 8 == 0 {
                bytes.extend_from_slice(b"\x1bc");
                bytes.extend_from_slice(&bytes.clone()[..200]);
            }
            terminal.feed(&bytes);
            let grid = terminal.term.grid();
            for line in grid.topmost_line().0..=grid.bottommost_line().0 {
                assert_offsets_cover(&terminal, line);
            }
            for query in ["a", "ab", "\t", "中", "é", " a", "b\t"] {
                let hits = terminal
                    .search_history_positions(query, SearchOptions::default())
                    .expect("a literal query compiles");
                for hit in hits {
                    let offsets = terminal.line_cell_offsets(hit.line);
                    let end = hit.column + hit.length;
                    assert!(
                        cell_at(&offsets, hit.column).is_some(),
                        "seed {seed} {hit:?}"
                    );
                    // A hit may end before a cell's zero-width marks (a tab
                    // that a combining mark followed), so the last cell is the
                    // one whose range holds the hit's last byte.
                    assert!(
                        offsets
                            .iter()
                            .any(|range| range.start < end && end <= range.end),
                        "seed {seed} {hit:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn alt_step_batches_plain_text_until_next_hazard_byte() {
        assert_eq!(TerminalCore::alt_step(b""), 0);
        assert_eq!(TerminalCore::alt_step(b"plain text without escapes"), 26);
        assert_eq!(TerminalCore::alt_step(b"hello world\x1b[31mred"), 11);
        assert_eq!(TerminalCore::alt_step(b"\x1b[31mred"), 5);
        assert_eq!(TerminalCore::alt_step(b"prefix\x9b2Jtail"), 6);
        assert_eq!(TerminalCore::alt_step(b"\x9b2Jtail"), 3);
        assert_eq!(TerminalCore::alt_step(b"abc\x80def"), 3);
    }

    #[test]
    fn alternate_screen_high_throughput_stream_batches_parsing_and_preserves_primary_scrollback() {
        let mut terminal = TerminalCore::new(80, 24, 128);
        for index in 0..200 {
            terminal.feed(format!("primary-line-{index:04}\r\n").as_bytes());
        }
        let primary_before = terminal.snapshot().text();
        let history_before = terminal.history();
        let anchor_before = terminal.anchor_line(-(history_before as i32) + 5, 0);
        assert_eq!(history_before, 128);

        // Build ~1 MiB of realistic mixed ANSI/text TUI frames on the alternate screen.
        let mut frame = Vec::with_capacity(2048);
        frame.extend_from_slice(b"\x1b[H");
        for row in 0..24 {
            frame.extend_from_slice(
                format!(
                    "\x1b[{};1H\x1b[38;5;{}mRow {:02} | cpu=42.5% mem=61.2% status=RUNNING   tasks=128\x1b[0m",
                    row + 1,
                    32 + (row % 200),
                    row
                )
                .as_bytes(),
            );
        }
        let repeats = (1024 * 1024) / frame.len() + 1;
        let mut payload = Vec::with_capacity(frame.len() * repeats + 32);
        for _ in 0..repeats {
            payload.extend_from_slice(&frame);
        }
        let total_bytes = payload.len();
        assert!(total_bytes >= 1024 * 1024);

        terminal.feed(b"\x1b[?1049h");
        terminal.alt_advance_calls = 0;
        let started = Instant::now();
        terminal.feed(&payload);
        let elapsed = started.elapsed();

        // Byte-by-byte would have called parser.advance on every plain byte (~800k+ times).
        // Batching to hazard bytes cuts calls by more than an order of magnitude.
        assert!(
            terminal.alt_advance_calls < total_bytes / 15,
            "expected batched alt_step calls << total_bytes, got {} calls for {} bytes (took {:?})",
            terminal.alt_advance_calls,
            total_bytes,
            elapsed
        );

        let alt_snapshot = terminal.snapshot().text();
        let mut reference = TerminalCore::new(80, 24, 0);
        reference.feed(b"\x1b[?1049h");
        reference.feed(&frame);
        assert_eq!(
            alt_snapshot,
            reference.snapshot().text(),
            "batched alternate-screen rendering must match reference"
        );

        terminal.feed(b"\x1b[?1049l");
        assert!(!terminal.mode().contains(TermMode::ALT_SCREEN));
        assert_eq!(terminal.history(), history_before);
        assert_eq!(terminal.snapshot().text(), primary_before);
        assert_eq!(
            terminal.line_of(anchor_before),
            Some(-(history_before as i32) + 5),
            "primary scrollback anchor must survive high-throughput alternate-screen output"
        );
    }

    #[test]
    fn split_leave_alternate_screen_sequences_do_not_swallow_primary_output() {
        for (part1, part2) in [
            (b"\x1b[?1049".as_slice(), b"l".as_slice()),
            (b"\x1b[?10".as_slice(), b"49l".as_slice()),
            (b"\x1b[".as_slice(), b"?1049l".as_slice()),
            (b"\x1b".as_slice(), b"[?1049l".as_slice()),
            (b"\x1b".as_slice(), b"c".as_slice()),
        ] {
            let mut terminal = TerminalCore::new(30, 5, 10);
            for i in 0..20 {
                terminal.feed(format!("before-{i:02}\r\n").as_bytes());
            }
            let tracked = terminal.anchor_line(-5, 0);
            let tracked_text = terminal.line_text(Line(-5));

            terminal.feed(b"\x1b[?1049h\x1b[Halt-content");
            assert!(terminal.mode().contains(TermMode::ALT_SCREEN));

            terminal.feed(part1);
            assert!(terminal.mode().contains(TermMode::ALT_SCREEN));

            // Immediately follow the completing byte with primary-screen output that
            // scrolls the full primary history ring.
            let mut tail = part2.to_vec();
            tail.extend_from_slice(b"after-1\r\nafter-2\r\nafter-3\r\n");
            terminal.feed(&tail);

            assert!(
                !terminal.mode().contains(TermMode::ALT_SCREEN),
                "expected to leave alt screen after {part1:?} + {part2:?}"
            );
            let joined = terminal.snapshot().text().join("\n");
            assert!(joined.contains("after-3"), "got:\n{joined}");

            if part2 != b"c" {
                let relocated = terminal
                    .line_of(tracked)
                    .expect("primary anchor stayed tracked across split exit");
                assert_eq!(
                    terminal.line_text(Line(relocated)),
                    tracked_text,
                    "primary lines_dropped accounting must stay exact after split leave ({part1:?} + {part2:?})"
                );
            }
        }
    }

    #[test]
    fn alternate_screen_utf8_with_c1_continuation_bytes_matches_reference() {
        // '一' = [0xe4, 0xb8, 0x80], '丛' = [0xe4, 0xb8, 0x9b], '丝' = [0xe4, 0xb8, 0x9d]
        // all carry continuation bytes inside 0x80..=0x9f (including 0x9b / 0x9d).
        let text = "标题: 一丛丝二三 \x1b[32m正常\x1b[0m 丛丝就绪";
        let mut terminal = TerminalCore::new(40, 6, 50);
        let mut reference = TerminalCore::new(40, 6, 0);
        let seq = format!("\x1b[?1049h\x1b[H{text}");
        terminal.feed(seq.as_bytes());
        reference.feed(seq.as_bytes());
        assert_eq!(terminal.parser_state, ParserState::Ground);
        assert_eq!(terminal.snapshot().text(), reference.snapshot().text());

        // Leaving alt screen right after '丛'/'丝' must still keep primary tracking intact.
        terminal.feed(b"\x1b[?1049l");
        assert!(!terminal.mode().contains(TermMode::ALT_SCREEN));
        assert_eq!(terminal.parser_state, ParserState::Ground);
    }

    #[test]
    fn room_fast_path_mid_sequence_transition_keeps_primary_scrollback_accounting() {
        // Reproduces the exact `room >= rows` mid-sequence transition:
        // history = 5, scrollback = 60, rows = 5 -> room / rows = 11 bytes, which splits
        // `b"\x1b[?1049h\x1b[?1049l"` right after `b"\x1b[?1049h\x1b[?"` (byte 11),
        // leaving vte on the alternate screen in CsiParam state.
        let mut terminal = TerminalCore::new(30, 5, 60);
        let mut reference = TerminalCore::new(30, 5, 60);
        for index in 0..9 {
            let line = format!("before-{index:02}\r\n");
            terminal.feed(line.as_bytes());
            reference.feed(line.as_bytes());
        }
        assert_eq!(terminal.history(), 5);
        let anchor_term = terminal.anchor_line(0, 0);
        let anchor_ref = reference.anchor_line(0, 0);
        let expected_line_text = terminal.line_text(Line(0));

        let mut chunk = b"\x1b[?1049h\x1b[?1049l".to_vec();
        for index in 0..100 {
            chunk.extend_from_slice(format!("after-{index:03}\r\n").as_bytes());
        }
        terminal.feed(&chunk);
        for byte in &chunk {
            reference.feed(std::slice::from_ref(byte));
        }

        assert!(!terminal.mode().contains(TermMode::ALT_SCREEN));
        assert_eq!(terminal.history(), reference.history());
        assert_eq!(terminal.lines_dropped, reference.lines_dropped);
        assert_eq!(terminal.top_start, reference.top_start);
        assert_eq!(terminal.snapshot().text(), reference.snapshot().text());
        assert_eq!(terminal.line_of(anchor_term), reference.line_of(anchor_ref));
        assert_eq!(
            terminal.offset_of(anchor_term),
            reference.offset_of(anchor_ref)
        );
        if let Some(line) = terminal.line_of(anchor_term) {
            assert_eq!(terminal.line_text(Line(line)), expected_line_text);
        }
    }

    #[test]
    fn vte_ignored_bytes_in_escape_and_csi_do_not_desync_alt_screen_exit() {
        // Cases where `vte 0.15.0` stays inside Escape/EscapeIntermediate/Csi/SOS/DCS
        // across bytes that naive state machines misclassify:
        // 1. 0x7f / 0x80 ignored in Escape before `[?1049l`
        // 2. 0x7f ignored in EscapeIntermediate before final byte + `\x1b[?1049l`
        // 3. 0x9c ignored in CsiParam across chunk boundary before `49l`
        // 4. SOS string aborted directly by `\x1b[?1049l`
        // 5. DCS passthrough ended by 0x9c followed by `\x1b[?1049l`
        let cases: &[(&[u8], &[u8])] = &[
            (b"", b"\x1b\x7f[?1049l"),
            (b"", b"\x1b\x80[?1049l"),
            (b"\x1b(\x7f", b"B\x1b[?1049l"),
            (b"\x1b[?10\x9c", b"49l"),
            (b"\x1bXpayload", b"\x1b[?1049l"),
            (b"\x1bP$qdata\x9c", b"\x1b[?1049l"),
        ];
        for &(part1, part2) in cases {
            let mut terminal = TerminalCore::new(30, 5, 10);
            let mut reference = TerminalCore::new(30, 5, 10);
            for index in 0..20 {
                let line = format!("before-{index:02}\r\n");
                terminal.feed(line.as_bytes());
                reference.feed(line.as_bytes());
            }
            let tracked = terminal.anchor_line(-5, 0);
            let tracked_ref = reference.anchor_line(-5, 0);
            let tracked_text = terminal.line_text(Line(-5));

            let enter = b"\x1b[?1049h\x1b[Halt-body";
            terminal.feed(enter);
            reference.feed(enter);
            assert!(terminal.mode().contains(TermMode::ALT_SCREEN));

            if !part1.is_empty() {
                terminal.feed(part1);
                for byte in part1 {
                    reference.feed(std::slice::from_ref(byte));
                }
            }

            let mut tail = part2.to_vec();
            tail.extend_from_slice(b"after-1\r\nafter-2\r\nafter-3\r\n");
            terminal.feed(&tail);
            for byte in &tail {
                reference.feed(std::slice::from_ref(byte));
            }

            assert!(
                !terminal.mode().contains(TermMode::ALT_SCREEN),
                "expected to leave alt screen for ({part1:?}, {part2:?})"
            );
            assert_eq!(terminal.lines_dropped, reference.lines_dropped);
            assert_eq!(terminal.top_start, reference.top_start);
            assert_eq!(terminal.line_of(tracked), reference.line_of(tracked_ref));
            let relocated = terminal
                .line_of(tracked)
                .expect("primary anchor remains tracked");
            assert_eq!(terminal.line_text(Line(relocated)), tracked_text);
        }
    }

    #[test]
    fn snapshot_skips_blank_rows_and_highlights_non_blank_rows_identically() {
        let mut terminal = TerminalCore::new(40, 8, 50);
        terminal.feed(b"ok 10.0.0.5\r\n\r\n   \r\nError: denied https://example.com\r\n");
        let snapshot = terminal.snapshot();
        // Row 0 has address highlight; rows 1 and 2 are blank/spaces; row 3 has Failure + Link.
        assert_eq!(
            colours_of(&terminal, "10.0.0.5"),
            vec![crate::highlight::Kind::Address.colour(); "10.0.0.5".len()]
        );
        assert!(
            snapshot.rows[1]
                .cells
                .iter()
                .all(|cell| cell.foreground == palette::FOREGROUND)
        );
        assert!(
            snapshot.rows[2]
                .cells
                .iter()
                .all(|cell| cell.foreground == palette::FOREGROUND)
        );
        let row3_text: String = snapshot.rows[3]
            .cells
            .iter()
            .map(|cell| cell.text.as_str())
            .collect();
        let err_at = row3_text.find("Error").expect("Error on row 3");
        assert_eq!(
            snapshot.rows[3].cells[err_at].foreground,
            crate::highlight::Kind::Failure.colour()
        );
        let url_at = row3_text.find("https://example.com").expect("url on row 3");
        assert_eq!(
            snapshot.rows[3].cells[url_at].foreground,
            crate::highlight::Kind::Link.colour()
        );
    }

    #[test]
    fn running_output_refresh_is_dirty_tracked_and_throttled_during_bursts() {
        let mut terminal = TerminalCore::new(60, 12, 500);
        terminal.set_presentation(TerminalMode::Integrated);
        terminal.feed(&osc("133;A"));
        terminal.feed(&osc("133;B"));
        terminal.feed(b"stream-cmd");
        terminal.feed(&osc("133;C"));
        terminal.feed(b"\r\n");

        terminal
            .running_output_refreshes
            .store(0, Ordering::Relaxed);
        for index in 0..200 {
            terminal.feed(format!("burst-line-{index:03}\r\n").as_bytes());
        }
        let refreshes_during_burst = terminal.running_output_refreshes.load(Ordering::Relaxed);
        assert!(
            refreshes_during_burst < 20,
            "200 rapid chunks must not trigger 200 grid scrapes, got {refreshes_during_burst}"
        );

        // Explicitly querying blocks flushes the dirty running output immediately.
        let blocks = terminal.command_blocks();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].status, BlockStatus::Running);
        assert!(
            blocks[0].output.contains("burst-line-199"),
            "querying running block must sync latest output, got: {}",
            blocks[0].output
        );

        // Querying again without new output does not re-scrape.
        let after_sync = terminal.running_output_refreshes.load(Ordering::Relaxed);
        let _ = terminal.block_generation();
        let _ = terminal.command_blocks();
        assert_eq!(
            terminal.running_output_refreshes.load(Ordering::Relaxed),
            after_sync
        );

        terminal.feed(&osc("133;D;0"));
        let finished = terminal.command_blocks();
        assert_eq!(finished[0].status, BlockStatus::Exited(0));
        assert!(finished[0].output.contains("burst-line-199"));
    }

    #[test]
    fn sixel_opaque_background_follows_shown_palette_and_osc11() {
        let light_bg = Rgb {
            r: 245,
            g: 247,
            b: 250,
        };
        let mut terminal = core_with_cells();
        terminal.set_shown_palette(ShownPalette::mapped(|color| {
            if color == palette::BACKGROUND {
                light_bg
            } else {
                color
            }
        }));
        // P2 = 0 (opaque background): top pixel drawn black ('@' = bit 0), bottom 5 untouched.
        terminal.feed(b"\x1bP0;0q#1;2;0;0;0#1@\x1b\\");
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.images.len(), 1);
        let image = &snapshot.images[0].image;
        assert_eq!(&image.rgba[0..4], &[0, 0, 0, 255]);
        assert_eq!(
            &image.rgba[4..8],
            &[light_bg.r, light_bg.g, light_bg.b, 255],
            "opaque Sixel background must follow the current light terminal background"
        );

        // OSC 11 dynamic background overrides ShownPalette for subsequent Sixel images.
        terminal.feed(b"\x1b]11;#112233\x07");
        terminal.feed(b"\x1bP0;0q#1;2;100;100;100#1@\x1b\\");
        let snapshot = terminal.snapshot();
        assert_eq!(snapshot.images.len(), 2);
        let second = &snapshot.images[1].image;
        assert_eq!(&second.rgba[4..8], &[0x11, 0x22, 0x33, 255]);

        // P2 = 1 (transparent background) keeps untouched pixels transparent.
        terminal.feed(b"\x1bP0;1q#1;2;100;0;0#1@\x1b\\");
        let snapshot = terminal.snapshot();
        let third = &snapshot.images[2].image;
        assert_eq!(third.rgba[7], 0, "P2=1 must remain transparent");
    }

    #[test]
    fn tail_text_empty_buffer_returns_zero_lines_and_not_truncated() {
        let mut terminal = TerminalCore::new(80, 24, 100);
        for (lines, bytes) in [(200, 32_768), (0, 0)] {
            assert_eq!(
                terminal.tail_text(lines, bytes),
                BoundedTerminalText::default()
            );
        }

        // Styled spaces without visible characters remain empty.
        terminal.feed(b"\x1b[44m     \x1b[0m");
        assert_eq!(terminal.tail_text(10, 1024), BoundedTerminalText::default());

        // Clearing content returns back to an empty buffer.
        terminal.feed(b"visible output\r\n");
        assert_eq!(terminal.tail_text(10, 1024).total_lines, 1);
        terminal.clear_screen_and_scrollback();
        assert_eq!(terminal.tail_text(10, 1024), BoundedTerminalText::default());
    }

    #[test]
    fn tail_text_reads_multiline_scrollback_and_respects_line_caps() {
        let mut terminal = TerminalCore::new(40, 5, 100);
        for index in 0..20 {
            terminal.feed(format!("line-{index:02}\r\n").as_bytes());
        }
        assert!(terminal.history() > 0);

        let last_five = terminal.tail_text(5, 4096);
        assert_eq!(
            last_five,
            BoundedTerminalText {
                text: "line-15\nline-16\nline-17\nline-18\nline-19".to_owned(),
                lines_returned: 5,
                total_lines: 20,
                truncated: true,
            }
        );

        let all_exact = terminal.tail_text(20, 4096);
        assert_eq!(all_exact.lines_returned, 20);
        assert_eq!(all_exact.total_lines, 20);
        assert!(!all_exact.truncated);
        assert!(all_exact.text.starts_with("line-00\n"));
        assert!(all_exact.text.ends_with("\nline-19"));

        let all_over = terminal.tail_text(200, 32_768);
        assert_eq!(all_over, all_exact);

        assert_eq!(
            terminal.tail_text(0, 4096),
            BoundedTerminalText {
                text: String::new(),
                lines_returned: 0,
                total_lines: 20,
                truncated: true,
            }
        );
        assert_eq!(
            terminal.tail_text(5, 0),
            BoundedTerminalText {
                text: String::new(),
                lines_returned: 0,
                total_lines: 20,
                truncated: true,
            }
        );

        // Interior blank lines are preserved while trailing unused screen rows are omitted.
        let mut with_gap = TerminalCore::new(40, 8, 50);
        with_gap.feed(b"first\r\n\r\nthird\r\n");
        assert_eq!(
            with_gap.tail_text(10, 1024),
            BoundedTerminalText {
                text: "first\n\nthird".to_owned(),
                lines_returned: 3,
                total_lines: 3,
                truncated: false,
            }
        );
    }

    #[test]
    fn tail_text_respects_byte_caps_and_utf8_char_boundaries() {
        let mut multi = TerminalCore::new(40, 8, 50);
        multi.feed(b"alpha\r\nbeta\r\ngamma\r\n");
        // "beta\ngamma" is 10 bytes; "alpha\nbeta\ngamma" is 16 bytes.
        assert_eq!(
            multi.tail_text(10, 16),
            BoundedTerminalText {
                text: "alpha\nbeta\ngamma".to_owned(),
                lines_returned: 3,
                total_lines: 3,
                truncated: false,
            }
        );
        assert_eq!(
            multi.tail_text(10, 15),
            BoundedTerminalText {
                text: "beta\ngamma".to_owned(),
                lines_returned: 2,
                total_lines: 3,
                truncated: true,
            }
        );
        assert_eq!(
            multi.tail_text(10, 9),
            BoundedTerminalText {
                text: "gamma".to_owned(),
                lines_returned: 1,
                total_lines: 3,
                truncated: true,
            }
        );

        // Multi-byte CJK truncation must never split a UTF-8 code point.
        let mut cjk = TerminalCore::new(40, 6, 50);
        cjk.feed("你好世界测试数据".as_bytes()); // 8 chars * 3 bytes = 24 bytes.
        let capped = cjk.tail_text(10, 10);
        assert_eq!(
            capped,
            BoundedTerminalText {
                text: "试数据".to_owned(),
                lines_returned: 1,
                total_lines: 1,
                truncated: true,
            }
        );
        assert!(capped.text.len() <= 10);

        let exact = cjk.tail_text(10, 24);
        assert_eq!(
            exact,
            BoundedTerminalText {
                text: "你好世界测试数据".to_owned(),
                lines_returned: 1,
                total_lines: 1,
                truncated: false,
            }
        );

        let too_small = cjk.tail_text(10, 2);
        assert_eq!(
            too_small,
            BoundedTerminalText {
                text: String::new(),
                lines_returned: 0,
                total_lines: 1,
                truncated: true,
            }
        );

        // 4-byte emoji truncation respects UTF-8 boundaries.
        let mut emoji = TerminalCore::new(40, 4, 20);
        emoji.feed("🚀🔥🎉🌟".as_bytes());
        assert_eq!(
            emoji.tail_text(10, 5),
            BoundedTerminalText {
                text: "🌟".to_owned(),
                lines_returned: 1,
                total_lines: 1,
                truncated: true,
            }
        );
        assert_eq!(
            emoji.tail_text(10, 3),
            BoundedTerminalText {
                text: String::new(),
                lines_returned: 0,
                total_lines: 1,
                truncated: true,
            }
        );

        // Soft-wrapped wide CJK across narrow columns rejoins without panicking on leading spacer.
        let mut wrapped = TerminalCore::new(5, 4, 20);
        wrapped.feed("abcd你好世界".as_bytes());
        assert_eq!(
            wrapped.tail_text(10, 1024),
            BoundedTerminalText {
                text: "abcd你好世界".to_owned(),
                lines_returned: 1,
                total_lines: 1,
                truncated: false,
            }
        );
        assert_eq!(
            wrapped.tail_text(10, 7),
            BoundedTerminalText {
                text: "世界".to_owned(),
                lines_returned: 1,
                total_lines: 1,
                truncated: true,
            }
        );
    }

    #[test]
    fn tail_text_does_not_mutate_selection_or_display_offset() {
        let mut terminal = TerminalCore::new(40, 5, 100);
        for index in 0..20 {
            terminal.feed(format!("line-{index:02}\r\n").as_bytes());
        }
        terminal.scroll(6);
        terminal.begin_selection(1, 0, Side::Left, SelectionType::Simple);
        terminal.extend_selection(2, 6, Side::Right);

        let before_text = terminal.selection_text();
        let before_range = terminal.selection_range();
        let before_offset = terminal.display_offset();
        assert!(before_text.is_some());
        assert!(before_range.is_some());
        assert_eq!(before_offset, 6);

        let tail = terminal.tail_text(3, 4096);
        assert_eq!(
            tail,
            BoundedTerminalText {
                text: "line-17\nline-18\nline-19".to_owned(),
                lines_returned: 3,
                total_lines: 20,
                truncated: true,
            }
        );
        assert_eq!(terminal.selection_text(), before_text);
        assert_eq!(terminal.selection_range(), before_range);
        assert_eq!(terminal.display_offset(), before_offset);
    }

    #[test]
    fn sanitize_scrollback_clamps_to_bounded_range() {
        assert_eq!(sanitize_scrollback(0), MIN_SCROLLBACK);
        assert_eq!(sanitize_scrollback(500), MIN_SCROLLBACK);
        assert_eq!(sanitize_scrollback(MIN_SCROLLBACK), MIN_SCROLLBACK);
        assert_eq!(sanitize_scrollback(25_000), 25_000);
        assert_eq!(sanitize_scrollback(MAX_SCROLLBACK), MAX_SCROLLBACK);
        assert_eq!(sanitize_scrollback(500_000), MAX_SCROLLBACK);

        let bounded = TerminalCore::new(40, 5, usize::MAX);
        assert_eq!(bounded.scrollback_limit(), MAX_SCROLLBACK);
    }

    #[test]
    fn set_scrollback_shrinks_history_without_losing_visible_screen_or_anchors() {
        let mut terminal = TerminalCore::new(40, 5, 2_000);
        terminal.feed(b"\x1b]0;shell-title\x07");
        for index in 0..1_504 {
            terminal.feed(format!("line-{index:04}\r\n").as_bytes());
        }
        terminal.feed(b"live-bottom");
        assert_eq!(terminal.history(), 1_500);

        let visible_before = terminal.snapshot().text();
        assert_eq!(
            visible_before,
            vec![
                "line-1500",
                "line-1501",
                "line-1502",
                "line-1503",
                "live-bottom",
            ]
        );

        let dropped_anchor = terminal.anchor_line(-1_400, 0);
        let surviving_anchor = terminal.anchor_line(-200, 0);
        let visible_anchor = terminal.anchor_line(2, 0);
        assert_eq!(terminal.line_text(Line(-200)), "line-1300");

        terminal.scroll(1_400);
        assert_eq!(terminal.display_offset(), 1_400);

        // Values below MIN_SCROLLBACK clamp to MIN_SCROLLBACK (1_000).
        terminal.set_scrollback(200);
        assert_eq!(terminal.scrollback_limit(), MIN_SCROLLBACK);
        assert_eq!(terminal.history(), MIN_SCROLLBACK);
        assert_eq!(terminal.display_offset(), MIN_SCROLLBACK);

        // Surviving anchors still point to the exact same rows; dropped ones report None.
        assert_eq!(terminal.line_of(dropped_anchor), None);
        assert_eq!(terminal.offset_of(dropped_anchor), MIN_SCROLLBACK);
        let surviving_line = terminal
            .line_of(surviving_anchor)
            .expect("surviving history row remains anchored");
        assert_eq!(terminal.line_text(Line(surviving_line)), "line-1300");
        assert_eq!(terminal.line_of(visible_anchor), Some(2));

        // Returning to live bottom shows every visible screen line intact.
        terminal.scroll_to_bottom();
        assert_eq!(terminal.snapshot().text(), visible_before);

        // Internal `set_options` must not leak a synthetic title effect into the next feed.
        let effects = terminal.feed(b"!");
        assert_eq!(effects.title, None);
        assert_eq!(terminal.title(), Some("shell-title"));
        assert_eq!(
            terminal.snapshot().row_text(4).as_deref(),
            Some("live-bottom!")
        );
    }

    #[test]
    fn set_scrollback_grows_limit_and_clamps_upper_bound() {
        let mut terminal = TerminalCore::new(40, 5, MIN_SCROLLBACK);
        for index in 0..1_204 {
            terminal.feed(format!("row-{index:04}\r\n").as_bytes());
        }
        assert_eq!(terminal.history(), MIN_SCROLLBACK);
        let anchor = terminal.anchor_line(-100, 0);
        let expected_row = terminal.line_text(Line(-100));

        terminal.set_scrollback(2_500);
        assert_eq!(terminal.scrollback_limit(), 2_500);
        assert_eq!(terminal.history(), MIN_SCROLLBACK);

        for index in 1_204..1_704 {
            terminal.feed(format!("row-{index:04}\r\n").as_bytes());
        }
        assert_eq!(terminal.history(), MIN_SCROLLBACK + 500);
        let moved_line = terminal.line_of(anchor).expect("anchor survives growth");
        assert_eq!(terminal.line_text(Line(moved_line)), expected_row);

        terminal.set_scrollback(MAX_SCROLLBACK + 50_000);
        assert_eq!(terminal.scrollback_limit(), MAX_SCROLLBACK);
    }

    #[test]
    fn set_scrollback_on_alternate_screen_preserves_alt_screen_and_primary_anchors() {
        let mut terminal = TerminalCore::new(40, 5, 2_000);
        for index in 0..1_504 {
            terminal.feed(format!("prim-{index:04}\r\n").as_bytes());
        }
        terminal.feed(b"prim-live");
        let surviving = terminal.anchor_line(-150, 0);
        let expected_line = terminal.line_text(Line(-150));

        // Enter alternate screen and draw full-screen content.
        terminal.feed(b"\x1b[?1049h\x1b[Halt-top\r\nalt-second");
        assert!(terminal.on_alternate_screen());

        terminal.set_scrollback(MIN_SCROLLBACK);
        assert_eq!(terminal.scrollback_limit(), MIN_SCROLLBACK);
        assert_eq!(terminal.snapshot().row_text(0).as_deref(), Some("alt-top"));
        assert_eq!(
            terminal.snapshot().row_text(1).as_deref(),
            Some("alt-second")
        );

        // Leave alternate screen: primary history was trimmed to MIN_SCROLLBACK,
        // visible primary lines remain intact, and surviving anchor still matches.
        terminal.feed(b"\x1b[?1049l");
        assert!(!terminal.on_alternate_screen());
        assert_eq!(terminal.history(), MIN_SCROLLBACK);
        assert_eq!(
            terminal.snapshot().row_text(4).as_deref(),
            Some("prim-live")
        );
        let line = terminal
            .line_of(surviving)
            .expect("surviving primary anchor stays valid after alt-screen trim");
        assert_eq!(terminal.line_text(Line(line)), expected_line);
    }

    #[test]
    fn default_cursor_style_updates_live_and_respects_program_overrides() {
        assert_eq!(parse_cursor_shape("block"), CursorShape::Block);
        assert_eq!(parse_cursor_shape("beam"), CursorShape::Beam);
        assert_eq!(parse_cursor_shape("UNDERLINE"), CursorShape::Underline);
        assert_eq!(parse_cursor_shape("unknown"), CursorShape::Block);

        let mut terminal = TerminalCore::new(40, 5, MIN_SCROLLBACK);
        terminal.feed(b"\x1b]0;cursor-test\x07prompt$ ");
        assert_eq!(terminal.default_cursor_style(), CursorStyle::default());
        assert_eq!(
            terminal.snapshot().cursor.map(|cursor| cursor.shape),
            Some(CursorShape::Block)
        );

        let beam = CursorStyle {
            shape: CursorShape::Beam,
            blinking: true,
        };
        terminal.set_default_cursor_style(beam);
        assert_eq!(terminal.default_cursor_style(), beam);
        assert_eq!(terminal.cursor_style(), beam);
        assert_eq!(
            terminal.snapshot().cursor.map(|cursor| cursor.shape),
            Some(CursorShape::Beam)
        );
        // Updating cursor options does not leak a synthetic title effect.
        assert_eq!(terminal.feed(b"a").title, None);
        assert_eq!(terminal.title(), Some("cursor-test"));

        // Program override via DECSCUSR (steady underline = 4) wins over user default.
        terminal.feed(b"\x1b[4 q");
        assert_eq!(
            terminal.cursor_style(),
            CursorStyle {
                shape: CursorShape::Underline,
                blinking: false,
            }
        );
        // Reset via DECSCUSR 0 returns to the user's configured default.
        terminal.feed(b"\x1b[0 q");
        assert_eq!(terminal.cursor_style(), beam);
    }

    #[test]
    fn shown_palette_from_theme_answers_queries_and_maps_default_colors() {
        let fg = palette::from_rgb_u32(0xcdd6f4);
        let bg = palette::from_rgb_u32(0x1e1e2e);
        let cursor = palette::from_rgb_u32(0xf5e0dc);
        let mut ansi = palette::ANSI;
        ansi[1] = palette::from_rgb_u32(0xf38ba8);
        ansi[4] = palette::from_rgb_u32(0x89b4fa);

        let theme = ShownPalette::from_theme(fg, bg, cursor, ansi);
        assert_eq!(theme.foreground(), fg);
        assert_eq!(theme.background(), bg);
        assert_eq!(theme.cursor(), cursor);
        assert_eq!(theme.ansi()[1], ansi[1]);
        assert_eq!(theme.color(196), Some(palette::indexed(196)));

        assert_eq!(theme.map_default_color(palette::FOREGROUND), fg);
        assert_eq!(theme.map_default_color(palette::BACKGROUND), bg);
        assert_eq!(theme.map_default_color(palette::CURSOR), cursor);
        assert_eq!(theme.map_default_color(palette::ANSI[1]), ansi[1]);
        assert_eq!(
            theme.map_default_color(palette::dim(palette::ANSI[4])),
            palette::dim(ansi[4])
        );
        let explicit = palette::from_rgb_u32(0x123456);
        assert_eq!(theme.map_default_color(explicit), explicit);

        let mut terminal = TerminalCore::new(40, 5, MIN_SCROLLBACK);
        terminal.set_shown_palette(theme.clone());
        assert_eq!(terminal.shown_palette(), &theme);
        let effects = terminal.feed(b"\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07\x1b]4;1;?\x07");
        let reply = String::from_utf8_lossy(&effects.writes);
        assert!(
            reply.contains("\x1b]10;rgb:cdcd/d6d6/f4f4\x07"),
            "{reply:?}"
        );
        assert!(
            reply.contains("\x1b]11;rgb:1e1e/1e1e/2e2e\x07"),
            "{reply:?}"
        );
        assert!(
            reply.contains("\x1b]12;rgb:f5f5/e0e0/dcdc\x07"),
            "{reply:?}"
        );
        assert!(
            reply.contains("\x1b]4;1;rgb:f3f3/8b8b/a8a8\x07"),
            "{reply:?}"
        );
    }

    #[test]
    fn set_scrollback_drops_trimmed_sixel_images_and_keeps_visible_ones() {
        let mut terminal = TerminalCore::new(40, 5, 2_000);
        // Place one Sixel image at the top, push it beyond MIN_SCROLLBACK, then place a visible one.
        terminal.feed(b"\x1bP0;0q#1;2;0;0;0#1@\x1b\\");
        assert_eq!(terminal.image_count(), 1);
        for index in 0..1_205 {
            terminal.feed(format!("pad-{index:04}\r\n").as_bytes());
        }
        terminal.feed(b"\x1bP0;0q#1;2;100;0;0#1@\x1b\\");
        assert_eq!(terminal.image_count(), 2);

        terminal.set_scrollback(MIN_SCROLLBACK);
        assert_eq!(terminal.image_count(), 1);
        assert_eq!(terminal.snapshot().images.len(), 1);
    }

    #[test]
    fn command_blocks_record_real_osc7_cwd_across_prompt_running_and_cd_transitions() {
        let mut terminal = TerminalCore::new(80, 10, MIN_SCROLLBACK);

        // 1. Without any OSC 7 report, block cwd stays None (never guessed from output).
        terminal.feed(
            b"\x1b]133;A\x07$ \x1b]133;B\x07pwd\r\n\x1b]133;C\x07/var/log\r\n\x1b]133;D;0\x07",
        );
        let blocks = terminal.command_blocks();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].command, "pwd");
        assert_eq!(blocks[0].cwd, None);

        // 2. OSC 7 emitted before 133;A is captured on the running and finished block.
        terminal.feed(b"\x1b]7;file://host/home/dev\x07");
        terminal.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07README.md\r\n");
        let running = terminal.command_blocks();
        assert_eq!(running.len(), 2);
        assert_eq!(running[1].status, BlockStatus::Running);
        assert_eq!(running[1].cwd.as_deref(), Some("/home/dev"));
        // Even if OSC 7 changes mid-execution (e.g. a cd command), the executing block
        // keeps the directory where it started, and the next block inherits the new cwd.
        terminal.feed(b"\x1b]7;file://host/var/log\x07\x1b]133;D;0\x07");
        let finished = terminal.command_blocks();
        assert_eq!(finished[1].status, BlockStatus::Exited(0));
        assert_eq!(finished[1].cwd.as_deref(), Some("/home/dev"));
        assert_eq!(terminal.directory(), Some("/var/log"));

        // 3. OSC 7 emitted between 133;A and 133;B updates the upcoming block's cwd.
        terminal.feed(
            b"\x1b]133;A\x07\x1b]7;file://host/etc/nginx\x07$ \x1b]133;B\x07nginx -t\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07",
        );
        let blocks = terminal.command_blocks();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[2].command, "nginx -t");
        assert_eq!(blocks[2].cwd.as_deref(), Some("/etc/nginx"));
    }

    #[test]
    fn command_block_captures_late_osc7_when_no_prior_cwd_existed() {
        let mut terminal = TerminalCore::new(80, 10, MIN_SCROLLBACK);
        terminal.feed(
            b"\x1b]133;A\x07$ \x1b]133;B\x07init\r\n\x1b]133;C\x07ready\r\n\x1b]7;file://host/srv/app\x07\x1b]133;D;0\x07",
        );
        let blocks = terminal.command_blocks();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].cwd.as_deref(), Some("/srv/app"));
    }
}
