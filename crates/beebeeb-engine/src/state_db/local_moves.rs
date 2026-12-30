//! A rename or move made on this computer whose op is still queued: what waits for it, and how the row goes back when the
//! server refuses it.
//!
//! Owns: the undo of the row's new place, what a save that also moved its file waits for, and how a rename or move goes
//! ahead of a save the account cannot take now (`ops.rs` asks both).
//! Must not: queue a change the person did not make (`landing.rs` `enqueue_app_rename` queues theirs), or touch the disk.
//! Tests: this file (the plan, the start), engine_bridge/tests/finder_move.rs, engine_bridge/tests/app_rename_pull.rs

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
pub(super) fn in_trash_conn(conn: &Connection, folder: Option<&str>) -> Result<bool> {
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
pub(super) fn gone_or_in_trash_conn(conn: &Connection, folder: Option<&str>) -> Result<bool> {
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
    move_row_with_entry_conn(conn, file_id, current_path, &path, parent)?;
    // And so do the places waiting renames in the folder left in the account, as `enqueue_local_rename` gave them the
    // new name. Not where entries are on disk: the folder's still has that name until the mover was there.
    if super::files::RENAME_HOLDS_THE_NAME_ONLY {
        conn.execute(
            "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.vacated_path',
                 ?2 || substr(TRIM(json_extract(metadata_json, '$.vacated_path'), '/'), length(?1) + 1))
             WHERE kind IN ('rename_file', 'move_file')
               AND EXISTS (SELECT 1 FROM files WHERE file_id = ?3 AND item_kind = 'folder')
               AND CASE WHEN json_valid(metadata_json)
                        THEN json_extract(metadata_json, '$.local_rename') = 1
                             AND substr(TRIM(json_extract(metadata_json, '$.vacated_path'), '/'), 1, length(?1) + 1)
                                 = ?1 || '/' END",
            params![current_path.trim_matches('/'), path.trim_matches('/'), file_id],
        )?;
    }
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
/// Returns how many rows changed. `own` (a JSON list): items that were in the Trash on their own before; they stay there,
/// with what is in them.
fn out_of_trash_conn(conn: &Connection, file_id: &str, own: &str) -> Result<usize> {
    let trashed: Vec<String> = conn
        .prepare_cached(
            "WITH RECURSIVE own(id) AS (
                 SELECT f.file_id FROM files f
                  WHERE f.file_id = ?1
                    AND NOT EXISTS (SELECT 1 FROM operation_queue q WHERE q.file_id = f.file_id AND q.kind = 'trash_file')
                 UNION
                 SELECT f.file_id FROM own JOIN files f ON f.parent_id = own.id
                  WHERE NOT EXISTS (SELECT 1 FROM operation_queue q WHERE q.file_id = f.file_id AND q.kind = 'trash_file')
                    AND f.file_id NOT IN (SELECT value FROM json_each(?2)))
             SELECT f.file_id FROM own JOIN files f ON f.file_id = own.id WHERE f.status = 'trashing'",
        )?
        .query_map(params![file_id, own], |row| row.get(0))?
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
    #[cfg_attr(not(any(target_os = "windows", test, feature = "test-support")), allow(dead_code))]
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
    /// `true`: the row has another place.
    ///
    /// On Windows the entry then has a line and is moved back to its row's place, and what stopped under a folder in the
    /// Trash is set right by a pass of its own (`parent_trashed.rs`). So there the row goes back only while both its
    /// folder and its name are still the op's, and the op only lets go of the row.
    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", test, feature = "test-support")),
        allow(dead_code)
    )]
    pub fn put_back_refused_rename(&self, op: &PendingOperation, item_in_trash: bool) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = put_back_refused_rename_conn(&tx, op, item_in_trash)?;
        tx.commit()?;
        Ok(changed)
    }

    /// [`Self::put_back_refused_rename`] for the move a File Provider save carries (`parent_changed`): the server refused
    /// it for good, and the edit is still to be sent. The file, and every save that carries the same move, goes back to
    /// the folder it left (or, when that one is in the Trash, to the top level, once); the upload then sends the edit
    /// there. The new name stays: the upload publishes it itself. `false`: `op` is no such save, and nothing changes.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-support")), allow(dead_code))]
    pub fn put_back_move_of_save(&self, op: &PendingOperation) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let put_back = put_back_move_of_save_conn(&tx, op)?;
        tx.commit()?;
        Ok(put_back)
    }

    /// The renames and moves the server refused, or that were given up, whose row was not put back because the engine
    /// stopped in between: they are put back now. Returns how many.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub fn put_back_given_up_renames(&self) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let given_up = local_changes_conn(&tx, "(attempts >= max_attempts OR paused_reason = 'permission')", params![])?;
        for op in &given_up {
            // Read again: the one before it may have changed where this one starts.
            put_back_refused_rename_conn(&tx, &queued_conn(&tx, &op.op_id)?, false)?;
        }
        tx.commit()?;
        Ok(given_up.len())
    }

    /// The server's list has `file_id` under `leaf` (`None`: it cannot be read) in `parent`, and a rename or move made
    /// here holds the row. When that is neither where the item was nor where it goes, another device changed it: the
    /// list is asked for again once the change made here is sent or put back, or that change would never show here.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(crate) fn note_change_elsewhere(&self, file_id: &str, leaf: Option<&str>, parent: Option<&str>) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let changes = local_changes_conn(&conn, "file_id = ?1", params![file_id])?;
        let (mut known_name, mut known_folder) = (leaf.is_none(), false);
        for op in &changes {
            let metadata: serde_json::Value = op
                .metadata_json
                .as_deref()
                .and_then(|text| serde_json::from_str(text).ok())
                .unwrap_or_default();
            known_name |= op.target_path.as_deref() == leaf
                || metadata["vacated_path"].as_str().is_none_or(|path| Some(leaf_of(path)) == leaf);
            known_folder |= metadata["vacated_parent_id"].as_str() == parent
                || (op.kind == OperationKind::MoveFile && op.parent_id.as_deref() == parent);
        }
        if let Some(last) = changes.last().filter(|_| !(known_name && known_folder)) {
            conn.execute(
                "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.server_moved', json('true'))
                  WHERE op_id = ?1",
                params![last.op_id],
            )?;
        }
        Ok(())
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

    /// [`Self::has_queued_create_for`], but only a create that is still tried: not one that stopped, is given up or is not
    /// allowed.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn has_tried_create_for(&self, file_id: &str, parent_id: Option<&str>) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_queue
               WHERE (kind IN ('create_folder', 'upload_file')
                      OR (kind = 'upload_version' AND CASE WHEN json_valid(metadata_json)
                              THEN json_extract(metadata_json, '$.operation') END = 'create_file'))
                 AND attempts < max_attempts AND COALESCE(paused_reason, '') != 'permission'
                 AND (file_id = ?1 OR (?2 IS NOT NULL AND file_id = ?2)))",
            params![file_id, parent_id],
            |r| r.get::<_, bool>(0),
        )
    }
}

impl StateDb {
    /// Whether a save that moved its file out of the folder `folder_id`, or out of one below it, has stopped.
    pub(crate) fn has_stopped_move_out_of(&self, folder_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            &format!("SELECT EXISTS({})", stopped_moves_out_sql()),
            params![folder_id],
            |row| row.get(0),
        )
    }

    /// The folder `folder_id` is about to go to the Trash outside the queue: the moves of [`Self::has_stopped_move_out_of`]
    /// are sent by themselves, as for a trash in the queue (`claim_operation`). `true`: the folder has to wait for one.
    pub(crate) fn send_stopped_moves_out_of(&self, folder_id: &str) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let stopped: Vec<String> = tx
            .prepare_cached(&stopped_moves_out_sql())?
            .query_map(params![folder_id], |row| row.get(0))?
            .collect::<Result<_>>()?;
        let mut waits = false;
        for op_id in &stopped {
            waits |= unblock_move_out_conn(&tx, op_id, true, now_secs())? != MoveOut::Nothing;
        }
        tx.commit()?;
        Ok(waits)
    }

    /// The folder `folder_id` is about to go to the Trash outside the queue: the moves out of it that wait for something
    /// else than their turn or the connection are set right, as for a trash in the queue (`claim_operation`). What is
    /// still to be sent after that keeps holding the folder ([`Self::has_unsent_move_out_of`]).
    pub(crate) fn settle_waiting_moves_out_of(&self, folder_id: &str) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let waiting: Vec<String> = tx
            .prepare_cached(&waiting_moves_out_sql())?
            .query_map(params![folder_id], |row| row.get(0))?
            .collect::<Result<_>>()?;
        for op_id in &waiting {
            let to: Option<Option<String>> = tx
                .prepare_cached("SELECT parent_id FROM operation_queue WHERE op_id = ?1")?
                .query_row(params![op_id], |row| row.get(0))
                .optional()?;
            // Gone: the one before it was set right, and this one with it.
            let Some(to) = to else {
                continue;
            };
            // Such a move is put back where it began. This folder is not in the Trash yet, so the item would go back into
            // it and be deleted along: the move stays, and holds the folder.
            if cfg!(any(target_os = "macos", test))
                && (folder_never_made_conn(&tx, to.as_deref())? || gone_or_in_trash_conn(&tx, to.as_deref())?)
            {
                continue;
            }
            unblock_move_out_conn(&tx, op_id, false, now_secs())?;
        }
        tx.commit()
    }
}

