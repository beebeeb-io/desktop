//! 0.9.4 (Windows): a synced file, or a folder made here, deleted while the app was closed. No callback told of the
//! delete, so the app cannot know whether the person meant it, and it never guesses: it comes back in the folder, online
//! only.
//!
//! - A full walk that saw the whole folder says which files are not where their rows are ([`Walk`]). It remembers a
//!   number per entry and opens nothing.
//! - Each of them is looked at twice, [`BETWEEN_LOOKS`] apart: its place is empty (not merely unreadable), its folder
//!   lists, the sync folder is the same folder, and no entry the walk had no row for, or one beside it, is that file
//!   under another name.
//! - Nor one whose content another file here has ([`with_a_copy_here`]): a plain file renamed or moved while the app was
//!   closed got a row of its own at its new place.
//! - Then its row is online only (`StateDb::missing_files_back_online`, which refuses a row with anything not sent),
//!   and one placeholder pass makes the entries. When the app ends between the two, the next start's pass makes them.
//!
//! A folder comes back with what was in it ([`folder_comes_back`]). One the account made is only online by its row, so the
//! placeholder pass makes it again at once; the files that were in it are found missing by one more walk ([`WALK_AGAIN`]).
//!
//! Whatever is not certain is left for the next full walk (an hour, or the next start).

use super::scan::{list_dir, ListedKind};
use super::*;
use crate::state_db::LocalFile;
use crate::unknown_check::{entry_identity_at, EntryIdentity};
use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};

const ACTIVE: bool = cfg!(any(target_os = "windows", test));
const BETWEEN_LOOKS: Duration = Duration::from_secs(60);
/// Files looked at in one tick, and entries opened for their identity in one tick or after one walk.
const PER_TICK: usize = 2_000;
/// Files taken from one walk; the rest wait for the next one.
const PER_WALK: usize = 20_000;
/// Files here by their rows, in a folder that was not there: one more full walk after this, when the folder is back.
const WALK_AGAIN: Duration = Duration::from_secs(3 * 60);
/// Rows read per hold of the database lock.
const PAGE: usize = 5_000;

/// A stored path as a number, whatever its case. Two paths with one number: a missing file is not noticed.
fn key(rel: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    rel.trim_matches('/').to_lowercase().hash(&mut hasher);
    hasher.finish()
}

/// The file id of the folder `dir`, from its parent's listing. `None`: not known.
fn folder_id(dir: &Path) -> Option<u64> {
    let name = dir.file_name()?.to_string_lossy().to_lowercase();
    let listed = list_dir(dir.parent()?).ok()?;
    let mut found = listed
        .iter()
        .filter(|entry| entry.kind == ListedKind::Dir && entry.name.to_string_lossy().to_lowercase() == name);
    let folder = found.next()?;
    if found.next().is_some() {
        return None;
    }
    #[cfg(unix)]
    return Some(folder.stamp.inode_and_change.0);
    #[cfg(not(unix))]
    folder.stamp.identity.map(|(_, id)| id)
}

/// What one full walk saw.
pub(super) struct Walk {
    root: u64,
    seen: RefCell<HashSet<u64>>,
    /// The files no row was found for, with their size: a missing file may be one of them.
    rowless: RefCell<Vec<(PathBuf, u64)>>,
    /// The sizes of the files with a name that is never sent: one of them may be a missing file too. Not counted.
    unsent_sizes: RefCell<HashSet<u64>>,
    /// Those files themselves, [`PER_TICK`] at most: a placeholder among them names its item, whatever its size is now.
    unsent: RefCell<Vec<PathBuf>>,
    too_many: Cell<bool>,
}

impl Walk {
    pub(super) fn saw_folder(&self, sync_root: &Path, path: &Path) {
        if let Some(rel) = crate::engine_bridge::relative_db_path(sync_root, path) {
            self.seen.borrow_mut().insert(key(&rel));
        }
    }

    pub(super) fn saw_file(&self, sync_root: &Path, path: &Path, len: u64, has_row: bool) {
        self.saw_folder(sync_root, path);
        let never_sent = || {
            path.file_name().and_then(|name| name.to_str()).is_some_and(crate::engine_bridge::is_ignored_finder_name)
        };
        if !has_row && never_sent() {
            self.unsent_sizes.borrow_mut().insert(len);
            let mut unsent = self.unsent.borrow_mut();
            if unsent.len() < PER_TICK {
                unsent.push(path.to_path_buf());
            }
        } else if !has_row {
            let mut rowless = self.rowless.borrow_mut();
            if rowless.len() < PER_TICK {
                rowless.push((path.to_path_buf(), len));
            } else {
                self.too_many.set(true);
            }
        }
    }

