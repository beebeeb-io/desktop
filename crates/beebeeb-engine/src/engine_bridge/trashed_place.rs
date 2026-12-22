//! 0.9.3: a name that only items in the Trash hold is free. Their rows stay in the state DB with their old path, so
//! what is on disk at such a path is either a leftover of the trashed item (its placeholder, or its trash has not
//! landed yet) or a new item of a person. This file tells the two apart and makes the new folders.

use super::*;
use crate::unknown_check::{entry_identity_at, EntryIdentity};
use std::sync::{Mutex, MutexGuard};

/// Held while rows are marked `Trashing` and their entries are removed from the sync folder. Between the two, a plain
/// file of a trashed item looks like a new one; whoever judges such a file waits here first and looks again.
static TRASH_LANDING: Mutex<()> = Mutex::new(());

pub(crate) fn trash_landing() -> MutexGuard<'static, ()> {
    TRASH_LANDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The app moved `file_id` to the Trash (the server has it): its rows are marked and, on Windows, what it left in the
/// sync folder is removed as for a trash made elsewhere (a file with changes that were not sent is kept as a copy).
///
/// A new file in the folder that was still waiting to upload goes with it and is not copied out: the queue has its bytes
/// (the staged copy), so it stays in the list of changes that are not sent, and [`put_back_unsent`] brings it back with
/// the folder. Only while the file on disk holds exactly those bytes; any other is kept as a copy.
pub(crate) fn trash_in_place(db: &StateDb, sync_root: &Path, file_id: &str) {
    let _landing = trash_landing();
    match db.mark_subtree_trashing(file_id) {
        Ok(mut marked) => {
            if cfg!(target_os = "windows") {
                for row in marked.iter_mut().filter(|row| !row.is_dir && row.file_id != file_id) {
                    if row.local_hash.is_none()
                        && row.fetched_hash.is_none()
                        && let Ok(Some(staged)) = db.staged_copy_of_new_file(&row.file_id)
                    {
                        row.local_hash = sha256_file_hex(Path::new(&staged)).ok();
                    }
                }
            }
            remove_pruned_placeholders(db, sync_root, &marked);
        }
        Err(e) => tracing::warn!(error = %e, "a trash made in the app could not be taken into the local state"),
    }
}

/// The app put `file_id` back from the Trash (the server has it back): its rows are live again, and the placeholder
/// pass makes their entries. An entry it had left behind goes first, so the item comes back once.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn restore_in_place(db: &StateDb, sync_root: &Path, file_id: &str) {
    let _landing = trash_landing();
    match db.untrash_restored(file_id) {
        Ok(back) => {
            remove_pruned_placeholders(db, sync_root, &back);
            put_back_unsent(db, sync_root, &back);
        }
        Err(e) => tracing::warn!(error = %e, "a restore made in the app could not be taken into the local state"),
    }
}

/// The new files among `back` (rows a restore made live) whose upload still waits: each is put back at its place from the
/// queue's staged copy, as it was before the trash. Only in its own folder and under a free name; else it is only
/// uploaded.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(super) fn put_back_unsent(db: &StateDb, sync_root: &Path, back: &[crate::state_db::PrunedRow]) {
    for row in back.iter().filter(|row| !row.is_dir) {
        let (Ok(Some(staged)), Ok(Some(now))) = (db.staged_copy_of_new_file(&row.file_id), db.get_file(&row.file_id))
        else {
            continue;
        };
        let rel = now.path.trim_matches('/');
        let Some(path) = EngineBridge::placeholder_path_under(sync_root, rel) else {
            continue;
        };
        // The one live item at `rel` is `id`.
        let only = |rel: &str, id: &str| {
            db.file_rows_at_path(rel).is_ok_and(|rows| {
                let mut live = rows.iter().filter(|at| at.status != FileStatus::Trashing).peekable();
                live.peek().is_some() && live.all(|at| at.file_id == id)
            })
        };
        let in_its_folder = match (rel.rsplit_once('/'), now.parent_id.as_deref()) {
            (None, None) => true,
            (Some((folder, _)), Some(id)) => only(folder, id),
            _ => false,
        };
        if !in_its_folder || !only(rel, &row.file_id) || std::fs::symlink_metadata(&path).is_ok() {
            continue;
        }
        let Some(dir) = path.parent().filter(|_| matches!(crate::name_alias::conflict_below(sync_root, &path), Ok(None)))
        else {
            continue;
        };
        // M13: a damaged copy never becomes the person's file; its upload finds the damage and says so.
        let damaged = match db.staged_payload_hash(&staged) {
            Ok(recorded) => recorded.is_some_and(|recorded| {
                !matches!(super::sha256_file_hex(Path::new(&staged)), Ok(hash) if hash == recorded)
            }),
            Err(_) => true,
        };
        if damaged {
            continue;
        }
        let put = std::fs::create_dir_all(dir).and_then(|()| copy_back(Path::new(&staged), &path));
        if let Err(e) = put {
            tracing::warn!(kind = ?e.kind(), "a restored file that was not sent could not be put back; it is only uploaded");
        }
    }
}

