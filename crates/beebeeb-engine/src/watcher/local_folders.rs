//! 0.9.4: folders made and deleted in Explorer.
//!
//! Windows tells a provider nothing of a plain folder, and a delete of a placeholder folder was seen to arrive without
//! its callback. So the scan keeps, for this run, which folder on disk (by its file id) is which item and where it was
//! last, and does two things with it:
//!
//! - **A folder made here** is turned into a placeholder of its item once the account has it, so its next rename, move
//!   or delete is reported ([`Folders::convert_due`]).
//! - **A folder deleted here** is known by the change journal, which names it by its file id. Its delete then goes the
//!   way of the callback's ([`NotifyEvent::FolderGone`]), but only when [`judge`] finds every sign of it: a folder that
//!   is only not found is no evidence. Whatever is not certain sends nothing, and the folder is made again.
//!
//! Nothing is written down: after a crash the folder is a placeholder or still plain (asked again next run), and a
//! delete that was not judged yet is forgotten, so the folder comes back. Work per tick is bounded, and there is none
//! while nothing changed.

use super::change_feed::in_recycle_bin;
use super::driver::NotifyEvent;
use super::*;
use crate::state_db::{FileEntry, FileStatus};
use crate::unknown_check::EntryIdentity;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};

/// Folders asked what they are per tick (one attribute-only open each, once a run and after a change of it).
const ASKS_PER_TICK: usize = 2_000;
/// Plain folders looked at per tick to be made placeholders.
const CONVERTS_PER_TICK: usize = 100;
/// Gone folders judged per tick.
const JUDGED_PER_TICK: usize = 200;
/// A delete is judged once no other folder went for this long (a folder goes after everything in it), ...
const QUIET: Duration = Duration::from_secs(5);
/// ... or after this long.
const QUIET_AT_MOST: Duration = Duration::from_secs(60);
/// A delete that could not be judged by then is forgotten.
const GIVE_UP: Duration = Duration::from_secs(5 * 60);
/// How long a folder the engine removed, or an item that moved here, is remembered.
const REMEMBERED: Duration = Duration::from_secs(10 * 60);

// ── What the engine and the placeholder pass ask ───────────────────────────────

/// The folders the engine removed itself, not consumed by an event (unlike the suppression set): the journal's word of
/// one can come long after its callback.
static ENGINE_REMOVED: Mutex<Option<HashMap<PathBuf, Instant>>> = Mutex::new(None);

/// The folders whose delete waits to be judged, and whether there are any.
static GONE_HERE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static ANY_GONE_HERE: AtomicBool = AtomicBool::new(false);

/// The engine is about to remove the folder `path`: its delete is nobody's wish.
pub fn note_engine_removed_folder(path: &Path) {
    let mut removed = ENGINE_REMOVED.lock().unwrap_or_else(|e| e.into_inner());
    let removed = removed.get_or_insert_default();
    // Swept when it has doubled, so that a long row of removals does not sweep at each.
    if removed.len() >= 64 && removed.len().is_power_of_two() {
        removed.retain(|_, at| at.elapsed() < REMEMBERED);
    }
    removed.insert(suppression::key(path), Instant::now());
}

/// The remove registered by [`note_engine_removed_folder`] did not happen.
pub fn forget_engine_removed_folder(path: &Path) {
    if let Some(removed) = ENGINE_REMOVED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        removed.remove(&suppression::key(path));
    }
}

fn engine_removed(path: &Path) -> bool {
    ENGINE_REMOVED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|removed| removed.get(&suppression::key(path)))
        .is_some_and(|at| at.elapsed() < REMEMBERED)
}

/// Whether `path` is, or is in, a folder whose delete here waits to be judged: the placeholder pass makes nothing there,
/// or the folder would be back before anybody looked.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn folder_gone_here(path: &Path) -> bool {
    ANY_GONE_HERE.load(Ordering::Relaxed)
        && GONE_HERE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|gone| path.starts_with(gone))
}

fn hold_back(paths: Vec<PathBuf>) {
    let mut held = GONE_HERE.lock().unwrap_or_else(|e| e.into_inner());
    ANY_GONE_HERE.store(!paths.is_empty(), Ordering::Relaxed);
    *held = paths;
}

/// A scan loop starts: nothing an earlier one held counts.
pub(super) fn start() {
    hold_back(Vec::new());
}

// ── Whether a folder's delete is the person's ──────────────────────────────────