    fn saw(&self, rel: &str) -> bool {
        self.seen.borrow().contains(&key(rel))
    }
}

/// The files found missing, between their looks. Part of [`ScanMemo`].
#[derive(Default)]
pub(super) struct MissingFiles {
    root: u64,
    found: VecDeque<LocalFile>,
    /// Missing at the first look, and when that was.
    once: VecDeque<(LocalFile, Instant)>,
    /// Made online only since the last placeholder pass was asked for.
    back: usize,
    /// One more full walk is due then ([`WALK_AGAIN`]).
    walk_again: Option<Instant>,
    /// It was asked for: once a run, as a folder can stay away for long (its new name is one Windows refuses).
    walks_again: bool,
}

impl MissingFiles {
    fn idle(&self) -> bool {
        self.found.is_empty() && self.once.is_empty()
    }

    /// A full walk begins. `None`: nothing is remembered of it (another system, the last walk's files still have a
    /// look to come, the account's first list is owed, or the sync folder cannot be told from another).
    pub(super) fn walk_begins(&self, bridge: &EngineBridge, sync_root: &Path, full: bool) -> Option<Walk> {
        if !ACTIVE || !full || !self.idle() || !matches!(bridge.db().get_sync_cursor(), Ok(Some(_))) {
            return None;
        }
        Some(Walk {
            root: folder_id(sync_root)?,
            seen: RefCell::default(),
            rowless: RefCell::default(),
            unsent_sizes: RefCell::default(),
            unsent: RefCell::default(),
            too_many: Cell::new(false),
        })
    }

    /// Whether the one more full walk is due; `true` once.
    pub(super) fn walk_is_due(&mut self) -> bool {
        let due = self.walk_again.is_some_and(|at| Instant::now() >= at);
        if due {
            self.walk_again = None;
        }
        due
    }

    /// `walk` ended and read every folder.
    pub(super) fn walk_ended(&mut self, bridge: &EngineBridge, walk: &Walk) {
        let mut folder_gone = false;
        let found = missing_from(bridge, walk, &mut folder_gone);
        if folder_gone && !self.walks_again {
            self.walks_again = true;
            self.walk_again = Some(Instant::now() + WALK_AGAIN);
        }
        let found = match found {
            Ok(found) => found,
            Err(e) => {
                tracing::debug!(error = %e, "enumeration scan: the rows could not be compared with the folder");
                return;
            }
        };
        if found.is_empty() || walk.too_many.get() {
            return;
        }
        // A file moved or renamed while the app was closed is not missing: an entry without a row names it, or (no
        // placeholder any more) has its size.
        let mut elsewhere = HashSet::new();
        let mut sizes = walk.unsent_sizes.borrow().clone();
        for (path, len) in walk.rowless.borrow().iter() {
            sizes.insert(*len);
            match named_at(bridge, path) {
                Ok(Some(id)) => drop(elsewhere.insert(id)),
                Ok(None) => {}
                Err(()) => return,
            }
        }
        // One of these that cannot be read says nothing: its size still counts.
        for path in walk.unsent.borrow().iter() {
            if let Ok(Some(id)) = named_at(bridge, path) {
                elsewhere.insert(id);
            }
        }
        self.root = walk.root;
        self.found = found
            .into_iter()
            .filter(|file| {
                !elsewhere.contains(&file.file_id) && (file.is_dir || !sizes.contains(&(file.size_bytes as u64)))
            })
            .collect();
        if !self.found.is_empty() {
            tracing::info!(
                missing = self.found.len(),
                "enumeration scan: synced files are not in the folder; looked at again before they come back"
            );
        }
    }