/// [`StateDb::put_back_refused_rename`] in the caller's transaction.
fn put_back_refused_rename_conn(tx: &Connection, op: &PendingOperation, item_in_trash: bool) -> Result<bool> {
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
    let kept: Option<(Option<String>, bool)> = tx
        .prepare_cached(
            "SELECT json_extract(metadata_json, '$.trashed_before'), COALESCE(json_extract(metadata_json, '$.server_moved'), 0)
             FROM operation_queue WHERE op_id = ?1 AND json_valid(metadata_json)",
        )?
        .query_row(params![op.op_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let (own_trash, moved_elsewhere) = kept.unwrap_or_default();
    if moved_elsewhere {
        StateDb::request_resnapshot_conn(tx)?;
    }
    let holds_the_row = metadata["local_rename"] == serde_json::Value::Bool(true);
    // Put back before, tried again by the person and refused again: it only ends.
    if !holds_the_row && metadata["put_back"] != serde_json::Value::Bool(true) {
        return Ok(false);
    }
    let end_op = |tx: &Connection| {
        tx.execute(
            if cfg!(target_os = "windows") {
                "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.local_rename', json('false'))
                  WHERE op_id = ?1 AND json_valid(metadata_json)"
            } else {
                "UPDATE operation_queue
                    SET attempts = max_attempts,
                        metadata_json = json_set(metadata_json, '$.local_rename', json('false'), '$.put_back', json('true'))
                  WHERE op_id = ?1 AND json_valid(metadata_json)"
            },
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
        end_op(tx)?;
        return Ok(false);
    };
    let vacated_parent = metadata["vacated_parent_id"].as_str();
    if cfg!(target_os = "windows") {
        end_op(tx)?;
        let still_the_ops = current_parent == op.parent_id && op.target_path.as_deref() == Some(leaf_of(&current_path));
        let put_back = still_the_ops && {
            let folder = folder_path_conn(tx, vacated_parent, folder_of(vacated_path))?;
            let back = (folder.as_str(), vacated_parent);
            place_row_conn(tx, file_id, (&current_path, current_parent.as_deref()), back, leaf_of(vacated_path))?
        };
        return Ok(put_back);
    }
    let moves = op.kind == OperationKind::MoveFile;
    let back_in_trash = moves && in_trash_conn(tx, vacated_parent)?;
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
        end_op(tx)?;
    }
    let (back_folder, back_parent) = if to_top {
        (String::new(), None)
    } else {
        (
            folder_path_conn(tx, vacated_parent, folder_of(vacated_path))?,
            vacated_parent,
        )
    };
    // A later change of the item started where this one put it, which the server never had: it starts where this
    // one did, so its own refusal goes back to the server's place.
    later_change_starts_at_conn(
        tx,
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
        // An op that is gone already was refused after it went ahead: then every one of them followed it.
        tx.execute(
            "UPDATE operation_queue SET parent_id = ?4
             WHERE file_id = ?2 AND kind IN ('upload_version', 'upload_file') AND parent_id IS ?3
               AND rowid > COALESCE((SELECT rowid FROM operation_queue WHERE op_id = ?1), rowid - 1)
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
        && gone_or_in_trash_conn(tx, op.parent_id.as_deref())?;
    let mut changed = place_row_conn(tx, file_id, (&current_path, current_parent.as_deref()), back, back_leaf)?;
    if went_with_the_folder && out_of_trash_conn(tx, file_id, own_trash.as_deref().unwrap_or("[]"))? > 0 {
        changed = true;
        if !to_top {
            tx.execute("DELETE FROM operation_queue WHERE op_id = ?1", params![op.op_id])?;
        }
        // The server's list says where the item is, or that it is in the Trash after all.
        StateDb::request_resnapshot_conn(tx)?;
    }
    Ok(changed)
}

/// [`StateDb::put_back_move_of_save`] in the caller's transaction.
fn put_back_move_of_save_conn(tx: &Connection, op: &PendingOperation) -> Result<bool> {
    let Some(file_id) = op.file_id.as_deref() else {
        return Ok(false);
    };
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
    let back_in_trash = in_trash_conn(tx, left)?;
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
    let back_folder = folder_path_conn(tx, back_parent, "")?;
    later_change_starts_at_conn(
        tx,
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
            (to_top || !back_in_trash) && gone_or_in_trash_conn(tx, op.parent_id.as_deref())?;
        place_row_conn(
            tx,
            file_id,
            (&path, parent.as_deref()),
            (&back_folder, back_parent),
            leaf_of(&path),
        )?;
        if went_with_the_folder && out_of_trash_conn(tx, file_id, "[]")? > 0 {
            StateDb::request_resnapshot_conn(tx)?;
        }
    }
    Ok(true)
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
                  AND (earlier.paused_reason IS NULL OR earlier.paused_reason = 'auth')
                  AND ({EARLIER_IN_QUEUE_SQL}))"
        ),
        params![op_id],
        |row| row.get(0),
    )
}

/// `op_id` as the queue has it now.
fn queued_conn(conn: &Connection, op_id: &str) -> Result<PendingOperation> {
    conn.query_row(
        &format!("SELECT {PENDING_OPERATION_COLUMNS} FROM operation_queue WHERE op_id = ?1"),
        params![op_id],
        pending_operation_from_row,
    )
}

/// The edits of a file (`?1`) that go where the file is: the File Provider's saves, a new file's first upload included,
/// and the sync folder's edits, which send no name and no folder. Not its first upload from there: that brings both.
const EDITS_OF_FILE_SQL: &str = "file_id = ?1 AND origin != 'backup' AND kind IN ('upload_version', 'upload_file')
     AND (write_id IS NOT NULL
          OR CASE WHEN json_valid(metadata_json) THEN json_extract(metadata_json, '$.operation') END IS NOT 'create_file')";

/// The File Provider saves of a file (`?1`), a new file's first upload included.
const SAVES_OF_FILE_SQL: &str = "file_id = ?1 AND write_id IS NOT NULL AND kind IN ('upload_version', 'upload_file')";

/// The save says it moved its file.
pub(super) const CARRIES_MOVE_SQL: &str =
    "CASE WHEN json_valid(metadata_json) THEN json_extract(metadata_json, '$.parent_changed') END = 1";

/// The same metadata with the move taken out.
const WITHOUT_ITS_MOVE_SQL: &str =
    "json_remove(json_set(metadata_json, '$.parent_changed', json('false')), '$.vacated_parent_id', '$.owner_only')";

/// What a rename or move finds when its file has a save the account refused ([`WAITS_FOR_THE_ACCOUNT_SQL`]).
pub(super) enum PastSave {
    /// No such save, or the change cannot go ahead of it: it waits for the file's saves.
    Waits,
    /// The save waits for space or a plan; the change does not wait for it.
    GoesAhead,
    /// The queue was changed instead; the caller commits, and the next pass sends what is due.
    Changed,
}

/// Whether the rename or move `op` made on this computer is sent before the file's saves. The account has no room for
/// the first of them, and everything behind it would wait for that room: also the delete that makes it.
///
/// - A new file is not on the server, so nothing can be sent for it: its first upload goes to the new folder instead,
///   from the File Provider or from the sync folder.
/// - A save of a file that was still being written (`settling.rs`) has bytes the new name must not stand for: the name
///   waits for it, and only the folder is sent.
///
/// `folder_goes`: the folder the move left is about to go to the Trash. Then a new file's first upload that is not on its
/// way for another reason counts too.
pub(super) fn past_refused_save_conn(conn: &Connection, op: &PendingOperation, folder_goes: bool) -> Result<PastSave> {
    let metadata: serde_json::Value = op
        .metadata_json
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default();
    let (true, Some(file_id)) = (metadata["local_rename"] == true, op.file_id.as_deref()) else {
        return Ok(PastSave::Waits);
    };
    let moves = op.kind == OperationKind::MoveFile;
    let save = if folder_goes { resting_first_upload_conn(conn, file_id)? } else { refused_save_conn(conn, file_id)? };
    let Some(save) = save else {
        return Ok(PastSave::Waits);
    };
    // A save before it moved the file too: that move goes first.
    if !save.create && moves && send_carried_move_conn(conn, file_id, op.updated_at)? {
        return Ok(PastSave::Changed);
    }
    if !save.create && !save.settling {
        return Ok(PastSave::GoesAhead);
    }
    let own = queue_place_conn(conn, &op.op_id)?;
    if !moves || live_change_before_conn(conn, file_id, own, true)? {
        return Ok(PastSave::Waits);
    }
    let to = op.parent_id.as_deref();
    let keeps_the_name = metadata["name_changed"] == false || metadata["name_encrypted"].is_null();
    if save.create {
        // Into a folder in the Trash only on the way to another one, or when the folder it names goes there too.
        if !folder_goes && gone_or_in_trash_conn(conn, to)? && !live_move_after_conn(conn, file_id, own)? {
            return Ok(PastSave::Waits);
        }
        if !create_goes_to_conn(conn, &save.op_id, file_id, to, own)? {
            return Ok(PastSave::Waits);
        }
    } else {
        if keeps_the_name && !live_change_before_conn(conn, file_id, own, false)? {
            return Ok(PastSave::GoesAhead);
        }
        // A save whose own move can not be sent yet: that one is first.
        let carried: bool = conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM operation_queue
                   WHERE {SAVES_OF_FILE_SQL} AND ({QUEUE_PLACE_SQL}) < (?2, ?3) AND {CARRIES_MOVE_SQL})"
            ),
            params![file_id, own.0, own.1],
            |row| row.get(0),
        )?;
        if carried {
            return Ok(PastSave::Waits);
        }
        let first_name = renames_start_in_conn(conn, file_id, to, own)?;
        let leaf = first_name.or_else(|| metadata["vacated_path"].as_str().map(|path| leaf_of(path).to_string()));
        let from = metadata["vacated_parent_id"].as_str();
        send_move_first_conn(conn, file_id, (from, to), &leaf.unwrap_or_default(), &metadata, op.updated_at)?;
        saves_go_to_conn(conn, file_id, to, own)?;
    }
    if keeps_the_name {
        conn.execute("DELETE FROM operation_queue WHERE op_id = ?1", params![op.op_id])?;
    } else {
        // Only its name is left to send, after the upload.
        let leaf = metadata["vacated_path"].as_str().map_or("", leaf_of);
        conn.execute(
            "UPDATE operation_queue
                SET kind = 'rename_file', claim_id = NULL, claimed_at = NULL,
                    metadata_json = json_remove(json_set(metadata_json, '$.vacated_path', ?2, '$.vacated_parent_id', ?3),
                                                '$.owner_only')
              WHERE op_id = ?1",
            params![op.op_id, path_in_conn(conn, to, leaf)?, to],
        )?;
    }
    Ok(PastSave::Changed)
}