/// A folder on disk this much newer than its trashed row is not that row's: a folder made on this PC is always older than
/// its row, but for a clock that is off.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const MADE_LATER_SECS: i64 = 86_400;

/// Whether the folder at `dir` was made since the rows an older version left were settled
/// ([`StateDb::settle_trash_once`]): then it is no leftover of that version, whatever item had its name.
fn made_since_settled(db: &StateDb, dir: &Path) -> bool {
    let made = std::fs::symlink_metadata(dir)
        .and_then(|meta| meta.created())
        .ok()
        .and_then(|at| at.duration_since(UNIX_EPOCH).ok());
    match (made, db.trash_settled_at()) {
        (Some(made), Ok(Some(settled))) => made.as_secs() as i64 >= settled,
        _ => false,
    }
}

/// What a trash made in the app under an older version left in the sync folder (it marked the rows only), removed once:
/// after the list that says which items are still in the Trash (`settle_trash_once`), never for an item it lists
/// (`listed`). A file goes only when its placeholder names that item; one changed since is kept as a copy, as for a
/// trash made elsewhere, and one on this PC whose content was never recorded stays. An ordinary folder goes only when it
/// is empty, not newer than the item, made before this version settled the rows, and the item was in the Trash then
/// ([`StateDb::is_settling`]).
#[cfg(target_os = "windows")]
pub(super) fn remove_older_leftovers(
    db: &StateDb,
    sync_root: &Path,
    listed: &HashSet<String>,
) -> Result<(), EngineError> {
    let _landing = trash_landing();
    let mut rows = db.settled_trashed_rows()?;
    rows.retain_mut(|row| {
        let Some(path) = EngineBridge::placeholder_path_under(sync_root, &row.path) else {
            return false;
        };
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            return false;
        };
        if listed.contains(&row.file_id) || meta.is_dir() != row.is_dir {
            return false;
        }
        if row.is_dir {
            if entry_identity_at(&path) != EntryIdentity::NotPlaceholder {
                return true;
            }
            // A folder made on this PC has no identity on disk.
            row.was_trashing = false;
            if !db.is_settling(&row.file_id).unwrap_or(false) || made_since_settled(db, &path) {
                return false;
            }
            let made = meta.created().ok().and_then(|at| at.duration_since(UNIX_EPOCH).ok());
            let known = db.get_file(&row.file_id).ok().flatten().map(|entry| entry.modified_at);
            return match (made, known) {
                (Some(made), Some(known)) if known > 0 => made.as_secs() as i64 <= known + MADE_LATER_SECS,
                _ => false,
            };
        }
        row.local_hash.is_some()
            || row.fetched_hash.is_some()
            || crate::windows_cf::placeholders::placeholder_local_entry_trusting(&path, false)
                == LocalEntry::NothingLocal
    });
    if !rows.is_empty() {
        tracing::info!(items = rows.len(), "what an older version left of trashed items is removed");
    }
    remove_pruned_placeholders(db, sync_root, &rows);
    Ok(())
}

/// The folder an entry of the sync folder is in, as the state DB knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParentFolder {
    /// The sync folder itself.
    Root,
    /// A folder of the account.
    Live(String),
    /// No row says which folder it is.
    Unknown,
    /// Only trashed items hold its path, or that of a folder above it: nothing is sent into it, and nothing in it is
    /// sent to the top level instead.
    Trashed,
}

/// How deep a leftover folder is searched for something new.
const MAX_DEPTH: usize = 32;