    /// The looks that are due now. Nothing while deletes are arriving: theirs are on their way to their rows.
    pub(super) fn look(&mut self, bridge: &EngineBridge, sync_root: &Path) {
        if self.idle() || bridge.trash_hold.is_armed() {
            return;
        }
        let due = |once: &VecDeque<(LocalFile, Instant)>| {
            once.front().is_some_and(|(_, first)| first.elapsed() >= BETWEEN_LOOKS)
        };
        if self.found.is_empty() && !due(&self.once) {
            return;
        }
        if folder_id(sync_root) != Some(self.root) {
            tracing::warn!("enumeration scan: the sync folder is another one or cannot be read; nothing comes back");
            self.found.clear();
            self.once.clear();
            return;
        }
        let mut folders = Folders::default();
        let mut gone = Vec::new();
        for _ in 0..PER_TICK {
            if !due(&self.once) {
                break;
            }
            let Some((file, first)) = self.once.pop_front() else { break };
            match folders.look(bridge, sync_root, &file) {
                Look::Missing => gone.push(file),
                Look::NotMissing => {}
                Look::Later => {
                    self.once.push_front((file, first));
                    break;
                }
            }
        }
        for _ in 0..PER_TICK {
            let Some(file) = self.found.pop_front() else { break };
            match folders.look(bridge, sync_root, &file) {
                Look::Missing => self.once.push_back((file, Instant::now())),
                Look::NotMissing => {}
                Look::Later => {
                    self.found.push_front(file);
                    break;
                }
            }
        }
        let gone_folders: Vec<LocalFile> = gone.extract_if(.., |file| file.is_dir).collect();
        self.back += gone_folders.iter().map(|folder| folder_comes_back(bridge, sync_root, &folder.file_id)).sum::<usize>();
        if !gone.is_empty() {
            match with_a_copy_here(bridge, sync_root, &gone) {
                Ok(copied) => gone.retain(|file| file.local_hash.as_ref().is_none_or(|hash| !copied.contains(hash))),
                Err(e) => {
                    tracing::warn!(error = %e, "enumeration scan: missing files could not be compared with the other files; left as they are");
                    gone.clear();
                }
            }
        }
        if !gone.is_empty() {
            match bridge.db().missing_files_back_online(&gone) {
                Ok(back) => self.back += back,
                Err(e) => tracing::warn!(error = %e, "enumeration scan: missing files could not be made online only"),
            }
        }
        if self.idle() && self.back > 0 {
            tracing::info!(back = self.back, "enumeration scan: files missing here come back, online only");
            self.back = 0;
            #[cfg(target_os = "windows")]
            crate::backup_protect::restore_placeholders_soon(bridge.db_arc(), sync_root);
        }
    }
}

/// The live folder `item` is not at its place any more, and that was no delete of the person that can be sent: it is only
/// online again with everything in it, so the placeholder pass makes it. While something that was in it waits at another
/// place for its rename to be sent, only the folder itself; the next full walk finds the rest. Returns how many rows.
pub(super) fn folder_comes_back(bridge: &EngineBridge, sync_root: &Path, item: &str) -> usize {
    let db = bridge.db();
    let row = match item_id_of(db, item).and_then(|id| db.get_file(&id)) {
        Ok(Some(row)) if row.is_dir() && row.status != crate::state_db::FileStatus::Trashing => row,
        _ => return 0,
    };
    // Renamed or moved, here or elsewhere, and not done: it is not gone.
    let renames = bridge.renames_waiting();
    if renames.takes_along(&row.file_id)
        || !db.disk_path_of(&row.file_id, &row.path).is_ok_and(|at| same_place(&at, &row.path))
        || !matches!(db.has_queued_create_for(&row.file_id, None), Ok(false))
    {
        return 0;
    }
    let gone = EngineBridge::placeholder_path_under(sync_root, &row.path)
        .is_some_and(|place| std::fs::symlink_metadata(place).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound));
    if !gone || !sync_root.is_dir() {
        return 0;
    }
    if !renames.holds(&row.file_id) {
        return crate::backup_protect::mark_missing_cloud_only(db, sync_root, &row.path);
    }
    use crate::state_db::FileStatus;
    usize::from(db.set_status_if(&row.file_id, FileStatus::Local, FileStatus::CloudOnly).unwrap_or(false))
}

/// The files and folders whose rows say they are on this PC and that `walk` did not see, in folders it did see.
/// `folder_gone`: some file is in a folder it did not see.
fn missing_from(
    bridge: &EngineBridge,
    walk: &Walk,
    folder_gone: &mut bool,
) -> Result<Vec<LocalFile>, rusqlite::Error> {
    let mut missing = Vec::new();
    let mut after = i64::MIN;
    loop {
        let page = bridge.db().local_files_after(after, PAGE)?;
        let Some(last) = page.last() else { break };
        after = last.rowid;
        for file in page {
            let rel = file.path.trim_matches('/');
            let folder_seen = rel.rsplit_once('/').is_none_or(|(folder, _)| walk.saw(folder));
            *folder_gone |= !folder_seen;
            if folder_seen && !walk.saw(rel) {
                missing.push(file);
                if missing.len() >= PER_WALK {
                    return Ok(missing);
                }
            }
        }
    }
    Ok(missing)
}

