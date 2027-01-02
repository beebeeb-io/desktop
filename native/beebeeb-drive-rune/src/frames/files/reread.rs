//! The folder the Files window shows, read again after the engine finished a check (`shell::host`,
//! `read_again_after_a_check`), and merged into the view. What arrived (synced from this PC's folder, or from another
//! device), was renamed or left shows without a click, as in a file manager; nothing else of the view moves:
//! - the selection, the focused row (the keyboard's, which the details panel shows) and where a Shift range starts
//!   stay with their items, by id; an item that left goes from them;
//! - a row that is still there keeps its place, with what the read says of it now (a new name, size or date does not
//!   move it until the folder is sorted again, as in File Explorer); a new row stands where the folder's sort puts it
//!   (`sorting::compare`); a protected folder shows its owner's order, as read. The Files list has no filter to keep;
//! - scrolled down the list, the first row in view stays where it is on screen when rows land or leave above it.
//!
//! While something is open over the rows (a name being typed in a row, a menu, a drag, a dialog) the read waits
//! ([`State::reread_waits`]) and runs once it closed.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use crate::source::{DriveItem, Listing, SourceError};
use crate::ui::file_list::ROW_H;
use crate::State;

/// The space above the list's first row inside its scroll viewport (`list::rows`: `.py(4.0)`).
pub(super) const LIST_TOP: f32 = 4.0;

/// How far down the Files list is scrolled, in points, as its viewport last said (`list::rows`, `on_scroll_offset`),
/// and how high that viewport is.
/// A viewport says it while a frame draws, which cannot change the state: it is kept beside it.
#[derive(Clone, Default)]
pub struct ListScroll(Arc<(AtomicU32, AtomicU32)>);

impl ListScroll {
    pub fn set(&self, y: f32) {
        self.0.0.store(y.to_bits(), Ordering::Relaxed);
    }

    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.0.load(Ordering::Relaxed))
    }

    pub fn set_height(&self, h: f32) {
        self.0.1.store(h.to_bits(), Ordering::Relaxed);
    }

    /// 0: no list was drawn yet.
    pub fn height(&self) -> f32 {
        f32::from_bits(self.0.1.load(Ordering::Relaxed))
    }
}

impl State {
    /// How far down the list stands: where an open is still to put it, else what its viewport last said.
    pub(super) fn list_place(&self) -> f32 {
        self.folder_reads.place.unwrap_or_else(|| self.actions.list_scroll.get())
    }

    /// Something is open over the rows that a read would move under it: a name typed in a row (its field stands on a
    /// row), a menu (opened for these rows), files dragged over the list (the row under them), a dialog of the Files
    /// window or of the shell, the message of a protected folder. The read of a finished check waits until it closed.
    pub(crate) fn reread_waits(&self) -> bool {
        let actions = &self.actions;
        actions.rename.is_some()
            || actions.menu.is_some()
            || actions.upload_menu.is_some()
            || actions.drop_hover.is_some()
            || actions.dialog.is_some()
            || actions.protected.alert.is_some()
            || self.shell.app.dialog().is_some()
    }

    /// Takes the folder shown, read again, into the view (the module's rules). Returns how far down the list is to be
    /// scrolled so the rows in view stay where they were on screen; `None`: as it is.
    ///
    /// A read whose worker died: an open or a gate shows the error with Try again, never an empty folder; a re-read
    /// keeps the rows it has. `true`: the window changed.
    pub(crate) fn lose_read(&mut self) -> bool {
        match self.folder_reads.lost.take() {
            Some(ReadFor::Open | ReadFor::Gate) => {
                self.list_error = Some(SourceError::Unreadable);
                self.selected = None;
                true
            }
            _ => false,
        }
    }

