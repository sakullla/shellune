//! Scrollback lines do not keep memory for the blank cells at their end (R6; the patch
//! is described in `vendor/README.md`). These tests compare every cell, and what is
//! read from the cells, with lines that keep all of them.
//!
//! The reference is the same grid with that switched off, which only a debug build of
//! `alacritty_terminal` can do.
#![cfg(debug_assertions)]

use std::fmt::Write as _;

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::{Dimensions, Scroll, with_full_rows};
use alacritty_terminal::index::{Boundary, Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::LineLength;
use alacritty_terminal::term::search::RegexSearch;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::Processor;
use shellune_terminal::GridSize;

/// A small generator, so a failing seed can be run again.
struct Random(u64);

impl Random {
    fn new(seed: u64) -> Self {
        Self(0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(seed + 1))
    }

    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 33).expect("31 bits") % end.max(1)
    }

    fn pick(&mut self, choices: &[&'static str]) -> &'static str {
        choices[self.below(choices.len())]
    }

    fn text(&mut self, out: &mut String, max: usize) {
        for _ in 0..self.below(max) {
            match self.below(40) {
                0 => out.push('中'),
                1 => out.push('文'),
                2 => out.push_str("e\u{301}"),
                3 => out.push('\u{1f600}'),
                4 => out.push('\t'),
                5..=11 => out.push(' '),
                12 => out.push_str("foo"),
                _ => out.push(char::from(
                    b'a' + u8::try_from(self.below(26)).expect("a letter"),
                )),
            }
        }
    }

    /// Output that writes, colours, erases, scrolls and switches screens.
    fn output(&mut self, cols: usize, rows: usize) -> String {
        let mut out = String::new();
        for _ in 0..=self.below(30) {
            match self.below(44) {
                0..=15 => {
                    let max = [4, 12, cols, cols * 3][self.below(4)];
                    self.text(&mut out, max + 1);
                    out.push_str("\r\n");
                }
                16 => {
                    for _ in 0..self.below(rows * 3) {
                        self.text(&mut out, 9);
                        out.push_str("\r\n");
                    }
                }
                17 => write!(out, "\x1b[{}m", 41 + self.below(7)).expect("a string"),
                18 => out.push_str("\x1b[m"),
                19 => {
                    let (ink, paper) = (self.below(256), self.below(256));
                    write!(out, "\x1b[38;5;{ink}m\x1b[48;2;1;2;{paper}m").expect("a string");
                }
                20 => out.push_str(self.pick(&["\x1b[K", "\x1b[1K", "\x1b[2K"])),
                21 => out.push_str(self.pick(&["\x1b[J", "\x1b[1J", "\x1b[2J"])),
                22 if self.below(6) == 0 => out.push_str("\x1b[3J"),
                23 => {
                    out.push_str("\x1b]8;id=a;http://example.com/\x1b\\");
                    self.text(&mut out, cols);
                    out.push_str("\x1b]8;;\x1b\\");
                }
                24 => {
                    let top = 1 + self.below(rows);
                    let bottom = (top + 1 + self.below(rows)).min(rows);
                    write!(out, "\x1b[{top};{bottom}r").expect("a string");
                }
                25 => out.push_str("\x1b[r"),
                26 => {
                    let count = 1 + self.below(rows + 2);
                    let action = self.pick(&["S", "T", "L", "M"]);
                    write!(out, "\x1b[{count}{action}").expect("a string");
                }
                27 => {
                    let count = 1 + self.below(cols + 2);
                    let action = self.pick(&["@", "P", "X", "G"]);
                    write!(out, "\x1b[{count}{action}").expect("a string");
                }
                28..=29 => {
                    let (line, column) = (1 + self.below(rows), 1 + self.below(cols));
                    write!(out, "\x1b[{line};{column}H").expect("a string");
                }
                30 => out.push_str(self.pick(&["\x1b[?1049h", "\x1b[?1049l", "\x1b[?1049l"])),
                31 if self.below(12) == 0 => out.push_str("\x1bc"),
                32 if self.below(4) == 0 => out.push_str("\x1b#8"),
                33 => out.push_str(self.pick(&["\x1b[4h", "\x1b[4l", "\x1b[4l"])),
                34 => out.push_str(self.pick(&["\x1b[?7l", "\x1b[?7h", "\x1b[?7h"])),
                35 => out.push_str(self.pick(&["\x1bM", "\x1bD", "\x1bE", "\x1b7", "\x1b8"])),
                36 => out.push_str(self.pick(&["\x1b[4m", "\x1b[7m", "\x1b[4;58;5;3m"])),
                37 => out.push('\n'),
                _ => self.text(&mut out, cols / 2 + 2),
            }
        }
        out
    }
}

struct Terminal {
    term: Term<VoidListener>,
    parser: Processor,
}

impl Terminal {
    fn new(cols: usize, rows: usize, scrollback: usize) -> Self {
        let config = Config {
            scrolling_history: scrollback,
            ..Config::default()
        };
        Self {
            term: Term::new(config, &GridSize::new(cols, rows), VoidListener),
            parser: Processor::new(),
        }
    }

    fn feed(&mut self, output: &str) {
        self.parser.advance(&mut self.term, output.as_bytes());
    }

    fn select(&mut self, kind: SelectionType, from: (usize, usize), to: (usize, usize)) {
        let grid = self.term.grid();
        let point = |(line, column): (usize, usize)| {
            let line = i32::try_from(line % grid.total_lines()).expect("a line");
            Point::new(
                Line(grid.topmost_line().0 + line),
                Column(column % grid.columns()),
            )
        };
        let mut selection = Selection::new(kind, point(from), Side::Left);
        selection.update(point(to), Side::Right);
        self.term.selection = Some(selection);
    }

    fn matches(&self, pattern: &str) -> String {
        let mut regex = RegexSearch::new(pattern).expect("a pattern");
        let grid = self.term.grid();
        let mut start = Point::new(grid.topmost_line(), Column(0));
        let end = Point::new(grid.bottommost_line(), grid.last_column());
        let mut found = String::new();
        for _ in 0..40 {
            let Some(hit) = self.term.regex_search_right(&mut regex, start, end) else {
                break;
            };
            write!(found, "{hit:?}").expect("a string");
            if *hit.end() >= end {
                break;
            }
            start = hit.end().add(&self.term, Boundary::Grid, 1);
        }
        found
    }

    /// Everything that can be read from the grid, line by line.
    fn dump(&self) -> Vec<String> {
        let grid = self.term.grid();
        let mut lines = vec![format!(
            "{:?} history {} offset {} columns {} selected {:?}",
            grid.cursor,
            grid.history_size(),
            grid.display_offset(),
            grid.columns(),
            self.term.selection_to_string(),
        )];
        for line in grid.topmost_line().0..=grid.bottommost_line().0 {
            let row = &grid[Line(line)];
            assert_eq!(row.len(), grid.columns(), "line {line} has every column");
            let cells: Vec<_> = (0..row.len()).map(|column| &row[Column(column)]).collect();
            assert!(row.into_iter().eq(cells.iter().copied()), "line {line}");
            assert!(row.into_iter().rev().eq(cells.iter().rev().copied()));
            lines.push(format!(
                "{line}: {:?} {} {cells:?}",
                row.line_length(),
                row.is_clear()
            ));
        }
        // Scrolling a region while looking back can leave the offset past the history.
        if grid.display_offset() <= grid.history_size() {
            lines.push(grid.display_iter().map(|cell| cell.c).collect());
        }
        lines
    }
}

/// Does the same to a terminal and to its reference, and compares them.
struct Pair {
    compact: Terminal,
    full: Terminal,
}

impl Pair {
    fn new(cols: usize, rows: usize, scrollback: usize) -> Self {
        Self {
            compact: Terminal::new(cols, rows, scrollback),
            full: with_full_rows(|| Terminal::new(cols, rows, scrollback)),
        }
    }

    fn act(&mut self, what: &str, action: impl Fn(&mut Terminal)) {
        action(&mut self.compact);
        with_full_rows(|| action(&mut self.full));
        for (compact, full) in self.compact.dump().iter().zip(&self.full.dump()) {
            assert_eq!(compact, full, "after {what}");
        }
        let grid = self.full.term.grid();
        for line in grid.topmost_line().0..=grid.bottommost_line().0 {
            assert!(grid[Line(line)].allocated_cells() >= grid.columns());
        }
    }

    fn feed(&mut self, output: &str) {
        self.act(&format!("{output:?}"), |terminal| terminal.feed(output));
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        self.act(&format!("a resize to {cols}x{rows}"), |terminal| {
            terminal.term.resize(GridSize::new(cols, rows));
        });
    }
}

#[test]
fn history_lines_hold_only_the_cells_they_need() {
    let mut pair = Pair::new(120, 10, 200);
    for line in 0..500 {
        pair.compact.feed(&format!("line {line}\r\n"));
    }
    let grid = pair.compact.term.grid();
    assert_eq!(grid.history_size(), 200);
    for line in grid.topmost_line().0..0 {
        let cells = grid[Line(line)].allocated_cells();
        assert!(cells <= 24, "line {line} holds {cells} cells");
    }
    for line in 0..10 {
        assert!(
            grid[Line(line)].allocated_cells() >= 120,
            "a line on the screen is complete"
        );
    }

    // Also after the width changed there and back.
    pair.compact.term.resize(GridSize::new(6, 10));
    pair.compact.term.resize(GridSize::new(120, 10));
    let grid = pair.compact.term.grid();
    let held: usize = (grid.topmost_line().0..0)
        .map(|line| grid[Line(line)].allocated_cells())
        .sum();
    assert!(
        held < 200 * 40,
        "{held} cells are held after reflowing back"
    );
}

#[test]
fn line_ends_with_colour_links_marks_and_wraps_read_the_same() {
    let mut pair = Pair::new(20, 4, 60);
    let lines = [
        "\x1b[44mblue to the end\x1b[K\x1b[m\r\n",
        "\x1b[44m\x1b[2K\x1b[mblue line\r\n",
        "\x1b]8;id=a;http://example.com/\x1b\\link at the end  \x1b]8;;\x1b\\\r\n",
        "\x1b[4munderlined blanks    \x1b[m\r\n",
        "wraps into the next line because it is long\r\n",
        "中文中文中文中文中文中文中文\r\n",
        "combining at the end e\u{301}\r\n",
        "tab\tat\tend\t\r\n",
        "trailing blanks          \r\n",
        "\r\n",
    ];
    for _ in 0..3 {
        for line in lines {
            pair.feed(line);
        }
    }
    for (cols, rows) in [(7, 4), (33, 4), (20, 9), (2, 3), (80, 4), (20, 4)] {
        pair.resize(cols, rows);
    }
    // A coloured pen is what a line that scrolls in is painted with.
    pair.feed("\x1b[42m\r\n\r\n\r\n\r\n\r\n\x1b[m");
    pair.feed("\x1b[1;3r\x1b[3;1H\r\n\r\nregion\r\n\x1b[r");
    pair.feed("\x1b[?1049halternate\r\n\r\n\r\n\r\n\r\n");
    pair.resize(31, 5);
    pair.feed("\x1b[?1049l");
    pair.feed("\x1b[2J\x1b[3J\x1b[Hafter clearing\r\n");
    for line in lines {
        pair.feed(line);
    }
}

#[test]
fn random_output_resizes_selections_and_searches_read_the_same() {
    for seed in 0..60 {
        let mut random = Random::new(seed);
        let (mut cols, mut rows) = (4 + random.below(50), 2 + random.below(12));
        let scrollback = [0, 5, 40, 300][random.below(4)];
        let mut pair = Pair::new(cols, rows, scrollback);
        for _ in 0..25 {
            match random.below(12) {
                0..=6 => {
                    let output = random.output(cols, rows);
                    pair.feed(&output);
                }
                7..=8 => {
                    cols = 4 + random.below(50);
                    if random.below(3) == 0 {
                        rows = 2 + random.below(12);
                    }
                    pair.resize(cols, rows);
                }
                9 => {
                    let lines = i32::try_from(random.below(60)).expect("a line") - 30;
                    pair.act("scrolling", |terminal| {
                        terminal.term.scroll_display(Scroll::Delta(lines));
                    });
                }
                10 => {
                    let kind = [
                        SelectionType::Simple,
                        SelectionType::Block,
                        SelectionType::Semantic,
                        SelectionType::Lines,
                    ][random.below(4)];
                    let from = (random.below(400), random.below(60));
                    let to = (random.below(400), random.below(60));
                    pair.act("selecting", |terminal| terminal.select(kind, from, to));
                }
                _ => {
                    for pattern in ["foo", "a.*b", " +$"] {
                        assert_eq!(
                            pair.compact.matches(pattern),
                            pair.full.matches(pattern),
                            "seed {seed}: {pattern}"
                        );
                    }
                }
            }
        }
    }
}
