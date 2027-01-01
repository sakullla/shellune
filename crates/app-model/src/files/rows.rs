//! A directory owns its entries. Counts, keyboard navigation and virtual rows
//! share a projection of their indices until a listing or view option changes.
use std::cell::RefCell;
use std::cmp::Reverse;
use std::ops::Index;
use std::rc::Rc;

use super::{DirEntry, FileSort, SortKey, compare_entries};

/// The name of the first, synthetic row that walks to the parent folder.
pub const PARENT_NAME: &str = "..";

#[derive(Default)]
pub(super) struct RowCache(RefCell<Option<Projection>>);

struct Projection {
    sort: FileSort,
    filter: String,
    show_hidden: bool,
    parent: bool,
    order: Rc<[usize]>,
}

impl RowCache {
    pub fn invalidate(&mut self) {
        *self.0.get_mut() = None;
    }

    pub fn rows<'a>(
        &self,
        entries: &'a [DirEntry],
        sort: FileSort,
        filter: &str,
        show_hidden: bool,
        parent: bool,
    ) -> FileRows<'a> {
        let filter = filter.trim();
        if let Some(cached) = &*self.0.borrow()
            && cached.sort == sort
            && cached.filter == filter
            && cached.show_hidden == show_hidden
            && cached.parent == parent
        {
            return FileRows {
                entries,
                order: cached.order.clone(),
                parent,
            };
        }

        let needle = filter.to_lowercase();
        let mut indices: Vec<_> = (0..entries.len())
            .filter(|&index| visible(entries[index].name(), &needle, show_hidden))
            .collect();
        // DirectoryListing already supplies the stable name tie-breaker,
        // including exact-case ordering for names that fold to the same key.
        match sort.key {
            SortKey::Name if sort.descending => {
                indices.sort_by_cached_key(|&index| {
                    let entry = &entries[index];
                    (!entry.is_directory(), Reverse(entry.name().to_lowercase()))
                });
            }
            SortKey::Name => {}
            SortKey::Permissions
            | SortKey::Owner
            | SortKey::Group
            | SortKey::Size
            | SortKey::Modified => {
                indices.sort_by(|&left, &right| {
                    compare_entries(&entries[left], &entries[right], sort)
                });
            }
        }
        let order = Rc::<[usize]>::from(indices);
        *self.0.borrow_mut() = Some(Projection {
            sort,
            filter: filter.to_owned(),
            show_hidden,
            parent,
            order: order.clone(),
        });
        FileRows {
            entries,
            order,
            parent,
        }
    }
}

pub fn visible(name: &str, folded_filter: &str, show_hidden: bool) -> bool {
    (show_hidden || !name.starts_with('.'))
        && (folded_filter.is_empty() || name.to_lowercase().contains(folded_filter))
}

/// One row of the listing the view draws: the synthetic parent on top, then the
/// entries the projection keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileRow<'a> {
    /// The first row, walking one folder up.
    Parent,
    /// One entry the directory really reported.
    Entry(&'a DirEntry),
}

impl<'a> FileRow<'a> {
    /// The name shown on the row.
    #[must_use]
    pub fn name(self) -> &'a str {
        match self {
            Self::Parent => PARENT_NAME,
            Self::Entry(entry) => entry.name(),
        }
    }

    /// Whether this is the synthetic parent row rather than a listed entry.
    #[must_use]
    pub const fn is_parent(self) -> bool {
        matches!(self, Self::Parent)
    }

    /// The reported entry, when the row is not the synthetic parent.
    #[must_use]
    pub const fn entry(self) -> Option<&'a DirEntry> {
        match self {
            Self::Parent => None,
            Self::Entry(entry) => Some(entry),
        }
    }

    /// Whether activating the row opens a folder.
    #[must_use]
    pub fn is_directory(self) -> bool {
        match self {
            Self::Parent => true,
            Self::Entry(entry) => entry.is_directory(),
        }
    }
}

#[derive(Default)]
pub struct FileRows<'a> {
    entries: &'a [DirEntry],
    order: Rc<[usize]>,
    parent: bool,
}

impl<'a> FileRows<'a> {
    /// One listed entry by its entry index (the synthetic parent is not counted).
    pub fn get(&self, index: usize) -> Option<&'a DirEntry> {
        self.order.get(index).map(|&row| &self.entries[row])
    }

    /// Every listed entry, in view order, without the synthetic parent row.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &'a DirEntry> + '_ {
        self.order.iter().map(|&row| &self.entries[row])
    }

    /// How many listed entries are shown (the synthetic parent is not counted).
    pub fn len(&self) -> usize {
        self.order.len()
    }

    /// Whether no listed entry is shown.
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// Whether the synthetic parent row is drawn above the entries.
    #[must_use]
    pub const fn has_parent(&self) -> bool {
        self.parent
    }

    /// How many synthetic rows precede the first listed entry.
    #[must_use]
    pub const fn parent_count(&self) -> usize {
        self.parent as usize
    }

    /// How many rows the view draws, including the synthetic parent row.
    #[must_use]
    pub fn row_count(&self) -> usize {
        self.order.len() + self.parent_count()
    }

    /// One drawn row, counting the synthetic parent at index 0 when present.
    #[must_use]
    pub fn row(&self, index: usize) -> Option<FileRow<'a>> {
        if self.parent && index == 0 {
            return Some(FileRow::Parent);
        }
        let entry_index = index.checked_sub(self.parent_count())?;
        self.order
            .get(entry_index)
            .map(|&row| FileRow::Entry(&self.entries[row]))
    }

    /// The drawn row index (including the synthetic parent, when present) of the entry
    /// called `name`. View code passes this index to its scroll and selection helpers.
    #[must_use]
    pub fn row_index_of(&self, name: &str) -> Option<usize> {
        (0..self.row_count()).find(|&index| self.row(index).is_some_and(|row| row.name() == name))
    }
}

impl Index<usize> for FileRows<'_> {
    type Output = DirEntry;

    fn index(&self, index: usize) -> &DirEntry {
        &self.entries[self.order[index]]
    }
}