/// Where an op is in the queue's order ([`QUEUE_PLACE_SQL`]).
type QueuePlace = (i64, i64);

fn queue_place_conn(conn: &Connection, op_id: &str) -> Result<QueuePlace> {
    conn.query_row(
        &format!("SELECT {QUEUE_PLACE_SQL} FROM operation_queue WHERE op_id = ?1"),
        params![op_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
}

/// `leaf` in `folder`, as `vacated_path` has it.
fn path_in_conn(conn: &Connection, folder: Option<&str>, leaf: &str) -> Result<String> {
    Ok(match folder_path_conn(conn, folder, "")?.as_str() {
        "" => leaf.to_string(),
        folder => format!("{folder}/{leaf}"),
    })
}

/// A save the account refused.
struct RefusedSave {
    op_id: String,
    /// It is a new file's first upload.
    create: bool,
    /// The file was still being written when it was saved.
    settling: bool,
}

/// The first save of `file_id` that is still to be sent, when the account refused it and it is not being sent now. Not a
/// new file with an upload open at the server: that one is in the folder it was opened for, and its trash takes it along.
fn refused_save_conn(conn: &Connection, file_id: &str) -> Result<Option<RefusedSave>> {
    let first: Option<(bool, RefusedSave)> = conn
        .prepare_cached(&format!(
            "SELECT op_id,
                    origin != 'backup' AND claim_id IS NULL AND COALESCE({WAITS_FOR_THE_ACCOUNT_SQL}, 0)
                    AND NOT EXISTS (SELECT 1 FROM upload_resume r
                                     WHERE r.op_id = operation_queue.op_id
                                       AND (r.completed_version IS NOT NULL OR r.is_create != 0)),
                    COALESCE(CASE WHEN json_valid(metadata_json)
                                  THEN json_extract(metadata_json, '$.operation') END = 'create_file', 0),
                    {} IS NOT NULL
             FROM operation_queue
             WHERE file_id = ?1 AND kind IN ('upload_version', 'upload_file')
               AND attempts < max_attempts AND paused_reason IS NULL
             {DUE_ORDER_SQL} LIMIT 1",
            super::settling::SINCE_SQL
        ))?
        .query_row(params![file_id], |row| {
            Ok((
                row.get(1)?,
                RefusedSave {
                    op_id: row.get(0)?,
                    create: row.get(2)?,
                    settling: row.get(3)?,
                },
            ))
        })
        .optional()?;
    Ok(first.and_then(|(refused, save)| refused.then_some(save)))
}

/// The first upload of the new file `file_id` when it is not on its way: the account refused it, it stopped, or it is paused
/// for more than a sign-in. Not while a save of the file is being sent, nor when the server may have the whole file already.
/// One that goes again by itself is on its way: a try that broke off can have left the new file in the old folder at the
/// server, also when nothing here says so any more, and the folder's trash would take it along on every device.
fn resting_first_upload_conn(conn: &Connection, file_id: &str) -> Result<Option<RefusedSave>> {
    if let Some(refused) = refused_save_conn(conn, file_id)?.filter(|save| save.create) {
        return Ok(Some(refused));
    }
    conn.prepare_cached(&format!(
        "SELECT o.op_id FROM operation_queue AS o
          WHERE o.file_id = ?1 AND o.kind != 'create_folder' AND {CREATE_OP_SQL} AND o.origin != 'backup'
            AND (o.attempts >= o.max_attempts OR COALESCE(o.paused_reason, 'auth') != 'auth')
            AND NOT EXISTS (SELECT 1 FROM operation_queue AS sent
                             WHERE sent.file_id = o.file_id AND sent.kind IN ('upload_version', 'upload_file')
                               AND sent.claim_id IS NOT NULL)
            AND NOT EXISTS (SELECT 1 FROM upload_resume AS r
                             WHERE r.op_id = o.op_id AND r.completed_version IS NOT NULL)
          LIMIT 1"
    ))?
    .query_row(params![file_id], |row| {
        Ok(RefusedSave {
            op_id: row.get(0)?,
            create: true,
            settling: false,
        })
    })
    .optional()
}

/// Whether a rename or move of `file_id` made here before `place` is still to be sent; `moves_only`: a move.
fn live_change_before_conn(conn: &Connection, file_id: &str, place: QueuePlace, moves_only: bool) -> Result<bool> {
    conn.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM operation_queue
               WHERE file_id = ?1 AND ({QUEUE_PLACE_SQL}) < (?2, ?3) AND attempts < max_attempts
                 AND (paused_reason IS NULL OR paused_reason = 'auth')
                 AND (kind = 'move_file' OR (kind = 'rename_file' AND NOT ?4)))"
        ),
        params![file_id, place.0, place.1, moves_only],
        |row| row.get(0),
    )
}

/// Whether a move of `file_id` made here after `place` is still to be sent.
fn live_move_after_conn(conn: &Connection, file_id: &str, place: QueuePlace) -> Result<bool> {
    conn.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM operation_queue
               WHERE file_id = ?1 AND ({QUEUE_PLACE_SQL}) > (?2, ?3) AND attempts < max_attempts
                 AND (paused_reason IS NULL OR paused_reason = 'auth') AND kind = 'move_file')"
        ),
        params![file_id, place.0, place.1],
        |row| row.get(0),
    )
}

