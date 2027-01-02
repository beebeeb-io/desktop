//! 0.9.3: queued changes whose folder is in the Trash. The server refuses every write into it, so such a change is not
//! sent: it stops, and goes up once its folder is right (a new folder of that name, or the old one restored).

use super::*;

/// Whether this build stops such changes: Windows, which also repairs them ([`EngineBridge::repair_ops_under_trashed`]),
/// and (0.9.5) a Mac, where they go on once the folder is live again. Elsewhere the queue keeps its rules.
pub(super) const STOPS_UNDER_A_TRASHED_FOLDER: bool = cfg!(any(target_os = "windows", target_os = "macos", test));

/// A change that is not sent: the state DB says that its folder is in the Trash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FolderInTrash;

impl std::fmt::Display for FolderInTrash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::state_db::STOPPED_PARENT_TRASHED)
    }
}

impl std::error::Error for FolderInTrash {}

/// What one repair did. Counts only.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StrandedOps {
    /// Changes given the live folder of that name.
    pub rehomed: usize,
    /// Changes whose folder was restored, due again.
    pub rearmed: usize,
    /// Moves into the trashed folder that the server never had: the item is back at its old place.
    pub moved_back: usize,
}

/// Whether `op` makes a new item, as against a change of one the server has.
pub(super) fn makes_an_item(op: &PendingOperation) -> bool {
    op.kind == OperationKind::CreateFolder
        || operation_metadata(op).is_ok_and(|metadata| is_create_file_operation(&metadata))
}

