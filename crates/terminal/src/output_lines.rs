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
            .field("current", &self.collect.current.len())
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Lines {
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
        self.completed.push(std::mem::take(&mut self.current));
        self.changed = true;
    }

    fn push(&mut self, character: char) {
        if self.returned {
            self.returned = false;
            self.current.clear();
        }
        self.current.push(character);
        self.changed = true;
        // A line that never ends is kept by its end, which is where a prompt is.
        if self.current.len() > self.limit {
            let mut cut = self.current.len() - self.limit;
            while !self.current.is_char_boundary(cut) {
                cut += 1;
            }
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
        &self.collect.current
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
        text.push_str(&self.collect.current);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_lines_are_returned_once_without_escapes_or_breaks() {
        let mut lines = OutputLines::new();
        let update = lines.feed(b"\x1b[31mER\x1b[0mROR one\r\nok two\r\npartial");
        assert_eq!(update.completed, vec!["ERROR one", "ok two"]);
        assert!(update.current_changed);
        assert_eq!(lines.current(), "partial");
        let update = lines.feed(b" line\r\n");
        assert_eq!(update.completed, vec!["partial line"]);
        assert_eq!(lines.current(), "");
        assert_eq!(
            lines.recent().collect::<Vec<_>>(),
            vec!["ERROR one", "ok two", "partial line"]
        );
    }

    #[test]
    fn a_prompt_without_a_line_break_is_the_current_line() {
        let mut lines = OutputLines::new();
        lines.feed(b"Last login: today\r\n");
        let update = lines.feed(b"\x1b[1mPassword: \x1b[0m");
        assert!(update.completed.is_empty());
        assert!(update.current_changed);
        assert_eq!(lines.current(), "Password: ");
        assert_eq!(lines.tail(1), "Last login: today\nPassword: ");
        assert_eq!(lines.tail(0), "Password: ");
    }

    #[test]
    fn an_escape_sequence_or_character_cut_between_chunks_is_one() {
        let mut lines = OutputLines::new();
        lines.feed(b"a\x1b[3");
        lines.feed(b"1mb\x1b");
        lines.feed(b"[0m");
        let (head, tail) = "é".as_bytes().split_at(1);
        lines.feed(head);
        let update = lines.feed(&[tail, b"\n"].concat());
        assert_eq!(update.completed, vec!["abé"]);
    }

    #[test]
    fn a_carriage_return_overwrites_and_a_backspace_takes_back() {
        let mut lines = OutputLines::new();
        let update = lines.feed(b" 10%\r 50%\r100%\r\nabd\x08c\n");
        assert_eq!(update.completed, vec!["100%", "abc"]);
    }

    #[test]
    fn the_kept_text_is_bounded_and_drops_the_oldest_lines() {
        let mut lines = OutputLines::with_limit(1024);
        for index in 0..500 {
            lines.feed(format!("line number {index:04}\n").as_bytes());
        }
        let kept: Vec<&str> = lines.recent().collect();
        let bytes: usize = kept.iter().map(|line| line.len() + 1).sum();
        assert!(bytes <= 1024, "{bytes}");
        assert_eq!(kept.last(), Some(&"line number 0499"));
        assert!(!kept.contains(&"line number 0000"));
    }

    #[test]
    fn a_line_that_never_ends_is_kept_by_its_end() {
        let mut lines = OutputLines::with_limit(1024);
        let long = "x".repeat(5000);
        lines.feed(long.as_bytes());
        lines.feed("é Password:".as_bytes());
        assert!(
            lines.current().len() <= 1024 + 4,
            "{}",
            lines.current().len()
        );
        assert!(lines.current().ends_with("é Password:"));
    }

    #[test]
    fn clearing_forgets_the_kept_lines_and_the_current_one() {
        let mut lines = OutputLines::new();
        lines.feed(b"one\r\ntwo");
        lines.clear();
        assert_eq!(lines.recent().count(), 0);
        assert_eq!(lines.current(), "");
        assert_eq!(lines.feed(b"three\n").completed, vec!["three"]);
    }
}