/// The first upload of a new file, which the server does not have, goes to the folder `to`, with the saves and renames
/// queued before `place`; the session opened for the old folder is not continued. `false`: nothing is written, because
/// one of the folders is somebody else's or is not known, or `to` is not made yet.
fn create_goes_to_conn(
    conn: &Connection,
    create: &str,
    file_id: &str,
    to: Option<&str>,
    place: QueuePlace,
) -> Result<bool> {
    use super::new_in_share::{PlaceOfNew, place_of_new_conn};
    let from: Option<String> =
        conn.query_row("SELECT parent_id FROM operation_queue WHERE op_id = ?1", params![create], |row| row.get(0))?;
    if place_of_new_conn(conn, from.as_deref())? != PlaceOfNew::OwnDrive
        || place_of_new_conn(conn, to)? != PlaceOfNew::OwnDrive
        // Elsewhere the create itself waits for its folder (`DUE_PARENT_GATE_SQL`).
        || (cfg!(any(target_os = "macos", test)) && folder_not_made_conn(conn, to)?)
    {
        return Ok(false);
    }
    saves_go_to_conn(conn, file_id, to, place)?;
    // The sync folder's create names its whole place.
    let named: Option<String> = conn.query_row(
        "SELECT CASE WHEN write_id IS NULL THEN target_path END FROM operation_queue WHERE op_id = ?1",
        params![create],
        |row| row.get(0),
    )?;
    let named = named.map(|path| path_in_conn(conn, to, leaf_of(&path))).transpose()?;
    conn.execute(
        "UPDATE operation_queue SET parent_id = ?2, target_path = COALESCE(?3, target_path) WHERE op_id = ?1",
        params![create, to, named],
    )?;
    // The row stays: the next attempt ends that session at the server before it opens one for the new folder.
    conn.execute(
        "UPDATE upload_resume SET acked_chunks = 0 WHERE op_id = ?1 AND completed_version IS NULL",
        params![create],
    )?;
    renames_start_in_conn(conn, file_id, to, place)?;
    Ok(true)
}

/// The file is in the folder `to` before the renames of `file_id` queued before `place` are sent: they start there.
/// Returns the name the first of them that is still to be sent took from the file.
fn renames_start_in_conn(
    conn: &Connection,
    file_id: &str,
    to: Option<&str>,
    place: QueuePlace,
) -> Result<Option<String>> {
    let renames: Vec<(String, String, bool)> = conn
        .prepare_cached(&format!(
            "SELECT op_id, json_extract(metadata_json, '$.vacated_path'), attempts < max_attempts FROM operation_queue
             WHERE file_id = ?1 AND ({QUEUE_PLACE_SQL}) < (?2, ?3) AND kind = 'rename_file'
               AND CASE WHEN json_valid(metadata_json)
                   THEN json_type(metadata_json, '$.vacated_path') END = 'text'
             {DUE_ORDER_SQL}"
        ))?
        .query_map(params![file_id, place.0, place.1], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<_>>()?;
    for (rename, vacated, _) in &renames {
        conn.execute(
            "UPDATE operation_queue
                SET metadata_json = json_set(metadata_json, '$.vacated_path', ?2, '$.vacated_parent_id', ?3)
              WHERE op_id = ?1",
            params![rename, path_in_conn(conn, to, leaf_of(vacated))?, to],
        )?;
    }
    Ok(renames.into_iter().find(|(.., live)| *live).map(|(_, vacated, _)| leaf_of(&vacated).to_string()))
}

/// Whether the create of `folder` is still queued: the server refuses a move into it.
fn folder_not_made_conn(conn: &Connection, folder: Option<&str>) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM operation_queue WHERE file_id = ?1 AND kind = 'create_folder')",
        params![folder],
        |row| row.get(0),
    )
}

/// The edits of `file_id` queued before `place` are for the folder `to`, and move nothing themselves.
fn saves_go_to_conn(conn: &Connection, file_id: &str, to: Option<&str>, place: QueuePlace) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE operation_queue
                SET parent_id = ?2,
                    metadata_json = CASE WHEN {CARRIES_MOVE_SQL} THEN {WITHOUT_ITS_MOVE_SQL} ELSE metadata_json END
              WHERE {EDITS_OF_FILE_SQL} AND ({QUEUE_PLACE_SQL}) < (?3, ?4)"
        ),
        params![file_id, to, place.0, place.1],
    )?;
    Ok(())
}

/// A move of `file_id` from one folder to the other, which keeps its name `leaf`, first in the queue: before every other
/// change of the file, and before the trash of the folder it left. `said`: the metadata of the change it was part of.
fn send_move_first_conn(
    conn: &Connection,
    file_id: &str,
    (from, to): (Option<&str>, Option<&str>),
    leaf: &str,
    said: &serde_json::Value,
    now: i64,
) -> Result<()> {
    let mut moved = serde_json::json!({
        "operation": "metadata_update",
        "name_encrypted": null,
        "name_changed": false,
        "local_rename": true,
        "vacated_path": path_in_conn(conn, from, leaf)?,
        "vacated_parent_id": from,
    });
    for field in ["owner_only", "owner_only_in", "shared_root_id", "share_id", "permission_bits"] {
        if !said[field].is_null() {
            moved[field] = said[field].clone();
        }
    }
    let op_id = uuid::Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO operation_queue (op_id, kind, file_id, parent_id, target_path, metadata_json, attempts,
                                      max_attempts, next_retry_at, created_at, updated_at)
         VALUES (?1, 'move_file', ?2, ?3, ?4, ?5, 0, 25, ?6,
                 COALESCE((SELECT MIN(created_at) FROM operation_queue WHERE file_id = ?2), ?6), ?6)",
        params![op_id, file_id, to, leaf, moved.to_string(), now],
    )?;
    conn.execute(
        "UPDATE operation_queue SET rowid = (SELECT MIN(rowid) FROM operation_queue) - 1 WHERE op_id = ?1",
        params![op_id],
    )?;
    Ok(())
}

/// The account refused the first save of `file_id`, and one of its saves carries a move: the move leaves the save and is
/// sent by itself, first in the queue, so the folder it left does not wait for space. `false`: nothing is written.
pub(super) fn send_carried_move_conn(conn: &Connection, file_id: &str, now: i64) -> Result<bool> {
    let Some(first) = refused_save_conn(conn, file_id)? else {
        return Ok(false);
    };
    let carrying: Option<(String, Option<String>, String)> = conn
        .prepare_cached(&format!(
            "SELECT op_id, parent_id, metadata_json FROM operation_queue
             WHERE {SAVES_OF_FILE_SQL} AND attempts < max_attempts AND paused_reason IS NULL AND {CARRIES_MOVE_SQL}
             {DUE_ORDER_SQL} LIMIT 1"
        ))?
        .query_row(params![file_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .optional()?;
    let Some((carrying, parent, metadata)) = carrying else {
        return Ok(false);
    };
    let place = queue_place_conn(conn, &carrying)?;
    let to = parent.as_deref();
    // A rename before it goes first, but for one that waits for the refused save itself.
    if live_change_before_conn(conn, file_id, place, first.settling)? || folder_not_made_conn(conn, to)? {
        return Ok(false);
    }
    let metadata: serde_json::Value = serde_json::from_str(&metadata).unwrap_or_default();
    let left = metadata["vacated_parent_id"].as_str();
    if first.create {
        if !create_goes_to_conn(conn, &first.op_id, file_id, to, place)? {
            return Ok(false);
        }
    } else {
        let path: Option<String> = conn
            .prepare_cached("SELECT path FROM files WHERE file_id = ?1")?
            .query_row(params![file_id], |row| row.get(0))
            .optional()?;
        let Some(path) = path else {
            return Ok(false);
        };
        let leaf = renames_start_in_conn(conn, file_id, to, place)?.unwrap_or_else(|| leaf_of(&path).to_string());
        send_move_first_conn(conn, file_id, (left, to), &leaf, &metadata, now)?;
        saves_go_to_conn(conn, file_id, to, place)?;
    }
    // The saves after it that repeat the same move.
    conn.execute(
        &format!(
            "UPDATE operation_queue SET metadata_json = {WITHOUT_ITS_MOVE_SQL}
              WHERE {SAVES_OF_FILE_SQL} AND parent_id IS ?2 AND {CARRIES_MOVE_SQL}
                AND json_extract(metadata_json, '$.vacated_parent_id') IS ?3"
        ),
        params![file_id, to, left],
    )?;
    Ok(true)
}

/// A rename or move made here that is about to leave the queue, for [`saves_follow_conn`].
pub(super) struct SentChange {
    place: QueuePlace,
    moves: bool,
    file_id: String,
    parent_id: Option<String>,
    target_path: Option<String>,
    metadata: serde_json::Value,
}

/// `op_id` as [`saves_follow_conn`] needs it. `None`: it is no rename or move made here.
pub(super) fn sent_change_conn(conn: &Connection, op_id: &str) -> Result<Option<SentChange>> {
    let change = conn
        .prepare_cached(
            &format!("SELECT {QUEUE_PLACE_SQL}, kind = 'move_file', file_id, parent_id, target_path, metadata_json
             FROM operation_queue
             WHERE op_id = ?1 AND file_id IS NOT NULL AND kind IN ('rename_file', 'move_file')"),
        )?
        .query_row(params![op_id], |row| {
            Ok(SentChange {
                place: (row.get(0)?, row.get(1)?),
                moves: row.get(2)?,
                file_id: row.get(3)?,
                parent_id: row.get(4)?,
                target_path: row.get(5)?,
                metadata: row
                    .get::<_, Option<String>>(6)?
                    .and_then(|text| serde_json::from_str(&text).ok())
                    .unwrap_or_default(),
            })
        })
        .optional()?;
    Ok(change.filter(|change| change.metadata["local_rename"] == true))
}

/// The server has the rename or move `sent`, which went ahead of edits queued before it: they are for the folder and the
/// name the file has now. One that has all its bytes on the server starts again: it sealed the old name.
pub(super) fn saves_follow_conn(conn: &Connection, sent: &SentChange) -> Result<()> {
    if sent.metadata["server_moved"] == true {
        StateDb::request_resnapshot_conn(conn)?;
    }
    if sent.moves {
        saves_go_to_conn(conn, &sent.file_id, sent.parent_id.as_deref(), sent.place)?;
    }
    if sent.metadata["name_changed"] == false {
        return Ok(());
    }
    conn.execute(
        &format!(
            "UPDATE operation_queue
                SET target_path = CASE WHEN write_id IS NULL THEN target_path ELSE COALESCE(?4, target_path) END,
                    metadata_json = json_set(metadata_json, '$.name_changed', json('false'),
                        '$.name_encrypted', COALESCE(?5, json_extract(metadata_json, '$.name_encrypted')))
              WHERE {EDITS_OF_FILE_SQL} AND ({QUEUE_PLACE_SQL}) < (?2, ?3) AND json_valid(metadata_json)
                AND json_extract(metadata_json, '$.operation') IS NOT 'create_file'"
        ),
        params![
            sent.file_id,
            sent.place.0,
            sent.place.1,
            sent.target_path,
            sent.metadata["name_encrypted"].as_str()
        ],
    )?;
    conn.execute(
        &format!(
            "UPDATE upload_resume SET acked_chunks = 0
              WHERE completed_version IS NULL
                AND op_id IN (SELECT op_id FROM operation_queue
                              WHERE {EDITS_OF_FILE_SQL} AND ({QUEUE_PLACE_SQL}) < (?2, ?3))"
        ),
        params![sent.file_id, sent.place.0, sent.place.1],
    )?;
    Ok(())
}

/// Whether a rename or move of the edit's file is being sent right now: the edit waits until it landed.
pub(super) fn change_being_sent_conn(conn: &Connection, op_id: &str) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM operation_queue AS this
            JOIN operation_queue AS sent ON sent.file_id = this.file_id AND sent.op_id != this.op_id
            WHERE this.op_id = ?1 AND this.origin != 'backup' AND sent.kind IN ('rename_file', 'move_file')
              AND sent.claim_id IS NOT NULL AND sent.attempts < sent.max_attempts AND sent.paused_reason IS NULL
              AND CASE WHEN json_valid(sent.metadata_json) THEN json_extract(sent.metadata_json, '$.local_rename') END = 1)",
        params![op_id],
        |row| row.get(0),
    )
}

