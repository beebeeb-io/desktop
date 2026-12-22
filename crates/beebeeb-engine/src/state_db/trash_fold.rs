//! 0.9.4: one item in the Trash. A folder deleted in Explorer arrives as one delete per thing in it, and then the
//! folder. The server takes a folder and what is in it as one item only when nothing in it was trashed before, so a
//! trash made in the sync folder waits a moment (`watcher/trash_hold.rs`), and a folder's trash takes the place of the
//! trashes of what is in it that nobody sent yet.

use super::*;

/// The trashes that wait for the deletes to end: never tried, with a time to come. A trash that failed has an attempt.
const HELD_TRASH_SQL: &str =
    "kind = 'trash_file' AND attempts = 0 AND claim_id IS NULL AND paused_reason IS NULL AND next_retry_at > ?1";

/// The trash `op` was queued in this transaction. When it is a folder's, the trashes of what is in it leave the queue:
/// their rows stay in the Trash with the folder. Only those never sent, tried, claimed or paused. Found by `parent_id`,
/// never by path (another folder can have the same path, backlog 1898). Kept, with all that is in it: an item whose
/// move to another folder was not sent, because the server still has it where it was, outside this folder perhaps. And
/// a trash whose item has another operation on its way: that one's landing asks for it. Windows only: elsewhere the
/// system deletes a folder as one item.
pub(super) fn drop_trashes_inside_conn(tx: &Connection, op: &PendingOperation) -> Result<usize> {
    if op.kind != OperationKind::TrashFile || !cfg!(any(target_os = "windows", test)) {
        return Ok(0);
    }
    let Some(folder_id) = op.file_id.as_deref() else {
        return Ok(0);
    };
    let is_folder: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM files WHERE file_id = ?1 AND item_kind = 'folder' AND namespace = 'my_files')
            AND EXISTS(SELECT 1 FROM operation_queue WHERE kind = 'trash_file' AND op_id != ?2)",
        params![folder_id, op.op_id],
        |row| row.get(0),
    )?;
    if !is_folder {
        return Ok(0);
    }
    const MOVE_UNSENT: &str = "EXISTS (SELECT 1 FROM operation_queue m WHERE m.file_id = f.file_id
                AND (m.kind = 'move_file'
                     OR CASE WHEN json_valid(m.metadata_json)
                         THEN json_extract(m.metadata_json, '$.parent_changed') END = 1))";
    // `CROSS JOIN` and `+` fix the plan: by `parent_id`, never all rows of the account once per item in the folder.
    tx.execute(
        &format!(
            "WITH RECURSIVE inside(file_id) AS (
                 SELECT f.file_id FROM files f
                  WHERE f.parent_id = ?1 AND +f.namespace = 'my_files' AND NOT {MOVE_UNSENT}
                 UNION
                 SELECT f.file_id FROM inside CROSS JOIN files f ON f.parent_id = inside.file_id
                  WHERE +f.namespace = 'my_files' AND NOT {MOVE_UNSENT}
             )
             DELETE FROM operation_queue
              WHERE kind = 'trash_file' AND op_id != ?2 AND file_id != ?1
                AND attempts = 0 AND claim_id IS NULL AND claimed_at IS NULL AND paused_reason IS NULL
                AND file_id IN (SELECT file_id FROM inside)
                AND NOT EXISTS (SELECT 1 FROM operation_queue o
                                 WHERE o.file_id = operation_queue.file_id AND o.claim_id IS NOT NULL)"
        ),
        params![folder_id, op.op_id],
    )
}

/// Whether the item of the trash `op` was made here and its create is still in the queue, in any state: sent now, the
/// trash names an item the server does not know, and the create that lands later makes it live again there. The Mac's
/// queue keeps its own order.
pub(super) fn trash_waits_for_its_create_conn(tx: &Connection, op: &PendingOperation) -> Result<bool> {
    if op.kind != OperationKind::TrashFile || cfg!(target_os = "macos") {
        return Ok(false);
    }
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM operation_queue
          WHERE file_id = ?1 AND op_id != ?2 AND write_id IS NULL
            AND (kind = 'create_folder'
                 OR (kind IN ('upload_version', 'upload_file')
                     AND CASE WHEN json_valid(metadata_json)
                         THEN json_extract(metadata_json, '$.operation') END = 'create_file')))",
        params![op.file_id, op.op_id],
        |row| row.get(0),
    )
}

/// The create, in the queue as `q`, was refused: by the account, for lack of permission or space, or it is out of tries.
const REFUSED_CREATE_SQL: &str = "(COALESCE(q.paused_reason, '') IN ('permission', 'quota') OR q.attempts >= q.max_attempts
      OR COALESCE(q.last_error, '') IN ('quota_exceeded', 'account_refused'))";

