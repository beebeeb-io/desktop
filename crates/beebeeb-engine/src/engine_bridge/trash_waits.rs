//! 0.9.4 (Windows): a delete in the app of an item in a folder somebody else shared. Its owner's Trash takes it, and only
//! the owner can put it back from there. So it goes through the queue and waits as a delete in File Explorer does
//! (`watcher/trash_hold.rs`), and until it is sent, Undo takes it out of the queue again.

use super::trashed_place::wholly_here;
use super::*;
use crate::unknown_check::EntryIdentity;
use std::collections::HashSet;

impl EngineBridge {
    /// Queue the trash of `file_id`, due after the wait, and take its entry out of the sync folder. `false`: nothing is
    /// queued and the item is live; the caller sends the delete itself. So for an item whose entry cannot go: an entry
    /// that stays would take the waiting delete back. A folder that holds something that is not sent, or a file the sync
    /// folder does not follow, is left as it was.
    /// That a file is in use is only known once the others in its folder are gone: those are online only then.
    pub(crate) fn queue_trash_that_waits(&self, sync_root: &Path, file_id: &str) -> Result<bool, EngineError> {
        let contract = self.ensure_item_allows_shared_write(file_id, "delete")?;
        if self.db.folder_holds_a_new_item(file_id)? || self.holds_a_file_without_a_row(sync_root, file_id)? {
            return Ok(false);
        }
        let mut payload = serde_json::json!({ "operation": Op::Trash.as_str(), "base_version_identifier": null });
        apply_shared_context(&mut payload, contract.as_ref());
        let mut op = self.finder_operation(
            OperationKind::TrashFile,
            Some(file_id.to_string()),
            None,
            None,
            payload,
            None,
            None,
            contract.and_then(|contract| contract.current_object_version_id),
        )?;
        op.next_retry_at += crate::watcher::TRASH_WAITS.as_secs() as i64;
        let _landing = trash_landing();
        // No queue step sends it while its entries go, which takes long for a large folder.
        let _not_sent_yet = self.begin_op(&op.op_id);
        if self.db.has_pending_trash(file_id)? {
            return Ok(false);
        }
        // The rows are `Trashing` in the transaction that queues the trash, as for a delete in the sync folder.
        let row = crate::state_db::QueuedRow::TrashedWithContents { file_id };
        if self.db.enqueue_finder_change(&op, row)? == crate::state_db::FinderEnqueue::AcceptsClosed {
            return Ok(false);
        }
        // The person can undo it once this returns: the wait counts from there.
        let waits_from_now = || {
            if let Err(error) = trashes_wait(&self.db, &[file_id], false) {
                tracing::warn!(%error, "the wait of a delete in the app could not be set again");
            }
        };
        let Some(mut rows) = self.db.rows_of_unsent_trash(file_id)? else {
            return Ok(true);
        };
        // They were not in the Trash until now: what is at their places is theirs.
        for row in &mut rows {
            row.was_trashing = false;
        }
        remove_pruned_placeholders(&self.db, sync_root, &rows);
        let entry_of = |row: &crate::state_db::PrunedRow| {
            EngineBridge::placeholder_path_under(sync_root, row.entry_path())
                .filter(|place| std::fs::symlink_metadata(place).is_ok())
        };
        if !rows.iter().any(|row| row.file_id == file_id && entry_of(row).is_some()) {
            tracing::info!(items = rows.len(), "a delete in the app of a shared item waits before it is sent");
            waits_from_now();
            return Ok(true);
        }
        let (mut stays, mut here) = (HashSet::new(), HashSet::new());
        for row in &rows {
            let Some(place) = entry_of(row).filter(|place| is_items_own(&self.db, place, &row.file_id)) else {
                continue;
            };
            if !row.is_dir && wholly_here(&place) {
                here.insert(row.file_id.clone());
            }
            stays.insert(row.file_id.clone());
        }
        let undone = self.db.take_back_app_trash(file_id, &here, &stays)?;
        if undone {
            crate::state_db::note_places_freed();
        } else {
            waits_from_now();
        }
        Ok(!undone)
    }

    /// Whether an ordinary file in the folder `file_id` on disk, at any depth, has no row at its place: one the sync folder
    /// ignores, or that no scan has seen yet. It would keep the folder there once all else in it is gone. Not the owner
    /// file Office left beside a document that goes: it goes with that one (`remove_office_owner_files`). One a program
    /// has open counts: so is its document.
    fn holds_a_file_without_a_row(&self, sync_root: &Path, file_id: &str) -> Result<bool, EngineError> {
        let Some(folder) = self.db.get_file(file_id)?.filter(FileEntry::is_dir) else {
            return Ok(false);
        };
        let mut to_read: Vec<PathBuf> = entry_place(&self.db, sync_root, file_id, &folder.path).into_iter().collect();
        while let Some(dir) = to_read.pop() {
            let (mut owner_names, mut owner_files) = (HashSet::new(), Vec::new());
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    to_read.push(path);
                    continue;
                }
                let Some(rel) = relative_db_path(sync_root, &path) else {
                    continue;
                };
                let name = entry.file_name().to_string_lossy().into_owned();
                let rows = self.db.file_rows_at_disk(&rel)?;
                if rows.iter().any(|row| row.status != FileStatus::Trashing) {
                    owner_names.extend(super::landing::office_owner_names(&name));
                } else if rows.is_empty()
                    && crate::unknown_check::entry_identity_at(&path) == EntryIdentity::NotPlaceholder
                {
                    if !name.starts_with("~$") {
                        return Ok(true);
                    }
                    owner_files.push((name, path));
                }
            }
            let is_left = |(name, path): &(String, PathBuf)| {
                owner_names.contains(name) && std::fs::OpenOptions::new().write(true).open(path).is_ok()
            };
            if !owner_files.iter().all(is_left) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// The deletes [`EngineBridge::queue_trash_that_waits`] queued of `file_ids` wait their time from now. `more`: other items
/// of the same press are still to go, so they wait far longer, until this is called again after the last.
pub(crate) fn trashes_wait(db: &StateDb, file_ids: &[&str], more: bool) -> Result<(), rusqlite::Error> {
    let wait = if more { crate::watcher::HELD_BY_A_PRESS_SECS } else { crate::watcher::TRASH_WAITS.as_secs() as i64 };
    db.set_trash_wait(file_ids, now_secs() + wait)
}

/// Undo of a delete [`EngineBridge::queue_trash_that_waits`] queued: it leaves the queue unsent, and the item is live
/// again, a folder with what went with it. The placeholder pass makes their entries. `Some(false)`: it may have
/// reached the server. `None`: it is being tried right now, and whether it reached the server is known after that.
pub(crate) fn take_back_waiting_trash(db: &StateDb, file_id: &str) -> Result<Option<bool>, rusqlite::Error> {
    let _landing = trash_landing();
    // Twice: a try can end between the two questions, and then the delete can be taken back after all.
    for _ in 0..2 {
        if db.take_back_app_trash(file_id, &HashSet::new(), &HashSet::new())? {
            crate::state_db::note_places_freed();
            tracing::info!("a delete in the app was taken back before it was sent");
            return Ok(Some(true));
        }
        if db.trash_is_being_sent(file_id)? {
            return Ok(None);
        }
    }
    Ok(Some(false))
}
