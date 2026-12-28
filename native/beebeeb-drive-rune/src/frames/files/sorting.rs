//! The order of the rows: the folder's sort, a click on a column header, and the order itself
//! (DW-0403, DW-0404). A protected folder keeps the order its owner gives it.

use super::{Sort, SortBy, long_list};
use crate::State;
use crate::source::DriveItem;

impl State {
    /// Change this folder's sort and put the rows in that order.
    pub fn set_sort(&mut self, sort: Sort) {
        // A protected folder keeps its owner's order: no choice of the Sort menu applies there.
        if self.in_protected_folder() {
            return;
        }
        self.actions.sort = sort;
        // The order of the rows is the window's; the source hears of it only with a session.
        if !self.session_ended() {
            self.actions.source.set_sort(self.listing.folder.id.as_deref(), sort);
        }
        self.forget_undo();
        self.apply_sort();
    }

    /// A click on a column header: sort by it; a second click reverses the order (DW-0404).
    pub fn sort_by_column(&mut self, by: SortBy) {
        let sort = self.actions.sort;
        self.set_sort(if sort.by == by {
            Sort {
                reversed: !sort.reversed,
                ..sort
            }
        } else {
            Sort {
                by,
                reversed: false,
                ..sort
            }
        });
    }

    /// Put the rows in the folder's order; what was selected stays selected. Backups stays the
    /// first row whatever the sort (DW-0404).
    pub fn apply_sort(&mut self) {
        // A protected folder stays in the order its owner gives it (devices, then services; the
        // years newest first: DW-0422, DW-0424).
        if self.in_protected_folder() {
            return;
        }
        let sort = self.actions.sort;
        // A folder opened again, one row renamed: the rows mostly stand so already.
        let Some(order) = order_of(sort, &self.listing.items) else {
            return;
        };
        // Where each row stands now, by where it stood.
        let mut now = vec![0; order.len()];
        for (row, &before) in order.iter().enumerate() {
            now[before] = row;
        }
        self.listing.items = moved(std::mem::take(&mut self.listing.items), &order);
        let row_of = |before: usize| now.get(before).copied();
        self.selected = self.selected.and_then(row_of);
        self.actions.anchor = self.actions.anchor.and_then(row_of);
        self.actions.selection = self.actions.selection.iter().filter_map(|&before| row_of(before)).collect();
    }
}

/// For each place, the row of `items` that stands there under `sort`. `None`: they stand so already.
fn order_of(sort: Sort, items: &[DriveItem]) -> Option<Vec<usize>> {
    if items.is_sorted_by(|a, b| compare(sort, a, b).is_le()) {
        return None;
    }
    // One key per name, not two per comparison.
    let keys: Vec<String> = match sort.by {
        SortBy::Name => items.iter().map(|item| long_list::sort_key(&item.name)).collect(),
        _ => Vec::new(),
    };
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| {
        compare_by(sort, &items[a], &items[b], || match (keys.get(a), keys.get(b)) {
            (Some(a), Some(b)) => a.cmp(b),
            _ => long_list::compare_names(&items[a].name, &items[b].name),
        })
    });
    Some(order)
}

/// `items`, moved into `order`.
fn moved(items: Vec<DriveItem>, order: &[usize]) -> Vec<DriveItem> {
    let mut items: Vec<Option<DriveItem>> = items.into_iter().map(Some).collect();
    order.iter().filter_map(|&before| items[before].take()).collect()
}

/// `items` in the order of `sort`. For a worker: a folder of tens of thousands takes several frames.
pub(super) fn in_order(sort: Sort, items: Vec<DriveItem>) -> Vec<DriveItem> {
    match order_of(sort, &items) {
        Some(order) => moved(items, &order),
        None => items,
    }
}

/// Which of two rows comes first in a folder of this sort ([`State::apply_sort`]). A row that the read after a check
/// brings in stands where this puts it (`reread.rs`).
pub(super) fn compare(sort: Sort, a: &DriveItem, b: &DriveItem) -> std::cmp::Ordering {
    compare_by(sort, a, b, || long_list::compare_names(&a.name, &b.name))
}

/// [`compare`], with the order of the two names from `names`: asked only where it decides.
fn compare_by(
    sort: Sort,
    a: &DriveItem,
    b: &DriveItem,
    names: impl Fn() -> std::cmp::Ordering,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    fn kind(item: &DriveItem) -> impl Iterator<Item = char> + '_ {
        let ext = item.name.rsplit_once('.').map_or("", |(_, ext)| ext);
        ext.chars().flat_map(char::to_lowercase)
    }
    let pinned = b.is_protected.cmp(&a.is_protected);
    let folders = if sort.folders_first {
        b.is_folder.cmp(&a.is_folder)
    } else {
        Ordering::Equal
    };
    let by = || {
        let by = match sort.by {
            SortBy::Name => names(),
            // Newest first, largest first: the board's first Order choice for these.
            SortBy::DateChanged => b.modified_at.cmp(&a.modified_at),
            SortBy::Size => b.size.unwrap_or(0).cmp(&a.size.unwrap_or(0)),
            SortBy::Type => kind(a).cmp(kind(b)),
        };
        if sort.reversed { by.reverse() } else { by }
    };
    pinned.then(folders).then_with(by).then_with(&names)
}
