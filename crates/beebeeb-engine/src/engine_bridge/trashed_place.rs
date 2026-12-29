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
        // Put back where the item's entry goes: in its folder as that is on disk.
        let Some(path) = entry_place(db, sync_root, &row.file_id, rel) else {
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
///
/// 0.9.4: a file that is whole at its place and was deleted in the sync folder is no leftover: that delete took it away,
/// so it was put back there. It becomes an ordinary file, sent as a new one. Where the activity log cannot say so any
/// more, a whole file stays as it is, with the folders it is in.
#[cfg(target_os = "windows")]
pub(super) fn remove_older_leftovers(
    db: &StateDb,
    sync_root: &Path,
    listed: &HashSet<String>,
) -> Result<(), EngineError> {
    let _landing = trash_landing();
    let mut rows = db.settled_trashed_rows()?;
    rows.retain_mut(|row| {
        let Some(path) = EngineBridge::placeholder_path_under(sync_root, row.entry_path()) else {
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
    let rows = without_put_back(db, sync_root, rows)?;
    if !rows.is_empty() {
        tracing::info!(items = rows.len(), "what an older version left of trashed items is removed");
    }
    remove_pruned_placeholders(db, sync_root, &rows);
    Ok(())
}

/// `rows` ([`remove_older_leftovers`]) without the files a person put back, or may have.
#[cfg(target_os = "windows")]
fn without_put_back(
    db: &StateDb,
    sync_root: &Path,
    rows: Vec<crate::state_db::PrunedRow>,
) -> Result<Vec<crate::state_db::PrunedRow>, EngineError> {
    let (deleted, all_known) = db.items_deleted_here()?;
    // The item itself, or a folder it is in: the delete of a folder can be the only one that was noted.
    let deleted_here = |file_id: &str| -> Result<bool, EngineError> {
        let mut id = file_id.to_string();
        for _ in 0..MAX_DEPTH {
            if deleted.contains(&id) {
                return Ok(true);
            }
            match db.get_file(&id)?.and_then(|row| row.parent_id).filter(|parent| !parent.is_empty()) {
                Some(parent) => id = parent,
                None => break,
            }
        }
        Ok(false)
    };
    let (mut put_back, mut goes, mut stays_in) = (Vec::new(), Vec::new(), HashSet::new());
    for row in rows {
        let Some(place) = super::landing::put_back_at(db, sync_root, &row) else {
            goes.push(row);
            continue;
        };
        let was_deleted = deleted_here(&row.file_id)?;
        if !was_deleted && all_known {
            goes.push(row);
            continue;
        }
        stays_in.extend(place.ancestors().skip(1).take_while(|dir| *dir != sync_root).map(Path::to_path_buf));
        if was_deleted {
            put_back.push(row);
        }
    }
    if !stays_in.is_empty() {
        goes.retain(|row| {
            !row.is_dir
                || EngineBridge::placeholder_path_under(sync_root, row.entry_path())
                    .is_none_or(|dir| !stays_in.contains(&dir))
        });
    }
    // All of these are whole at their places: none is given back to be removed.
    super::landing::leave_what_was_put_back(db, sync_root, put_back);
    Ok(goes)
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

/// Whether the file at `place` is there with all its bytes.
pub(super) fn wholly_here(place: &Path) -> bool {
    #[cfg(target_os = "windows")]
    let whole = crate::windows_cf::placeholders::fully_on_disk(place);
    #[cfg(not(target_os = "windows"))]
    let whole = true;
    whole && std::fs::symlink_metadata(place).is_ok_and(|meta| meta.is_file())
}

/// How deep a leftover folder is searched for something new.
const MAX_DEPTH: usize = 32;

impl EngineBridge {
    /// The folder `path` is in ([`folder_at`]): `Unknown` is asked again, never read as the top level. So is one that may be
    /// another folder than the item whose place it has.
    pub(crate) fn parent_folder_of(&self, sync_root: &Path, path: &Path) -> ParentFolder {
        match path.parent().map_or(ParentFolder::Unknown, |dir| folder_at(&self.db, sync_root, dir)) {
            ParentFolder::Live(_) if crate::watcher::in_a_folder_in_doubt(self, sync_root, path) => ParentFolder::Unknown,
            folder => folder,
        }
    }

    /// Whether the trash of the item at `rel` (on disk), or of a folder it is in, still waits to be sent.
    pub(crate) fn trash_waits_at(&self, rel: &str) -> bool {
        let mut above = rel;
        loop {
            let waits = self.db.file_rows_at_disk(above).unwrap_or_default().iter().any(|row| {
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

    /// Whether the queued trash `op` waits because something is at its item's place that no scan has judged since (none
    /// looked, or a program has it open): the item put back, or a new one. The scan tells the two apart
    /// ([`Self::saved_over_a_delete`], [`Self::undo_delete_at`]).
    pub(super) fn trash_waits_for_a_look(&self, sync_root: &Path, op: &PendingOperation) -> Result<bool, EngineError> {
        let Some(file_id) = op.file_id.as_deref() else {
            return Ok(false);
        };
        let Some(row) = self.db.get_file(file_id)?.filter(|row| row.status == FileStatus::Trashing) else {
            return Ok(false);
        };
        let Some(place) = entry_place(&self.db, sync_root, &row.file_id, &row.path) else {
            return Ok(false);
        };
        // One look at its metadata: no file is opened here. An error that does not say it is gone counts as something there.
        if let Err(error) = std::fs::symlink_metadata(&place)
            && !crate::watcher::is_there_unread(&error)
        {
            self.trash_hold.nothing_there(&op.op_id);
            return Ok(false);
        }
        // Another item has the place: what is there is that one, and the scan knew it.
        let rel = self.db.disk_path_of(&row.file_id, &row.path)?;
        let rows = self.db.file_rows_at_disk(rel.trim_matches('/'))?;
        if rows.iter().any(|row| row.status != FileStatus::Trashing) {
            self.trash_hold.nothing_there(&op.op_id);
            return Ok(false);
        }
        Ok(self.trash_hold.waits_for_a_look(&op.op_id, &place))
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
            Err(error) if crate::watcher::is_there_unread(&error) => return Ok(RowAtPath::NotRead),
            // Its entry went with the trash that was landing.
            _ => return Ok(RowAtPath::NotWhollyOnDisk),
        };
        if self.db.is_kept_original_pending(rel)? {
            return Ok(RowAtPath::NotWhollyOnDisk);
        }
        let folder = self.parent_folder_of(sync_root, path);
        if let Some(row) = self.saved_over_a_delete(path, &folder, &rows)? {
            return Ok(RowAtPath::One(row));
        }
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

    /// 0.9.4: the item whose delete the plain file at `path` takes back: a program that saves by delete and write, or the
    /// file put back. Its bytes are the item's next version then, or the same ones. Only the one file of `rows` whose own
    /// trash nobody sent yet, in the same live folder, and only when what is there can be sent as an edit of it (or the item
    /// is one somebody else shared): in every other case the file is a new item.
    fn saved_over_a_delete(
        &self,
        path: &Path,
        folder: &ParentFolder,
        rows: &[FileEntry],
    ) -> Result<Option<FileEntry>, EngineError> {
        let folder = match folder {
            ParentFolder::Root => "",
            ParentFolder::Live(id) => id.as_str(),
            ParentFolder::Unknown | ParentFolder::Trashed => return Ok(None),
        };
        let mut deleted = Vec::new();
        for row in rows {
            if !row.is_dir()
                && row.parent_id.as_deref().unwrap_or_default() == folder
                && self.db.rows_of_unsent_trash(&row.file_id)?.is_some()
            {
                deleted.push(row.file_id.as_str());
            }
        }
        let [file_id] = deleted[..] else {
            return Ok(None);
        };
        // A delete that was tried and failed can be hours old (no connection): other bytes written there since are a new
        // file, the same ones are the file put back.
        if self.db.trash_was_tried(file_id)?
            && !matches!(sync_folder_content(&self.db, file_id, path, None)?, SyncFolderContent::Agreed)
        {
            return Ok(None);
        }
        // For an item somebody else shared, what cannot be sent is held and listed as its edit.
        if !(is_shared_item(&self.db, file_id)? || self.can_be_its_edit(file_id, path)?)
            || !self.db.undo_unsent_trash(file_id, &HashSet::from([file_id.to_string()]))? {
            return Ok(None);
        }
        tracing::info!("upload driver: a deleted file has bytes at its place again; its delete is not sent");
        // 0.9.5: a file put back from the Recycle Bin is an ordinary file; it is the item's placeholder again.
        #[cfg(target_os = "windows")]
        match crate::windows_cf::placeholders::stamp_if_agreed_put_back(&self.db, file_id, path) {
            // Renamed elsewhere meanwhile: its entry can be moved at the next tick.
            Ok(true) => drop(self.db.try_moved_place_now(file_id)?),
            Ok(false) => {}
            Err(e) => tracing::warn!(file_id = %file_id, error = %e, "a file put back could not be made the row's placeholder again"),
        }
        Ok(self.db.get_file(file_id)?)
    }

    /// Whether the ordinary file at `path` can be sent as an edit of `file_id`, or is what the account has already: its
    /// content was agreed at a known version, or an upload of it still waits (its landing gives the base).
    pub(crate) fn can_be_its_edit(&self, file_id: &str, path: &Path) -> Result<bool, EngineError> {
        Ok(match sync_folder_content(&self.db, file_id, path, None)? {
            SyncFolderContent::Agreed | SyncFolderContent::Changed { base: Some(_) } => true,
            SyncFolderContent::Queued => self.db.has_waiting_upload(file_id)?,
            _ => false,
        })
    }

    /// The files of `rows` whose bytes are wholly on this PC, at their own place. Read once per undo: they are looked at
    /// for edits again.
    fn wholly_here_of(&self, sync_root: &Path, rows: &[crate::state_db::PrunedRow]) -> HashSet<String> {
        rows.iter()
            .filter(|row| {
                !row.is_dir
                    && EngineBridge::placeholder_path_under(sync_root, row.entry_path())
                        .is_some_and(|place| wholly_here(&place) && is_items_own(&self.db, &place, &row.file_id))
            })
            .map(|row| row.file_id.clone())
            .collect()
    }

    /// 0.9.6: the folder at `path` is the live item `item`, and it came back as an ordinary folder: it was deleted and put
    /// back before its own delete was handled. The deletes of what is in it that still wait are taken back. Removes no file,
    /// row or entry.
    pub(crate) fn folder_is_back(&self, sync_root: &Path, path: &Path, item: &str) {
        let taken_back = (|| -> Result<usize, EngineError> {
            let id = item_id_of(&self.db, item)?;
            let (Some(row), Some(rel)) = (self.db.get_file(&id)?, relative_db_path(sync_root, path)) else {
                return Ok(0);
            };
            if !row.is_dir()
                || row.status == FileStatus::Trashing
                || !same_place(&self.db.disk_path_of(&id, &row.path)?, &rel)
            {
                return Ok(0);
            }
            // The look at a large folder takes longer than the trashes wait.
            self.trash_hold.delete_arrived();
            let _landing = trash_landing();
            let longest = crate::watcher::TRASH_HELD_SECS;
            let rows = self.db.rows_of_held_trashes_inside(&id, now_secs(), longest)?;
            if rows.is_empty() {
                return Ok(0);
            }
            let here = self.wholly_here_of(sync_root, &rows);
            Ok(self.db.take_back_held_trashes_inside(&id, now_secs(), longest, &here)?)
        })();
        match taken_back {
            Ok(0) => {}
            Ok(count) => {
                // What did not come back with it is made again.
                crate::state_db::note_places_freed();
                tracing::info!(
                    files = count,
                    "sync folder: a deleted folder was put back; the deletes in it are not sent"
                );
            }
            Err(e) => tracing::warn!(
                error = %e,
                "sync folder: the deletes in a folder that was put back could not be taken back"
            ),
        }
    }

    /// 0.9.4: the placeholder at `path` (or a folder that was none yet, by its file id) is an item that was deleted here,
    /// and its trash still waits: Ctrl+Z, or a restore from the Recycle Bin. The delete is taken back, a
    /// folder's with what went with it. `true`: it is.
    pub(crate) fn undo_delete_at(&self, sync_root: &Path, path: &Path) -> bool {
        let seen = entry_identity_at(path);
        let (named, plain) = match &seen {
            EntryIdentity::Names(named) => (named.clone(), None),
            EntryIdentity::NotPlaceholder if path.is_dir() => match crate::watcher::deleted_plain_folder(self, path) {
                Some((folder, item)) => (item, Some(folder)),
                None => return false,
            },
            _ => return false,
        };
        let _landing = trash_landing();
        // A delete in the app took the entry away while this waited for it.
        if entry_identity_at(path) != seen {
            return false;
        }
        let mut asked = false;
        let undone = (|| -> Result<bool, EngineError> {
            let id = item_id_of(&self.db, &named)?;
            let (Some(row), Some(rel)) = (self.db.get_file(&id)?, relative_db_path(sync_root, path)) else {
                return Ok(false);
            };
            if row.status != FileStatus::Trashing
                || row.is_dir() != path.is_dir()
                || !same_place(&self.db.disk_path_of(&id, &row.path)?, &rel)
            {
                return Ok(false);
            }
            if let Some(rows) = self.db.rows_of_unsent_trash(&id)? {
                // The look at a large folder takes longer than the trash waits.
                self.trash_hold.delete_arrived();
                let here = self.wholly_here_of(sync_root, &rows);
                return Ok(self.db.undo_unsent_trash(&id, &here)?);
            }
            // 0.9.5: a folder deleted here, whose delete reached the account less than a day ago, is put back with what
            // went with that delete. A file, or a folder somebody else shared, waits for the account's Trash.
            if !row.is_dir()
                || self.db.get_file_contract_state(&id)?.is_some_and(|item| item.is_shared())
                || (self.db.has_pending_trash(&id)? && !self.db.trash_is_being_sent(&id)?)
            {
                return Ok(false);
            }
            let Some(rows) = self.db.rows_of_sent_folder_trash(&id, now_secs())? else {
                return Ok(false);
            };
            self.trash_hold.delete_arrived();
            let here = self.wholly_here_of(sync_root, &rows);
            let restore = self.finder_operation(
                OperationKind::RestoreFile,
                Some(id.clone()),
                None,
                None,
                serde_json::json!({ "operation": "restore_file" }),
                None,
                None,
                None,
            )?;
            // Live here and asked for in one step: with only the first, the account would keep it in the Trash unseen.
            asked = self.db.take_back_sent_folder_trash(&id, now_secs(), &here, &restore)?.is_some();
            Ok(asked)
        })();
        match undone {
            Ok(true) => {
                if asked {
                    tracing::info!("upload driver: a deleted item was put back; the account is asked to restore it");
                } else {
                    tracing::info!("upload driver: a delete was taken back before it was sent");
                }
                if let Some(folder) = plain {
                    crate::watcher::plain_folder_is_back(self, folder, &named);
                }
                // What did not come back with it is made again.
                crate::state_db::note_places_freed();
                true
            }
            Ok(false) => false,
            Err(e) => {
                tracing::warn!(error = %e, "upload driver: whether a delete was taken back could not be read");
                false
            }
        }
    }

    /// 0.9.4: the entry at `path` was put back into the sync folder from outside it (a restore from the Recycle Bin), and
    /// its item is in the Trash with no delete of it left to take back: the account is asked to restore it (after the
    /// delete, when that is being sent in this very moment). Its row
    /// follows when the account says so. Only at its own place, and only for such an event: an entry of a trashed item that
    /// a walk finds is a leftover.
    pub(crate) fn restore_put_back(&self, sync_root: &Path, path: &Path) {
        let EntryIdentity::Names(named) = entry_identity_at(path) else {
            return;
        };
        let _landing = trash_landing();
        let item = (|| -> Result<Option<String>, rusqlite::Error> {
            let id = item_id_of(&self.db, &named)?;
            let (Some(row), Some(rel)) = (self.db.get_file(&id)?, relative_db_path(sync_root, path)) else {
                return Ok(None);
            };
            // Only its owner can restore a shared item, and a request that waits would keep it away when they do.
            if self.db.get_file_contract_state(&id)?.is_some_and(|item| item.is_shared()) {
                return Ok(None);
            }
            // 0.9.5: a folder put back after its delete reached the account is restored with what went with it by
            // `undo_delete_at`, within a day; after that it is a new folder here and the Trash keeps it. One of which
            // nothing was kept (an older version deleted it) is asked for as a file is; not one in a folder somebody else
            // shared, which is in its owner's Trash.
            if row.is_dir() && (self.db.has_trash_undo(&id)? || self.is_in_a_share(&id)?) {
                return Ok(None);
            }
            Ok((row.status == FileStatus::Trashing
                && same_place(&self.db.disk_path_of(&id, &row.path)?, &rel)
                && (!self.db.has_pending_trash(&id)? || self.db.trash_is_being_sent(&id)?))
            .then_some(id))
        })();
        let queued = match item {
            Ok(None) => return,
            Ok(Some(id)) => self.enqueue_finder_operation(
                OperationKind::RestoreFile,
                Some(id),
                None,
                None,
                serde_json::json!({ "operation": "restore_file" }),
                None,
                None,
                None,
                crate::state_db::QueuedRow::Unchanged,
            ),
            Err(e) => Err(e.into()),
        };
        match queued {
            Ok(_) => tracing::info!("upload driver: a deleted item was put back; the account is asked to restore it"),
            Err(e) => tracing::warn!(error = %e, "upload driver: a deleted item that was put back could not be restored"),
        }
    }

    /// 0.9.4: whether `error` refuses the trash `op` for good, of an item somebody else shared with this person or that
    /// this person put in their folder, or ends it as the step of a save it was. Not a refusal that ends by itself or by what the person does about the account.
    pub(super) fn is_refused_shared_trash(&self, op: &PendingOperation, error: &anyhow::Error) -> bool {
        let refused = error_http_status(error) == Some(403)
            || engine_cause::<crate::api_client::ProtectedFolderRefused>(error).is_some()
            || engine_cause::<super::shared_create::SavedUnderOtherCapitals>(error).is_some();
        let Some(file_id) = op.file_id.as_deref().filter(|_| refused && op.kind == OperationKind::TrashFile) else {
            return false;
        };
        let shared = |id: &str| is_shared_item(&self.db, id).unwrap_or(false);
        engine_cause::<crate::api_client::AccountRefused>(error).is_none()
            && (super::parent_trashed::is_shared(op)
                || shared(file_id)
                || matches!(self.db.get_file(file_id), Ok(Some(row)) if row.parent_id.as_deref().is_some_and(shared)))
    }

    /// Whether the folder the item `file_id` is in is one somebody else shared, or in one.
    pub(super) fn is_in_a_share(&self, file_id: &str) -> Result<bool, rusqlite::Error> {
        let Some(row) = self.db.get_file(file_id)? else {
            return Ok(false);
        };
        let place = self.db.place_of_new(row.parent_id.as_deref())?;
        Ok(matches!(place, crate::state_db::PlaceOfNew::Share(_)))
    }

    /// 0.9.4: whether no earlier try of the trash `op` reached the server.
    pub(super) fn trash_was_never_sent(op: &PendingOperation) -> bool {
        op.kind == OperationKind::TrashFile
            && (op.attempts == 0 || op.last_error.as_deref() == Some(crate::state_db::NO_CONNECTION))
    }

    /// 0.9.4: whether no try of the trash `op` of a shared item has reached the server, this one, which failed with `error`,
    /// included: only a request that got no connection is known not to have.
    pub(super) fn trash_never_left(&self, op: &PendingOperation, error: &anyhow::Error) -> bool {
        Self::trash_was_never_sent(op)
            && error
                .chain()
                .any(|cause| cause.downcast_ref::<reqwest::Error>().is_some_and(reqwest::Error::is_connect))
            && op.file_id.as_deref().is_some_and(|id| is_shared_item(&self.db, id).unwrap_or(false))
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
        let Ok(rows) = self.db.file_rows_at_disk(&rel) else {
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
        if matches!(self.parent_folder_of(sync_root, dir), ParentFolder::Trashed | ParentFolder::Unknown)
            || !std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir())
        {
            return None;
        }
        let placeholder = match entry_identity_at(dir) {
            EntryIdentity::NotPlaceholder => false,
            EntryIdentity::Nameless => true,
            EntryIdentity::Unreadable => return None,
            EntryIdentity::Names(id) => {
                let id = item_id_of(&self.db, &id).ok()?;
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
        dirs.into_iter().all(|dir| match folder_at(&self.db, sync_root, dir) {
            ParentFolder::Root | ParentFolder::Live(_) => true,
            ParentFolder::Trashed => may_make(dir) && self.folder_over_trashed(sync_root, dir, true).is_some(),
            ParentFolder::Unknown => {
                may_make(dir)
                    && match entry_identity_at(dir) {
                        EntryIdentity::NotPlaceholder => self.ensure_local_folder(sync_root, dir).is_some(),
                        // The placeholder of a folder that is gone from the account: something new is in it, so it is a
                        // new folder, as over a trashed one.
                        EntryIdentity::Names(_) => self.folder_over_trashed(sync_root, dir, true).is_some(),
                        EntryIdentity::Nameless | EntryIdentity::Unreadable => false,
                    }
            }
        })
    }

    /// For a file that is not sent because only a trashed folder has its folder's name, or because its folder has no row
    /// yet: when the file is new, its folders are made. `true`: they are, and the file can be judged again.
    pub(crate) fn make_folders_for_new_file(
        &self,
        sync_root: &Path,
        path: &Path,
        may_make: &dyn Fn(&Path) -> bool,
    ) -> bool {
        matches!(self.parent_folder_of(sync_root, path), ParentFolder::Trashed | ParentFolder::Unknown)
            && self.is_new_here(sync_root, path, 0)
            && self.make_folders_above(sync_root, path, may_make)
    }
}