/// The renames and moves made here that still hold their row, oldest first; `which`: more conditions on the op.
fn local_changes_conn(conn: &Connection, which: &str, values: impl rusqlite::Params) -> Result<Vec<PendingOperation>> {
    conn.prepare(&format!(
        "SELECT {PENDING_OPERATION_COLUMNS} FROM {RENAMES_IN_QUEUE}
         WHERE kind IN ('rename_file', 'move_file') AND {which}
           AND CASE WHEN json_valid(metadata_json) THEN json_extract(metadata_json, '$.local_rename') END = 1
         ORDER BY rowid"
    ))?
    .query_map(values, pending_operation_from_row)?
    .collect()
}

/// An older version paused a rename or move that met a busy database or a full account, and nothing resumed it: it is due.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(super) fn resume_paused_renames_conn(conn: &Connection, now: i64) -> Result<usize> {
    conn.execute(
        "UPDATE operation_queue SET paused_reason = NULL, last_error_class = NULL, next_retry_at = ?1
          WHERE kind IN ('rename_file', 'move_file') AND paused_reason IN ('locked', 'quota')",
        params![now],
    )
}

/// Whether the create of `folder`, or of a folder above it, was refused or given up: the server never gets that folder.
fn folder_never_made_conn(conn: &Connection, folder: Option<&str>) -> Result<bool> {
    conn.query_row(
        "WITH RECURSIVE up(id) AS (
             SELECT ?1
             UNION
             SELECT f.parent_id FROM up JOIN files f ON f.file_id = up.id WHERE f.parent_id IS NOT NULL)
         SELECT EXISTS(SELECT 1 FROM up JOIN operation_queue o ON o.file_id = up.id
                        WHERE o.kind = 'create_folder'
                          AND (o.attempts >= o.max_attempts OR o.paused_reason IN ('permission', 'key_replaced')))",
        params![folder],
        |row| row.get(0),
    )
}

/// What the trash of a folder does about a move out of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MoveOut {
    /// The move is still to be sent; the trash waits for it.
    Waits,
    /// The queue was changed; the caller commits, and asks again in the next pass.
    Changed,
    /// Nothing is left to wait for.
    Nothing,
}

impl MoveOut {
    fn changed_or_waits(changed: bool) -> Self {
        if changed { Self::Changed } else { Self::Waits }
    }
}

