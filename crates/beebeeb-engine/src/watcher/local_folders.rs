//! 0.9.4: folders made and deleted in Explorer.
//!
//! Windows tells a provider nothing of a plain folder, and a delete of a placeholder folder was seen to arrive without
//! its callback. So the scan keeps, for this run, which folder on disk (by its file id) is which item and where it was
//! last, and does three things with it:
//!
//! - **A folder made here** is turned into a placeholder of its item once the account has it, so its next rename, move
//!   or delete is reported ([`Folders::convert_due`]).
//! - **A folder deleted here** is known by the change journal, which names it by its file id. Its delete then goes the
//!   way of the callback's ([`NotifyEvent::FolderGone`]), but only when [`judge`] finds every sign of it: a folder that
//!   is only not found is no evidence. Whatever is not certain sends nothing, and the folder is made again.
//!
//! - **A folder made here and renamed or moved before it is a placeholder** has no name on it: its file id says which
//!   item it is ([`PlainFolders`]), and its rename is sent as any other ([`follow_plain`]), not made as a second folder.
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Folders asked what they are per tick (one attribute-only open each, once a run and after a change of it).
/// High enough that a first walk's folders are known within minutes: a delete is recognised only then.
const ASKS_PER_TICK: usize = 20_000;
/// Plain folders looked at per tick to be made placeholders. Each one made is a change the next tick walks.
const CONVERTS_PER_TICK: usize = 2_000;
/// Gone folders judged per tick.
const JUDGED_PER_TICK: usize = 200;
/// A delete is judged once no other folder went for this long (a folder goes after everything in it), ...
const QUIET: Duration = Duration::from_secs(5);
/// ... or after this long.
const QUIET_AT_MOST: Duration = Duration::from_secs(60);
/// A delete that was looked at and could not be judged by then is forgotten; one nobody got to, after twice as long.
const GIVE_UP: Duration = Duration::from_secs(5 * 60);
/// How long a plain folder at the place of an item whose own folder is known waits for that one to be found.
const LOOK_FOR_IT: Duration = Duration::from_secs(2 * 60);
/// How long a folder the engine removed, or an item that moved here, is remembered.
const REMEMBERED: Duration = Duration::from_secs(10 * 60);

// ── What the engine and the placeholder pass ask ───────────────────────────────

/// The folders the engine removed itself, not consumed by an event (unlike the suppression set): the journal's word of
/// one can come long after its callback.
static ENGINE_REMOVED: Mutex<Option<HashMap<PathBuf, Instant>>> = Mutex::new(None);

/// The folders whose delete waits to be judged, and whether there are any.
static GONE_HERE: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);
static ANY_GONE_HERE: AtomicBool = AtomicBool::new(false);

/// A scan runs, or ran and the journal was not read since: a folder can be gone without anybody knowing yet.
static SCAN_RUNS: AtomicBool = AtomicBool::new(false);

/// How far one scan loop has read the change journal of its sync folder.
struct Reads {
    root: PathBuf,
    /// Which loop it is: its own number.
    of: u64,
    /// The newest reading whose folders are held.
    taken: u64,
}

/// One per scan loop that runs: two sync folders in one process do not take each other's place.
static READS: Mutex<Vec<Reads>> = Mutex::new(Vec::new());
/// The number of the last reading that began, or of the last loop that started. It only goes up.
static READ_NUMBER: AtomicU64 = AtomicU64::new(0);

fn next_read_number() -> u64 {
    READ_NUMBER.fetch_add(1, Ordering::SeqCst) + 1
}

/// One scan loop's place in [`READS`], for as long as the loop lives.
pub(crate) struct Reading(u64);

/// A loop reads the journal of `sync_root` from now on.
pub(crate) fn follow(sync_root: &Path) -> Reading {
    let mut reads = READS.lock().unwrap_or_else(|e| e.into_inner());
    let of = next_read_number();
    reads.push(Reads {
        root: suppression::key(sync_root),
        of,
        taken: 0,
    });
    Reading(of)
}

impl Reading {
    /// A reading of the journal begins: its number.
    pub(crate) fn begins(&self) -> u64 {
        next_read_number()
    }

    /// The reading `number` is done, and the folders it named are held.
    pub(crate) fn taken(&self, number: u64) {
        let mut reads = READS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(own) = reads.iter_mut().find(|reads| reads.of == self.0) {
            own.taken = own.taken.max(number);
        }
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        READS.lock().unwrap_or_else(|e| e.into_inner()).retain(|reads| reads.of != self.0);
    }
}

/// Whether the placeholder pass waits for the journal before it makes a folder again that is not at its place. `Some(mark)`:
/// it waits, and asks again with this mark (`missed`); `None`: a reading that began after the folder was missed is done, or
/// no loop reads the journal of this sync folder. A reading that already ran when the folder was missed does not count.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn wait_for_the_journal(sync_root: &Path, missed: Option<u64>) -> Option<u64> {
    let root = suppression::key(sync_root);
    let reads = READS.lock().unwrap_or_else(|e| e.into_inner());
    let taken = reads.iter().filter(|reads| reads.root == root).max_by_key(|reads| reads.of)?.taken;
    let mark = missed.unwrap_or_else(|| READ_NUMBER.load(Ordering::SeqCst));
    (taken <= mark).then_some(mark)
}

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
            .as_ref()
            .is_some_and(|gone| path.ancestors().any(|above| gone.contains(above)))
}

