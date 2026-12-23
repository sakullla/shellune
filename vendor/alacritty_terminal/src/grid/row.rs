//! Defines the Row type which makes up lines in the grid.

use std::cmp::{max, min};
use std::iter::{self, Chain, RepeatN};
use std::ops::{Index, IndexMut, Range};
use std::{ptr, slice};

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::grid::GridCell;
use crate::index::Column;
use crate::term::cell::ResetDiscriminant;

/// A row in the grid.
#[derive(Default, Clone, Debug)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Row<T> {
    inner: Vec<T>,

    /// Maximum number of occupied entries.
    ///
    /// This is the upper bound on the number of elements in the row, which have been modified
    /// since the last reset. All cells after this point are guaranteed to be equal.
    pub(crate) occ: usize,

    /// Cells left off the end of `inner`, each equal to the last cell it keeps.
    ///
    /// Only rows in the scrollback are kept short this way, see [`Row::compact`]. Reading a cell
    /// gives the same answer either way; anything that writes to the row fills it up first.
    #[cfg_attr(feature = "serde", serde(default))]
    missing: u32,

    /// Whether the cells from `occ` on are known to be equal, as they are after a reset. Reflow
    /// moves cells without keeping `occ` exact, so rows it built have to be compared in full.
    #[cfg_attr(feature = "serde", serde(default))]
    uniform_tail: bool,
}

impl<T: PartialEq> PartialEq for Row<T> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len()
            && (0..self.len()).all(|i| self[Column(i)] == other[Column(i)])
    }
}

