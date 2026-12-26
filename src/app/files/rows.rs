//! A directory owns its entries. Counts, keyboard navigation and virtual rows
//! share a projection of their indices until a listing or view option changes.
use std::cell::RefCell;
use std::cmp::Reverse;
use std::ops::Index;
use std::rc::Rc;

use super::{DirEntry, FileSort, SortKey, compare_entries};

#[derive(Default)]
pub(super) struct RowCache(RefCell<Option<Projection>>);

struct Projection {
    sort: FileSort,
    filter: String,
    show_hidden: bool,
    order: Rc<[usize]>,
}

impl RowCache {
    pub(super) fn invalidate(&mut self) {
        *self.0.get_mut() = None;
    }

    pub(super) fn rows<'a>(
        &self,
        entries: &'a [DirEntry],
        sort: FileSort,
        filter: &str,
        show_hidden: bool,
    ) -> FileRows<'a> {
        let filter = filter.trim();
        if let Some(cached) = &*self.0.borrow()
            && cached.sort == sort
            && cached.filter == filter
            && cached.show_hidden == show_hidden
        {
            return FileRows {
                entries,
                order: cached.order.clone(),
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
            SortKey::Size | SortKey::Modified => {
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
            order: order.clone(),
        });
        FileRows { entries, order }
    }
}

pub(super) fn visible(name: &str, folded_filter: &str, show_hidden: bool) -> bool {
    (show_hidden || !name.starts_with('.'))
        && (folded_filter.is_empty() || name.to_lowercase().contains(folded_filter))
}

#[derive(Default)]
pub(crate) struct FileRows<'a> {
    entries: &'a [DirEntry],
    order: Rc<[usize]>,
}

impl<'a> FileRows<'a> {
    pub(crate) fn get(&self, index: usize) -> Option<&'a DirEntry> {
        self.order.get(index).map(|&row| &self.entries[row])
    }

    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = &'a DirEntry> + '_ {
        self.order.iter().map(|&row| &self.entries[row])
    }

    pub(crate) fn len(&self) -> usize {
        self.order.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    #[cfg(test)]
    pub(super) fn shares_order(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.order, &other.order)
    }
}

impl Index<usize> for FileRows<'_> {
    type Output = DirEntry;

    fn index(&self, index: usize) -> &DirEntry {
        &self.entries[self.order[index]]
    }
}