/// The files the journal said were deleted and the scan has not handled yet, by [`suppression::key`]: the placeholder pass
/// makes nothing there, or it would be back before its delete was sent.
static DELETES_HELD: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);
static ANY_DELETE_HELD: AtomicBool = AtomicBool::new(false);

/// These are the held ones from now on, and no others: none once the scan handled or dropped them.
pub(super) fn hold_deletes(paths: HashSet<PathBuf>) {
    let mut held = DELETES_HELD.lock().unwrap_or_else(|e| e.into_inner());
    ANY_DELETE_HELD.store(!paths.is_empty(), Ordering::Relaxed);
    *held = Some(paths);
}

/// Whether `path` is a file whose delete the journal named and the scan has not handled yet.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn pending_delete_here(path: &Path) -> bool {
    ANY_DELETE_HELD.load(Ordering::Relaxed)
        && DELETES_HELD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|held| held.contains(&suppression::key(path)))
}

/// Whether a folder's delete still waits to be judged: the trashes of what was in it wait along (`trash_hold`).
pub(super) fn a_folder_waits() -> bool {
    ANY_GONE_HERE.load(Ordering::Relaxed)
}

fn hold_back(paths: HashSet<PathBuf>) {
    let mut held = GONE_HERE.lock().unwrap_or_else(|e| e.into_inner());
    ANY_GONE_HERE.store(!paths.is_empty(), Ordering::Relaxed);
    *held = Some(paths);
}

/// Whether the scan runs now, so a folder that is not on disk any more may have been deleted a moment ago: the
/// placeholder pass leaves one it placed before until the journal was read.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn scan_runs() -> bool {
    SCAN_RUNS.load(Ordering::Relaxed)
}

pub(super) fn set_scan_runs(runs: bool) {
    SCAN_RUNS.store(runs, Ordering::Relaxed);
}

/// A scan loop starts: nothing an earlier one held counts. What it gives back lives as long as the loop.
pub(super) fn start(sync_root: &Path) -> Reading {
    hold_back(HashSet::new());
    hold_deletes(HashSet::new());
    set_scan_runs(false);
    follow(sync_root)
}

// ── Which item a plain folder is ───────────────────────────────────────────────

/// The plain folders of this run that are an item of the account, by file id, both ways: a rename keeps the id. Windows
/// only: elsewhere a new folder can get the id of one that is gone.
#[derive(Debug, Default)]
pub(crate) struct PlainFolders(Mutex<PlainIds>);

#[derive(Debug, Default)]
struct PlainIds {
    item_of: HashMap<u64, String>,
    folder_of: HashMap<String, u64>,
    /// The folders that were deleted in this run, placeholders too: put back, such a folder is a plain one with its file
    /// id again. One folder for each item, the last ([`Self::note_deleted`]).
    deleted: HashMap<u64, String>,
    /// `deleted` by item.
    deleted_folder_of: HashMap<String, u64>,
    /// Deletes Windows reported that the scan has to judge first ([`withhold`]): where the folder was, and its item.
    withheld: Vec<(PathBuf, String)>,
    /// The folder each item's placeholder was last seen as: a rename keeps the id, so a plain folder with another one at
    /// its place is not that item, also before Windows' word of the rename is handled.
    placeholder_of: HashMap<String, u64>,
    /// Other folders seen at the place of an item whose own folder is known ([`in_a_folder_in_doubt`]), and since when.
    in_its_place: HashMap<u64, Instant>,
}

impl PlainIds {
    fn forget(&mut self, folder: u64) {
        if let Some(item) = self.item_of.remove(&folder)
            && self.folder_of.get(&item) == Some(&folder)
        {
            self.folder_of.remove(&item);
        }
    }

    /// The folder `folder` was deleted while it was `item`; an older number of that item no longer counts. Windows only, as
    /// all file ids here.
    fn note_deleted(&mut self, folder: u64, item: &str) {
        if !cfg!(target_os = "windows") {
            return;
        }
        self.forget_deleted(folder);
        if let Some(before) = self.deleted_folder_of.insert(item.to_string(), folder) {
            self.deleted.remove(&before);
        }
        self.deleted.insert(folder, item.to_string());
    }

    fn forget_deleted(&mut self, folder: u64) {
        if let Some(item) = self.deleted.remove(&folder) {
            self.deleted_folder_of.remove(&item);
        }
    }
}

impl PlainFolders {
    fn ids(&self) -> std::sync::MutexGuard<'_, PlainIds> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the plain folder `folder`, at the place of `item`, may be another one: the item's own folder is known in this
    /// run and is not this one, so it was renamed or moved a moment ago. Not for longer than [`LOOK_FOR_IT`]: a folder that
    /// left without a word is not waited for, and this one is the item from then on. `None`: nothing is known of the item.
    fn is_another(&self, folder: u64, item: &str) -> Option<bool> {
        let mut ids = self.ids();
        let known = *ids.folder_of.get(item).or_else(|| ids.placeholder_of.get(item))?;
        if known == folder {
            return Some(false);
        }
        if ids.in_its_place.entry(folder).or_insert_with(Instant::now).elapsed() < LOOK_FOR_IT {
            return Some(true);
        }
        ids.in_its_place.remove(&folder);
        ids.forget(known);
        ids.placeholder_of.remove(item);
        Some(false)
    }