    /// What the window holds of the folder shown when its read failed (`read`: what the reader gave): the same folder
    /// with no rows, so Try again and the next check read THAT folder and not the top of Files. Data that is not this
    /// account's leaves nothing, no name of a folder either.
    pub(super) fn unread_listing(&self, read: Listing, error: SourceError) -> Listing {
        if error == SourceError::NotThisAccounts {
            return read;
        }
        Listing {
            folder: self.listing.folder.clone(),
            path: self.listing.path.clone(),
            items: Vec::new(),
        }
    }

    /// A read that failed: a list with rows keeps them when the data could not be read for a moment (the next check
    /// reads again); a folder that is gone, or data that is not this account's, shows what navigation shows, and
    /// nothing of the rows stays.
    ///
    /// Whether the window shows something else for it, and the scroll that keeps the rows in view in place. A read that
    /// says what is shown already changes nothing (win/094: each check that found nothing drew the whole window).
    pub(crate) fn take_reread(&mut self, read: Listing, error: Option<SourceError>) -> (bool, Option<f32>) {
        if let Some(error) = error {
            if error == SourceError::Unreadable && self.list_error.is_none() && !self.listing.items.is_empty() {
                return (false, None);
            }
            let shown = self.unread_listing(read, error);
            let same = self.list_error == Some(error)
                && self.listing == shown
                && self.selected.is_none()
                && self.actions.selection.is_empty();
            self.listing = shown;
            self.list_error = Some(error);
            self.selected = None;
            self.actions.selection.clear();
            self.actions.anchor = None;
            return (!same, None);
        }
        // A protected folder keeps the order its owner gives it (`sorting.rs`): as read.
        let owners_order = self
            .actions
            .source
            .protection(read.folder.id.as_deref(), None)
            .is_some();
        // What most checks find: the same rows, in the places they had. The selection and the rows in view stand as they
        // are; only an item still waiting to be shown (`reveal`) can be found now.
        if self.list_error.is_none()
            && self.listing.folder == read.folder
            && self.listing.path == read.path
            && (self.listing.items == read.items || !owners_order && same_rows(&self.listing.items, &read.items))
        {
            let waited = self.actions.reveal.is_some();
            let scroll = self.apply_reveal();
            return (waited && self.actions.reveal.is_none(), scroll);
        }
        let id_of = |s: &State, row: usize| s.listing.items.get(row).map(|item| item.id.clone());
        let focus = self.selected.and_then(|row| id_of(self, row));
        let anchor = self.actions.anchor.and_then(|row| id_of(self, row));
        let chosen: Vec<String> = self
            .actions
            .selection
            .iter()
            .filter_map(|&row| id_of(self, row))
            .collect();
        // The first row in view (list view, scrolled off its top), or the first after it that is still there: its row
        // before the read, and its item.
        let scrolled = self.list_place();
        let held = if scrolled > 0.0 && !crate::frames::global::grid::on(self) {
            let first = ((scrolled - LIST_TOP).max(0.0) / ROW_H) as usize;
            let kept: HashSet<&str> = read.items.iter().map(|item| item.id.as_str()).collect();
            (first..self.listing.items.len())
                .find(|&row| kept.contains(self.listing.items[row].id.as_str()))
                .map(|row| (row, self.listing.items[row].id.clone()))
        } else {
            None
        };
        let Listing { folder, path, items } = read;
        let items = if owners_order {
            items
        } else {
            let shown: HashSet<&str> = self.listing.items.iter().map(|item| item.id.as_str()).collect();
            let (still, new): (Vec<_>, Vec<_>) = items.into_iter().partition(|item| shown.contains(item.id.as_str()));
            let mut now: HashMap<String, _> = still.into_iter().map(|item| (item.id.clone(), item)).collect();
            let mut kept = self
                .listing
                .items
                .iter()
                .filter_map(|row| now.remove(&row.id))
                .collect::<Vec<_>>()
                .into_iter()
                .peekable();
            // The new rows in the folder's sort, each before the first row still there that comes after it: one pass,
            // however many arrived (the first sync brings every row at once).
            let sort = self.actions.sort;
            let mut new = new;
            new.sort_by(|a, b| super::sorting::compare(sort, a, b));
            let mut rows = Vec::with_capacity(kept.len() + new.len());
            for item in new {
                while let Some(row) =
                    kept.next_if(|row| super::sorting::compare(sort, row, &item) != std::cmp::Ordering::Greater)
                {
                    rows.push(row);
                }
                rows.push(item);
            }
            rows.extend(kept);
            rows
        };
        self.listing = Listing { folder, path, items };
        self.list_error = None;
        let shown = self.listing.folder.id.clone();
        self.actions.source.folder_read_again(shown.as_deref());
        // Each id's row, read once: with every row of a large folder chosen, a search per id would stop the window.
        let row_of: HashMap<&str, usize> = self
            .listing
            .items
            .iter()
            .enumerate()
            .map(|(row, item)| (item.id.as_str(), row))
            .collect();
        let row = |id: &String| row_of.get(id.as_str()).copied();
        let selected = focus.as_ref().and_then(row);
        let anchor = anchor.as_ref().and_then(row);
        let selection = chosen.iter().filter_map(row).collect();
        let held = held.map(|(before, id)| (before, row(&id)));
        self.selected = selected;
        self.actions.anchor = anchor;
        self.actions.selection = selection;
        if let Some(y) = self.apply_reveal() {
            return (true, Some(y));
        }
        let scroll = held.and_then(|(before, now)| {
            let now = now?;
            (now != before).then(|| (scrolled + (now as f32 - before as f32) * ROW_H).max(0.0))
        });
        (true, scroll)
    }
}