impl EngineBridge {
    pub(crate) fn parent_folder_of(&self, sync_root: &Path, path: &Path) -> ParentFolder {
        let Some(parent_dir) = path.parent() else {
            return ParentFolder::Unknown;
        };
        if parent_dir == sync_root {
            return ParentFolder::Root;
        }
        let Some(rel) = relative_db_path(sync_root, parent_dir) else {
            return ParentFolder::Unknown;
        };
        let mut above = rel.as_str();
        loop {
            match self.db.get_file_by_path(above) {
                Ok(Some(row)) if row.status == FileStatus::Trashing => return ParentFolder::Trashed,
                Ok(Some(row)) if above.len() == rel.len() && row.is_dir() => return ParentFolder::Live(row.file_id),
                // A row that is somehow a file, or a live folder above one with no row yet.
                Ok(Some(_)) | Err(_) => return ParentFolder::Unknown,
                Ok(None) => {}
            }
            match above.rsplit_once('/') {
                Some((up, _)) => above = up,
                None => return ParentFolder::Unknown,
            }
        }
    }

    /// Whether the trash of the item at `rel`, or of a folder it is in, still waits to be sent.
    pub(crate) fn trash_waits_at(&self, rel: &str) -> bool {
        let mut above = rel;
        loop {
            let waits = self.db.file_rows_at_path(above).unwrap_or_default().iter().any(|row| {
                row.status == FileStatus::Trashing && self.db.has_waiting_trash(&row.file_id).unwrap_or(true)
            });
            if waits {
                return true;
            }
            match above.rsplit_once('/') {
                Some((up, _)) => above = up,
                None => return false,
            }
        }
    }

