//! A rename or move made on this computer whose op is still queued: what waits for it, and how the row goes back when the
//! server refuses it.
//!
//! Owns: the undo of the row's new place, and the two waits `ops.rs` asks for.
//! Must not: queue anything (`landing.rs` `enqueue_app_rename` does), or touch the disk.
//! Tests: engine_bridge/tests/finder_move.rs, engine_bridge/tests/app_rename_pull.rs

use super::*;

/// The name at the end of a stored path.
fn leaf_of(path: &str) -> &str {
    path.trim_matches('/').rsplit('/').next().unwrap_or_default()
}

/// The folder part of a stored path, without slashes at either end.
fn folder_of(path: &str) -> &str {
    path.trim_matches('/').rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// Whether `folder` or a folder above it is in the Trash here. The top level (`None`) never is.
fn in_trash_conn(conn: &Connection, folder: Option<&str>) -> Result<bool> {
    conn.query_row(
        "WITH RECURSIVE up(id) AS (
             SELECT ?1
             UNION
             SELECT f.parent_id FROM up JOIN files f ON f.file_id = up.id WHERE f.parent_id IS NOT NULL)
         SELECT EXISTS(SELECT 1 FROM up JOIN files f ON f.file_id = up.id WHERE f.status = 'trashing')",
        params![folder],
        |row| row.get(0),
    )
}

/// Whether the folder an unsent move put its item in is in the Trash here, or is not in the list any more.
fn gone_or_in_trash_conn(conn: &Connection, folder: Option<&str>) -> Result<bool> {
    let known: bool = conn.query_row(
        "SELECT ?1 IS NULL OR EXISTS(SELECT 1 FROM files WHERE file_id = ?1)",
        params![folder],
        |row| row.get(0),
    )?;
    Ok(!known || in_trash_conn(conn, folder)?)
}

/// The path of `folder` as it is now (it may have been renamed or moved), `""` for the top level; `known` when it has
/// no row.
fn folder_path_conn(conn: &Connection, folder: Option<&str>, known: &str) -> Result<String> {
    let Some(folder) = folder else {
        return Ok(known.to_string());
    };
    let path: Option<String> = conn
        .prepare_cached("SELECT path FROM files WHERE file_id = ?1")?
        .query_row(params![folder], |row| row.get(0))
        .optional()?;
    Ok(path.map_or_else(|| known.to_string(), |path| path.trim_matches('/').to_string()))
}

/// The row of `file_id` goes to the folder `parent` (its path: `folder`) under `leaf`, with everything in it, and the
/// change is logged for the working set. `false`: it is there already.
fn place_row_conn(
    conn: &Connection,
    file_id: &str,
    (current_path, current_parent): (&str, Option<&str>),
    (folder, parent): (&str, Option<&str>),
    leaf: &str,
) -> Result<bool> {
    let slash = if current_path.starts_with('/') { "/" } else { "" };
    let path = match folder {
        "" => format!("{slash}{leaf}"),
        folder => format!("{slash}{folder}/{leaf}"),
    };
    if path == current_path && parent == current_parent {
        return Ok(false);
    }
    conn.execute(
        "UPDATE files SET path = ?2, parent_id = ?3 WHERE file_id = ?1",
        params![file_id, path, parent],
    )?;
    // Descendants take the leading part along, as `enqueue_app_rename` gave them the other one: on the trimmed path,
    // each row rebuilt in its own stored form.
    conn.execute(
        "UPDATE files SET path = (CASE WHEN substr(path, 1, 1) = '/' THEN '/' ELSE '' END)
                                 || ?3 || substr(TRIM(path, '/'), length(?2) + 1)
         WHERE file_id IN (WITH RECURSIVE d(id) AS (
                  SELECT file_id FROM files WHERE parent_id = ?1
                  UNION SELECT f.file_id FROM files f JOIN d ON f.parent_id = d.id)
              SELECT id FROM d)
           AND substr(TRIM(path, '/'), 1, length(?2) + 1) = ?2 || '/'",
        params![file_id, current_path.trim_matches('/'), path.trim_matches('/')],
    )?;
    let kind = if current_parent == parent {
        FpChangeKind::Modified
    } else {
        FpChangeKind::Reparented
    };
    // The top level is named, as `enqueue_app_rename` names it.
    let left = match kind {
        FpChangeKind::Reparented => Some(current_parent.unwrap_or(FP_LOG_TOP).to_string()),
        _ => current_parent.map(str::to_string),
    };
    record_file_change_conn(&conn, file_id, kind, left)?;
    Ok(true)
}

