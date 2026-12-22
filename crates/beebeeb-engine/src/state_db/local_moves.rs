//! A rename or move made on this computer whose op is still queued: what waits for it, and how the row goes back when the
//! server refuses it.
//!
//! Owns: the undo of the row's new place, and the two waits `ops.rs` asks for.
//! Must not: queue anything (`landing.rs` `enqueue_app_rename` does), or touch the disk.
//! Tests: engine_bridge/tests/finder_move.rs, engine_bridge/tests/app_rename_pull.rs

use super::*;

impl StateDb {
    /// The server refused the Files window's rename or move for good, or it was given up. The row
    /// (and a folder's descendants, by path prefix, each in the form it is stored in) goes back where `op` found it
    /// (`vacated_path`, `vacated_parent_id`), the change is logged for the working set, and the op stops holding the
    /// row against the server's rows (`local_rename` off). The op itself stays in the queue, paused or out of attempts,
    /// for the words the window already has for a change that was not sent. The folder goes back only while it is
    /// still the one this op gave the item, and so does the name: a later change of either is the person's, and is
    /// left alone, though this op, which will not be sent as it was, holds nothing either way.
    /// `true`: the row was put back. A Windows rename is never put back by this (its file is renamed on disk); the
    /// caller is the Mac's.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-support")), allow(dead_code))]
    pub fn revert_app_rename(&self, op: &PendingOperation) -> Result<bool> {
        let Some(file_id) = op.file_id.as_deref() else {
            return Ok(false);
        };
        let Some(metadata) = op
            .metadata_json
            .as_deref()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        else {
            return Ok(false);
        };
        if metadata["local_rename"] != serde_json::Value::Bool(true) {
            return Ok(false);
        }
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // The op no longer holds the row: whatever the server says next about the item is read as any row.
        tx.execute(
            "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.local_rename', json('false'))
             WHERE op_id = ?1 AND json_valid(metadata_json)",
            params![op.op_id],
        )?;
        let vacated_parent = metadata["vacated_parent_id"].as_str();
        let row: Option<(String, Option<String>)> = tx
            .prepare_cached("SELECT path, parent_id FROM files WHERE file_id = ?1")?
            .query_row(params![file_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let (Some(vacated_path), Some((current_path, current_parent))) = (metadata["vacated_path"].as_str(), row)
        else {
            tx.commit()?;
            return Ok(false);
        };
        // A later change of the item started where this one put it, which the server never had: it starts where this
        // one did, so its own refusal goes back to the server's place.
        tx.execute(
            "UPDATE operation_queue
                SET metadata_json = json_set(metadata_json, '$.vacated_path', ?2, '$.vacated_parent_id', ?3)
              WHERE rowid = (SELECT MIN(later.rowid) FROM operation_queue AS later
                              WHERE later.file_id = ?4 AND later.kind IN ('rename_file', 'move_file')
                                AND later.rowid > (SELECT rowid FROM operation_queue WHERE op_id = ?1)
                                AND CASE WHEN json_valid(later.metadata_json)
                                    THEN json_extract(later.metadata_json, '$.local_rename') END = 1)",
            params![op.op_id, vacated_path, vacated_parent, file_id],
        )?;
        // The folder and the name go back each on its own: only what is still as this op made it. A later change of the
        // other one is the person's.
        let leaf_of = |path: &str| {
            path.trim_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_string()
        };
        let folder_of = |path: &str| {
            path.trim_matches('/')
                .rsplit_once('/')
                .map_or(String::new(), |(folder, _)| folder.to_string())
        };
        let leaf = leaf_of(&current_path);
        let back_leaf = if op.target_path.as_deref() == Some(leaf.as_str()) {
            leaf_of(vacated_path)
        } else {
            leaf
        };
        let (back_parent, back_folder) = if current_parent != op.parent_id {
            (current_parent.as_deref(), folder_of(&current_path))
        } else {
            // The folder's path as it is now: it may have been renamed or moved since.
            let folder: Option<String> = match vacated_parent {
                Some(parent) => tx
                    .prepare_cached("SELECT path FROM files WHERE file_id = ?1")?
                    .query_row(params![parent], |r| r.get::<_, String>(0))
                    .optional()?,
                None => None,
            };
            let folder = folder.map_or_else(|| folder_of(vacated_path), |path| path.trim_matches('/').to_string());
            (vacated_parent, folder)
        };
        let slash = if current_path.starts_with('/') { "/" } else { "" };
        let back_path = match back_folder.as_str() {
            "" => format!("{slash}{back_leaf}"),
            folder => format!("{slash}{folder}/{back_leaf}"),
        };
        if back_path == current_path && back_parent == current_parent.as_deref() {
            tx.commit()?;
            return Ok(false);
        }
        tx.execute(
            "UPDATE files SET path = ?2, parent_id = ?3 WHERE file_id = ?1",
            params![file_id, back_path, back_parent],
        )?;
        // Descendants take the old leading part back, as `enqueue_app_rename` gave them the new one: on the trimmed path,
        // each row rebuilt in its own stored form.
        let (current_trim, vacated_trim) = (current_path.trim_matches('/'), back_path.trim_matches('/'));
        tx.execute(
            "UPDATE files SET path = (CASE WHEN substr(path, 1, 1) = '/' THEN '/' ELSE '' END)
                                     || ?3 || substr(TRIM(path, '/'), length(?2) + 1)
             WHERE file_id IN (WITH RECURSIVE d(id) AS (
                      SELECT file_id FROM files WHERE parent_id = ?1
                      UNION SELECT f.file_id FROM files f JOIN d ON f.parent_id = d.id)
                  SELECT id FROM d)
               AND substr(TRIM(path, '/'), 1, length(?2) + 1) = ?2 || '/'",
            params![file_id, current_trim, vacated_trim],
        )?;
        let kind = if current_parent.as_deref() == back_parent {
            FpChangeKind::Modified
        } else {
            FpChangeKind::Reparented
        };
        // The top level is named, as `enqueue_app_rename` names it.
        let left = match kind {
            FpChangeKind::Reparented => current_parent.or_else(|| Some(FP_LOG_TOP.to_string())),
            _ => current_parent,
        };
        record_file_change_conn(&tx, file_id, kind, left)?;
        tx.commit()?;
        Ok(true)
    }
    /// A create (folder, file or upload) for `file_id`, or for `parent_id` the item sits in, is still queued, so
    /// the server may not know the item yet: a 404 for its rename (a 400 for the folder it goes into) is "not yet", not
    /// a refusal.
    pub fn has_queued_create_for(&self, file_id: &str, parent_id: Option<&str>) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_queue
               WHERE (kind IN ('create_folder', 'upload_file')
                      OR (kind = 'upload_version' AND CASE WHEN json_valid(metadata_json)
                              THEN json_extract(metadata_json, '$.operation') END = 'create_file'))
                 AND (file_id = ?1 OR (?2 IS NOT NULL AND file_id = ?2)))",
            params![file_id, parent_id],
            |r| r.get::<_, bool>(0),
        )
    }
}