    /// The trashed row the plain file at `path` still is, of the `rows` that hold its path (all of them trashed):
    /// one whose trash waits to be sent, and whose size (and hash, when it has one) the file has. `None`: a new file.
    /// A row of the folder that had this name before is never it.
    pub(super) fn trashed_row_of_plain_file(
        &self,
        sync_root: &Path,
        rel: &str,
        path: &Path,
        rows: Vec<FileEntry>,
    ) -> Result<RowAtPath, EngineError> {
        drop(trash_landing());
        let size = match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => meta.len() as i64,
            // Its entry went with the trash that was landing.
            _ => return Ok(RowAtPath::NotWhollyOnDisk),
        };
        if self.db.is_kept_original_pending(rel)? {
            return Ok(RowAtPath::NotWhollyOnDisk);
        }
        let folder = self.parent_folder_of(sync_root, path);
        for row in rows {
            let of_another_folder = matches!(
                (&folder, &row.parent_id),
                (ParentFolder::Live(live), Some(parent)) if live != parent
            );
            if row.is_dir() || of_another_folder || row.size_bytes != size || !self.db.has_waiting_trash(&row.file_id)? {
                continue;
            }
            let same = match &row.content_hash {
                Some(recorded) => cached_sha256_file_hex(&row.file_id, path)? == *recorded,
                None => true,
            };
            if same {
                return Ok(RowAtPath::One(row));
            }
        }
        Ok(RowAtPath::None)
    }

    /// Whether a person put the entry at `path` there: no row of the account and no leftover of a trashed item. A
    /// folder counts when it is a new one or something in it is new. What cannot be read counts as not new.
    fn is_new_here(&self, sync_root: &Path, path: &Path, depth: usize) -> bool {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            return false;
        };
        if depth >= MAX_DEPTH || is_ignored_finder_name(name) || path_is_engine_internal(sync_root, path) {
            return false;
        }
        let (Some(rel), Ok(meta)) = (relative_db_path(sync_root, path), std::fs::symlink_metadata(path)) else {
            return false;
        };
        let Ok(rows) = self.db.file_rows_at_path(&rel) else {
            return false;
        };
        if rows.iter().any(|row| row.status != FileStatus::Trashing) {
            return false;
        }
        let plain = entry_identity_at(path) == EntryIdentity::NotPlaceholder;
        if meta.is_dir() {
            let new_folder = plain && rows.is_empty() && !self.db.is_removed_folder(&rel).unwrap_or(true);
            return new_folder || self.holds_something_new(sync_root, path, depth + 1);
        }
        if !meta.is_file() || !plain || self.db.is_kept_original(&rel).unwrap_or(true) {
            return false;
        }
        // Deleted and put back while the trash waits: it goes up once the trash landed.
        let still_it = rows.iter().any(|row| !row.is_dir() && row.size_bytes == meta.len() as i64);
        !(still_it && self.trash_waits_at(&rel))
    }

    fn holds_something_new(&self, sync_root: &Path, dir: &Path, depth: usize) -> bool {
        std::fs::read_dir(dir).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|entry| self.is_new_here(sync_root, &entry.path(), depth))
        })
    }

    /// The folder at `dir`, whose path only trashed items hold: made as a new folder (its id is returned) when it is
    /// one. A plain folder is new when it is empty or holds something new; the trashed folder's own placeholder only
    /// when it holds something new. `wanted`: the caller knows of something new in it. `None`: it is left as it is.
    pub(crate) fn folder_over_trashed(&self, sync_root: &Path, dir: &Path, wanted: bool) -> Option<String> {
        drop(trash_landing());
        if self.parent_folder_of(sync_root, dir) == ParentFolder::Trashed
            || !std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir())
        {
            return None;
        }
        let placeholder = match entry_identity_at(dir) {
            EntryIdentity::NotPlaceholder => false,
            EntryIdentity::Nameless => true,
            EntryIdentity::Unreadable => return None,
            EntryIdentity::Names(id) => {
                let id = self.db.resolve_alias(&id).ok()?.unwrap_or(id);
                // Another item's folder (renamed elsewhere, not followed on disk yet) is that item's.
                if self.db.get_file(&id).ok()?.is_some_and(|row| row.status != FileStatus::Trashing) {
                    return None;
                }
                true
            }
        };
        let empty = || std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none());
        // Over an item an older version may have left in the Trash, an empty folder may be its leftover until the list
        // that settles it came ([`remove_older_leftovers`]), unless it was made since. Over any other it is new.
        let may_be_leftover = || {
            let rows = relative_db_path(sync_root, dir).map(|rel| self.db.file_rows_at_path(&rel));
            let Some(Ok(rows)) = rows else {
                return true;
            };
            rows.iter().any(|row| self.db.is_settling(&row.file_id).unwrap_or(true))
        };
        let new_and_empty = !placeholder && empty() && (made_since_settled(&self.db, dir) || !may_be_leftover());
        if !wanted && !new_and_empty && !self.holds_something_new(sync_root, dir, 0) {
            return None;
        }
        // The folder is a new one from here on: it must not keep the trashed folder's identity, or a later delete or
        // rename of it would be read as one of the trashed folder.
        #[cfg(target_os = "windows")]
        if placeholder && let Err(e) = crate::windows_cf::registration_teardown::revert(dir) {
            tracing::warn!(kind = ?e.kind(), "a new folder over a trashed one: its old identity could not be taken off");
        }
        self.ensure_local_folder(sync_root, dir)
    }

    /// Make the folders above `path` that are not in the account, parents first, so what is new at `path` has a folder
    /// to go to. `may_make` is the caller's gate per folder. `true`: every folder above `path` is one of the account.
    pub(crate) fn make_folders_above(
        &self,
        sync_root: &Path,
        path: &Path,
        may_make: &dyn Fn(&Path) -> bool,
    ) -> bool {
        // As the scan (R3): none while the account's first file list is owed.
        if !matches!(self.db.get_sync_cursor(), Ok(Some(_))) {
            return false;
        }
        let mut dirs: Vec<&Path> = path.ancestors().skip(1).take_while(|dir| *dir != sync_root).collect();
        dirs.reverse();
        dirs.into_iter().all(|dir| {
            let Some(Ok(row)) = relative_db_path(sync_root, dir).map(|rel| self.db.get_file_by_path(&rel)) else {
                return false;
            };
            match row {
                Some(row) if row.status != FileStatus::Trashing => row.is_dir(),
                Some(_) => may_make(dir) && self.folder_over_trashed(sync_root, dir, true).is_some(),
                None => {
                    may_make(dir)
                        && entry_identity_at(dir) == EntryIdentity::NotPlaceholder
                        && self.ensure_local_folder(sync_root, dir).is_some()
                }
            }
        })
    }

    /// For a file that is not sent because only a trashed folder has its folder's name: when the file is new, its
    /// folders are made. `true`: they are, and the file can be judged again.
    pub(crate) fn make_folders_for_new_file(
        &self,
        sync_root: &Path,
        path: &Path,
        may_make: &dyn Fn(&Path) -> bool,
    ) -> bool {
        self.parent_folder_of(sync_root, path) == ParentFolder::Trashed
            && self.is_new_here(sync_root, path, 0)
            && self.make_folders_above(sync_root, path, may_make)
    }
}