/// A folder the journal says is gone.
#[derive(Debug, Clone)]
pub struct GoneFolder {
    path: PathBuf,
    /// The item it was.
    item: String,
    /// The file id of the sync folder it was in.
    root_id: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    /// The person deleted it.
    Deleted,
    /// Not certain, and it may be later.
    Later,
    /// Not a delete of this item, or nothing is left to send.
    No,
}

/// What a folder the journal named as gone is now. The state DB is asked first, the disk only for a live row.
fn judge(bridge: &EngineBridge, sync_root: &Path, gone: &GoneFolder) -> Look {
    if engine_removed(&gone.path) {
        return Look::No;
    }
    let db = bridge.db();
    let row = match item_id_of(db, &gone.item).and_then(|id| db.get_file(&id)) {
        Ok(Some(row)) => row,
        Ok(None) => return Look::No,
        Err(_) => return Look::Later,
    };
    // Trashed already: by the callback, by this job, elsewhere, or with the folder it is in.
    if !row.is_dir() || row.status == FileStatus::Trashing {
        return Look::No;
    }
    let Some(rel) = crate::engine_bridge::relative_db_path(sync_root, &gone.path) else {
        return Look::No;
    };
    // The item is somewhere else: moved elsewhere, or here and its row has not followed yet.
    if !same_place(&row.path, &rel) {
        return Look::Later;
    }
    // The sync folder itself must be the one the folder was in: not away, not moved, not another one at its path.
    if folder_at(sync_root).map(|(id, _)| id) != Some(gone.root_id) {
        return Look::Later;
    }
    match std::fs::symlink_metadata(&gone.path) {
        Ok(_) => return Look::No,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Look::Later,
    }
    // The folder it was in must list; one that is gone too is judged first, and takes this one with it.
    let listed = gone
        .path
        .parent()
        .and_then(|parent| std::fs::read_dir(parent).ok())
        .is_some_and(|mut entries| entries.next().is_none_or(|entry| entry.is_ok()));
    if listed { Look::Deleted } else { Look::Later }
}

/// What [`debounce_loop`] does with `event`: a gone folder becomes a `Delete` if it still is one, and so does a move of
/// an item into the Recycle Bin, which is what Explorer's Delete can be. A protected item keeps its own way back
/// ([`handle_rename_with`]). Every other event stays as it is. `None`: nothing to do.
pub(super) fn as_delete(bridge: &EngineBridge, sync_root: &Path, event: NotifyEvent) -> Option<NotifyEvent> {
    match event {
        NotifyEvent::FolderGone(gone) => {
            (judge(bridge, sync_root, &gone) == Look::Deleted).then_some(NotifyEvent::Delete {
                path: gone.path,
                file_id: Some(gone.item),
                by_this_process: false,
            })
        }
        NotifyEvent::Rename {
            source,
            target,
            file_id: Some(file_id),
            by_this_process: false,
        } if in_recycle_bin(&target)
            && crate::engine_bridge::relative_db_path(sync_root, &source)
                .is_some_and(|rel| protected(bridge, &rel, beebeeb_core::backup::Mutation::Trash).is_none()) =>
        {
            // Put back since, or something new is at its name: then it is no delete.
            let gone = std::fs::symlink_metadata(&source).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            gone.then_some(NotifyEvent::Delete {
                path: source,
                file_id: Some(file_id),
                by_this_process: false,
            })
        }
        other => Some(other),
    }
}

// ── What the scan knows of the folders ─────────────────────────────────────────

struct Known {
    path: PathBuf,
    /// The item it is: the one its placeholder names, or for a plain folder the one live folder row at its path.
    /// `None`: not certain which.
    item: Option<String>,
    plain: bool,
    /// The full walk that saw it last.
    walk: u64,
}

/// A plain folder to be made a placeholder, and when to look at it.
struct Plain {
    folder: u64,
    at: Instant,
    wait: Duration,
}

impl Plain {
    /// Look again later, each time after twice as long, `at_most` in the end.
    fn later(&mut self, at_least: Duration, at_most: Duration) {
        self.wait = (self.wait * 2).clamp(at_least, at_most);
        self.at = Instant::now() + self.wait;
    }
}

struct Gone {
    folder: GoneFolder,
    since: Instant,
    /// When it was handed to [`debounce_loop`].
    sent: Option<Instant>,
    /// The placeholder pass waits for it.
    holds: bool,
}