/// `file_id` and what is in it went to the Trash here only with the folder an unsent move had put it in: on the server it
/// never was in that folder. They are live again; what has a trash of its own queued stays, with everything in it.
/// Returns how many rows changed.
fn out_of_trash_conn(conn: &Connection, file_id: &str) -> Result<usize> {
    let trashed: Vec<String> = conn
        .prepare_cached(
            "WITH RECURSIVE own(id) AS (
                 SELECT f.file_id FROM files f
                  WHERE f.file_id = ?1
                    AND NOT EXISTS (SELECT 1 FROM operation_queue q WHERE q.file_id = f.file_id AND q.kind = 'trash_file')
                 UNION
                 SELECT f.file_id FROM own JOIN files f ON f.parent_id = own.id
                  WHERE NOT EXISTS (SELECT 1 FROM operation_queue q WHERE q.file_id = f.file_id AND q.kind = 'trash_file'))
             SELECT f.file_id FROM own JOIN files f ON f.file_id = own.id WHERE f.status = 'trashing'",
        )?
        .query_map(params![file_id], |row| row.get(0))?
        .collect::<Result<_>>()?;
    for id in &trashed {
        conn.execute(
            // As a save presents its file: on its way, or (all of them parked) not sent.
            "UPDATE files SET status = CASE
                     WHEN EXISTS (SELECT 1 FROM operation_queue q WHERE q.file_id = files.file_id
                                     AND q.kind IN ('upload_version', 'upload_file') AND q.origin != 'backup'
                                     AND q.attempts < q.max_attempts) THEN 'uploading'
                     WHEN EXISTS (SELECT 1 FROM operation_queue q WHERE q.file_id = files.file_id
                                     AND q.kind IN ('upload_version', 'upload_file') AND q.write_id IS NOT NULL)
                         THEN 'error'
                     ELSE 'cloud_only' END
             WHERE file_id = ?1",
            params![id],
        )?;
        conn.execute("DELETE FROM settling_trash WHERE file_id = ?1", params![id])?;
        record_file_change_conn(&conn, id, FpChangeKind::Modified, None)?;
    }
    Ok(trashed.len())
}

