//! 0.9.3: the queued changes whose folder is in the Trash, read from the queue (never from `files`: an account can hold
//! hundreds of thousands of rows), and the writes that give them a live folder again (`engine_bridge/parent_trashed.rs`).

use super::local_moves::{gone_or_in_trash_conn, in_trash_conn};
use super::*;

/// The changes that are sent into a folder. A backup has its own rules.
const SENT_INTO_A_FOLDER_SQL: &str = "kind IN ('create_folder', 'upload_version', 'upload_file', 'move_file')
     AND origin != 'backup' AND claim_id IS NULL AND parent_id IS NOT NULL AND parent_id != ''";

/// The folders a change made in Finder can go into: the one it names, and for a change of a file the account has also
/// the one that file is in now, as a move of it may have been sent since. It stops only when all of them are in the
/// Trash, and goes on as soon as one of them is live: never both, or it would stop and go on at every step.
fn folders_of_send_conn(
    conn: &Connection,
    parent_id: Option<&str>,
    file_id: Option<&str>,
    makes_an_item: bool,
) -> Result<Vec<Option<String>>> {
    let mut folders = vec![parent_id.map(str::to_string)];
    if !makes_an_item {
        let now_in: Option<Option<String>> = conn
            .prepare_cached("SELECT parent_id FROM files WHERE file_id = ?1")?
            .query_row(params![file_id], |row| row.get(0))
            .optional()?;
        folders.extend(now_in);
    }
    Ok(folders)
}

/// Make a change due now, as Try again does (`retry_unsent_change`): never one that is held, parked, being sent, or
/// that the checks before a send refuse. `true`: it is due. A save from Finder on an older version is asked all the same: it
/// names that version, so the server refuses it and the person gets the choice between the two. A create names none.
fn rearm_conn(conn: &Connection, op_id: &str, now: i64) -> Result<bool> {
    match presend_block_conn(conn, op_id)? {
        None => {}
        Some(crate::held_queue::PresendBlock::Superseded) if is_finder_save_conn(conn, op_id)? => {}
        Some(_) => return Ok(false),
    }
    Ok(conn.execute(
        "UPDATE operation_queue SET attempts = 0, next_retry_at = ?2, last_error = NULL, updated_at = ?2
         WHERE op_id = ?1 AND paused_reason IS NULL AND last_error_class IS NULL AND claim_id IS NULL",
        params![op_id, now],
    )? == 1)
}

/// Whether `op_id` is a save made in Finder of a file the account has, with its staged copy and the version it was made on.
fn is_finder_save_conn(conn: &Connection, op_id: &str) -> Result<bool> {
    let staged: Option<String> = conn
        .prepare_cached(
            "SELECT payload_path FROM operation_queue
              WHERE op_id = ?1 AND kind = 'upload_version' AND write_id IS NOT NULL AND base_version IS NOT NULL
                AND payload_path IS NOT NULL
                AND CASE WHEN json_valid(metadata_json)
                    THEN json_extract(metadata_json, '$.operation') END IS NOT 'create_file'",
        )?
        .query_row(params![op_id], |row| row.get(0))
        .optional()?;
    Ok(staged.is_some_and(|path| std::path::Path::new(&path).exists()))
}

