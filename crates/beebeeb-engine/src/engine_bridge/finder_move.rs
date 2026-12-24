//! A rename or move the system hands over without contents: the item gets its new place here at once, in the
//! transaction that queues the change for the server, so the reply names the place Finder already shows.
//!
//! Owns: which rename or move is queued, which changes nothing, and which cannot be (the reply then names the item's
//! real place, and the system puts it back there); that a move out of the Trash takes the item out first
//! (`put_back.rs`); and what a save that also moves its file does when the folder takes no items, or the server refuses
//! that move.
//! Must not: queue contents (`finder_edit.rs`), or touch anything on disk.
//! Tests: engine_bridge/tests/finder_move.rs

use super::put_back::OutOfTrash;
use super::*;

/// One rename or move at a time: a file's new path is built from its folder's row, which another one may be moving.
static PLACING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The most folders the walk to the top reads (a path has fewer; a cycle in the rows never ends).
const MOST_LEVELS: usize = 512;

/// The `/`-joined folder part of `path`, without slashes at either end.
fn folder_of(path: &str) -> &str {
    path.trim_matches('/').rsplit_once('/').map_or("", |(folder, _)| folder)
}

impl EngineBridge {
    /// The File Provider's rename or move of an item that has a row. A tag or a date alone names the item's own place
    /// and queues nothing. Any name is taken, one that a new item is ignored under too: the item is in the account, and
    /// an answer without an item makes the system delete it on disk.
    pub(super) fn queue_finder_place(
        &self,
        target: FinderWriteTarget,
        present_as: Option<String>,
    ) -> anyhow::Result<FpWrite> {
        if self.is_stopping() {
            return Err(anyhow::anyhow!(
                "engine is stopping; refusing to enqueue a new local write"
            ));
        }
        let _turn = PLACING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let placed = |outcome| FpWrite {
            outcome,
            token: None,
            present_as: present_as.clone(),
        };
        let file_id = target
            .file_id
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Finder modify callback did not include a file id"))?;
        let unknown = |file_id: &str| {
            anyhow::Error::new(UnknownItem {
                requested_id: present_as.clone().unwrap_or_else(|| file_id.to_string()),
            })
        };
        let mut row = self.db.get_file(&file_id)?.ok_or_else(|| unknown(&file_id))?;
        if target.parent_id.as_deref().is_some_and(crate::state_db::is_file_provider_trash) {
            return Err(anyhow::Error::new(ItemInTrash));
        }
        if row.status == FileStatus::Trashing {
            match self.take_out_of_trash(&target, &row)? {
                OutOfTrash::Back => row = self.db.get_file(&file_id)?.ok_or_else(|| unknown(&file_id))?,
                OutOfTrash::Stays => {
                    return Ok(placed(where_it_is(file_id, "the folder takes no items; not moved")));
                }
            }
        }
        let leaf = row.path.trim_matches('/').rsplit('/').next().unwrap_or_default();
        let same_name = target.filename == leaf;
        let same_parent = target.parent_id == row.parent_id;
        if same_name && same_parent {
            return Ok(placed(where_it_is(file_id, "unchanged place; nothing to send")));
        }
        // The server's Trash takes it with its folder, whatever this change says.
        if self.is_in_trash(row.parent_id.as_deref())? {
            return Err(anyhow::Error::new(ItemInTrash));
        }

        let item_contract = self.ensure_item_allows_shared_write(&file_id, "modify")?;
        self.refuse_protected_drive_change(&file_id, &target, item_contract.as_ref())?;
        let folder = if same_parent {
            folder_of(&row.path).to_string()
        } else {
            match self.folder_to_move_into(&file_id, target.parent_id.as_deref())? {
                Some(folder) => folder,
                None => {
                    tracing::warn!(
                        file_id = %file_id,
                        "a move into a folder that is gone, in the Trash or inside the item: the item stays where it is"
                    );
                    return Ok(placed(where_it_is(file_id, "the folder takes no items; not moved")));
                }
            }
        };
        let mut new_path = match folder.as_str() {
            "" => target.filename.clone(),
            folder => format!("{folder}/{}", target.filename),
        };
        if row.path.starts_with('/') {
            new_path.insert(0, '/');
        }
        self.enqueue_placed(target, file_id, item_contract, &row.path, &new_path, !same_name)
            .map(placed)
    }