/// The first rename or move of `file_id` queued after `op_id` starts where the server has the item: in `parent`, whose
/// path is `folder`, under `leaf` (`None`: the name it recorded itself). `only_from`: only when it recorded that folder.
fn later_change_starts_at_conn(
    conn: &Connection,
    op_id: &str,
    file_id: &str,
    (folder, parent): (&str, Option<&str>),
    leaf: Option<&str>,
    only_from: Option<Option<&str>>,
) -> Result<()> {
    let later: Option<(String, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT later.op_id, json_extract(later.metadata_json, '$.vacated_path'),
                    json_extract(later.metadata_json, '$.vacated_parent_id')
             FROM operation_queue AS later
             WHERE later.file_id = ?2 AND later.kind IN ('rename_file', 'move_file')
               AND later.rowid > (SELECT rowid FROM operation_queue WHERE op_id = ?1)
               AND CASE WHEN json_valid(later.metadata_json)
                   THEN json_extract(later.metadata_json, '$.local_rename') END = 1
             ORDER BY later.rowid LIMIT 1",
            params![op_id, file_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((later, recorded_path, recorded_parent)) = later else {
        return Ok(());
    };
    if only_from.is_some_and(|from| from != recorded_parent.as_deref()) {
        return Ok(());
    }
    let leaf = leaf.unwrap_or_else(|| recorded_path.as_deref().map_or("", leaf_of));
    let path = match folder {
        "" => leaf.to_string(),
        folder => format!("{folder}/{leaf}"),
    };
    conn.execute(
        "UPDATE operation_queue
            SET metadata_json = json_set(metadata_json, '$.vacated_path', ?2, '$.vacated_parent_id', ?3)
          WHERE op_id = ?1",
        params![later, path, parent],
    )?;
    Ok(())
}

impl StateDb {
    /// [`Self::put_back_refused_rename`] of an item the server did not say is in the Trash.
    #[cfg_attr(not(any(test, feature = "test-support")), allow(dead_code))]
    pub fn revert_app_rename(&self, op: &PendingOperation) -> Result<bool> {
        self.put_back_refused_rename(op, false)
    }

    /// The server refused the Files window's or Finder's rename or move for good, or it was given up. In one transaction:
    /// - The op is never sent again by itself, and stops holding the row against the server's rows (`local_rename` off).
    ///   It stays in the queue, paused or out of attempts, for the words the window already has for a change that was
    ///   not sent, until a later change of the same kind takes its place (`enqueue_app_rename`).
    /// - The row (and a folder's descendants) goes back where `op` found it (`vacated_path`, `vacated_parent_id`), and
    ///   the change is logged for the working set. The folder goes back only while it is still the one this op gave the
    ///   item, and so does the name: a later change of either is the person's, and is left alone.
    /// - A row that went to the Trash here only because the folder it was moved into did is live again: on the server it
    ///   never was in that folder. The op goes then, and the server's list is asked for.
    /// - A move out of a folder that is in the Trash itself goes to the top level instead (once): back in there the item
    ///   would go to the Trash with the folder, and the person had taken it out. The op keeps its place in the queue, so
    ///   that folder's trash still waits for it.
    ///
    /// `item_in_trash`: the server says the item itself is in its Trash; then nothing is made live.
    /// `true`: the row has another place. A Windows rename is never put back by this (its file is renamed on disk); the
    /// caller is the Mac's.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-support")), allow(dead_code))]
    pub fn put_back_refused_rename(&self, op: &PendingOperation, item_in_trash: bool) -> Result<bool> {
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
        let holds_the_row = metadata["local_rename"] == serde_json::Value::Bool(true);
        // Put back before, tried again by the person and refused again: it only ends.
        if !holds_the_row && metadata["put_back"] != serde_json::Value::Bool(true) {
            return Ok(false);
        }
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let end_op = |tx: &Connection| {
            tx.execute(
                "UPDATE operation_queue
                    SET attempts = max_attempts,
                        metadata_json = json_set(metadata_json, '$.local_rename', json('false'), '$.put_back', json('true'))
                  WHERE op_id = ?1 AND json_valid(metadata_json)",
                params![op.op_id],
            )
        };
        let row: Option<(String, Option<String>)> = tx
            .prepare_cached("SELECT path, parent_id FROM files WHERE file_id = ?1")?
            .query_row(params![file_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let (true, Some(vacated_path), Some((current_path, current_parent))) =
            (holds_the_row, metadata["vacated_path"].as_str(), row)
        else {
            end_op(&tx)?;
            tx.commit()?;
            return Ok(false);
        };
        let vacated_parent = metadata["vacated_parent_id"].as_str();
        let moves = op.kind == OperationKind::MoveFile;
        let back_in_trash = moves && in_trash_conn(&tx, vacated_parent)?;
        let to_top = back_in_trash
            && !item_in_trash
            && op.parent_id.is_some()
            && metadata["to_top"] != serde_json::Value::Bool(true)
            && tx.execute(
                "UPDATE operation_queue
                    SET parent_id = NULL, target_path = ?2, attempts = 0,
                        next_retry_at = CAST(strftime('%s', 'now') AS INTEGER),
                        paused_reason = NULL, last_error = NULL, last_error_class = NULL,
                        metadata_json = json_remove(json_set(metadata_json, '$.to_top', json('true')),
                                                    '$.name_encrypted', '$.owner_only')
                  WHERE op_id = ?1 AND json_valid(metadata_json)",
                params![op.op_id, leaf_of(vacated_path)],
            )? == 1;
        if !to_top {
            end_op(&tx)?;
        }
        let (back_folder, back_parent) = if to_top {
            (String::new(), None)
        } else {
            (
                folder_path_conn(&tx, vacated_parent, folder_of(vacated_path))?,
                vacated_parent,
            )
        };
        // A later change of the item started where this one put it, which the server never had: it starts where this
        // one did, so its own refusal goes back to the server's place.
        later_change_starts_at_conn(
            &tx,
            &op.op_id,
            file_id,
            (
                if to_top { "" } else { folder_of(vacated_path) },
                back_parent,
            ),
            Some(leaf_of(vacated_path)),
            None,
        )?;
        if moves && op.parent_id.as_deref() != back_parent {
            // The saves made since: one that moved nothing lands where the file is, one that moved it on left the
            // folder this op started in.
            tx.execute(
                "UPDATE operation_queue SET parent_id = ?4
                 WHERE file_id = ?2 AND kind IN ('upload_version', 'upload_file') AND parent_id IS ?3
                   AND rowid > (SELECT rowid FROM operation_queue WHERE op_id = ?1)
                   AND IFNULL(CASE WHEN json_valid(metadata_json)
                                   THEN json_extract(metadata_json, '$.parent_changed') END, 0) != 1",
                params![op.op_id, file_id, op.parent_id, back_parent],
            )?;
            tx.execute(
                "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.vacated_parent_id', ?4)
                 WHERE file_id = ?2 AND kind IN ('upload_version', 'upload_file') AND parent_id IS NOT ?3
                   AND rowid > (SELECT rowid FROM operation_queue WHERE op_id = ?1)
                   AND CASE WHEN json_valid(metadata_json)
                       THEN json_extract(metadata_json, '$.parent_changed') = 1
                            AND json_extract(metadata_json, '$.vacated_parent_id') IS ?3 END",
                params![op.op_id, file_id, op.parent_id, back_parent],
            )?;
        }
        // The folder and the name go back each on its own: only what is still as this op made it. A later change of the
        // other one is the person's.
        let leaf = leaf_of(&current_path);
        let back_leaf = if op.target_path.as_deref() == Some(leaf) {
            leaf_of(vacated_path)
        } else {
            leaf
        };
        let still_there = current_parent == op.parent_id;
        let back = if still_there {
            (back_folder.as_str(), back_parent)
        } else {
            (folder_of(&current_path), current_parent.as_deref())
        };
        let went_with_the_folder = moves
            && still_there
            && !item_in_trash
            && (to_top || !back_in_trash)
            && gone_or_in_trash_conn(&tx, op.parent_id.as_deref())?;
        let mut changed = place_row_conn(&tx, file_id, (&current_path, current_parent.as_deref()), back, back_leaf)?;
        if went_with_the_folder && out_of_trash_conn(&tx, file_id)? > 0 {
            changed = true;
            if !to_top {
                tx.execute("DELETE FROM operation_queue WHERE op_id = ?1", params![op.op_id])?;
            }
            // The server's list says where the item is, or that it is in the Trash after all.
            Self::request_resnapshot_conn(&tx)?;
        }
        tx.commit()?;
        Ok(changed)
    }

    /// [`Self::put_back_refused_rename`] for the move a File Provider save carries (`parent_changed`): the server refused
    /// it for good, and the edit is still to be sent. The file, and every save that carries the same move, goes back to
    /// the folder it left (or, when that one is in the Trash, to the top level, once); the upload then sends the edit
    /// there. The new name stays: the upload publishes it itself. `false`: `op` is no such save, and nothing changes.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-support")), allow(dead_code))]
    pub fn put_back_move_of_save(&self, op: &PendingOperation) -> Result<bool> {
        let Some(file_id) = op.file_id.as_deref() else {
            return Ok(false);
        };
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let metadata: serde_json::Value = tx
            .query_row(
                "SELECT metadata_json FROM operation_queue
                 WHERE op_id = ?1 AND write_id IS NOT NULL AND kind IN ('upload_version', 'upload_file')",
                params![op.op_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let left = metadata["vacated_parent_id"].as_str();
        if metadata["parent_changed"] != serde_json::Value::Bool(true)
            || metadata["operation"].as_str() == Some("create_file")
            || left == op.parent_id.as_deref()
        {
            return Ok(false);
        }
        let back_in_trash = in_trash_conn(&tx, left)?;
        let to_top = back_in_trash && op.parent_id.is_some() && metadata["to_top"] != serde_json::Value::Bool(true);
        let back_parent = left.filter(|_| !to_top);
        let metadata_sql = if to_top {
            "json_remove(json_set(metadata_json, '$.to_top', json('true')), '$.owner_only')"
        } else {
            "json_remove(json_set(metadata_json, '$.parent_changed', json('false')), '$.vacated_parent_id', '$.owner_only')"
        };
        tx.execute(
            &format!(
                "UPDATE operation_queue SET parent_id = ?3, metadata_json = {metadata_sql}
                 WHERE file_id = ?1 AND write_id IS NOT NULL AND kind IN ('upload_version', 'upload_file')
                   AND parent_id IS ?2
                   AND CASE WHEN json_valid(metadata_json) THEN json_extract(metadata_json, '$.parent_changed') END = 1"
            ),
            params![file_id, op.parent_id, back_parent],
        )?;
        // A later save or move that took the file on from there left the folder this one started in.
        tx.execute(
            "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.vacated_parent_id', ?3)
             WHERE file_id = ?1 AND write_id IS NOT NULL AND kind IN ('upload_version', 'upload_file')
               AND parent_id IS NOT ?2
               AND CASE WHEN json_valid(metadata_json)
                   THEN json_extract(metadata_json, '$.parent_changed') = 1
                        AND json_extract(metadata_json, '$.vacated_parent_id') IS ?2 END",
            params![file_id, op.parent_id, back_parent],
        )?;
        let back_folder = folder_path_conn(&tx, back_parent, "")?;
        later_change_starts_at_conn(
            &tx,
            &op.op_id,
            file_id,
            (&back_folder, back_parent),
            None,
            Some(op.parent_id.as_deref()),
        )?;
        let row: Option<(String, Option<String>)> = tx
            .prepare_cached("SELECT path, parent_id FROM files WHERE file_id = ?1")?
            .query_row(params![file_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if let Some((path, parent)) = row.filter(|(_, parent)| *parent == op.parent_id) {
            let went_with_the_folder =
                (to_top || !back_in_trash) && gone_or_in_trash_conn(&tx, op.parent_id.as_deref())?;
            place_row_conn(
                &tx,
                file_id,
                (&path, parent.as_deref()),
                (&back_folder, back_parent),
                leaf_of(&path),
            )?;
            if went_with_the_folder && out_of_trash_conn(&tx, file_id)? > 0 {
                Self::request_resnapshot_conn(&tx)?;
            }
        }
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

/// The trash of `folder` waits while something moved out of it or into it, or out of or into a folder in it, is still to
/// be sent. The server puts everything it has in the folder in the Trash: an item moved out is still in it there, and one
/// moved in is not in it yet and would be refused. A save that also moved its file in is not waited for: it can wait for
/// space that only this trash gives, and when its move is refused the edit goes to the folder the file came from.
pub(super) fn moves_of_folder_wait_conn(conn: &Connection, op_id: &str, folder: &str) -> Result<bool> {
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
            "WITH RECURSIVE moved(out_of, into_folder) AS (
                 SELECT CASE WHEN json_valid(earlier.metadata_json)
                        THEN json_extract(earlier.metadata_json, '$.vacated_parent_id') END,
                        CASE WHEN earlier.kind = 'move_file' THEN earlier.parent_id END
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
             ),
             above(id) AS (
                 SELECT out_of FROM moved
                 UNION
                 SELECT into_folder FROM moved
                 UNION
                 SELECT f.parent_id FROM above JOIN files f ON f.file_id = above.id
             )
             SELECT EXISTS(SELECT 1 FROM above WHERE id = ?2)"
        ),
        params![op_id, folder],
        |row| row.get(0),
    )
}
