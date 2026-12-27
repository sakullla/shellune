//! Bounded reads for window-wide search. Each pane supplies its own scrollback
//! cursor. Only the short copy step needs the grid, regex work can run off-thread.
use super::*;

/// A stable slice of primary-screen rows, ending where the scan started.
/// Output arriving later cannot keep extending the search.
pub struct HistoryCursor {
    epoch: u64,
    remaining: Range<i64>,
}

/// A snapshot of one row. Several matches share the text and the row identity.
pub struct SearchLine {
    epoch: u64,
    stable: i64,
    text: String,
    hidden: bool,
}

/// A search hit's row and its position in the logical line. A resize can
/// join two matching rows or split one row between two matches.
#[derive(Clone, Copy, Debug)]
pub struct SearchAnchor {
    row: LineAnchor,
    cell: usize,
    byte_in_cell: usize,
}

impl TerminalCore {
    /// Remember a byte in a search row as a logical cell, keeping the offset
    /// within that cell for a query starting on a combining character.
    #[must_use]
    pub fn anchor_search(&self, line: i32, column: usize) -> SearchAnchor {
        let row = self.anchor_line(line, column);
        let offsets = self.line_cell_offsets(line);
        let index = offsets.partition_point(|range| range.end <= column);
        let byte_in_cell = offsets.get(index).map_or(0, |range| column - range.start);
        // A wide character moved to the next row may leave a leading spacer
        // at the right edge. That spacer does not survive a reflow.
        let grid = self.term.grid();
        let mut start = line;
        let mut cell = row.cell + index;
        while start > grid.topmost_line().0 && start <= grid.bottommost_line().0 {
            let last = grid[Line(start - 1)][grid.last_column()].flags;
            if !last.contains(Flags::WRAPLINE) {
                break;
            }
            cell -= usize::from(last.contains(Flags::LEADING_WIDE_CHAR_SPACER));
            start -= 1;
        }
        SearchAnchor {
            row,
            cell,
            byte_in_cell,
        }
    }

    /// Locate the search byte in the current grid after scrolling or reflow.
    #[must_use]
    pub fn search_position(&self, anchor: SearchAnchor) -> Option<(i32, usize)> {
        if anchor.row.epoch == self.anchor_epoch || anchor.row.epoch < self.origin_epoch {
            return Some((self.line_of(anchor.row)?, anchor.row.column()));
        }
        let tracked = self.tracked.lines.get(&anchor.row.line)?;
        let mut cell = anchor.cell.checked_sub(tracked.skip)?;
        let grid = self.term.grid();
        for row in 0..tracked.rows {
            let stable = tracked.first + row;
            let Some(line) = self.line_from_stable(stable) else {
                cell = cell.checked_sub(tracked.cols)?;
                continue;
            };
            let last = grid[Line(line)][grid.last_column()].flags;
            let width = tracked.cols - usize::from(last.contains(Flags::LEADING_WIDE_CHAR_SPACER));
            if cell < width {
                let bytes = self.line_cell_offsets(line);
                return Some((line, bytes.get(cell)?.start + anchor.byte_in_cell));
            }
            cell -= width;
        }
        None
    }
}

impl HistoryCursor {
    /// Begin at the oldest retained row. Full-screen programs have no searchable grid.
    #[must_use]
    pub fn new(core: &TerminalCore) -> Option<Self> {
        let grid = core.term.grid();
        (!core.on_alternate_screen()).then(|| Self {
            epoch: core.anchor_epoch,
            remaining: core.stable_line(grid.topmost_line().0)
                ..core.stable_line(grid.bottommost_line().0) + 1,
        })
    }

    /// Copy the next batch without moving the viewport. Reflow or a change of screen
    /// ends this scan, and a ring rotation skips any discarded rows.
    pub fn read(&mut self, core: &TerminalCore) -> Vec<SearchLine> {
        const BATCH: i64 = 128;
        if self.epoch != core.anchor_epoch || core.on_alternate_screen() {
            return Vec::new();
        }
        let grid = core.term.grid();
        let mut start = self
            .remaining
            .start
            .max(core.stable_line(grid.topmost_line().0));
        let end = (start + BATCH).min(self.remaining.end);
        self.remaining.start = end;
        let mut rows = Vec::new();
        while start < end {
            let Some(line) = core.line_from_stable(start) else {
                break;
            };
            rows.push(SearchLine {
                epoch: self.epoch,
                stable: start,
                text: core.line_text(Line(line)),
                hidden: (0..grid.columns())
                    .any(|c| grid[Line(line)][Column(c)].flags.contains(Flags::HIDDEN)),
            });
            start += 1;
        }
        rows
    }
}

/// Compiled with the same case, regex and empty-match rules as the pane's own search.
pub struct HistoryPattern(Matcher);

impl HistoryPattern {
    /// Compile once for all the panes.
    ///
    /// # Errors
    /// Returns the pane's diagnostic for invalid regular expressions.
    pub fn new(query: &str, options: SearchOptions) -> Result<Self, SearchFailure> {
        Matcher::compile(query, options).map(Self)
    }

    /// Matching byte ranges within already displayed command or output text.
    /// Uses the same matcher as scrollback, including Unicode case folding.
    pub fn ranges<'a>(&'a self, text: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
        self.0.find_all(text).map(|(start, end)| start..end)
    }

    /// Keep just one copy of a matching row, even for a pattern like `.`.
    #[must_use]
    pub fn matches(&self, rows: Vec<SearchLine>) -> Vec<(SearchLine, usize)> {
        rows.into_iter()
            .filter_map(|row| {
                let count = self.0.find_all(&row.text).count();
                (count > 0).then_some((row, count))
            })
            .collect()
    }

    /// Give a little preceding context and the matching text, without revealing
    /// a concealed cell in a different pane.
    #[must_use]
    pub fn excerpt(&self, row: &SearchLine, index: usize) -> String {
        self.excerpt_with_match(row, index).0
    }

    /// The byte range is relative to the displayed excerpt, including a
    /// leading ellipsis. Concealed rows give no clue about match length.
    #[must_use]
    pub fn excerpt_with_match(
        &self,
        row: &SearchLine,
        index: usize,
    ) -> (String, Option<Range<usize>>) {
        if row.hidden {
            return ("•••".into(), None);
        }
        let Some((column, end)) = self.0.find_all(&row.text).nth(index) else {
            return (String::new(), None);
        };
        let start = row.text[..column]
            .char_indices()
            .rev()
            .nth(11)
            .map_or(0, |(at, _)| at);
        let mut display = if start == 0 {
            String::new()
        } else {
            "…".into()
        };
        let prefix = display.len();
        let mut chars = row.text[start..].chars();
        display.extend(chars.by_ref().take(160));
        let range = (prefix + column - start)..(prefix + end - start).min(display.len());
        if chars.next().is_some() {
            display.push('…');
        }
        (display, (!range.is_empty()).then_some(range))
    }

    /// Locate the exact occurrence again. Rotation can move it, while overwrites,
    /// erasure or eviction must never redirect a jump to an unrelated row.
    #[must_use]
    pub fn resolve(
        &self,
        core: &TerminalCore,
        row: &SearchLine,
        index: usize,
    ) -> Option<HistoryPosition> {
        if core.on_alternate_screen() || core.anchor_epoch != row.epoch {
            return None;
        }
        let line = core.line_from_stable(row.stable)?;
        if core.line_text(Line(line)) != row.text {
            return None;
        }
        let (column, end) = self.0.find_all(&row.text).nth(index)?;
        Some(HistoryPosition {
            line,
            column,
            length: end - column,
        })
    }
}
