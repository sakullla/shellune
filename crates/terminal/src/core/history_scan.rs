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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_anchor_tracks_the_same_occurrence_through_joins_and_splits() {
        for (text, query) in [
            ("ERRxxxxxERR", "ERR"),
            ("ERRxxxx中ERR", "ERR"),
            ("中e\u{301}xxxxx中e\u{301}", "\u{301}"),
        ] {
            let mut core = TerminalCore::new(8, 6, 20);
            core.feed(text.as_bytes());
            let second = |core: &TerminalCore| {
                core.search_history_positions(query, SearchOptions::literal())
                    .unwrap()[1]
            };
            let hit = second(&core);
            let anchor = core.anchor_search(hit.line, hit.column);
            for width in [20, 8, 7, 20] {
                core.resize(GridSize::new(width, 6));
                let expected = second(&core);
                assert_eq!(
                    core.search_position(anchor),
                    Some((expected.line, expected.column)),
                    "{text:?} at width {width}"
                );
            }
            core.feed(&b"\r\n".repeat(30));
            assert_eq!(core.search_position(anchor), None);
        }
    }

    #[test]
    fn excerpts_highlight_only_the_chosen_utf8_occurrence_within_the_display_limit() {
        let row = SearchLine {
            text: format!("{}成功 / 成功 {}", "进度".repeat(15), "长".repeat(180)),
            stable: 0,
            epoch: 0,
            hidden: false,
        };
        let pattern = HistoryPattern::new("成功", SearchOptions::literal()).unwrap();
        let (display, range) = pattern.excerpt_with_match(&row, 1);
        let range = range.unwrap();
        assert!(display.starts_with('…') && display.ends_with('…'));
        assert_eq!(&display[range.clone()], "成功");
        assert!(display[..range.start].contains("成功 / "));
        let long = HistoryPattern::new(&"长".repeat(180), SearchOptions::literal()).unwrap();
        let (display, range) = long.excerpt_with_match(&row, 0);
        assert_eq!(&display[range.unwrap()], "长".repeat(148));
        let hidden = SearchLine {
            hidden: true,
            ..row
        };
        assert_eq!(pattern.excerpt_with_match(&hidden, 1), ("•••".into(), None));
    }

    #[test]
    fn history_cursor_uses_pane_matching_and_rejects_reused_or_evicted_rows() {
        let mut core = TerminalCore::new(40, 6, 160);
        core.feed("a中文 AA a\r\n".as_bytes());
        core.feed(b"\x1b[8mhide a\x1b[0m\r\n");
        let pattern = HistoryPattern::new("a", SearchOptions::literal()).unwrap();
        let mut cursor = HistoryCursor::new(&core).unwrap();
        let rows = pattern.matches(cursor.read(&core));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].1, 4);
        assert_eq!(pattern.excerpt(&rows[1].0, 0), "•••");
        assert!(cursor.read(&core).is_empty());
        core.feed(&b"line\r\n".repeat(150));
        let found = pattern.resolve(&core, &rows[0].0, 2).unwrap();
        assert_eq!(
            core.search_history_positions("a", SearchOptions::literal())
                .unwrap()[2],
            found
        );
        core.feed(&b"line\r\n".repeat(20));
        assert!(pattern.resolve(&core, &rows[0].0, 0).is_none());
        let mut cursor = HistoryCursor::new(&core).unwrap();
        assert_eq!(cursor.read(&core).len(), 128);
        core.feed(b"\x1b[?1049h");
        assert!(cursor.read(&core).is_empty());
        assert!(HistoryCursor::new(&core).is_none());
    }
}