impl StateDb {
    /// Whether the folder `op` is sent into is in the Trash.
    pub fn folder_of_op_is_trashed(&self, op: &PendingOperation) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM files WHERE file_id = ?1 AND status = 'trashing')",
            params![op.parent_id],
            |row| row.get(0),
        )
    }

    /// [`Self::folder_of_op_is_trashed`] for a change made in Finder: also when a folder above is in the Trash. What is
    /// made in a new folder in there after the delete has a live folder itself.
    pub fn finder_send_is_under_trashed(&self, op: &PendingOperation, makes_an_item: bool) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        for folder in folders_of_send_conn(&conn, op.parent_id.as_deref(), op.file_id.as_deref(), makes_an_item)? {
            if !in_trash_conn(&conn, folder.as_deref())? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The staged copy of the newest queued upload of `file_id`, a file the server never had: the queue holds those
    /// bytes until they are sent or the change is cancelled. `None`: no such upload (a File Provider write and a
    /// backup have their own rules).
    pub fn staged_copy_of_new_file(&self, file_id: &str) -> Result<Option<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let newest: Option<Option<String>> = conn
            .query_row(
                "SELECT q.payload_path FROM operation_queue q JOIN files f ON f.file_id = q.file_id
                 WHERE q.file_id = ?1 AND q.kind IN ('upload_version', 'upload_file')
                   AND q.write_id IS NULL AND q.origin != 'backup'
                   AND f.current_version <= 0 AND f.remote_updated_at <= 0
                 ORDER BY q.rowid DESC LIMIT 1",
                params![file_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(newest.flatten())
    }

    /// Every change sent into a folder that is in the Trash, with that folder's path, or into one that has no row any
    /// more (`None`).
    pub fn ops_under_trashed(&self) -> Result<Vec<(PendingOperation, Option<String>)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {PENDING_OPERATION_COLUMNS},
                    (SELECT f.path FROM files f WHERE f.file_id = operation_queue.parent_id)
             FROM operation_queue
             WHERE {SENT_INTO_A_FOLDER_SQL} AND write_id IS NULL
               AND NOT EXISTS (SELECT 1 FROM files f
                               WHERE f.file_id = operation_queue.parent_id AND f.status != 'trashing')
             {DUE_ORDER_SQL}"
        ))?;
        stmt.query_map([], |row| Ok((pending_operation_from_row(row)?, row.get(16)?)))?
            .collect()
    }

    /// `op` goes into `folder_id` instead of the folder it named, with its item's row when that is still in the old one;
    /// and it is due now, unless it is held. `false`: the op changed meanwhile, nothing is written.
    pub fn rehome_op(&self, op: &PendingOperation, folder_id: &str, now: i64) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let moved = tx.execute(
            "UPDATE operation_queue SET parent_id = ?3, updated_at = ?4
             WHERE op_id = ?1 AND parent_id = ?2 AND claim_id IS NULL",
            params![op.op_id, op.parent_id, folder_id, now],
        )?;
        if moved != 1 {
            return Ok(false);
        }
        // A session opened for the old folder is not continued.
        tx.execute(
            "UPDATE upload_resume SET acked_chunks = 0
              WHERE op_id = ?1 AND completed_version IS NULL AND acked_chunks < chunk_count",
            params![op.op_id],
        )?;
        if let Some(file_id) = op.file_id.as_deref()
            && tx.execute(
                "UPDATE files SET parent_id = ?3 WHERE file_id = ?1 AND parent_id = ?2",
                params![file_id, op.parent_id, folder_id],
            )? == 1
        {
            record_file_change_conn(&tx, file_id, FpChangeKind::Reparented, op.parent_id.clone())?;
            // The live folder has the trashed one's name and place: the entry did not move.
            super::moved_places::forget_place_conn(&tx, file_id)?;
        }
        rearm_conn(&tx, &op.op_id, now)?;
        tx.commit()?;
        Ok(true)
    }

    /// The changes that stopped because their folder was in the Trash, and whose folder is live again: due now. How it
    /// was restored does not matter. A new file's row that came out of the Trash with the folder is an upload again, and
    /// so is the row of any file changed in Finder, which was shown as not sent. On a Mac also the create of an item that has
    /// a delete of its own in the queue: that waits for the create, and the item stays in the Trash meanwhile.
    pub fn rearm_ops_of_restored_folders(&self, now: i64) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        type Stopped = (String, Option<String>, Option<String>, OperationKind, bool, bool, bool);
        let stopped: Vec<Stopped> = tx
            .prepare_cached(&format!(
                "SELECT op_id, file_id, parent_id, kind,
                        COALESCE(CASE WHEN json_valid(metadata_json)
                                      THEN json_extract(metadata_json, '$.operation') = 'create_file' END, 0),
                        write_id IS NOT NULL,
                        EXISTS (SELECT 1 FROM files f
                                WHERE f.file_id = operation_queue.parent_id AND f.status != 'trashing')
                 FROM operation_queue
                 WHERE {SENT_INTO_A_FOLDER_SQL} AND last_error = '{STOPPED_PARENT_TRASHED}' AND attempts >= max_attempts
                   AND NOT EXISTS (SELECT 1 FROM files f
                                   WHERE f.file_id = operation_queue.file_id AND f.status = 'trashing'
                                     AND NOT (?1 AND (operation_queue.kind = 'create_folder'
                                                      OR CASE WHEN json_valid(operation_queue.metadata_json)
                                                         THEN json_extract(operation_queue.metadata_json, '$.operation')
                                                         END IS 'create_file')
                                              AND EXISTS (SELECT 1 FROM operation_queue t
                                                          WHERE t.file_id = f.file_id AND t.kind = 'trash_file')))"
            ))?
            .query_map(params![cfg!(target_os = "macos")], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    OperationKind::from_str(&row.get::<_, String>(3)?),
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })?
            .collect::<Result<_>>()?;
        let mut rearmed = 0;
        for (op_id, file_id, parent_id, kind, create_file, finder_write, folder_is_live) in stopped {
            // As the stop was decided (`stops_under_trashed`).
            let live = if finder_write || cfg!(target_os = "macos") {
                let makes_an_item = create_file || kind == OperationKind::CreateFolder;
                let mut live = false;
                for folder in folders_of_send_conn(&tx, parent_id.as_deref(), file_id.as_deref(), makes_an_item)? {
                    live |= !gone_or_in_trash_conn(&tx, folder.as_deref())?;
                }
                live
            } else {
                folder_is_live
            };
            if !live || !rearm_conn(&tx, &op_id, now)? {
                continue;
            }
            rearmed += 1;
            let Some(file_id) = file_id.as_deref() else {
                continue;
            };
            let uploads_again = if finder_write && matches!(kind, OperationKind::UploadVersion | OperationKind::UploadFile) {
                tx.execute(
                    "UPDATE files SET status = 'uploading' WHERE file_id = ?1 AND status IN ('error', 'cloud_only')",
                    params![file_id],
                )?
            } else if create_file {
                tx.execute(
                    "UPDATE files SET status = 'uploading'
                     WHERE file_id = ?1 AND status = 'cloud_only' AND current_version <= 0 AND remote_updated_at <= 0",
                    params![file_id],
                )?
            } else {
                0
            };
            if uploads_again == 1 {
                record_file_change_conn(&tx, file_id, FpChangeKind::Modified, None)?;
            }
        }
        tx.commit()?;
        Ok(rearmed)
    }

    /// `op` moved an item into a folder that went to the Trash before the server had the move, and the item's row went
    /// with it: on the server the item is still where it was. The row goes back there (its placeholder is made again; a
    /// folder's with everything in it) and the move is dropped. `false`: not such a move, or the item's own trash waits,
    /// or its old folder is not live; nothing is written.
    pub fn take_back_unsent_move(&self, op: &PendingOperation, now: i64) -> Result<bool> {
        let metadata = op
            .metadata_json
            .as_deref()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
            .unwrap_or_default();
        let (Some(file_id), Some(path), true) = (
            op.file_id.as_deref(),
            metadata["vacated_path"].as_str(),
            op.kind == OperationKind::MoveFile && metadata["local_rename"] == serde_json::Value::Bool(true),
        ) else {
            return Ok(false);
        };
        let folder = metadata["vacated_parent_id"].as_str();
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let moved: Option<(String, bool)> = tx
            .prepare_cached("SELECT path, item_kind = 'folder' FROM files WHERE file_id = ?1")?
            .query_row(params![file_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        let Some((was_at, is_dir)) = moved else {
            return Ok(false);
        };
        // A folder and what is in it leave the Trash below, once their paths are the old ones again.
        let taken_back = tx.execute(
            "UPDATE files SET path = CASE WHEN item_kind = 'folder' THEN path ELSE ?3 END, parent_id = ?4,
                              status = CASE WHEN item_kind = 'folder' THEN status ELSE 'cloud_only' END
             WHERE file_id = ?1 AND parent_id = ?2 AND status = 'trashing'
               AND (?4 IS NULL OR EXISTS (SELECT 1 FROM files f WHERE f.file_id = ?4 AND f.status != 'trashing'))
               AND NOT EXISTS (SELECT 1 FROM operation_queue q WHERE q.file_id = ?1 AND q.kind = 'trash_file')
               AND EXISTS (SELECT 1 FROM operation_queue q WHERE q.op_id = ?5 AND q.claim_id IS NULL)",
            params![file_id, op.parent_id, path, folder, op.op_id],
        )?;
        if taken_back != 1 {
            return Ok(false);
        }
        if is_dir {
            move_row_with_entry_conn(&tx, file_id, &was_at, path, folder)?;
            super::removals::untrash_folder_conn(&tx, file_id)?;
        }
        tx.execute("DELETE FROM operation_queue WHERE op_id = ?1", params![op.op_id])?;
        // Its entry went with the trashed folder: a new one is made at the row's place.
        super::moved_places::forget_place_conn(&tx, file_id)?;
        // Edits made after the move go where the file is; stopped ones are due again (their folder is live).
        tx.execute(
            "UPDATE operation_queue SET parent_id = ?3, updated_at = ?4 WHERE file_id = ?1 AND parent_id = ?2",
            params![file_id, op.parent_id, folder, now],
        )?;
        let stopped: Vec<String> = tx
            .prepare_cached("SELECT op_id FROM operation_queue WHERE file_id = ?1 AND last_error = ?2")?
            .query_map(params![file_id, STOPPED_PARENT_TRASHED], |row| row.get(0))?
            .collect::<Result<_>>()?;
        for op_id in stopped {
            rearm_conn(&tx, &op_id, now)?;
        }
        record_file_change_conn(&tx, file_id, FpChangeKind::Reparented, op.parent_id.clone())?;
        tx.commit()?;
        Ok(true)
    }
}