/// A save that also moved its file waits for the file's earlier move or rename that is still to be sent: sent first, the
/// earlier one would take the file out of the folder the save put it in.
pub(super) fn save_move_waits_conn(conn: &Connection, op_id: &str) -> Result<bool> {
    conn.query_row(
        &format!(
            "SELECT EXISTS(
                SELECT 1 FROM operation_queue AS this
                JOIN operation_queue AS earlier ON earlier.file_id = this.file_id AND earlier.op_id != this.op_id
                WHERE this.op_id = ?1 AND this.write_id IS NOT NULL
                  AND CASE WHEN json_valid(this.metadata_json)
                      THEN json_extract(this.metadata_json, '$.parent_changed') END = 1
                  AND earlier.kind IN ('rename_file', 'move_file')
                  AND CASE WHEN json_valid(earlier.metadata_json)
                      THEN json_extract(earlier.metadata_json, '$.local_rename') END = 1
                  AND earlier.attempts < earlier.max_attempts
                  AND (earlier.paused_reason IS NULL OR earlier.paused_reason IN ('auth', 'locked'))
                  AND ({EARLIER_IN_QUEUE_SQL}))"
        ),
        params![op_id],
        |row| row.get(0),
    )
}

/// The trash of `folder` waits while something moved out of it, or out of a folder in it, is still to be sent: the
/// server puts everything it has in the folder in the Trash, and that item is still in it there.
pub(super) fn moves_out_of_folder_wait_conn(conn: &Connection, op_id: &str, folder: &str) -> Result<bool> {
    let is_folder: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM files WHERE file_id = ?1 AND item_kind = 'folder')",
        params![folder],
        |row| row.get(0),
    )?;
    if !is_folder {
        return Ok(false);
    }
    conn.query_row(
        &format!(
            "WITH RECURSIVE above(id) AS (
                 SELECT CASE WHEN json_valid(earlier.metadata_json)
                        THEN json_extract(earlier.metadata_json, '$.vacated_parent_id') END
                   FROM operation_queue AS this
                   JOIN operation_queue AS earlier ON earlier.op_id != this.op_id
                  WHERE this.op_id = ?1 AND earlier.file_id IS NOT ?2
                    AND ((earlier.kind = 'move_file'
                          AND CASE WHEN json_valid(earlier.metadata_json)
                              THEN json_extract(earlier.metadata_json, '$.local_rename') END = 1)
                         OR (earlier.kind = 'upload_version'
                             AND CASE WHEN json_valid(earlier.metadata_json)
                                 THEN json_extract(earlier.metadata_json, '$.parent_changed') END = 1))
                    AND earlier.attempts < earlier.max_attempts
                    AND (earlier.paused_reason IS NULL OR earlier.paused_reason IN ('auth', 'locked'))
                    AND ({EARLIER_IN_QUEUE_SQL})
                 UNION
                 SELECT f.parent_id FROM above JOIN files f ON f.file_id = above.id
             )
             SELECT EXISTS(SELECT 1 FROM above WHERE id = ?2)"
        ),
        params![op_id, folder],
        |row| row.get(0),
    )
}
