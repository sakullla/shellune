//! The text a session printed, line by line, for login scripts and triggers (R3).
//!
//! A login script waits for a prompt such as `Password:` and a trigger watches for a
//! pattern such as `ERROR`. Neither can read the grid: a full-screen program redraws
//! it, and a prompt has no line break after it. [`OutputLines`] reads the same bytes
//! the terminal receives instead, drops the escape sequences with the parser the grid
//! uses (so a colour code in the middle of a word does not split it), and keeps:
//!
//! * the lines completed by each chunk, returned once, for triggers;
//! * the line still being written, for a script waiting on a prompt;
//! * the most recent completed lines, bounded to [`DEFAULT_OUTPUT_LINES_BYTES`].
//!
//! A carriage return followed by more text overwrites the line, as it does on
//! screen (a progress bar ends as its last state), and a backspace takes back the
//! character before it, so an echoed correction reads as the result.

use std::collections::VecDeque;

use alacritty_terminal::vte::{Parser, Perform};

/// How much completed text is kept, in bytes, by default.
pub const DEFAULT_OUTPUT_LINES_BYTES: usize = 64 * 1024;

/// What one chunk of output completed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutputUpdate {
    /// Lines that ended in this chunk, oldest first, without their line break.
    pub completed: Vec<String>,
    /// Whether the line still being written changed.
    pub current_changed: bool,
}

/// A bounded, escape-free view of a session's output (R3).
pub struct OutputLines {
    parser: Parser,
    collect: Lines,
    recent: VecDeque<String>,
    recent_bytes: usize,
    limit: usize,
}

impl Default for OutputLines {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for OutputLines {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputLines")
            .field("recent", &self.recent.len())
            .field("recent_bytes", &self.recent_bytes)
            .field("current", &self.collect.visible().len())
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Lines {
    /// The line being written. It may hold up to twice `limit` bytes: the front is
    /// dropped in one batch when it reaches that, so a line that never ends costs
    /// constant time per character rather than a move of the whole buffer.
    /// [`Lines::visible`] is the part that is shown, at most `limit` bytes.
    current: String,
    /// A carriage return arrived: the next printed character starts the line over.
    returned: bool,
    completed: Vec<String>,
    changed: bool,
    limit: usize,
}

impl Lines {
    fn end_line(&mut self) {
        self.returned = false;
        let mut line = std::mem::take(&mut self.current);
        let start = self.visible_start(&line);
        if start > 0 {
            line.drain(..start);
        }
        self.completed.push(line);
        self.changed = true;
    }

    /// Where the last `limit` bytes of `line` start, on a character boundary.
    fn visible_start(&self, line: &str) -> usize {
        let mut start = line.len().saturating_sub(self.limit);
        while !line.is_char_boundary(start) {
            start += 1;
        }
        start
    }

    /// The end of the line being written, at most `limit` bytes.
    fn visible(&self) -> &str {
        &self.current[self.visible_start(&self.current)..]
    }

    fn push(&mut self, character: char) {
        if self.returned {
            self.returned = false;
            self.current.clear();
        }
        self.current.push(character);
        self.changed = true;
        // A line that never ends is kept by its end, which is where a prompt is. The
        // front is dropped only once the buffer holds twice the limit, so each drop
        // moves `limit` bytes after at least `limit` new ones: amortised O(1).
        if self.current.len() > self.limit.saturating_mul(2) {
            let cut = self.visible_start(&self.current);
            self.current.drain(..cut);
        }
    }
}

impl Perform for Lines {
    fn print(&mut self, c: char) {
        self.push(c);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' | 0x0b | 0x0c => self.end_line(),
            b'\r' => self.returned = true,
            b'\t' => self.push('\t'),
            0x08 if !self.returned && self.current.pop().is_some() => self.changed = true,
            _ => {}
        }
    }
}

impl OutputLines {
    /// An empty view keeping [`DEFAULT_OUTPUT_LINES_BYTES`] of text.
    #[must_use]
    pub fn new() -> Self {
        Self::with_limit(DEFAULT_OUTPUT_LINES_BYTES)
    }

    /// An empty view keeping about `limit` bytes of completed text (at least 1 KiB).
    #[must_use]
    pub fn with_limit(limit: usize) -> Self {
        let limit = limit.max(1024);
        Self {
            parser: Parser::new(),
            collect: Lines {
                limit,
                ..Lines::default()
            },
            recent: VecDeque::new(),
            recent_bytes: 0,
            limit,
        }
    }

    /// Reads one chunk of output and says which lines it completed.
    pub fn feed(&mut self, bytes: &[u8]) -> OutputUpdate {
        self.parser.advance(&mut self.collect, bytes);
        let completed = std::mem::take(&mut self.collect.completed);
        let current_changed = std::mem::take(&mut self.collect.changed);
        for line in &completed {
            self.remember(line.clone());
        }
        OutputUpdate {
            completed,
            current_changed,
        }
    }

    fn remember(&mut self, line: String) {
        self.recent_bytes += line.len() + 1;
        self.recent.push_back(line);
        while self.recent_bytes > self.limit {
            let Some(oldest) = self.recent.pop_front() else {
                break;
            };
            self.recent_bytes -= oldest.len() + 1;
        }
    }

    /// The line still being written: a prompt is usually here, with no line break.
    #[must_use]
    ///
    /// After a carriage return it is still the old text until something overwrites
    /// it, as on screen.
    pub fn current(&self) -> &str {
        self.collect.visible()
    }

    /// The completed lines kept, oldest first.
    pub fn recent(&self) -> impl DoubleEndedIterator<Item = &str> + ExactSizeIterator {
        self.recent.iter().map(String::as_str)
    }

    /// The last `lines` completed lines and the current one, joined by `\n`: the text
    /// a login script matches a prompt against.
    #[must_use]
    pub fn tail(&self, lines: usize) -> String {
        let skip = self.recent.len().saturating_sub(lines);
        let mut text = String::new();
        for line in self.recent.iter().skip(skip) {
            text.push_str(line);
            text.push('\n');
        }
        text.push_str(self.collect.visible());
        text
    }

    /// Forgets everything kept, for a new connection or a script step that must not
    /// match text it already consumed. A sequence cut by the previous chunk stays
    /// parsed as one.
    pub fn clear(&mut self) {
        self.recent.clear();
        self.recent_bytes = 0;
        self.collect.current.clear();
        self.collect.returned = false;
        self.collect.completed.clear();
        self.collect.changed = false;
    }
}