/// The folders under the sync root as this run saw them ([`ScanMemo`]), by file id.
#[derive(Default)]
pub struct Folders {
    known: HashMap<u64, Known>,
    /// Folders to be asked what they are: named by the journal, and found by the walk.
    named: Vec<PathBuf>,
    ask: VecDeque<PathBuf>,
    plain: BTreeMap<PathBuf, Plain>,
    gone: HashMap<u64, Gone>,
    last_gone: Option<Instant>,
    /// Items whose folder moved here a short while ago: a plain folder at such an item's old path is another folder.
    moved: HashMap<String, Instant>,
    root_id: Option<u64>,
    walk: u64,
}

impl Folders {
    /// The scan met the folder at `path`. Its listing gives the file id; a folder the journal named has none here, and
    /// is asked again, as something happened to it.
    pub(super) fn saw(&mut self, path: &Path, stamp: &DiskStamp) {
        let Some((_, id)) = stamp.identity else {
            self.named.push(path.to_path_buf());
            return;
        };
        let Some(known) = self.known.get_mut(&id).filter(|known| known.path == path) else {
            self.ask.push_back(path.to_path_buf());
            return;
        };
        known.walk = self.walk;
        if known.plain {
            if known.item.is_none() {
                self.ask.push_back(path.to_path_buf());
            } else if !self.plain.contains_key(path) {
                self.plain.insert(path.to_path_buf(), due_now(id));
            }
        }
    }

    /// A full walk begins: it meets every folder, so what was still to be asked is found again.
    pub(super) fn begin_full_walk(&mut self) {
        self.walk += 1;
        self.ask.clear();
    }

    fn forget_all(&mut self) {
        *self = Folders {
            walk: self.walk,
            ..Default::default()
        };
        hold_back(Vec::new());
    }

    /// Take over what the feed says of folders. `true`: some of it is missing, and only a full walk can say again where
    /// each folder is.
    pub(super) fn note(&mut self, folders: FolderChanges) -> bool {
        if folders.lost {
            self.forget_all();
            return true;
        }
        if folders.changes.is_empty() {
            return false;
        }
        let now = Instant::now();
        // What is in a moved folder is not where it was either; the walk of its new place meets it again.
        let mut moved: HashSet<PathBuf> = HashSet::new();
        for (id, change) in folders.changes {
            let Some(known) = self.known.remove(&id) else { continue };
            self.plain.remove(&known.path);
            let in_moved = known.path.ancestors().skip(1).any(|above| moved.contains(above));
            match change {
                FolderChange::Moved => {
                    if let Some(item) = known.item {
                        self.moved.insert(item, now);
                    }
                    moved.insert(known.path);
                }
                FolderChange::Gone if in_moved => {}
                FolderChange::Gone => {
                    if let (Some(item), Some(root_id)) = (known.item, self.root_id) {
                        self.last_gone = Some(now);
                        self.gone.insert(
                            id,
                            Gone {
                                folder: GoneFolder {
                                    path: known.path,
                                    item,
                                    root_id,
                                },
                                since: now,
                                sent: None,
                                holds: true,
                            },
                        );
                    }
                }
            }
        }
        if !moved.is_empty() {
            let stays = |path: &Path| !path.ancestors().any(|above| moved.contains(above));
            self.known.retain(|_, known| stays(&known.path));
            self.plain.retain(|path, _| stays(path));
            self.gone.retain(|_, gone| stays(&gone.folder.path));
        }
        self.hold();
        false
    }

    /// The placeholder pass waits for every delete not judged yet.
    fn hold(&self) {
        let held = self.gone.values().filter(|gone| gone.holds).map(|gone| gone.folder.path.clone());
        hold_back(held.collect());
    }