/// Whether a read holds the rows shown, each as it is, whatever the order of the two.
fn same_rows(shown: &[DriveItem], read: &[DriveItem]) -> bool {
    if shown.len() != read.len() {
        return false;
    }
    let read: HashMap<&str, &DriveItem> = read.iter().map(|item| (item.id.as_str(), item)).collect();
    shown.iter().all(|row| read.get(row.id.as_str()).is_some_and(|now| *now == row))
}

/// Reads a folder (`None`: the root) as the window holds it (`shell::state::load`). It may take long on a large
/// account: the running app calls it on a worker, never on the window's thread.
pub type FolderReader = Arc<dyn Fn(Option<&str>) -> (Listing, Option<SourceError>) + Send + Sync>;

/// Why a folder read was asked for, which says how its answer is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadFor {
    /// The folder shown, read again after a check: merged by id ([`State::take_reread`]).
    Reread,
    /// Another folder opened (Open, Forward, Back, a path's folder): it replaces the rows.
    Open,
    /// The root, read after the session gate opened.
    Gate,
}

/// A folder read on a worker, stamped with the folder and the account that asked for it.
pub struct PendingRead {
    pub(crate) folder: Option<String>,
    pub(crate) account: Option<String>,
    pub(crate) kind: ReadFor,
    answer: std::sync::mpsc::Receiver<(Listing, Option<SourceError>)>,
    /// When the read was asked for (the press), for `files: folder shown`.
    pub(crate) asked_at: std::time::Instant,
    /// How long the worker's read took, in ms; set just before the answer is sent.
    pub(crate) read_ms: Arc<std::sync::atomic::AtomicU64>,
}

impl PendingRead {
    /// The line of an open whose rows showed with the press, as the shell says it of the others (`take_folder_read`):
    /// milliseconds and a count only.
    pub(crate) fn log_shown(&self, rows: usize, read: bool) {
        let from = if read { "local" } else { "none" };
        let complete_ms = self.read_ms.load(Ordering::Relaxed);
        let first_rows_ms = self.asked_at.elapsed().as_millis() as u64;
        tracing::info!(rows, from, first_rows_ms, complete_ms, "files: folder shown");
    }
}

/// How long the press of a folder waits for its rows before skeleton rows stand in for them.
pub(super) const SOON: std::time::Duration = std::time::Duration::from_millis(12);