    fn remember(&self, folder: u64, item: &str) {
        if !cfg!(target_os = "windows") {
            return;
        }
        let mut ids = self.ids();
        ids.forget(folder);
        ids.forget_deleted(folder);
        ids.item_of.insert(folder, item.to_string());
        ids.folder_of.insert(item.to_string(), folder);
    }

    /// Whether no folder of this run is known to be an item: then none can be told from another by its file id.
    fn none_known(&self) -> bool {
        let ids = self.ids();
        ids.folder_of.is_empty() && ids.placeholder_of.is_empty()
    }
}

/// Whether a folder above `path` may be another one than the item that has its place by the rows: the item was renamed or
/// moved, and a new folder has its old name. A plain folder has no name on it, so until the first walk of this run ended,
/// or while a rename that was found is not sent, nothing in it is taken for something in that item, nor for a file that
/// has the same place in it. Asked again by the pass after. (After that walk each folder is known by its file id.)
pub(crate) fn in_a_folder_in_doubt(bridge: &EngineBridge, sync_root: &Path, path: &Path) -> bool {
    if !cfg!(any(target_os = "windows", test)) {
        return false;
    }
    let walk_owed = crate::state_db::first_walk_owed();
    if !walk_owed && !bridge.any_renamed_here() && bridge.plain_folders.none_known() {
        return false;
    }
    let db = bridge.db();
    let renames = bridge.renames_waiting();
    for dir in path.ancestors().skip(1).take_while(|dir| *dir != sync_root) {
        let folder = match folder_at(dir) {
            Some((folder, EntryIdentity::NotPlaceholder)) => folder,
            // A folder with a name on it is certain, wherever it is. Only the rows of what is in it do not say so yet while
            // its own rename waits for the walk.
            Some((_, EntryIdentity::Names(named))) => {
                return walk_owed && item_id_of(db, &named).map_or(true, |id| renames.takes_along(&id));
            }
            _ => continue,
        };
        let row = crate::engine_bridge::relative_db_path(sync_root, dir)
            .and_then(|rel| db.get_file_by_disk_path(&rel).ok().flatten())
            .filter(|row| row.is_dir() && row.status != FileStatus::Trashing);
        if row.is_some_and(|row| {
            renames.takes_along(&row.file_id)
                || bridge.plain_folders.is_another(folder, &row.file_id).unwrap_or(walk_owed)
        }) {
            return true;
        }
    }
    false
}

/// The folder at `path` was made in the account as `item` ([`EngineBridge::ensure_local_folder`]): a later delete of it
/// is the person's, whatever the engine removed at this path before, and it stays this item when it is renamed.
pub(crate) fn folder_made_here(bridge: &EngineBridge, path: &Path, item: &str) {
    forget_engine_removed_folder(path);
    if cfg!(target_os = "windows")
        && let Some((folder, EntryIdentity::NotPlaceholder)) = folder_at(path)
    {
        bridge.plain_folders.remember(folder, item);
    }
}

/// The item the plain folder at `path` was when it was deleted, in this run or less than a day ago in an earlier one, and
/// its file id: it was put back.
pub(crate) fn deleted_plain_folder(bridge: &EngineBridge, path: &Path) -> Option<(u64, String)> {
    let (folder, EntryIdentity::NotPlaceholder) = folder_at(path)? else {
        return None;
    };
    let in_this_run = bridge.plain_folders.ids().deleted.get(&folder).cloned();
    let item = in_this_run.or_else(|| {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
        bridge.db().folder_of_trash_disk_id(folder, now).ok().flatten()
    })?;
    Some((folder, item))
}

/// The deleted folder of `item` leaves [`Folders::judge_gone`]: when the item is in the Trash, its number is kept with the
/// delete, so that the folder is known when it is put back after a restart.
fn keep_number(bridge: &EngineBridge, item: &str) {
    if !is_trashed(bridge, item) {
        return;
    }
    let number = bridge.plain_folders.ids().deleted_folder_of.get(item).copied();
    let Some(number) = number else { return };
    let db = bridge.db();
    if let Err(e) = item_id_of(db, item).and_then(|id| db.note_trash_folder_disk_id(&id, number)) {
        tracing::debug!(error = %e, "sync folder: the number of a deleted folder could not be kept");
    }
}

/// [`deleted_plain_folder`]'s delete was taken back: it is that item again.
pub(crate) fn plain_folder_is_back(bridge: &EngineBridge, folder: u64, item: &str) {
    bridge.plain_folders.remember(folder, item);
}

/// It could not be read; asked again later.
struct NotNow;