/// The contents of `missing` that another synced file, whose own entry is on this PC, has too. All rows are read once,
/// in pages: no index has the content.
fn with_a_copy_here(
    bridge: &EngineBridge,
    sync_root: &Path,
    missing: &[LocalFile],
) -> Result<HashSet<String>, rusqlite::Error> {
    let db = bridge.db();
    let ids: HashSet<&str> = missing.iter().map(|file| file.file_id.as_str()).collect();
    let mut asked: HashSet<&str> = missing.iter().filter_map(|file| file.local_hash.as_deref()).collect();
    let mut copied = HashSet::new();
    let mut after = i64::MIN;
    while !asked.is_empty() {
        let page = db.local_files_after(after, PAGE)?;
        let Some(last) = page.last() else { break };
        after = last.rowid;
        for file in &page {
            let Some(hash) = file.local_hash.as_deref().filter(|hash| asked.contains(hash)) else { continue };
            if !ids.contains(file.file_id.as_str())
                && entry_place(db, sync_root, &file.file_id, &file.path)
                    .is_some_and(|place| place.is_file() && crate::engine_bridge::is_items_own(db, &place, &file.file_id))
            {
                asked.remove(hash);
                copied.insert(hash.to_string());
            }
        }
    }
    Ok(copied)
}

/// The item the entry at `path` is, by its placeholder. `Ok(None)`: it names none. `Err`: not known.
fn named_at(bridge: &EngineBridge, path: &Path) -> Result<Option<String>, ()> {
    match entry_identity_at(path) {
        EntryIdentity::Names(id) => item_id_of(bridge.db(), &id).map(Some).map_err(drop),
        EntryIdentity::NotPlaceholder | EntryIdentity::Nameless => Ok(None),
        EntryIdentity::Unreadable => Err(()),
    }
}

enum Look {
    Missing,
    /// It is there, or it is not certain that it is not.
    NotMissing,
    /// This tick opened enough entries.
    Later,
}

/// The folders one tick looked into, each once.
#[derive(Default)]
struct Folders {
    /// The items the files of a folder are. `None`: the folder does not list, holds more than [`PER_WALK`] files, or has
    /// one that cannot be read. One with more than a tick may open gets a tick of its own.
    named: HashMap<PathBuf, Option<HashSet<String>>>,
    opened: usize,
}

impl Folders {
    fn look(&mut self, bridge: &EngineBridge, sync_root: &Path, file: &LocalFile) -> Look {
        let Some(path) = EngineBridge::placeholder_path_under(sync_root, &file.path) else {
            return Look::NotMissing;
        };
        if !std::fs::symlink_metadata(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            return Look::NotMissing;
        }
        let Some(folder) = path.parent() else {
            return Look::NotMissing;
        };
        if file.is_dir {
            // Its delete may still be judged, and then it goes to the Trash.
            let certain = !local_folders::folder_gone_here(&path) && list_dir(folder).is_ok();
            return if certain { Look::Missing } else { Look::NotMissing };
        }
        if !self.named.contains_key(folder) {
            let files: Option<Vec<PathBuf>> = list_dir(folder).ok().map(|listed| {
                listed
                    .into_iter()
                    .filter(|entry| entry.kind == ListedKind::File)
                    .map(|entry| folder.join(entry.name))
                    .collect()
            });
            let files = files.filter(|files| files.len() <= PER_WALK);
            let count = files.as_ref().map_or(0, Vec::len);
            if self.opened > 0 && self.opened + count > PER_TICK {
                return Look::Later;
            }
            self.opened += count;
            let named = files.and_then(|files| {
                let mut ids = HashSet::new();
                for path in files {
                    ids.extend(named_at(bridge, &path).ok()?);
                }
                Some(ids)
            });
            self.named.insert(folder.to_path_buf(), named);
        }
        match self.named.get(folder) {
            Some(Some(ids)) if !ids.contains(&file.file_id) => Look::Missing,
            _ => Look::NotMissing,
        }
    }
}