    /// The end of a tick, after its pass (`full`: it met every folder).
    pub(super) fn settle(&mut self, bridge: &EngineBridge, sync_root: &Path, full: bool) {
        if self.root_id.is_none() || !self.gone.is_empty() {
            let root = folder_at(sync_root).map(|(id, _)| id);
            if root.is_some() && self.root_id.is_some() && root != self.root_id {
                // Another folder is at the sync folder's path: nothing seen before says anything about it.
                tracing::warn!("sync folder: another folder is at its path now; nothing is taken as deleted");
                self.forget_all();
            }
            self.root_id = self.root_id.or(root);
        }
        if full {
            let walk = self.walk;
            self.known.retain(|_, known| known.walk == walk);
        }
        if !self.moved.is_empty() {
            self.moved.retain(|_, at| at.elapsed() < REMEMBERED);
        }
        self.ask_some(bridge, sync_root);
        // One item can have two folders here (renamed, and a new one at its old name). Nothing is decided on a plain
        // folder's path before every folder was asked which item it is.
        if self.ask.is_empty() && self.named.is_empty() {
            self.convert_due(bridge, sync_root);
            self.judge_gone(bridge, sync_root);
        }
        if self.gone.values().any(|gone| gone.since.elapsed() >= GIVE_UP) {
            let before = self.gone.len();
            self.gone.retain(|_, gone| gone.since.elapsed() < GIVE_UP);
            tracing::info!(
                folders = before - self.gone.len(),
                "sync folder: deleted folders whose delete is not certain are not sent; they come back"
            );
            self.hold();
        }
    }

    fn ask_some(&mut self, bridge: &EngineBridge, sync_root: &Path) {
        for _ in 0..ASKS_PER_TICK {
            let Some(path) = self.named.pop().or_else(|| self.ask.pop_front()) else { break };
            self.plain.remove(&path);
            let Some((id, identity)) = folder_at(&path) else { continue };
            let (item, plain) = match identity {
                EntryIdentity::Names(item) => (Some(item), false),
                EntryIdentity::NotPlaceholder => {
                    let row = self.row_of_plain(bridge, sync_root, &path);
                    self.plain.insert(path.clone(), due_now(id));
                    (row.map(|row| row.file_id), true)
                }
                EntryIdentity::Nameless | EntryIdentity::Unreadable => {
                    self.known.remove(&id);
                    continue;
                }
            };
            let walk = self.walk;
            self.known.insert(id, Known { path, item, plain, walk });
        }
    }

    /// The item a plain folder at `path` is: the one live folder row there, while nothing of it is on its way to another
    /// place.
    fn row_of_plain(&self, bridge: &EngineBridge, sync_root: &Path, path: &Path) -> Option<FileEntry> {
        let rel = crate::engine_bridge::relative_db_path(sync_root, path)?;
        let mut rows = bridge.db().file_rows_at_path(&rel).ok()?;
        rows.retain(|row| row.status != FileStatus::Trashing);
        let row = rows.pop().filter(|row| rows.is_empty() && row.is_dir())?;
        let stays = !self.moved.contains_key(&row.file_id)
            && bridge.db().queued_moves_at_or_above(&row.file_id).is_ok_and(|moves| moves.is_empty());
        stays.then_some(row)
    }

    /// How many folders here are each item.
    fn items_seen(&self) -> HashMap<&str, usize> {
        let mut seen = HashMap::with_capacity(self.known.len());
        for item in self.known.values().filter_map(|known| known.item.as_deref()) {
            *seen.entry(item).or_insert(0) += 1;
        }
        seen
    }

    /// Make the plain folders that are due placeholders of their items: never before the account has the folder.
    fn convert_due(&mut self, bridge: &EngineBridge, sync_root: &Path) {
        if !cfg!(target_os = "windows") {
            self.plain.clear();
            return;
        }
        let now = Instant::now();
        let due: Vec<(PathBuf, u64)> = self
            .plain
            .iter()
            .filter(|(_, plain)| plain.at <= now)
            .take(CONVERTS_PER_TICK)
            .map(|(path, plain)| (path.clone(), plain.folder))
            .collect();
        if due.is_empty() {
            return;
        }
        // Decided first, so that the items are counted once.
        let seen = self.items_seen();
        let ready: Vec<Option<String>> = due
            .iter()
            .map(|(path, folder)| {
                let row = self.row_of_plain(bridge, sync_root, path)?;
                let own = self.known.get(folder)?.item.as_ref() == Some(&row.file_id);
                let only = seen.get(row.file_id.as_str()).copied().unwrap_or(0) == usize::from(own);
                (only && create_landed(bridge, &row)).then_some(row.file_id)
            })
            .collect();
        let (mut made, mut failed) = (0usize, 0usize);
        for ((path, folder), item) in due.into_iter().zip(ready) {
            let Some(item) = item else {
                if let Some(plain) = self.plain.get_mut(&path) {
                    plain.later(Duration::from_secs(10), Duration::from_secs(10 * 60));
                }
                continue;
            };
            match convert(&path, folder, &item) {
                Ok(true) => {
                    made += 1;
                    self.plain.remove(&path);
                    if let Some(known) = self.known.get_mut(&folder) {
                        (known.item, known.plain) = (Some(item), false);
                    }
                }
                // Something else is there now: ask what.
                Ok(false) => {
                    self.plain.remove(&path);
                    self.named.push(path);
                }
                Err(_) => {
                    failed += 1;
                    if let Some(plain) = self.plain.get_mut(&path) {
                        plain.later(Duration::from_secs(60), Duration::from_secs(60 * 60));
                    }
                }
            }
        }
        if made + failed > 0 {
            tracing::info!(
                made,
                failed,
                "sync folder: folders made on this PC are placeholders now, so Windows reports their changes"
            );
        }
    }