/// The trash `op` waits for the create of an item the server never had, and that create is not on its way: both go, with
/// the item's row and its staged copy, and nothing is sent. `false`: not so, nothing is written; the trash waits.
///
/// - Asked as the trash is claimed, so after the time in which an undo still finds the row.
/// - A file: its create has no upload session, or was refused; never once its completion is recorded.
/// - A folder: only one whose create was refused, or waits for a folder that is not made yet (so it was never sent). One
///   whose answer was lost may be on the server and is waited for. And only when all that is in it is new and in the
///   Trash too, with nothing else queued into it: a file moved out keeps the folder its create names.
pub(super) fn drop_never_sent_conn(tx: &Connection, op: &PendingOperation) -> Result<bool> {
    let Some(item) = op.file_id.as_deref().filter(|_| op.kind == OperationKind::TrashFile && !cfg!(target_os = "macos"))
    else {
        return Ok(false);
    };
    // The item first: for one the server has, what is in it is not read.
    let new_here: bool = tx.query_row(
        &format!(
            "SELECT EXISTS(
                 SELECT 1 FROM files f WHERE f.file_id = ?1 AND f.status = 'trashing' AND f.namespace = 'my_files'
                    AND f.current_version <= 0 AND f.remote_updated_at <= 0
                    AND (f.item_kind != 'folder' OR EXISTS (
                        SELECT 1 FROM operation_queue q WHERE q.file_id = f.file_id AND q.kind = 'create_folder'
                           AND ({REFUSED_CREATE_SQL}
                                OR EXISTS (SELECT 1 FROM operation_queue p
                                            WHERE p.file_id = q.parent_id AND p.kind = 'create_folder')))))"
        ),
        params![item],
        |row| row.get(0),
    )?;
    if !new_here {
        return Ok(false);
    }
    const INSIDE: &str = "WITH RECURSIVE inside(file_id) AS (
             SELECT ?1
             UNION
             SELECT f.file_id FROM inside CROSS JOIN files f ON f.parent_id = inside.file_id
         )";
    let kept: bool = tx.query_row(
        &format!(
            "{INSIDE}
             SELECT EXISTS(SELECT 1 FROM inside CROSS JOIN files f ON f.file_id = inside.file_id
                            WHERE NOT (f.status = 'trashing' AND f.namespace = 'my_files'
                                       AND f.current_version <= 0 AND f.remote_updated_at <= 0))
                 OR EXISTS(SELECT 1 FROM inside CROSS JOIN operation_queue q ON q.file_id = inside.file_id
                            WHERE q.claim_id IS NOT NULL OR q.write_id IS NOT NULL OR q.origin = 'backup'
                               OR q.kind NOT IN ('create_folder', 'upload_version', 'upload_file', 'rename_file',
                                                 'move_file', 'trash_file')
                               OR EXISTS (SELECT 1 FROM upload_resume r WHERE r.op_id = q.op_id
                                             AND (r.completed_version IS NOT NULL OR NOT {REFUSED_CREATE_SQL})))
                 OR EXISTS(SELECT 1 FROM inside CROSS JOIN operation_queue q ON q.parent_id = inside.file_id
                            WHERE q.file_id IS NULL OR q.file_id NOT IN (SELECT file_id FROM inside))"
        ),
        params![item],
        |row| row.get(0),
    )?;
    if kept {
        return Ok(false);
    }
    let items: Vec<String> = tx
        .prepare(&format!("{INSIDE} SELECT file_id FROM inside"))?
        .query_map(params![item], |row| row.get(0))?
        .collect::<Result<_>>()?;
    for item in &items {
        tx.execute(
            "INSERT INTO staged_payloads(path, completed)
             SELECT payload_path, 1 FROM operation_queue WHERE file_id = ?1 AND payload_path IS NOT NULL
             ON CONFLICT(path) DO UPDATE SET completed = 1",
            params![item],
        )?;
        tx.execute(
            "DELETE FROM upload_resume WHERE op_id IN (SELECT op_id FROM operation_queue WHERE file_id = ?1)",
            params![item],
        )?;
        tx.execute("DELETE FROM operation_queue WHERE file_id = ?1", params![item])?;
        delete_file_conn(&tx, item)?;
    }
    tracing::info!(items = items.len(), "a delete of items that were never sent: they leave the queue, nothing is sent");
    Ok(true)
}

impl StateDb {
    /// The trashes that waited for the deletes to end go now ([`HELD_TRASH_SQL`]). Returns how many.
    pub fn release_held_trashes(&self, now: i64) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            &format!("UPDATE operation_queue SET next_retry_at = ?1, updated_at = ?1 WHERE {HELD_TRASH_SQL}"),
            params![now],
        )
    }
}