/// The folders read earlier in this session, last 32 (their last rows show at once when one opens again).
pub const CACHE_FOLDERS: usize = 32;
/// How many rows those folders hold together, at most (some tens of megabytes); the folder left last always stays.
const CACHE_ROWS: usize = 60_000;

/// A per-session cache of folder listings, kept for one account; the oldest goes first.
#[derive(Default)]
pub struct ListingCache {
    account: Option<String>,
    /// Oldest first.
    folders: Vec<Listing>,
}

impl ListingCache {
    /// The rows of a folder left earlier, taken out: they are the window's now, and come back when it is left again.
    pub(crate) fn take(&mut self, account: Option<&str>, folder: Option<&str>) -> Option<Listing> {
        if self.account.as_deref() != account {
            return None;
        }
        let at = self.folders.iter().position(|l| l.folder.id.as_deref() == folder)?;
        Some(self.folders.remove(at))
    }

    #[cfg(test)]
    pub(crate) fn get(&self, account: Option<&str>, folder: Option<&str>) -> Option<Listing> {
        if self.account.as_deref() != account {
            return None;
        }
        self.folders.iter().find(|l| l.folder.id.as_deref() == folder).cloned()
    }

    pub(crate) fn put(&mut self, account: Option<&str>, listing: Listing) {
        if self.account.as_deref() != account {
            self.folders.clear();
            self.account = account.map(str::to_owned);
        }
        self.folders.retain(|l| l.folder.id != listing.folder.id);
        self.folders.push(listing);
        let mut rows: usize = self.folders.iter().map(|l| l.items.len()).sum();
        while self.folders.len() > CACHE_FOLDERS || (rows > CACHE_ROWS && self.folders.len() > 1) {
            rows -= self.folders.remove(0).items.len();
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.folders.len()
    }
}

/// An open that is out: the route shows from the press. `cached`: the folder's last rows are shown already, and the
/// read merges into them; otherwise the list is skeleton rows until the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opening {
    pub cached: bool,
    /// How many items the folder pressed holds, when its row said (the skeleton draws that many, dm-173).
    pub known: Option<usize>,
}

/// Wakes the window (the engine's `wake_host`): called by a worker after it sent its answer.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// The folder shown when the screen locked ([`FolderReads::back_to`]).
pub(crate) struct BackTo {
    /// Whose folder it is: another account never gets it.
    pub account: Option<String>,
    pub folder: String,
    /// How far down its list stood.
    pub place: f32,
}

/// The Files window's folder reads on a worker (task 050): while one is out the rows shown stay (no flash); ONE read
/// is out at a time, and a newer open replaces the one before (its answer is dropped). `reader: None` (a scene, a
/// test, a `--db` window): every read is made at once on the caller's thread, as before.
#[derive(Default)]
pub struct FolderReads {
    pub(crate) reader: Option<FolderReader>,
    pub(crate) pending: Option<PendingRead>,
    /// Called by the worker once it sent its answer, so the window takes it without another event.
    pub(crate) waker: Option<Waker>,
    /// The open that is out, if any (`State::show_folder`).
    pub(crate) opening: Option<Opening>,
    /// The folders read in this session; dropped with the session (`drop_pending`).
    pub(crate) cache: ListingCache,
    /// How far down each folder left was scrolled, for Back and Forward; dropped with the session.
    pub(crate) places: HashMap<Option<String>, f32>,
    /// Where the list of the folder opened last is still to be put (`State::place_list`, `State::take_opened`): the lists
    /// of two folders are one viewport, which stays where the folder left had it.
    pub(crate) place: Option<f32>,
    /// The kind of a read whose worker died without answering, until the window has said so ([`State::lose_read`]).
    pub(crate) lost: Option<ReadFor>,
    /// The folder shown when the screen locked: opened again after the unlock; an id, in memory only.
    pub(crate) back_to: Option<BackTo>,
    /// The folder being opened again after an unlock.
    pub(crate) after_lock: Option<String>,
}