/// The item the plain folder at `dir` is, when it was at another place before: its row has not followed. `None`: it is no
/// such folder, and may be made as a new one. `listed`: its file id, when a listing gave it.
fn renamed_item(
    bridge: &EngineBridge,
    sync_root: &Path,
    dir: &Path,
    listed: Option<u64>,
) -> std::result::Result<Option<FileEntry>, NotNow> {
    {
        let ids = bridge.plain_folders.ids();
        if ids.item_of.is_empty() || listed.is_some_and(|folder| !ids.item_of.contains_key(&folder)) {
            return Ok(None);
        }
    }
    let folder = match folder_at(dir) {
        Some((folder, EntryIdentity::NotPlaceholder)) => folder,
        Some((_, EntryIdentity::Names(_) | EntryIdentity::Nameless)) => return Ok(None),
        Some((_, EntryIdentity::Unreadable)) => return Err(NotNow),
        None => {
            return match std::fs::symlink_metadata(dir) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                _ => Err(NotNow),
            };
        }
    };
    let Some(item) = bridge.plain_folders.ids().item_of.get(&folder).cloned() else {
        return Ok(None);
    };
    let db = bridge.db();
    let row = item_id_of(db, &item).and_then(|id| db.get_file(&id)).map_err(|_| NotNow)?;
    let Some(row) = row.filter(|row| row.is_dir() && row.status != FileStatus::Trashing) else {
        // Its item is in the Trash or gone: what is here is a new folder.
        bridge.plain_folders.ids().forget(folder);
        return Ok(None);
    };
    let own = entry_place(db, sync_root, &row.file_id, &row.path).ok_or(NotNow)?;
    if own == dir {
        return Ok(None);
    }
    match std::fs::symlink_metadata(&own) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Some(row)),
        Err(_) => return Err(NotNow),
        // A file has its old name now.
        Ok(meta) if !meta.is_dir() => return Ok(Some(row)),
        Ok(_) => {}
    }
    match folder_at(&own) {
        // The item has an entry of its own again: this one is another folder.
        Some((_, EntryIdentity::Names(named))) if item_id_of(db, &named).map_err(|_| NotNow)? == row.file_id => {
            bridge.plain_folders.ids().forget(folder);
            Ok(None)
        }
        Some((_, EntryIdentity::Unreadable)) | None => Err(NotNow),
        // A new folder at its old name, or itself (another case of the same name).
        Some(_) => Ok(Some(row)),
    }
}

/// Whether the folder at `dir` is an item that was renamed or moved here and is not sent yet, or may be: no new folder
/// is made for it.
pub(super) fn is_renamed_plain(bridge: &EngineBridge, sync_root: &Path, dir: &Path) -> bool {
    !matches!(renamed_item(bridge, sync_root, dir, None), Ok(None))
}