/// The trash of a folder waits for the move `op_id` out of it. What can never be sent as it is, is set right, so the
/// trash does not wait for ever and takes nothing along that the person moved out:
/// - A move into a folder that is never made goes back, or to the top level.
/// - A move carried by a save the account refused is sent by itself. So is that of a save that `stopped`; the save stays
///   as it is, with its contents and what is said about it.
/// - A move of a new file whose first upload is not on its way is no change for the server: that upload goes where the
///   file is, and stays stopped when it was.
pub(super) fn unblock_move_out_conn(conn: &Connection, op_id: &str, stopped: bool, now: i64) -> Result<MoveOut> {
    let found: Option<(bool, bool)> = conn
        .query_row(
            "SELECT claim_id IS NOT NULL, paused_reason IS NOT NULL FROM operation_queue WHERE op_id = ?1",
            params![op_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    // Gone: the one before it was set right, and this one with it.
    let Some((being_sent, paused)) = found else {
        return Ok(MoveOut::Nothing);
    };
    let op = queued_conn(conn, op_id)?;
    let Some(file_id) = op.file_id.as_deref() else {
        return Ok(MoveOut::Waits);
    };
    let is_move = op.kind == OperationKind::MoveFile;
    if stopped && let Some(first) = before_the_move_of_a_stopped_save_conn(conn, &op, file_id, now)? {
        return Ok(first);
    }
    // Not where entries are on disk: the move waits there until its folder can be made (`HELD_FOLDER_CTE`), and the
    // window names the folder it waits for.
    if cfg!(any(target_os = "macos", test)) && !being_sent && folder_never_made_conn(conn, op.parent_id.as_deref())? {
        if is_move {
            // `false` when the row has its place already; the op ended or changed all the same.
            put_back_refused_rename_conn(conn, &op, false)?;
            return Ok(MoveOut::Changed);
        }
        if put_back_move_of_save_conn(conn, &op)? {
            return Ok(MoveOut::Changed);
        }
        let changed = conn.execute(
            &format!("UPDATE operation_queue SET metadata_json = {WITHOUT_ITS_MOVE_SQL} WHERE op_id = ?1 AND {CARRIES_MOVE_SQL}"),
            params![op_id],
        )?;
        return Ok(MoveOut::changed_or_waits(changed == 1));
    }
    if stopped {
        return send_move_of_stopped_save_conn(conn, &op, file_id, now);
    }
    if is_move {
        return Ok(MoveOut::changed_or_waits(
            !being_sent && !paused && unblock_move_of_new_file_conn(conn, &op, file_id, now)?,
        ));
    }
    // As in `unblock_move_of_new_file_conn`: a new file's first upload is not pointed at a folder in the Trash.
    let changed = if cfg!(any(target_os = "macos", test))
        && refused_save_conn(conn, file_id)?.is_some_and(|save| save.create)
        && gone_or_in_trash_conn(conn, op.parent_id.as_deref())?
    {
        put_back_move_of_save_conn(conn, &op)?
    } else {
        send_carried_move_conn(conn, file_id, now)?
    };
    Ok(MoveOut::changed_or_waits(changed))
}

/// What comes before the move of the stopped save `op`: another change of the file that is still to be sent, which takes
/// the file on from there. `None`: nothing does. `Nothing`: there is no move left to send.
fn before_the_move_of_a_stopped_save_conn(
    conn: &Connection,
    op: &PendingOperation,
    file_id: &str,
    now: i64,
) -> Result<Option<MoveOut>> {
    // The one before it was set right, and this one with it; or the server never had the file.
    let nothing_to_move: bool = conn.query_row(
        &format!(
            "SELECT NOT EXISTS(SELECT 1 FROM operation_queue
                      WHERE op_id = ?1 AND {CARRIES_MOVE_SQL}
                        AND json_extract(metadata_json, '$.vacated_parent_id') IS NOT NULLIF(parent_id, ''))
                 OR EXISTS(SELECT 1 FROM operation_queue AS o WHERE o.file_id = ?2 AND {CREATE_OP_SQL})"
        ),
        params![op.op_id, file_id],
        |row| row.get(0),
    )?;
    if nothing_to_move {
        return Ok(Some(MoveOut::Nothing));
    }
    let other: Option<(String, bool)> = conn
        .prepare_cached(&format!(
            "SELECT op_id, kind = 'move_file' FROM operation_queue
              WHERE file_id = ?1 AND attempts < max_attempts
                AND COALESCE(paused_reason, '') NOT IN ('permission', 'key_replaced')
                AND (kind = 'move_file'
                     OR (write_id IS NOT NULL AND kind IN ('upload_version', 'upload_file') AND {CARRIES_MOVE_SQL}))
              ORDER BY kind = 'move_file' DESC, rowid LIMIT 1"
        ))?
        .query_row(params![file_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    match other {
        None => Ok(None),
        // Sent, or put back when it is refused.
        Some((_, true)) => Ok(Some(MoveOut::Waits)),
        // A later save that repeats the move or took the file on. It can wait for space itself.
        Some((save, false)) => unblock_move_out_conn(conn, &save, false, now).map(Some),
    }
}

/// The stopped save `op` took its file out of a folder whose trash is next: the move is sent by itself, to where the last
/// save took the file, and the saves only have their contents left. Refused, it goes as any other move.
fn send_move_of_stopped_save_conn(
    conn: &Connection,
    op: &PendingOperation,
    file_id: &str,
    now: i64,
) -> Result<MoveOut> {
    let carrying: Vec<String> = conn
        .prepare_cached(&format!(
            "SELECT op_id FROM operation_queue WHERE {SAVES_OF_FILE_SQL} AND {CARRIES_MOVE_SQL} {DUE_ORDER_SQL}"
        ))?
        .query_map(params![file_id], |row| row.get(0))?
        .collect::<Result<_>>()?;
    let Some(last) = carrying.last() else {
        return Ok(MoveOut::Nothing);
    };
    let read = |op: &PendingOperation| -> serde_json::Value {
        op.metadata_json.as_deref().and_then(|text| serde_json::from_str(text).ok()).unwrap_or_default()
    };
    let (said, last_op) = (read(op), queued_conn(conn, last)?);
    let (left, to) = (said["vacated_parent_id"].as_str(), last_op.parent_id.as_deref().filter(|id| !id.is_empty()));
    let row: Option<(String, Option<String>)> = conn
        .prepare_cached("SELECT path, NULLIF(parent_id, '') FROM files WHERE file_id = ?1")?
        .query_row(params![file_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    // Put back in there since, or taken somewhere else by a change the server has: not this move's to say.
    let Some((path, _)) = row.filter(|(_, parent)| parent.as_deref() == to && left != to) else {
        return Ok(MoveOut::Nothing);
    };
    let place = queue_place_conn(conn, last)?;
    let leaf = renames_start_in_conn(conn, file_id, to, place)?.unwrap_or_else(|| leaf_of(&path).to_string());
    send_move_first_conn(conn, file_id, (left, to), &leaf, &read(&last_op), now)?;
    // That last save included.
    saves_go_to_conn(conn, file_id, to, (place.0, place.1 + 1))?;
    Ok(MoveOut::Changed)
}

/// [`unblock_move_out_conn`] for the move `op` of a file whose first upload is not on its way: that upload names the
/// folder whose trash waits, and nothing would ever send the move.
fn unblock_move_of_new_file_conn(conn: &Connection, op: &PendingOperation, file_id: &str, now: i64) -> Result<bool> {
    let Some(create) = resting_first_upload_conn(conn, file_id)? else {
        return Ok(false);
    };
    // Both folders are in the Trash. A Mac takes the file to the top level, as it does with a move the server refuses;
    // elsewhere it stays with the folder it was moved to, and is sent when that one comes back.
    if cfg!(any(target_os = "macos", test)) && gone_or_in_trash_conn(conn, op.parent_id.as_deref())? {
        return put_back_refused_rename_conn(conn, op, false).map(|_| true);
    }
    if matches!(past_refused_save_conn(conn, op, true)?, PastSave::Changed) {
        return Ok(true);
    }
    new_file_goes_to_share_conn(conn, &create.op_id, file_id, now)
}

/// The new file, made in an own folder, is in a folder somebody else shared now. A file made there waits for a key and is
/// not sent (`new_in_share.rs`), so its first upload waits there too. `false`: it is not in such a folder.
fn new_file_goes_to_share_conn(conn: &Connection, create: &str, file_id: &str, now: i64) -> Result<bool> {
    use super::new_in_share::{PlaceOfNew, new_item_follows_its_row_conn, place_of_new_conn};
    let folder: Option<String> = conn
        .query_row("SELECT parent_id FROM files WHERE file_id = ?1", params![file_id], |row| row.get(0))
        .optional()?
        .flatten();
    if !matches!(place_of_new_conn(conn, folder.as_deref())?, PlaceOfNew::Share(_)) {
        return Ok(false);
    }
    let refused: Option<String> =
        conn.query_row("SELECT last_error FROM operation_queue WHERE op_id = ?1", params![create], |row| row.get(0))?;
    let set_reason = |reason: Option<&str>| {
        conn.execute("UPDATE operation_queue SET last_error = ?2 WHERE op_id = ?1", params![create, reason])
    };
    set_reason(Some(WAITS_FOR_ITEM_KEY))?;
    let follows = new_item_follows_its_row_conn(conn, file_id, now)?;
    if !follows {
        set_reason(refused.as_deref())?;
    }
    Ok(follows)
}

/// The folder `folder_id` was deleted for good on another device, before its row and what is in it go here. An item that
/// a move put in there and that is not sent yet is not gone: on the server it is where it was. It goes back there.
pub(super) fn moves_into_deleted_go_back_conn(conn: &Connection, folder_id: &str) -> Result<()> {
    if cfg!(not(any(target_os = "macos", test))) {
        return Ok(());
    }
    const INSIDE: &str = "WITH RECURSIVE inside(id) AS (
             SELECT ?1
             UNION
             SELECT f.file_id FROM inside CROSS JOIN files f ON f.parent_id = inside.id WHERE f.item_kind = 'folder')";
    let moved = local_changes_conn(
        conn,
        &format!(
            "kind = 'move_file' AND attempts < max_attempts AND file_id != ?1 AND parent_id IN ({INSIDE} SELECT id FROM inside)"
        ),
        params![folder_id],
    )?;
    // The outermost first: a folder that goes back takes what was moved into it along.
    let mut from_the_outside: Vec<(i64, PendingOperation)> = Vec::with_capacity(moved.len());
    for op in moved {
        let above: i64 = conn.query_row(
            "WITH RECURSIVE up(id) AS (
                 SELECT ?1
                 UNION
                 SELECT f.parent_id FROM up JOIN files f ON f.file_id = up.id WHERE f.parent_id IS NOT NULL)
             SELECT COUNT(*) FROM up",
            params![op.parent_id],
            |row| row.get(0),
        )?;
        from_the_outside.push((above, op));
    }
    from_the_outside.sort_by_key(|(above, _)| *above);
    for (_, op) in from_the_outside {
        // Read again: the one before it may have changed where this one starts, or taken its folder along.
        let op = queued_conn(conn, &op.op_id)?;
        let goes_back: bool = conn.query_row(
            &format!(
                "SELECT ?3 IN ({INSIDE} SELECT id FROM inside)
                        AND (?2 IS NULL OR (EXISTS(SELECT 1 FROM files WHERE file_id = ?2)
                                            AND ?2 NOT IN ({INSIDE} SELECT id FROM inside)))"
            ),
            params![
                folder_id,
                op.metadata_json
                    .as_deref()
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
                    .and_then(|metadata| metadata["vacated_parent_id"].as_str().map(str::to_string)),
                op.parent_id
            ],
            |row| row.get(0),
        )?;
        if !goes_back {
            continue;
        }
        put_back_refused_rename_conn(conn, &op, false)?;
        // Nothing was refused, so nothing is said; a move on to the top level stays and is sent.
        conn.execute(
            "DELETE FROM operation_queue WHERE op_id = ?1 AND attempts >= max_attempts",
            params![op.op_id],
        )?;
        StateDb::request_resnapshot_conn(conn)?;
    }
    Ok(())
}

/// The folder `folder_id` is about to be marked as in the Trash, with everything in it. A folder an unsent move put in
/// there comes back live when the server refuses the move; its op says what was in the Trash in it on its own.
pub(super) fn note_own_trash_of_moved_folders_conn(conn: &Connection, folder_id: &str) -> Result<()> {
    if cfg!(not(any(target_os = "macos", test))) {
        return Ok(());
    }
    let moved = local_changes_conn(
        conn,
        "kind = 'move_file' AND attempts < max_attempts AND file_id != ?1
         AND EXISTS (SELECT 1 FROM files f WHERE f.file_id = operation_queue.file_id
                        AND f.item_kind = 'folder' AND f.status != 'trashing')
         AND EXISTS (
             WITH RECURSIVE up(id) AS (
                 SELECT f.parent_id FROM files f WHERE f.file_id = operation_queue.file_id
                 UNION
                 SELECT f.parent_id FROM up JOIN files f ON f.file_id = up.id WHERE f.parent_id IS NOT NULL)
             SELECT 1 FROM up WHERE up.id = ?1)",
        params![folder_id],
    )?;
    for op in moved {
        let Some(file_id) = op.file_id.as_deref() else {
            continue;
        };
        let own: Vec<String> = super::trash_fold::trashed_inside_conn(conn, file_id)?
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        conn.execute(
            "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.trashed_before', json(?2)) WHERE op_id = ?1",
            params![op.op_id, serde_json::json!(own).to_string()],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn move_op(op_id: &str) -> PendingOperation {
        PendingOperation {
            op_id: op_id.into(),
            kind: OperationKind::MoveFile,
            file_id: Some(format!("file-of-{op_id}")),
            parent_id: None,
            target_path: Some("notes.txt".into()),
            metadata_json: Some(serde_json::json!({ "local_rename": true }).to_string()),
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts: 0,
            max_attempts: 25,
            next_retry_at: 0,
            last_error: None,
            backup_source_key: None,
            created_at: 1,
            updated_at: 1,
        }
    }

    /// A folder's trash reads only the moves in the queue, however many uploads wait in it.
    #[test]
    fn the_trash_of_a_folder_reads_the_moves_by_their_index() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        let conn = db.0.lock().unwrap();
        for (sql, id) in [
            (moves_before_trash_sql(), "trash"),
            (stopped_moves_out_sql(), "folder"),
            (waiting_moves_out_sql(), "folder"),
        ] {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let steps = stmt.query_map(params![id], |row| row.get::<_, String>(3)).unwrap();
            let plan = steps.map(Result::unwrap).collect::<Vec<_>>().join("\n");
            assert!(plan.contains("idx_operation_queue_moves_out"), "{plan}");
            assert!(id == "folder" || !plan.contains("SCAN this"), "{plan}");
            assert!(!plan.contains("SCAN files") && !plan.contains("SCAN folder"), "{plan}");
        }
    }

    /// What an older version paused for a busy database or a full account is due again at the start; a sign-in that is
    /// needed and a refusal stay what they are.
    #[test]
    fn a_move_an_older_version_paused_is_due_again() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        for reason in ["locked", "quota", "auth", "permission"] {
            db.enqueue_operation(&move_op(reason)).unwrap();
            db.0.lock()
                .unwrap()
                .execute("UPDATE operation_queue SET paused_reason = ?1 WHERE op_id = ?1", params![reason])
                .unwrap();
        }
        assert_eq!(resume_paused_renames_conn(&db.0.lock().unwrap(), 5).unwrap(), 2);
        let due: Vec<String> = db.list_due_operations(5).unwrap().into_iter().map(|op| op.op_id).collect();
        assert_eq!(due, ["locked", "quota"]);
    }

    /// The folders `a` and `b`, and the new file `x` in `a`, made in the sync folder: its create waits for `refused`. Then
    /// `x` is moved to `b`, and `a` is deleted.
    fn new_file_moved_out_of_a_deleted_folder(db: &StateDb, refused: &str) {
        for (id, path, kind) in [
            ("a", "A", ItemKind::Folder),
            ("b", "B", ItemKind::Folder),
            ("x", "A/x.txt", ItemKind::File),
        ] {
            db.upsert_file(&FileEntry {
                file_id: id.into(),
                path: path.into(),
                status: FileStatus::Uploading,
                size_bytes: 1,
                modified_at: 1,
                content_hash: None,
                remote_updated_at: 0,
                parent_id: None,
                item_kind: kind,
            })
            .unwrap();
        }
        db.0.lock()
            .unwrap()
            .execute_batch("UPDATE files SET parent_id = 'a' WHERE file_id = 'x'; UPDATE files SET status = 'cloud_only', item_kind = 'folder' WHERE file_id IN ('a', 'b');")
            .unwrap();
        let create = PendingOperation {
            kind: OperationKind::UploadVersion,
            file_id: Some("x".into()),
            parent_id: Some("a".into()),
            target_path: Some("A/x.txt".into()),
            metadata_json: Some(serde_json::json!({ "operation": "create_file" }).to_string()),
            payload_path: Some("/staged/x".into()),
            ..move_op("create")
        };
        db.enqueue_operation(&create).unwrap();
        db.record_operation_attempt("create", 1, 0, Some(refused)).unwrap();
        let moved = PendingOperation {
            file_id: Some("x".into()),
            parent_id: Some("b".into()),
            target_path: Some("x.txt".into()),
            metadata_json: Some(
                serde_json::json!({ "local_rename": true, "name_changed": false, "name_encrypted": null,
                                    "vacated_path": "A/x.txt", "vacated_parent_id": "a" })
                .to_string(),
            ),
            created_at: 2,
            ..move_op("move")
        };
        db.enqueue_local_rename(&moved, "x", "B/x.txt", Some("b"), None).unwrap();
        let trash = PendingOperation {
            kind: OperationKind::TrashFile,
            file_id: Some("a".into()),
            target_path: None,
            metadata_json: None,
            created_at: 3,
            ..move_op("trash")
        };
        db.enqueue_finder_change(&trash, QueuedRow::TrashedWithContents { file_id: "a" }).unwrap();
    }

    fn waits(db: &StateDb, op_id: &str) -> bool {
        matches!(db.claim_operation(op_id, 5).unwrap(), ClaimOutcome::Wait)
    }

    /// A new file of the sync folder there is no room for, moved, and its old folder deleted: the file is made in the
    /// folder it was moved to, and the delete that makes room does not wait for it.
    #[test]
    fn a_new_file_of_the_sync_folder_does_not_hold_the_trash_of_the_folder_it_left() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        new_file_moved_out_of_a_deleted_folder(&db, WAITS_FOR_SPACE);
        assert!(waits(&db, "trash"), "the create is set right first");
        assert!(db.get_operation("move").unwrap().is_none(), "the server has nothing to move");
        let create = db.get_operation("create").unwrap().unwrap();
        assert_eq!(create.parent_id.as_deref(), Some("b"));
        assert_eq!(create.target_path.as_deref(), Some("B/x.txt"));
        assert!(!waits(&db, "trash"));
    }

    /// [`new_file_moved_out_of_a_deleted_folder`] before the delete: `a` is live, and no trash is queued.
    fn new_file_moved_out_of_a_folder(db: &StateDb, refused: &str) {
        new_file_moved_out_of_a_deleted_folder(db, refused);
        db.remove_operation("trash").unwrap();
        db.0.lock()
            .unwrap()
            .execute("UPDATE files SET status = 'cloud_only' WHERE file_id = 'a'", [])
            .unwrap();
    }

    /// The delete of the folder in the window does not go through the queue: the new file there is no room for is made in
    /// the folder it was moved to, and does not hold the one it left.
    #[test]
    fn the_window_can_delete_the_folder_a_refused_new_file_left() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        new_file_moved_out_of_a_folder(&db, WAITS_FOR_SPACE);
        assert!(db.has_unsent_move_out_of("a").unwrap());
        db.settle_waiting_moves_out_of("a").unwrap();
        assert!(!db.has_unsent_move_out_of("a").unwrap());
        let create = db.get_operation("create").unwrap().unwrap();
        assert_eq!(create.parent_id.as_deref(), Some("b"));
        assert_eq!(create.payload_path.as_deref(), Some("/staged/x"), "its contents stay in the queue");
    }

    /// The first upload is tried again by itself: the server can have the file in the old folder, which stays held.
    #[test]
    fn a_move_that_is_on_its_way_still_holds_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        new_file_moved_out_of_a_folder(&db, "the connection broke");
        db.settle_waiting_moves_out_of("a").unwrap();
        assert!(db.has_unsent_move_out_of("a").unwrap());
        assert_eq!(db.get_operation("create").unwrap().unwrap().parent_id.as_deref(), Some("a"));
        assert!(db.get_operation("move").unwrap().is_some());
    }

    /// The folder the file was moved to was refused: put back, the file would be deleted with the folder it left. It stays
    /// where the person moved it, and the folder it left stays held.
    #[test]
    fn a_move_into_a_folder_that_is_never_made_is_not_put_back_into_the_folder_being_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        new_file_moved_out_of_a_folder(&db, WAITS_FOR_SPACE);
        let make = PendingOperation {
            kind: OperationKind::CreateFolder,
            file_id: Some("b".into()),
            target_path: Some("B".into()),
            metadata_json: None,
            ..move_op("make-b")
        };
        db.enqueue_operation(&make).unwrap();
        db.0.lock()
            .unwrap()
            .execute("UPDATE operation_queue SET paused_reason = 'permission' WHERE op_id = 'make-b'", [])
            .unwrap();
        db.settle_waiting_moves_out_of("a").unwrap();
        assert!(db.has_unsent_move_out_of("a").unwrap());
        assert!(db.get_operation("move").unwrap().is_some());
        let row = db.get_file("x").unwrap().unwrap();
        assert_eq!((row.path.as_str(), row.parent_id.as_deref()), ("B/x.txt", Some("b")));
    }

    /// The first upload stopped: the delete of the old folder does not wait for it. It is for the new folder, and what is
    /// said about it stays.
    #[test]
    fn a_new_file_whose_first_upload_stopped_does_not_hold_the_trash_of_the_folder_it_left() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        new_file_moved_out_of_a_deleted_folder(&db, "refused");
        db.record_operation_attempt("create", 25, 0, Some("refused")).unwrap();
        assert!(waits(&db, "trash"), "the create is set right first");
        assert!(db.get_operation("move").unwrap().is_none(), "the server has nothing to move");
        let create = db.get_operation("create").unwrap().unwrap();
        assert_eq!(create.parent_id.as_deref(), Some("b"));
        assert_eq!((create.attempts, create.last_error.as_deref()), (25, Some("refused")));
        assert!(!waits(&db, "trash"));
    }

    /// The first upload was tried and goes again by itself: the server can have the new file in the old folder, with an
    /// upload that is known here or not, and the delete of that folder waits.
    #[test]
    fn a_first_upload_that_goes_again_keeps_its_folder() {
        for attempts in [1, 24] {
            let dir = tempfile::tempdir().unwrap();
            let db = StateDb::open(dir.path().join("state.db")).unwrap();
            new_file_moved_out_of_a_deleted_folder(&db, "the connection broke");
            db.record_operation_attempt("create", attempts, 0, Some("the connection broke")).unwrap();
            assert!(waits(&db, "trash"));
            assert!(waits(&db, "trash"));
            assert_eq!(db.get_operation("create").unwrap().unwrap().parent_id.as_deref(), Some("a"));
            assert!(db.get_operation("move").unwrap().is_some());
        }
    }

    /// There was no more room halfway through the first upload: the server has the new file in the old folder. The delete
    /// waits for the next try, which ends that upload before it asks for room.
    #[test]
    fn a_refused_first_upload_open_at_the_server_keeps_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        new_file_moved_out_of_a_deleted_folder(&db, WAITS_FOR_SPACE);
        db.put_upload_resume(&UploadResume {
            op_id: "create".into(),
            payload_path: "/staged/x".into(),
            payload_size: 2,
            payload_mtime_ns: 1,
            upload_session_id: "session".into(),
            server_file_id: "x".into(),
            object_version_id: "object".into(),
            chunk_size_bytes: 1,
            chunk_count: 2,
            acked_chunks: 1,
            metadata_applied: false,
            is_create: true,
            self_minted: true,
            direct: false,
            completed_version: None,
            completed_object_version_id: None,
            completed_mime_type: None,
        })
        .unwrap();
        assert!(waits(&db, "trash"));
        assert!(waits(&db, "trash"));
        assert_eq!(db.get_operation("create").unwrap().unwrap().parent_id.as_deref(), Some("a"));
        assert!(db.get_operation("move").unwrap().is_some());
        // The next try ended it, and was refused at once.
        db.clear_upload_resume("create").unwrap();
        assert!(waits(&db, "trash"), "the create is set right first");
        assert_eq!(db.get_operation("create").unwrap().unwrap().parent_id.as_deref(), Some("b"));
        assert!(!waits(&db, "trash"));
    }

    /// The same upload while it is being sent: the delete waits.
    #[test]
    fn a_first_upload_that_is_being_sent_keeps_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        new_file_moved_out_of_a_deleted_folder(&db, "refused");
        assert!(matches!(db.claim_operation("create", 5).unwrap(), ClaimOutcome::Claimed(_)));
        assert!(waits(&db, "trash"));
        assert_eq!(db.get_operation("create").unwrap().unwrap().parent_id.as_deref(), Some("a"));
        assert!(db.get_operation("move").unwrap().is_some());
    }

    /// The same without the delete asking: the move, in its turn, does it.
    #[test]
    fn the_move_of_a_new_file_of_the_sync_folder_takes_its_first_upload_along() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        new_file_moved_out_of_a_deleted_folder(&db, WAITS_FOR_SPACE);
        assert!(waits(&db, "move"));
        assert!(db.get_operation("move").unwrap().is_none());
        assert!(!waits(&db, "trash"));
    }

    /// In somebody else's share the new file is not sent, and its create goes along with the move: the server never had
    /// the file in the old folder, so its delete does not wait.
    #[test]
    fn a_new_file_in_a_share_does_not_hold_the_trash_of_the_folder_it_left() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        new_file_moved_out_of_a_deleted_folder(&db, WAITS_FOR_ITEM_KEY);
        assert_eq!(db.get_operation("create").unwrap().unwrap().parent_id.as_deref(), Some("b"));
        assert!(db.get_operation("move").unwrap().is_some(), "it still says where the file is");
        assert!(!waits(&db, "trash"));
    }

    /// There is no room for a new file of the person's own, and it is moved into somebody else's folder: it waits there,
    /// as a file made there does, and its old folder goes.
    #[test]
    fn a_new_file_moved_into_a_share_does_not_hold_the_trash_of_the_folder_it_left() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        new_file_moved_out_of_a_deleted_folder(&db, WAITS_FOR_SPACE);
        db.0.lock()
            .unwrap()
            .execute("UPDATE files SET namespace = 'shared_with_me' WHERE file_id = 'b'", [])
            .unwrap();
        assert!(waits(&db, "trash"));
        assert_eq!(db.get_operation("create").unwrap().unwrap().parent_id.as_deref(), Some("b"));
        assert!(!waits(&db, "trash"));
    }

    /// Without a connection it is only tried again: the new file goes up in its old folder, and the move and the delete of
    /// that folder follow. In the share it would wait for a key, also when the connection is back.
    #[test]
    fn a_new_file_moved_into_a_share_without_a_connection_is_still_sent() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        new_file_moved_out_of_a_deleted_folder(&db, "no connection");
        db.0.lock()
            .unwrap()
            .execute("UPDATE files SET namespace = 'shared_with_me' WHERE file_id = 'b'", [])
            .unwrap();
        assert!(waits(&db, "trash"));
        let create = db.get_operation("create").unwrap().unwrap();
        assert_eq!((create.parent_id.as_deref(), create.last_error.as_deref()), (Some("a"), Some("no connection")));
        assert!(db.get_operation("move").unwrap().is_some());
        assert!(waits(&db, "trash"));
    }

    /// The folder the new file was moved to went to the Trash too: its first upload is not pointed at that folder. The
    /// delete of the old one takes the file to the top level, live.
    #[test]
    fn a_new_file_there_is_no_room_for_is_never_made_in_a_folder_in_the_trash() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        new_file_moved_out_of_a_deleted_folder(&db, WAITS_FOR_SPACE);
        db.mark_subtree_trashing("b").unwrap();
        assert!(waits(&db, "move"));
        assert_eq!(db.get_operation("create").unwrap().unwrap().parent_id.as_deref(), Some("a"));
        assert!(waits(&db, "trash"));
        let row = db.get_file("x").unwrap().unwrap();
        // On Windows a move that cannot be sent ends where it began: the file goes to the Trash with the folder it was
        // made in. The folder it was moved to is there too, so the person deleted it either way.
        if cfg!(target_os = "windows") {
            assert_eq!((row.path.as_str(), row.parent_id.as_deref(), row.status), ("A/x.txt", Some("a"), FileStatus::Trashing));
            return;
        }
        assert_eq!((row.path.as_str(), row.parent_id, row.status), ("x.txt", None, FileStatus::Uploading));
        assert!(waits(&db, "trash"), "and the first upload follows");
        assert_eq!(db.get_operation("create").unwrap().unwrap().parent_id, None);
        assert!(!waits(&db, "trash"));
    }
}