    /// Hand the folders the person deleted to [`debounce_loop`], the outermost first.
    fn judge_gone(&mut self, bridge: &EngineBridge, sync_root: &Path) {
        if self.gone.is_empty() {
            return;
        }
        let quiet = self.last_gone.is_none_or(|at| at.elapsed() >= QUIET)
            || self.gone.values().any(|gone| gone.since.elapsed() >= QUIET_AT_MOST);
        if !quiet {
            return;
        }
        let waiting: HashSet<&Path> = self.gone.values().map(|gone| gone.folder.path.as_path()).collect();
        // What is in a gone folder goes with it.
        let outermost: Vec<u64> = self
            .gone
            .iter()
            .filter(|(_, gone)| !gone.folder.path.ancestors().skip(1).any(|above| waiting.contains(above)))
            .map(|(id, _)| *id)
            .take(JUDGED_PER_TICK)
            .collect();
        let seen = self.items_seen();
        let looks: Vec<(u64, Look)> = outermost
            .into_iter()
            .map(|id| {
                let folder = &self.gone[&id].folder;
                // The item has another folder here: this one was a leftover.
                let look = if seen.contains_key(folder.item.as_str()) {
                    Look::No
                } else {
                    judge(bridge, sync_root, folder)
                };
                (id, look)
            })
            .collect();
        let mut send = Vec::new();
        for (id, look) in looks {
            match look {
                Look::No => {
                    self.gone.remove(&id);
                }
                Look::Later => {}
                Look::Deleted => {
                    if let Some(gone) = self.gone.get_mut(&id).filter(|gone| gone.sent.is_none()) {
                        gone.sent = Some(Instant::now());
                        // A protected folder is put back at once instead (`restore_protected`).
                        gone.holds = crate::engine_bridge::relative_db_path(sync_root, &gone.folder.path)
                            .is_some_and(|rel| protected(bridge, &rel, beebeeb_core::backup::Mutation::Trash).is_none());
                        send.push(gone.folder.clone());
                    }
                }
            }
        }
        self.hold();
        if !send.is_empty() {
            tracing::info!(folders = send.len(), "sync folder: folders deleted on this PC, by the change journal");
            tell(send);
        }
    }
}

fn due_now(folder: u64) -> Plain {
    Plain {
        folder,
        at: Instant::now(),
        wait: Duration::ZERO,
    }
}

/// The account has the folder: it said so in a list or a change, and no create of it is waiting.
fn create_landed(bridge: &EngineBridge, row: &FileEntry) -> bool {
    row.remote_updated_at > 0 && matches!(bridge.db().has_queued_create_for(&row.file_id, None), Ok(false))
}

/// The file id of the folder at `path` and what it is; `None`: gone, not a folder, or it could not be opened.
fn folder_at(path: &Path) -> Option<(u64, EntryIdentity)> {
    #[cfg(target_os = "windows")]
    {
        crate::windows_cf::placeholders::folder_at(path)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path).ok().filter(|meta| meta.is_dir())?;
        Some((meta.ino(), crate::unknown_check::entry_identity_at(path)))
    }
}

fn convert(path: &Path, folder: u64, item: &str) -> anyhow::Result<bool> {
    #[cfg(target_os = "windows")]
    {
        crate::windows_cf::placeholders::convert_folder(path, folder, item)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (path, folder, item);
        Ok(false)
    }
}

/// Queue the folders behind the callbacks' own events, where each is judged once more ([`as_delete`]).
fn tell(folders: Vec<GoneFolder>) {
    #[cfg(target_os = "windows")]
    if let Some(events) = crate::windows_cf::notify_sender() {
        for folder in folders {
            let _ = events.send(NotifyEvent::FolderGone(folder));
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = folders;
}