/// A change in a folder shared with this account: never sent into a folder of its own instead.
pub(super) fn is_shared(op: &PendingOperation) -> bool {
    operation_metadata(op).is_ok_and(|metadata| {
        ["shared_root_id", "share_id"]
            .iter()
            .any(|field| metadata[*field].as_str().is_some_and(|id| !id.is_empty()))
    })
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
impl EngineBridge {
    /// Whether the claimed change must not be sent now: the folder it goes into is in the Trash here.
    pub(super) fn stops_under_trashed(&self, claimed: &ClaimedOp) -> Result<bool, EngineError> {
        let op = &claimed.op;
        if !STOPS_UNDER_A_TRASHED_FOLDER
            || !matches!(
                op.kind,
                OperationKind::CreateFolder
                    | OperationKind::UploadVersion
                    | OperationKind::UploadFile
                    | OperationKind::MoveFile
            )
        {
            return Ok(false);
        }
        if claimed.write.is_none() && !cfg!(target_os = "macos") {
            return Ok(self.db.folder_of_op_is_trashed(op)?);
        }
        // A Mac sends a move all the same, alone or in a save: the server refuses it, and the item is put back where the
        // server has it (`put_back_refused_rename`, `put_back_move_of_save`). Stopped, it would stay in the Trash here
        // while it is live in the account.
        if op.kind == OperationKind::MoveFile {
            return Ok(false);
        }
        let resume = self.db.get_upload_resume(&op.op_id)?;
        // The server has these bytes: only the landing here is left, and that never stops.
        if resume.as_ref().is_some_and(|resume| resume.completed_version.is_some()) {
            return Ok(false);
        }
        let makes_an_item = makes_an_item(op);
        let move_unsent = !makes_an_item
            && !resume.is_some_and(|resume| resume.metadata_applied)
            && operation_metadata(op).is_ok_and(|metadata| metadata["parent_changed"].as_bool() == Some(true));
        Ok(!move_unsent && self.db.finder_send_is_under_trashed(op, makes_an_item)?)
    }

    /// A Mac's part of [`Self::repair_ops_under_trashed`], at the start of a queue step: what stopped goes on once its
    /// folder is live again, restored here, on another device, or by a new list. An error leaves it for the next step.
    pub(super) fn send_on_in_restored_folders(&self, now: i64) {
        match self.db.rearm_ops_of_restored_folders(now) {
            Ok(0) => {}
            Ok(rearmed) => tracing::info!(rearmed, "queued changes go on: their folder is out of the Trash"),
            Err(error) => {
                tracing::warn!(%error, "queued changes whose folder was in the Trash: not looked at; the next step does");
            }
        }
    }

    /// The queued changes whose folder is in the Trash, set right where that is possible; run after a pull and before
    /// the queue sends anything. What is on disk decides: a change whose item is still there, in a folder of the
    /// trashed one's name, goes into the live folder of that name, which is made when there is none. One whose item is
    /// gone from disk went with the trashed folder and stays stopped. A folder that was restored makes the changes
    /// that stopped for it due again.
    pub async fn repair_ops_under_trashed(&self, sync_root: &Path, now: i64) -> Result<StrandedOps, EngineError> {
        let mut done = StrandedOps {
            rearmed: self.db.rearm_ops_of_restored_folders(now)?,
            ..StrandedOps::default()
        };
        // Not while the list that says which folders are really in the Trash is owed: such a folder may be live again, and
        // the change belongs in it.
        if self.db.trash_list_owed()? {
            return Ok(done);
        }
        let mut stranded = self.db.ops_under_trashed()?;
        // A folder before what is in it, and a file's move before its later edits: both look at what the first one set.
        stranded.sort_by_key(|(op, folder)| {
            let depth = folder.as_deref().map_or(0, |path| path.trim_matches('/').matches('/').count());
            (depth, op.kind != OperationKind::MoveFile)
        });
        for (op, trashed_folder) in stranded {
            let Some(row) = op.file_id.as_deref().map(|id| self.db.get_file(id)).transpose()?.flatten() else {
                continue;
            };
            if is_shared(&op) {
                continue;
            }
            if row.status == FileStatus::Trashing {
                if self.db.take_back_unsent_move(&op, now)? {
                    done.moved_back += 1;
                }
                continue;
            }
            let Some(folder_id) = self.live_folder_for(sync_root, &op, trashed_folder.as_deref(), &row)? else {
                continue;
            };
            // A session opened for the old folder is never completed there.
            self.abandon_upload_after_give_up(&op).await;
            if self.db.rehome_op(&op, &folder_id, now)? {
                done.rehomed += 1;
            }
        }
        if done.moved_back > 0 {
            // The server's list says where those files are, or that they are in the Trash after all.
            self.db.request_resnapshot()?;
        }
        if done != StrandedOps::default() {
            tracing::info!(
                rehomed = done.rehomed,
                rearmed = done.rearmed,
                moved_back = done.moved_back,
                "queued changes whose folder is in the Trash were set right"
            );
        }
        Ok(done)
    }

    /// The live folder `op` belongs in, made when only the trashed one has its name; `None`: there is none.
    fn live_folder_for(
        &self,
        sync_root: &Path,
        op: &PendingOperation,
        trashed_folder: Option<&str>,
        row: &FileEntry,
    ) -> Result<Option<String>, EngineError> {
        if op.kind != OperationKind::MoveFile && !makes_an_item(op) {
            // An edit goes where its file is: the move before it was set right already, or the file was never in the
            // trashed folder. A file that is in it on the server has nothing to be sent to.
            let Some(parent) = row.parent_id.as_deref().filter(|parent| op.parent_id.as_deref() != Some(*parent)) else {
                return Ok(None);
            };
            let live = self.db.get_file(parent)?.is_some_and(|row| row.status != FileStatus::Trashing);
            return Ok(live.then(|| parent.to_string()));
        }
        let target = op.target_path.as_deref().unwrap_or_default().trim_matches('/');
        let rel = match trashed_folder {
            // A move names its item by the new name alone.
            Some(folder) => format!(
                "{}/{}",
                folder.trim_matches('/'),
                target.rsplit('/').next().unwrap_or_default()
            ),
            // The folder has no row any more: a create says where it goes, a move does not.
            None if makes_an_item(op) => target.to_string(),
            None => return Ok(None),
        };
        // The item's own entry; a folder that only the Trash has now has its line no more, and its path is the row's.
        let rel = self.db.disk_path_at(&rel)?;
        let Some(place) = Self::placeholder_path_under(sync_root, &rel) else {
            return Ok(None);
        };
        if !std::fs::symlink_metadata(&place).is_ok_and(|meta| meta.is_dir() == row.is_dir()) {
            return Ok(None);
        }
        let may_make = |dir: &Path| crate::watcher::may_make_folder(self, sync_root, dir);
        if !self.make_folders_above(sync_root, &place, &may_make) {
            return Ok(None);
        }
        Ok(match self.parent_folder_of(sync_root, &place) {
            ParentFolder::Live(folder_id) => Some(folder_id),
            ParentFolder::Root | ParentFolder::Unknown | ParentFolder::Trashed => None,
        })
    }
}