impl FolderReads {
    /// Asks the worker for `folder`. `false`: no reader is wired, nothing was asked.
    pub(crate) fn ask(&mut self, folder: Option<String>, account: Option<String>, kind: ReadFor) -> bool {
        self.ask_sorted(folder, account, kind, None)
    }

    /// [`FolderReads::ask`], with the rows in the order of `sort` when they come (`None`: as they were read).
    pub(crate) fn ask_sorted(
        &mut self,
        folder: Option<String>,
        account: Option<String>,
        kind: ReadFor,
        sort: Option<super::Sort>,
    ) -> bool {
        let Some(reader) = self.reader.clone() else {
            return false;
        };
        let (send, answer) = std::sync::mpsc::channel();
        let (asked, worker, on_worker) = (folder.clone(), send.clone(), reader.clone());
        let waker = self.waker.clone();
        let asked_at = std::time::Instant::now();
        let read_ms = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let took = read_ms.clone();
        let spawned = std::thread::Builder::new().name("files-read".into()).spawn(move || {
            let started = std::time::Instant::now();
            let answer = on_worker(asked.as_deref());
            let answer = match (answer, sort) {
                ((mut listing, None), Some(sort)) => {
                    listing.items = super::sorting::in_order(sort, std::mem::take(&mut listing.items));
                    (listing, None)
                }
                (answer, _) => answer,
            };
            // Milliseconds only: never a name or an id.
            let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            took.store(ms, Ordering::Relaxed);
            if kind == ReadFor::Open {
                eprintln!("beebeeb files: folder open read took {ms} ms");
            }
            let _ = worker.send(answer);
            if let Some(wake) = waker {
                wake();
            }
        });
        if spawned.is_err() {
            // No thread: the read is made here, as without a reader (never a folder that is never read).
            let _ = send.send(reader(folder.as_deref()));
        }
        self.pending = Some(PendingRead {
            folder,
            account,
            kind,
            answer,
            asked_at,
            read_ms,
        });
        true
    }

    /// The answer of the read out, once it came (the read is no longer out then). A worker that died answers nothing.
    pub(crate) fn take(&mut self) -> Option<(PendingRead, Listing, Option<SourceError>)> {
        let pending = self.pending.as_ref()?;
        match pending.answer.try_recv() {
            Ok((listing, error)) => self.pending.take().map(|p| (p, listing, error)),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.lost = self.pending.take().map(|p| p.kind);
                self.opening = None;
                None
            }
        }
    }

    /// [`FolderReads::take`], waiting for the answer for as long as `soon`.
    pub(crate) fn take_within(
        &mut self,
        soon: std::time::Duration,
    ) -> Option<(PendingRead, Listing, Option<SourceError>)> {
        let (listing, error) = self.pending.as_ref()?.answer.recv_timeout(soon).ok()?;
        self.pending.take().map(|p| (p, listing, error))
    }

    /// Forgets the read out: its answer, when it comes, is dropped.
    pub(crate) fn drop_pending(&mut self) {
        self.pending = None;
        self.opening = None;
        self.cache = ListingCache::default();
        self.places.clear();
        self.place = None;
        self.after_lock = None;
        // `back_to` stays: a lock drops the reads and returns to that folder (`reset::keep_the_place` forgets it).
    }

    /// Skeleton rows are drawn: an open, or the read after an unlock, is out and nothing of the folder is shown yet.
    pub(crate) fn skeleton(&self) -> bool {
        self.opening.is_some_and(|o| !o.cached) && self.opening()
    }

    pub(crate) fn opening(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.kind != ReadFor::Reread)
    }

    /// An open is out and the window showed nothing of its folder yet: Back and Forward do not know it.
    pub(crate) fn unseen(&self) -> bool {
        self.opening() && !self.opening.is_some_and(|o| o.cached)
    }
}