#[cfg(debug_assertions)]
thread_local! {
    static FULL_ROWS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `action` with scrollback rows that keep all their cells in memory, as they did before rows
/// were made compact. Only for tests that compare the two; it is not part of a release build.
#[cfg(debug_assertions)]
pub fn with_full_rows<R>(action: impl FnOnce() -> R) -> R {
    let before = FULL_ROWS.replace(true);
    let result = action();
    FULL_ROWS.set(before);
    result
}

/// Whether [`with_full_rows`] is in force.
#[inline]
fn keeps_full_rows() -> bool {
    #[cfg(debug_assertions)]
    return FULL_ROWS.get();
    #[cfg(not(debug_assertions))]
    false
}

impl<T: Clone> Row<T> {
    /// Give a compact row all its cells again.
    #[inline]
    pub(super) fn fill(&mut self) {
        if self.missing != 0 {
            self.fill_missing();
        }
    }

    #[cold]
    fn fill_missing(&mut self) {
        let columns = self.len();
        if let Some(last) = self.inner.last().cloned() {
            self.inner.reserve_exact(self.missing as usize);
            self.inner.resize(columns, last);
        }
        self.missing = 0;
    }
}

impl<T: Clone + Default + PartialEq> Row<T> {
    /// Create a blank row that takes no room for its cells until it is written to.
    pub(super) fn blank(columns: usize) -> Row<T> {
        debug_assert!(columns >= 1);

        if keeps_full_rows() {
            return Row::new(columns);
        }

        Row {
            inner: vec![T::default()],
            occ: 0,
            missing: (columns - 1) as u32,
            uniform_tail: true,
        }
    }

    /// How many cells a compact version of this full row keeps, `None` if it is not worth making.
    #[inline]
    fn compact_len(&self) -> Option<usize>
    where
        T: GridCell,
    {
        if keeps_full_rows() {
            return None;
        }

        let len = self.inner.len();
        let last = self.inner.last()?;

        // After a reset only the cells before `occ` can differ from the last one.
        let compared = if self.uniform_tail { min(self.occ, len - 1) } else { len - 1 };
        debug_assert!(self.inner[compared..].iter().all(|cell| cell == last));
        let kept = compared - last.count_at_end(&self.inner[..compared]) + 1;

        (kept + len / 8 < len).then_some(kept)
    }

    /// Create a row of `cells` followed by blank ones, without taking memory for those.
    pub(super) fn padded(mut cells: Vec<T>, columns: usize) -> Row<T> {
        let occ = cells.len();
        if occ < columns {
            let kept = if keeps_full_rows() { columns } else { occ + 1 };
            cells.resize_with(kept, T::default);
        }
        let missing = columns.saturating_sub(cells.len()) as u32;
        Row { inner: cells, occ, missing, uniform_tail: true }
    }

    /// Keep only one of the equal cells at the end of the row.
    ///
    /// `occ` and the content of every cell stay what they were.
    pub(super) fn compact(&mut self)
    where
        T: GridCell,
    {
        if self.missing != 0 {
            return;
        }

        if let Some(kept) = self.compact_len() {
            self.missing = (self.inner.len() - kept) as u32;
            self.inner.truncate(kept);
            let mut short = Vec::with_capacity(kept);
            short.append(&mut self.inner);
            self.inner = short;
        }
    }

    /// Compact `self`, a row that just left the screen, and reset `line`, the one that comes in.
    ///
    /// The result is that of [`Row::compact`] and [`Row::reset`]. In a scrollback that is full,
    /// `line` is its oldest row and compact, so the two swap the memory for their cells instead of
    /// allocating it for every line of output.
    #[inline]
    pub(super) fn compact_into<D>(&mut self, line: &mut Row<T>, template: &T)
    where
        T: ResetDiscriminant<D> + GridCell,
        D: PartialEq,
    {
        // With a uniform tail a reset leaves every cell blank, whatever was in the row.
        let kept = match self.missing == 0 && line.missing != 0 && line.uniform_tail {
            true => self.compact_len(),
            false => None,
        };
        let Some(kept) = kept else {
            self.compact();
            line.reset(template);
            return;
        };

        let len = self.inner.len();
        debug_assert_eq!(len, line.len());

        let mut short = std::mem::take(&mut line.inner);
        short.clear();
        if short.capacity() < kept || short.capacity() > kept + kept / 4 + 8 {
            short = Vec::with_capacity(kept);
        }

        // Made anew for every cell, which takes less time than cloning one.
        let blank = || {
            let mut cell = T::default();
            cell.reset(template);
            cell
        };
        let last = self.inner[len - 1].clone();
        let blank_tail = last == blank();
        short.extend(self.inner[..kept - 1].iter_mut().map(|c| std::mem::replace(c, blank())));
        short.push(last);
        if !blank_tail {
            self.inner[kept - 1..].fill_with(blank);
        }

        line.inner = std::mem::replace(&mut self.inner, short);
        line.missing = 0;
        line.occ = 0;
        self.missing = (len - kept) as u32;
    }
}

impl<T: Default> Row<T> {
    /// Create a new terminal row.
    ///
    /// Ideally the `template` should be `Copy` in all performance sensitive scenarios.
    pub fn new(columns: usize) -> Row<T> {
        debug_assert!(columns >= 1);

        let mut inner: Vec<T> = Vec::with_capacity(columns);

        // This is a slightly optimized version of `std::vec::Vec::resize`.
        unsafe {
            let mut ptr = inner.as_mut_ptr();

            for _ in 1..columns {
                ptr::write(ptr, T::default());
                ptr = ptr.offset(1);
            }
            ptr::write(ptr, T::default());

            inner.set_len(columns);
        }

        Row { inner, occ: 0, missing: 0, uniform_tail: true }
    }

    /// Increase the number of columns in the row.
    #[inline]
    pub fn grow(&mut self, columns: usize)
    where
        T: Clone + PartialEq,
    {
        let len = self.len();
        if len >= columns {
            return;
        }

        let blank_end = self.inner.last().is_none_or(|last| *last == T::default());
        if self.missing != 0 && blank_end {
            self.missing += (columns - len) as u32;
            return;
        }

        self.fill();
        self.uniform_tail &= blank_end || self.occ >= len;
        self.inner.resize_with(columns, T::default);
    }

    /// Reduce the number of columns in the row.
    ///
    /// This will return all non-empty cells that were removed.
    pub fn shrink(&mut self, columns: usize) -> Option<Vec<T>>
    where
        T: GridCell + Clone,
    {
        if self.len() <= columns {
            return None;
        }

        // Empty cells that were left off are not returned, so they need not be there.
        if self.missing != 0 && self.inner.last().is_some_and(GridCell::is_empty) {
            self.missing = columns.saturating_sub(self.inner.len()) as u32;
            if self.inner.len() <= columns {
                self.occ = min(self.occ, columns);
                return None;
            }
        }

        self.fill();

        // Split off cells for a new row.
        let mut new_row = self.inner.split_off(columns);
        let index = new_row.iter().rposition(|c| !c.is_empty()).map_or(0, |i| i + 1);
        new_row.truncate(index);

        self.occ = min(self.occ, columns);

        if new_row.is_empty() { None } else { Some(new_row) }
    }

    /// Reset all cells in the row to the `template` cell.
    #[inline]
    pub fn reset<D>(&mut self, template: &T)
    where
        T: ResetDiscriminant<D> + GridCell + Clone,
        D: PartialEq,
    {
        debug_assert!(!self.inner.is_empty());

        self.fill();

        // Mark all cells as dirty if template cell changed.
        let len = self.inner.len();
        if self.inner[len - 1].discriminant() != template.discriminant() {
            self.occ = len;
        }

        // Reset every dirty cell in the row.
        for item in &mut self.inner[0..self.occ] {
            item.reset(template);
        }

        // Cells that were not reset are only known to be equal if they were before.
        self.uniform_tail |= self.occ == len;
        self.occ = 0;
    }
}

#[allow(clippy::len_without_is_empty)]
impl<T> Row<T> {
    /// All cells, to change them.
    ///
    /// There is no shared slice of a row, because a compact one does not have all its cells in
    /// memory; index it or iterate over it to read it.
    #[inline]
    pub fn cells_mut(&mut self) -> &mut [T]
    where
        T: Clone,
    {
        self.fill();
        self.occ = self.inner.len();
        &mut self.inner
    }

    /// The cells in `range`, to change them.
    #[inline]
    pub fn range_mut(&mut self, range: Range<Column>) -> &mut [T]
    where
        T: Clone,
    {
        self.fill();
        self.occ = max(self.occ, *range.end);
        &mut self.inner[range.start.0..range.end.0]
    }

    #[inline]
    pub fn from_vec(vec: Vec<T>, occ: usize) -> Row<T> {
        Row { inner: vec, occ, missing: 0, uniform_tail: false }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.inner.len() + self.missing as usize
    }

    /// Number of cells the row takes memory for.
    pub fn allocated_cells(&self) -> usize {
        self.inner.capacity()
    }

    #[inline]
    pub fn last(&self) -> Option<&T> {
        self.inner.last()
    }

    #[inline]
    pub fn last_mut(&mut self) -> Option<&mut T>
    where
        T: Clone,
    {
        self.fill();
        self.occ = self.inner.len();
        self.inner.last_mut()
    }

    #[inline]
    pub fn append(&mut self, vec: &mut Vec<T>)
    where
        T: GridCell + Clone,
    {
        self.fill();
        self.uniform_tail = false;
        self.occ += vec.len();
        self.inner.append(vec);
    }

    #[inline]
    pub fn append_front(&mut self, mut vec: Vec<T>) {
        self.occ += vec.len();

        vec.append(&mut self.inner);
        self.inner = vec;
    }

    /// Check if all cells in the row are empty.
    #[inline]
    pub fn is_clear(&self) -> bool
    where
        T: GridCell,
    {
        self.inner.iter().all(GridCell::is_empty)
    }

    #[inline]
    pub fn front_split_off(&mut self, at: usize) -> Vec<T>
    where
        T: Clone,
    {
        // Leave at least the last cell in memory for the missing ones to refer to.
        if at >= self.inner.len() && self.missing != 0 {
            let missing = at + 1 - self.inner.len();
            if let Some(last) = self.inner.last().cloned() {
                self.inner.resize(self.inner.len() + min(missing, self.missing as usize), last);
            }
            self.missing = self.missing.saturating_sub(missing as u32);
        }
        self.uniform_tail = false;
        self.occ = self.occ.saturating_sub(at);

        let mut split = self.inner.split_off(at);
        std::mem::swap(&mut split, &mut self.inner);
        split
    }
}

impl<'a, T> IntoIterator for &'a Row<T> {
    type IntoIter = Chain<slice::Iter<'a, T>, RepeatN<&'a T>>;
    type Item = &'a T;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        // A row always has a cell, so the slice is not empty when cells are missing.
        let missing = self.inner.last().map(|last| iter::repeat_n(last, self.missing as usize));
        self.inner.iter().chain(missing.expect("a row has at least one cell"))
    }
}

impl<T> Index<Column> for Row<T> {
    type Output = T;

    #[inline]
    fn index(&self, index: Column) -> &T {
        match (self.inner.get(index.0), self.inner.last()) {
            (Some(cell), _) => cell,
            // A cell that a compact row left off is equal to the last one it kept.
            (None, Some(last)) if index.0 < self.len() => last,
            _ => panic!("column {index} is outside of the row"),
        }
    }
}

impl<T: Clone> IndexMut<Column> for Row<T> {
    #[inline]
    fn index_mut(&mut self, index: Column) -> &mut T {
        self.fill();
        self.occ = max(self.occ, *index + 1);
        &mut self.inner[index.0]
    }
}
