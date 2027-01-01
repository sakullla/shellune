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
use crate::charset::{CharsetDecoder, TerminalCharset};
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchOptions {
    /// Whether letters must also match in case.
    ///
    /// Off by default: a search usually starts from text the user half remembers,
    /// and prompts and output do not agree on case.
    pub case_sensitive: bool,
    /// Whether the query is a regular expression instead of literal text.
    pub regex: bool,
    /// Whether a match must sit on word boundaries (R2).
    pub whole_word: bool,
    /// Whether scrollback matches are limited to the current selection (R2).
    pub in_selection: bool,
    /// Whether stepping past the last match wraps to the first, and back (R2).
    pub wrap: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self::literal()
    }
}

impl SearchOptions {
    /// Literal, case-insensitive matching: what a query means before any switch.
    #[must_use]
    pub const fn literal() -> Self {
        Self {
            case_sensitive: false,
            regex: false,
            whole_word: false,
            in_selection: false,
            wrap: true,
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
    whole_word: bool,
}

/// Whether `character` counts as a word character for whole-word matching.
fn is_word_char(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// Whether the match `text[start..end]` sits on word boundaries.
///
/// A query that starts or ends with punctuation is only bounded on the side that
/// touches a word character, so patterns such as `-n` still match in `-n` and
/// ` -n ` alike.
fn whole_word_match(text: &str, start: usize, end: usize) -> bool {
    let Some(first) = text[start..end].chars().next() else {
        return false;
    };
    let Some(last) = text[start..end].chars().next_back() else {
        return false;
    };
    let before = text[..start].chars().next_back();
    let after = text[end..].chars().next();
    let left = !is_word_char(first) || before.is_none_or(|character| !is_word_char(character));
    let right = !is_word_char(last) || after.is_none_or(|character| !is_word_char(character));
    left && right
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
            .map(|pattern| Self {
                pattern,
                whole_word: options.whole_word,
            })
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
        let whole_word = self.whole_word;
        self.pattern
            .find_iter(text)
            .filter(|found| !found.is_empty())
            .map(|found| (found.start(), found.end()))
            .filter(move |&(start, end)| !whole_word || whole_word_match(text, start, end))
    }

    /// Whether `text` holds at least one non-empty match.
    pub(crate) fn is_match(&self, text: &str) -> bool {
        self.find_all(text).next().is_some()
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
    /// The session encoding whose bytes are decoded into UTF-8 before parsing (R2).
    charset: TerminalCharset,
    /// Streaming decoder state for [`Self::charset`], kept across chunks.
    decoder: CharsetDecoder,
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
            charset: TerminalCharset::Utf8,
            decoder: CharsetDecoder::default(),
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

    /// The encoding session output is decoded from (R2).
    #[must_use]
    pub fn charset(&self) -> TerminalCharset {
        self.charset
    }

    /// Switches the output encoding at run time (R2).
    ///
    /// Any incomplete sequence from the previous encoding is discarded and the
    /// bytes that arrive afterwards are decoded with the new one; text already on
    /// the grid is left as it is displayed.
    pub fn set_charset(&mut self, charset: TerminalCharset) {
        self.charset = charset;
        self.decoder.set_charset(charset);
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
        let decoded = if self.charset == TerminalCharset::Utf8 {
            Cow::Borrowed(bytes)
        } else {
            Cow::Owned(self.decoder.decode(bytes))
        };
        if decoded.is_empty() {
            return TerminalEffects::default();
        }
        let effects = self.feed_segments(&decoded);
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
        if options.in_selection {
            // A grid selection has no counterpart among command blocks (R2).
            return Ok(Vec::new());
        }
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
        if options.in_selection {
            // A grid selection has no counterpart among command blocks (R2).
            return Ok(Vec::new());
        }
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
        let selection = if options.in_selection {
            match self.selection_range() {
                Some(range) => Some(range),
                // "Only in the selection" with nothing selected can match nothing.
                None => return Ok(Vec::new()),
            }
        } else {
            None
        };
        let top = self.term.grid().topmost_line().0;
        let bottom = self.term.grid().bottommost_line().0;
        let mut matches = Vec::new();
        for line in top..=bottom {
            let bounds = selection
                .as_ref()
                .and_then(|range| self.selection_line_bytes(line, range));
            if selection.is_some() && bounds.is_none() {
                continue;
            }
            let text = self.line_text(Line(line));
            for (column, end) in matcher.find_all(&text) {
                if let Some((start_byte, end_byte)) = bounds
                    && (column < start_byte || end > end_byte)
                {
                    continue;
                }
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

    /// The byte range of the selected cells on `line`, if the selection covers it.
    ///
    /// A block selection keeps its columns on every line; an ordinary selection
    /// takes the full width of the rows between its first and last. The byte range
    /// uses the same offsets as [`Self::line_cell_offsets`], so a match is compared
    /// with the selection in one coordinate system.
    fn selection_line_bytes(
        &self,
        line: i32,
        selection: &SelectionRange,
    ) -> Option<(usize, usize)> {
        if line < selection.start.line.0 || line > selection.end.line.0 {
            return None;
        }
        let offsets = self.line_cell_offsets(line);
        let last = offsets.len().checked_sub(1)?;
        let clamp = |column: usize| column.min(last);
        let (start_column, end_column) = if selection.is_block {
            (
                clamp(selection.start.column.0.min(selection.end.column.0)),
                clamp(selection.start.column.0.max(selection.end.column.0)),
            )
        } else if line == selection.start.line.0 && line == selection.end.line.0 {
            (
                clamp(selection.start.column.0),
                clamp(selection.end.column.0),
            )
        } else if line == selection.start.line.0 {
            (clamp(selection.start.column.0), last)
        } else if line == selection.end.line.0 {
            (0, clamp(selection.end.column.0))
        } else {
            (0, last)
        };
        let start_byte = if start_column > 0 && self.wide_char_spacer_at(line, start_column) {
            offsets[start_column - 1].start
        } else {
            offsets[start_column].start
        };
        let end_byte = if end_column > 0 && self.wide_char_spacer_at(line, end_column) {
            offsets[end_column - 1].end
        } else {
            offsets[end_column].end
        };
        (end_byte > start_byte).then_some((start_byte, end_byte))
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
    use crate::blocks::BlockStatus;

    fn core() -> TerminalCore {
        TerminalCore::new(40, 10, 100)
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

        // R2: whole-word and selection-limited matching narrow the same history.
        let whole_word = SearchOptions {
            whole_word: true,
            ..SearchOptions::literal()
        };
        assert!(
            terminal
                .search_history("hell", whole_word)
                .expect("a literal query compiles")
                .is_empty(),
            "whole word rejects the middle of hello"
        );
        let exact = terminal
            .search_history("hello", whole_word)
            .expect("a literal query compiles");
        assert!(!exact.is_empty());
        assert!(exact.iter().all(|hit| hit.text.contains("hello")));
        assert!(exact.iter().any(|hit| hit.text == "hello"));
        terminal.begin_selection(1, 0, Side::Left, SelectionType::Simple);
        terminal.extend_selection(1, 5, Side::Right);
        let inside = terminal
            .search_history(
                "hello",
                SearchOptions {
                    in_selection: true,
                    ..SearchOptions::literal()
                },
            )
            .expect("a literal query compiles");
        assert_eq!(inside.len(), 1, "only the selected row is searched");
        assert_eq!(inside[0].text, "hello");
        terminal.clear_selection();
        assert!(
            terminal
                .search_history(
                    "hello",
                    SearchOptions {
                        in_selection: true,
                        ..SearchOptions::literal()
                    },
                )
                .expect("a literal query compiles")
                .is_empty(),
            "without a selection, selection-only search matches nothing"
        );
        assert!(
            terminal
                .search_blocks(
                    "hello",
                    BlockFilter::ExitedZero,
                    SearchOptions {
                        in_selection: true,
                        ..SearchOptions::literal()
                    },
                )
                .expect("a literal query compiles")
                .is_empty(),
            "command blocks have no grid selection to search inside"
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
    fn an_osc8_link_wins_over_text_that_looks_like_another_address() {
        let mut terminal = core();
        terminal.feed(&osc8(None, "https://real.example", "https://shown.example"));
        let link = terminal.link_at(0, 2).expect("a link");
        assert_eq!(link.kind, LinkKind::Osc8);
        assert_eq!(link.url, "https://real.example");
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

    /// `ESC _ G <control> ; <base64 of pixels> ESC \`.
    fn kitty(control: &str, pixels: &[u8]) -> Vec<u8> {
        use base64::Engine;
        let payload = base64::engine::general_purpose::STANDARD.encode(pixels);
        format!("\x1b_G{control};{payload}\x1b\\").into_bytes()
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
}