    /// The folder of a save that also moves its file, when that folder takes items; else the one its file is in: the edit
    /// is kept whatever the move does. With it: the turn, held until the save is accepted, so no other move comes between.
    pub(super) fn place_of_save(
        &self,
        file_id: &str,
        parent_id: Option<String>,
    ) -> anyhow::Result<(Option<String>, std::sync::MutexGuard<'static, ()>)> {
        let turn = PLACING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(row) = self.db.get_file(file_id)? else {
            return Ok((parent_id, turn)); // The accept refuses it.
        };
        // The system's Trash: refused by the accept, not kept in place.
        if row.parent_id == parent_id || parent_id.as_deref().is_some_and(crate::state_db::is_file_provider_trash) {
            return Ok((parent_id, turn));
        }
        let out_of_trash = self.is_in_trash(row.parent_id.as_deref())?;
        // An error is a folder that is read-only for this account.
        match self.folder_to_move_into(file_id, parent_id.as_deref()) {
            Ok(Some(_)) if !out_of_trash => Ok((parent_id, turn)),
            Ok(_) | Err(_) => {
                tracing::warn!(
                    file_id = %file_id,
                    "a save moves its file out of the Trash or into a folder that takes no items: kept in place"
                );
                Ok((row.parent_id, turn))
            }
        }
    }

    /// The move step of a save (`sent`), in the upload: when the server refused the move for good, the file goes back to
    /// its folder and this attempt ends with [`SaveMovePutBack`]; the next one sends the edit there. Else `sent` as it is.
    #[cfg(target_os = "macos")]
    pub(super) fn without_a_refused_move(
        &self,
        op: &PendingOperation,
        metadata: &serde_json::Value,
        sent: anyhow::Result<()>,
    ) -> Result<anyhow::Result<()>, EngineError> {
        let Err(error) = sent else {
            crate::owner_keys::note_owner_only_move(metadata);
            return Ok(sent);
        };
        let final_answer = lifecycle::is_final_refusal(classify_operation_error(&error.to_string()), &error)
            // The file itself is in the Trash: the edit has nowhere to go, and the upload's own rules hold it.
            && engine_cause::<crate::api_client::MoveConflictRefused>(&error).is_none()
            // Space or the plan: the person's to solve, and the upload waits for it.
            && !is_curable_refusal(&error)
            // The folder is not on the server yet: not a refusal.
            && !(matches!(error_http_status(&error), Some(400 | 404)) && self.create_not_landed(op));
        if final_answer && self.db.put_back_move_of_save(op)? {
            tracing::warn!(
                op_id = %op.op_id,
                file_id = op.file_id.as_deref().unwrap_or_default(),
                "the move of a save was refused and put back; the edit is sent to the folder its file is in"
            );
            return Err(anyhow::Error::new(SaveMovePutBack).into());
        }
        Ok(Err(error))
    }

    /// Whether the folder `parent_id`, or one above it, is in the Trash or on its way there.
    pub(super) fn is_in_trash(&self, parent_id: Option<&str>) -> anyhow::Result<bool> {
        let mut above = parent_id.map(str::to_string);
        for _ in 0..MOST_LEVELS {
            let Some(folder) = above.map(|id| self.db.get_file(&id)).transpose()?.flatten() else {
                return Ok(false);
            };
            if folder.status == FileStatus::Trashing {
                return Ok(true);
            }
            above = folder.parent_id;
        }
        Ok(false)
    }

    /// The path of the folder `parent_id` (`""`: the top level) when `file_id` can move into it. `None`: it has no row,
    /// is a file, is in the Trash itself or through a folder above it, or is `file_id` or inside it (the server's side
    /// can have moved the folder there meanwhile).
    pub(super) fn folder_to_move_into(&self, file_id: &str, parent_id: Option<&str>) -> anyhow::Result<Option<String>> {
        let Some(parent_id) = parent_id else {
            return Ok(Some(String::new()));
        };
        let Some(folder) = self.db.get_file(parent_id)? else {
            return Ok(None);
        };
        if !folder.is_dir() {
            return Ok(None);
        }
        self.ensure_item_allows_shared_write(parent_id, "modify")?;
        let path = folder.path.trim_matches('/').to_string();
        let mut above = Some(folder);
        for _ in 0..MOST_LEVELS {
            let Some(level) = above else {
                return Ok(Some(path));
            };
            if level.file_id == file_id || level.status == FileStatus::Trashing {
                return Ok(None);
            }
            above = match level.parent_id.as_deref() {
                Some(next) => self.db.get_file(next)?,
                None => None,
            };
        }
        Ok(None)
    }
}

/// The move a save carried was refused for good and is put back (`StateDb::put_back_move_of_save`); the edit is still to
/// be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) struct SaveMovePutBack;

impl std::fmt::Display for SaveMovePutBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the folder was refused; the edit goes where the file was")
    }
}

impl std::error::Error for SaveMovePutBack {}

/// Nothing queued: the reply reads the item back from its row.
fn where_it_is(file_id: String, message: &str) -> FinderWriteOutcome {
    FinderWriteOutcome::Queued {
        op_id: "unchanged".to_string(),
        file_id: Some(file_id),
        kind: OperationKind::RenameFile,
        ignored: false,
        message: message.to_string(),
    }
}