/// The scan met the folder at `dir`, and no live row is there. When it is a plain folder of an item that was somewhere
/// else, that item's rename or move is sent, with everything in it, before anything in it is looked at. `None`: it is
/// not. Else the folders to be asked again next pass.
pub(super) fn follow_plain(
    bridge: &EngineBridge,
    sync_root: &Path,
    dir: &Path,
    listed: Option<u64>,
) -> Option<Vec<PathBuf>> {
    let row = match renamed_item(bridge, sync_root, dir, listed) {
        Ok(Some(row)) => row,
        Ok(None) => return None,
        Err(NotNow) => return Some(vec![dir.to_path_buf()]),
    };
    let was = entry_place(bridge.db(), sync_root, &row.file_id, &row.path);
    Some(match send_rename(bridge, sync_root, dir, &row.file_id, None, None, ProtectionCheck::Check) {
        // A new folder that has its old name was taken for it until now.
        Rename::Sent => was.filter(|was| was.is_dir()).into_iter().collect(),
        Rename::Known | Rename::Stale => Vec::new(),
        Rename::Later => vec![dir.to_path_buf()],
    })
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

/// Whether the entry that was at `path` is no protected item: the rule is about the path the account has.
fn may_be_trashed(bridge: &EngineBridge, sync_root: &Path, path: &Path) -> bool {
    crate::engine_bridge::relative_db_path(sync_root, path).is_some_and(|rel| {
        let row_side = bridge.db().row_path_at_disk(&rel).unwrap_or(rel);
        protected(bridge, &row_side, beebeeb_core::backup::Mutation::Trash).is_none()
    })
}

/// What [`debounce_loop`] does with `event`: a gone folder becomes a `Delete` if it still is one, and so does a move of
/// an item into the Recycle Bin, which is what Explorer's Delete can be. A protected item keeps its own way back
/// ([`handle_rename_with`]). Every other event stays as it is. `None`: nothing to do.
///
/// Nor to do now: a folder's delete while something in it was moved out here and the account does not know yet. Trashed
/// now, that would go with it. It is kept instead ([`withhold`]), and the scan judges it as a delete the journal named.
pub(super) fn as_delete(bridge: &EngineBridge, sync_root: &Path, event: NotifyEvent) -> Option<NotifyEvent> {
    match event {
        NotifyEvent::Delete {
            path,
            file_id: Some(file_id),
            by_this_process: false,
        } if may_hold_a_moved_one(bridge, &file_id) => {
            withhold(bridge, path, file_id);
            None
        }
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
            && may_be_trashed(bridge, sync_root, &source) =>
        {
            // Put back since, or something new is at its name: then it is no delete.
            let gone = std::fs::symlink_metadata(&source).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            if gone && may_hold_a_moved_one(bridge, &file_id) {
                withhold(bridge, source, file_id);
                return None;
            }
            // 0.9.5: put back as an ordinary file, which names no item: settled now, while the event still does.
            if !gone {
                put_back::is_put_back(bridge, sync_root, &source, &file_id);
            }
            gone.then_some(NotifyEvent::Delete {
                path: source,
                file_id: Some(file_id),
                by_this_process: false,
            })
        }
        other => Some(other),
    }
}

/// Whether the folder `identity` names has something in it, by the rows, that may be at another place here: a plain folder,
/// whose moves nobody reports, or an item whose rename or move is noted and not sent. `false` for a file: its own delete
/// takes nothing along. Until this run's first walk ended nobody knows what was moved while the app was closed, nor the
/// plain folders of an earlier run: every folder may hold one then.
fn may_hold_a_moved_one(bridge: &EngineBridge, identity: &str) -> bool {
    let db = bridge.db();
    let walk_owed = crate::state_db::first_walk_owed();
    let any_plain = !bridge.plain_folders.ids().folder_of.is_empty();
    if !walk_owed && !any_plain && !bridge.any_renamed_here() {
        return false;
    }
    let row = match item_id_of(db, identity).and_then(|id| db.get_file(&id)) {
        Ok(Some(row)) if row.is_dir() && row.status != FileStatus::Trashing => row,
        Ok(_) => return false,
        Err(_) => return true,
    };
    // Nothing goes to the Trash with a folder someone shared (`keep_a_share`), and the deletes of what was in it wait for it.
    if is_a_share(db, &row.file_id) {
        return false;
    }
    if walk_owed || bridge.renames_waiting().holds(&row.file_id) {
        return true;
    }
    // The rows first: the database is never asked under the lock of the folders.
    any_plain
        && db.live_folders_inside(&row.file_id).map_or(true, |inside| {
            let ids = bridge.plain_folders.ids();
            inside.iter().any(|id| ids.folder_of.contains_key(id))
        })
}

/// Windows reported the delete of the folder that was at `path`, and [`may_hold_a_moved_one`]: the next [`Folders::note`]
/// takes it over. Until then nothing is made there.
fn withhold(bridge: &EngineBridge, path: PathBuf, item: String) {
    bridge.plain_folders.ids().withheld.push((path.clone(), item));
    let mut held = GONE_HERE.lock().unwrap_or_else(|e| e.into_inner());
    held.get_or_insert_default().insert(path);
    ANY_GONE_HERE.store(true, Ordering::Relaxed);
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
    /// When it was judged last.
    looked: Option<Instant>,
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
        hold_back(HashSet::new());
    }

    /// Take over what the feed says of folders. `true`: some of it is missing, and only a full walk can say again where
    /// each folder is.
    pub(super) fn note(&mut self, bridge: &EngineBridge, folders: FolderChanges) -> bool {
        let lost = folders.lost;
        if lost {
            self.forget_all();
        } else if !folders.changes.is_empty() {
            self.note_changes(bridge, folders);
        }
        self.take_withheld(bridge);
        self.hold(bridge);
        lost
    }

    /// The deletes of [`withhold`] are judged as the journal's are. Its own word of the same folder, before or after, adds
    /// nothing.
    fn take_withheld(&mut self, bridge: &EngineBridge) {
        // Not known yet which folder the sync folder is: at the next one.
        let Some(root_id) = self.root_id else { return };
        let withheld = std::mem::take(&mut bridge.plain_folders.ids().withheld);
        if withheld.is_empty() {
            return;
        }
        let now = Instant::now();
        let paths: HashSet<&Path> = withheld.iter().map(|(path, _)| path.as_path()).collect();
        {
            let mut ids = bridge.plain_folders.ids();
            for (folder, known) in self.known.iter().filter(|(_, known)| paths.contains(known.path.as_path())) {
                if let Some(item) = &known.item {
                    ids.note_deleted(*folder, item);
                }
            }
        }
        self.known.retain(|_, known| !paths.contains(known.path.as_path()));
        let named: HashSet<String> = self.gone.values().map(|gone| gone.folder.item.clone()).collect();
        // No folder has such a file id.
        let mut key = u64::MAX;
        for (path, item) in withheld.into_iter().filter(|(_, item)| !named.contains(item)) {
            while self.gone.contains_key(&key) {
                key -= 1;
            }
            self.last_gone = Some(now);
            self.gone.insert(
                key,
                Gone {
                    folder: GoneFolder { path, item, root_id },
                    since: now,
                    looked: None,
                    sent: None,
                    holds: true,
                },
            );
        }
    }

    fn note_changes(&mut self, bridge: &EngineBridge, folders: FolderChanges) {
        let now = Instant::now();
        // The items of the plain ones that are gone, also where no place of one is known (it was renamed just before).
        let mut plain_gone: HashMap<u64, String> = HashMap::new();
        {
            let mut plain = bridge.plain_folders.ids();
            for (id, _) in folders.changes.iter().filter(|(_, change)| *change == FolderChange::Gone) {
                if let Some(item) = plain.item_of.get(id).cloned() {
                    plain.note_deleted(*id, &item);
                    plain_gone.insert(*id, item);
                }
                plain.forget(*id);
            }
        }
        // What is in a moved folder is not where it was either; the walk of its new place meets it again.
        let mut moved: HashSet<PathBuf> = HashSet::new();
        for (id, change) in folders.changes {
            if change == FolderChange::Gone
                && let Some(item) = plain_gone.get(&id)
            {
                self.moved.remove(item);
            }
            let Some(known) = self.known.remove(&id) else { continue };
            self.plain.remove(&known.path);
            let in_moved = known.path.ancestors().skip(1).any(|above| moved.contains(above));
            // Moved before, and gone now: it is not somewhere else any more.
            if change == FolderChange::Gone
                && let Some(item) = &known.item
            {
                self.moved.remove(item);
            }
            match change {
                FolderChange::Moved => {
                    if let Some(item) = known.item {
                        self.moved.insert(item, now);
                    }
                    moved.insert(known.path);
                }
                FolderChange::Gone if in_moved => {}
                FolderChange::Gone => {
                    if let Some(item) = &known.item {
                        bridge.plain_folders.ids().note_deleted(id, item);
                    }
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
                                looked: None,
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
    }

    /// The placeholder pass waits for every delete not judged yet.
    fn hold(&self, bridge: &EngineBridge) {
        let mut held: HashSet<PathBuf> =
            self.gone.values().filter(|gone| gone.holds).map(|gone| gone.folder.path.clone()).collect();
        held.extend(bridge.plain_folders.ids().withheld.iter().map(|(path, _)| path.clone()));
        hold_back(held);
    }

    /// The end of a tick, after its pass (`full`: it met every folder). Nothing for an engine that is stopping: what is
    /// held back, and the events, are the next one's by now.
    pub(super) fn settle(&mut self, bridge: &EngineBridge, sync_root: &Path, full: bool) {
        if bridge.is_stopping() {
            return;
        }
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
        let given_up: HashSet<PathBuf> = self
            .gone
            .values()
            .filter(|gone| gone.since.elapsed() >= if gone.looked.is_some() { GIVE_UP } else { GIVE_UP * 2 })
            .map(|gone| gone.folder.path.clone())
            .collect();
        if !given_up.is_empty() {
            let before = self.gone.len();
            // With what was in it: that comes back too, and would else be read as deleted from the folder that is back.
            let (over, stays): (HashMap<_, _>, HashMap<_, _>) = std::mem::take(&mut self.gone)
                .into_iter()
                .partition(|(_, gone)| gone.folder.path.ancestors().any(|above| given_up.contains(above)));
            self.gone = stays;
            let back: usize = over
                .values()
                .filter(|gone| given_up.contains(&gone.folder.path))
                .map(|gone| missing_files::folder_comes_back(bridge, sync_root, &gone.folder.item))
                .sum();
            if back > 0 {
                crate::state_db::note_places_freed();
            }
            tracing::info!(
                folders = before - self.gone.len(),
                "sync folder: deleted folders whose delete is not certain are not sent; they come back"
            );
            self.hold(bridge);
        }
    }

    fn ask_some(&mut self, bridge: &EngineBridge, sync_root: &Path) {
        // The plain folders that had a placeholder, or were deleted in this run, the same folders: deleted and put back.
        let mut back: Vec<(PathBuf, String)> = Vec::new();
        for _ in 0..ASKS_PER_TICK {
            if bridge.is_stopping() {
                break;
            }
            let Some(path) = self.named.pop().or_else(|| self.ask.pop_front()) else { break };
            self.plain.remove(&path);
            let Some((id, identity)) = folder_at(&path) else { continue };
            let (item, plain) = match identity {
                EntryIdentity::Names(item) => {
                    let mut ids = bridge.plain_folders.ids();
                    ids.forget(id);
                    // Its item has a placeholder: the plain folder it was before is no more.
                    if let Some(before) = ids.folder_of.get(&item).copied() {
                        ids.forget(before);
                    }
                    if cfg!(target_os = "windows") {
                        ids.placeholder_of.insert(item.clone(), id);
                    }
                    drop(ids);
                    (Some(item), false)
                }
                EntryIdentity::NotPlaceholder => {
                    let row = self.row_of_plain(bridge, sync_root, &path, id);
                    if let Some(row) = &row {
                        // Asked first: remembered again, it is no deleted one any more.
                        let was_deleted = bridge.plain_folders.ids().deleted.get(&id) == Some(&row.file_id);
                        bridge.plain_folders.remember(id, &row.file_id);
                        let mut ids = bridge.plain_folders.ids();
                        let had_placeholder = ids.placeholder_of.get(&row.file_id) == Some(&id);
                        if had_placeholder {
                            ids.placeholder_of.remove(&row.file_id);
                        }
                        if had_placeholder || was_deleted {
                            back.push((path.clone(), row.file_id.clone()));
                        }
                    }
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
        for (path, item) in back {
            bridge.folder_is_back(sync_root, &path, &item);
            tell_back(path, item);
        }
    }

    /// The item the plain folder `folder` at `path` is: the one live folder row whose entry is there, while no other
    /// folder is known to be that item and nothing of it is on its way to another place.
    fn row_of_plain(&self, bridge: &EngineBridge, sync_root: &Path, path: &Path, folder: u64) -> Option<FileEntry> {
        let rel = crate::engine_bridge::relative_db_path(sync_root, path)?;
        if !matches!(crate::engine_bridge::is_another_items_folder(bridge.db(), sync_root, &rel), Ok(false)) {
            return None;
        }
        let mut rows = bridge.db().file_rows_at_disk(&rel).ok()?;
        rows.retain(|row| row.status != FileStatus::Trashing);
        let row = rows.pop().filter(|row| rows.is_empty() && row.is_dir())?;
        let known = bridge.plain_folders.ids().folder_of.get(&row.file_id).copied();
        // In the folder of several shares, or as that folder itself, an ordinary one only has the name of the row, but for
        // one that is known to be its item.
        if known != Some(folder)
            && !matches!(crate::engine_bridge::shares_in(bridge.db(), sync_root, &rel), Ok(crate::engine_bridge::SharesIn::One))
        {
            return None;
        }
        let is_it = match known {
            Some(known) => known == folder,
            None => {
                !self.moved.contains_key(&row.file_id)
                    && bridge.plain_folders.is_another(folder, &row.file_id) != Some(true)
            }
        };
        let stays = is_it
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
                let row = self.row_of_plain(bridge, sync_root, path, *folder)?;
                let own = self.known.get(folder)?.item.as_ref() == Some(&row.file_id);
                let only = seen.get(row.file_id.as_str()).copied().unwrap_or(0) == usize::from(own);
                (only && create_landed(bridge, &row)).then_some(row.file_id)
            })
            .collect();
        let (mut made, mut failed) = (0usize, 0usize);
        for ((path, folder), item) in due.into_iter().zip(ready) {
            if bridge.is_stopping() {
                break;
            }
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
                    let mut ids = bridge.plain_folders.ids();
                    ids.forget(folder);
                    ids.placeholder_of.insert(item.clone(), folder);
                    drop(ids);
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
                "sync folder: folders made on this PC are placeholders now, so Windows tells of their changes"
            );
        }
    }

    /// Hand the folders the person deleted to [`debounce_loop`], the outermost first.
    fn judge_gone(&mut self, bridge: &EngineBridge, sync_root: &Path) {
        if self.gone.is_empty() {
            return;
        }
        let places = places_of(&self.known);
        // The ones handed over: their delete was handled by now, and what was in them went along.
        let over: HashSet<PathBuf> = self
            .gone
            .values()
            .filter(|gone| gone.sent.is_some())
            .map(|gone| &gone.folder)
            .filter(|folder| places.contains_key(folder.item.as_str()) || judge(bridge, sync_root, folder) == Look::No)
            .map(|folder| folder.path.clone())
            .collect();
        if !over.is_empty() {
            for gone in self.gone.values().filter(|gone| over.contains(&gone.folder.path)) {
                keep_number(bridge, &gone.folder.item);
            }
            self.gone.retain(|_, gone| {
                let path = &gone.folder.path;
                !(over.contains(path)
                    || (path.ancestors().any(|above| over.contains(above)) && is_trashed(bridge, &gone.folder.item)))
            });
        }
        // Nor before the first walk ended: what it did not find yet may have been moved out of a gone folder.
        let quiet = !crate::state_db::first_walk_owed()
            && (self.last_gone.is_none_or(|at| at.elapsed() >= QUIET)
                || self.gone.values().any(|gone| gone.since.elapsed() >= QUIET_AT_MOST));
        if !quiet {
            return self.hold(bridge);
        }
        let waiting: HashSet<&Path> = self.gone.values().map(|gone| gone.folder.path.as_path()).collect();
        // What is in a gone folder goes with it.
        let mut outermost: Vec<(Option<Instant>, u64)> = self
            .gone
            .iter()
            .filter(|(_, gone)| gone.sent.is_none())
            .filter(|(_, gone)| !gone.folder.path.ancestors().skip(1).any(|above| waiting.contains(above)))
            .map(|(id, gone)| (gone.looked, *id))
            .collect();
        // The ones not looked at yet first, then the longest ago: one that must wait keeps no other from its turn.
        outermost.sort_unstable();
        let renames = bridge.renames_waiting();
        let looks: Vec<(u64, Look)> = outermost
            .into_iter()
            .take(JUDGED_PER_TICK)
            .map(|(_, id)| {
                let folder = &self.gone[&id].folder;
                // The item has another folder here: this one was a leftover.
                let look = if places.contains_key(folder.item.as_str()) {
                    Look::No
                } else {
                    judge(bridge, sync_root, folder)
                };
                // Something was moved out of it, and the account does not have it elsewhere yet.
                let look = match look {
                    Look::Deleted
                        if self.holds_a_moved_one(bridge, folder, &places)
                            || item_id_of(bridge.db(), &folder.item).map_or(true, |id| renames.holds(&id)) =>
                    {
                        Look::Later
                    }
                    look => look,
                };
                (id, look)
            })
            .collect();
        let now = Instant::now();
        let mut send = Vec::new();
        for (id, look) in looks {
            let Some(gone) = self.gone.get_mut(&id) else { continue };
            gone.looked = Some(now);
            match look {
                Look::No => {
                    keep_number(bridge, &gone.folder.item);
                    self.gone.remove(&id);
                }
                Look::Later => {}
                Look::Deleted => {
                    gone.sent = Some(now);
                    // A protected folder is put back at once instead (`restore_protected`).
                    gone.holds = may_be_trashed(bridge, sync_root, &gone.folder.path);
                    send.push(gone.folder.clone());
                }
            }
        }
        self.hold(bridge);
        if !send.is_empty() {
            tracing::info!(folders = send.len(), "sync folder: folders deleted on this PC, by the change journal");
            tell(send);
        }
    }

    /// Whether a folder that the account still has in the gone folder `gone` is at another place here, or was moved and
    /// not seen since: trashed now, it would go to the Trash with it. One that is known at a place in the gone folder went
    /// with it (what is in a folder sent to the Recycle Bin has no record of its own).
    fn holds_a_moved_one(
        &self,
        bridge: &EngineBridge,
        gone: &GoneFolder,
        places: &HashMap<&str, Vec<&Path>>,
    ) -> bool {
        let db = bridge.db();
        let Ok(inside) = item_id_of(db, &gone.item).and_then(|id| db.live_folders_inside(&id)) else {
            return true;
        };
        inside.iter().any(|id| match places.get(id.as_str()) {
            Some(places) => places.iter().any(|place| !place.starts_with(&gone.path)),
            None => self.moved.contains_key(id),
        })
    }
}

/// Where the folders known here are, by item.
fn places_of(known: &HashMap<u64, Known>) -> HashMap<&str, Vec<&Path>> {
    let mut places: HashMap<&str, Vec<&Path>> = HashMap::with_capacity(known.len());
    for known in known.values() {
        if let Some(item) = known.item.as_deref() {
            places.entry(item).or_default().push(&known.path);
        }
    }
    places
}

/// Whether the item is in the Trash, or gone from the account.
fn is_trashed(bridge: &EngineBridge, item: &str) -> bool {
    let db = bridge.db();
    item_id_of(db, item)
        .and_then(|id| db.get_file(&id))
        .is_ok_and(|row| row.is_none_or(|row| row.status == FileStatus::Trashing))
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
        let (folder, identity) = crate::windows_cf::placeholders::folder_at(path)?;
        // A test's folder is in no sync folder, and Windows does not say what it is: what the test says of it counts.
        #[cfg(test)]
        let identity = match identity {
            EntryIdentity::Unreadable => crate::unknown_check::entry_identity_at(path),
            read => read,
        };
        Some((folder, identity))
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

/// Queue the folder that came back behind the deletes already told: those in it that are handled after the look at it are
/// taken back too.
fn tell_back(path: PathBuf, item: String) {
    #[cfg(target_os = "windows")]
    if let Some(events) = crate::windows_cf::notify_sender() {
        let _ = events.send(NotifyEvent::FolderBack { path, item });
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (path, item);
}

#[cfg(test)]
mod journal_reads {
    use super::*;

    #[test]
    fn only_a_reading_that_began_after_the_question_answers_it() {
        let root = Path::new("/journal-reads/after");
        let journal = follow(root);
        let before = journal.begins();
        let mark = wait_for_the_journal(root, None).expect("nothing was read yet");
        journal.taken(before);
        assert_eq!(wait_for_the_journal(root, Some(mark)), Some(mark), "that reading already ran");
        let after = journal.begins();
        assert_eq!(wait_for_the_journal(root, Some(mark)), Some(mark), "it is not done yet");
        journal.taken(after);
        assert_eq!(wait_for_the_journal(root, Some(mark)), None);
        // A reading that ends late takes nothing back.
        journal.taken(before);
        assert_eq!(wait_for_the_journal(root, Some(mark)), None);
    }

    #[test]
    fn a_folder_nobody_reads_the_journal_of_waits_for_nothing() {
        let root = Path::new("/journal-reads/one");
        let journal = follow(root);
        assert_eq!(wait_for_the_journal(Path::new("/journal-reads/another"), None), None);
        let mark = wait_for_the_journal(root, None);
        assert!(mark.is_some());
        drop(journal);
        assert_eq!(wait_for_the_journal(root, None), None);
        assert_eq!(wait_for_the_journal(root, mark), None);
    }

    #[test]
    fn a_new_loop_answers_an_old_mark() {
        let root = Path::new("/journal-reads/again");
        let first = follow(root);
        let mark = wait_for_the_journal(root, None);
        assert!(mark.is_some());
        drop(first);
        let second = follow(root);
        assert_eq!(wait_for_the_journal(root, mark), mark, "the new loop read nothing yet");
        second.taken(second.begins());
        assert_eq!(wait_for_the_journal(root, mark), None);
    }
}
