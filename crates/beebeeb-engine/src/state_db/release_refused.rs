//! 0.9.4: the rows of `engine_bridge/release_refused.rs`: which uploads and new folders an older version stopped, and
//! their release, once per database.

use super::*;

const KEY: &str = "old_stops_released";

/// The changes an older version stopped that are sent again: paused for a reason waiting or the person cures, or out of
/// tries. Never a park (its class is recorded and the bytes wait for a decision), a change held for the person, the
/// session or the key, or one whose folder is in the Trash. A backup's that is out of tries is queued afresh by the
/// next pass; a paused one held its file for good.
fn stopped_sql() -> String {
    format!(
        "kind IN ('upload_version', 'upload_file', 'create_folder')
         AND (paused_reason IN {REFUSAL_PAUSES_SQL}
              OR (paused_reason IS NULL AND last_error_class IS NULL AND attempts >= max_attempts
                  AND origin != 'backup' AND COALESCE(last_error, '') != '{STOPPED_PARENT_TRASHED}'))"
    )
}

impl StateDb {
    pub fn old_stops_released(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_state WHERE key = ?1)",
            params![KEY],
            |row| row.get(0),
        )
    }

    pub fn set_old_stops_released(&self) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, '1') ON CONFLICT(key) DO NOTHING",
            params![KEY],
        )?;
        Ok(())
    }

    /// The next `limit` stopped changes behind the row `after`, each with its row number.
    pub fn old_stopped_uploads(&self, after: i64, limit: usize) -> Result<Vec<(i64, PendingOperation)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&format!(
            "SELECT {PENDING_OPERATION_COLUMNS}, rowid AS queue_row FROM operation_queue
             WHERE rowid > ?1 AND {} ORDER BY rowid LIMIT ?2",
            stopped_sql()
        ))?;
        let rows = stmt.query_map(params![after, i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
            Ok((row.get("queue_row")?, pending_operation_from_row(row)?))
        })?;
        rows.collect()
    }

    /// Release these stopped changes, in one transaction: `(op id, whether its name opens under this session's key)`.
    /// Each is looked at again as it is now. Returns how many were made due; what cannot be sent stays as it is, listed.
    pub fn release_old_stops(&self, ops: &[(String, bool)], now: i64) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut released = 0;
        for (op_id, opens) in ops {
            if !may_be_sent_conn(&tx, op_id, &stopped_sql(), false)? {
                continue;
            }
            if *opens {
                released += usize::from(send_again_conn(&tx, op_id, now)?);
            } else {
                tx.execute(
                    "UPDATE operation_queue SET paused_reason = ?2, updated_at = ?3 WHERE op_id = ?1",
                    params![op_id, OperationPauseReason::KeyReplaced.as_str(), now],
                )?;
            }
        }
        tx.commit()?;
        Ok(released)
    }
}

/// Whether a stopped change can still be sent without a loss:
/// - its item is here and not in the Trash (a backup's item needs no row);
/// - spec D8's checks pass. One exception: an edit of the sync folder made on a version that is not the newest any more
///   goes, because it names that version, so the server refuses it and both copies are kept. Never when the file reads as
///   synced since: a later save of it landed, and the old one would come back as a second copy;
/// - an edit of a file the server has names the version it was made on: without one it would go over a newer version.
///
/// `stopped`: the condition of a change that was stopped. `saves_too`: a save made in the app goes on a superseded version
/// as well (it stops as a stale base then, with its own ways out).
fn may_be_sent_conn(conn: &Connection, op_id: &str, stopped: &str, saves_too: bool) -> Result<bool> {
    type Row = (String, bool, bool, bool, bool, Option<String>, bool);
    let row: Option<Row> = conn
        .query_row(
            &format!(
                "SELECT kind, origin = 'backup', write_id IS NOT NULL, base_version IS NOT NULL,
                        COALESCE(CASE WHEN json_valid(metadata_json)
                                      THEN json_extract(metadata_json, '$.operation') = 'create_file' END, 0),
                        (SELECT f.status FROM files f WHERE f.file_id = operation_queue.file_id),
                        COALESCE((SELECT f.current_version > 0 OR f.remote_updated_at > 0 FROM files f
                                   WHERE f.file_id = operation_queue.file_id), 0)
                 FROM operation_queue WHERE op_id = ?1 AND {stopped}"
            ),
            params![op_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((kind, backup, has_write, has_base, creates_file, status, server_known)) = row else {
        return Ok(false);
    };
    if backup {
        return Ok(true);
    }
    let Some(status) = status.filter(|status| status != FileStatus::Trashing.as_str()) else {
        return Ok(false);
    };
    let is_edit = kind != "create_folder" && !creates_file;
    if is_edit && server_known && !has_base {
        return Ok(false);
    }
    Ok(match presend_block_conn(conn, op_id)? {
        None => true,
        Some(crate::held_queue::PresendBlock::Superseded) => {
            is_edit
                && has_base
                && (saves_too || !has_write)
                && status != FileStatus::Local.as_str()
                && payload_is_here(conn, op_id)?
        }
        Some(crate::held_queue::PresendBlock::NoPayload) => false,
    })
}

/// D8 looks at the version first, so a superseded edit's staged copy is asked for here.
fn payload_is_here(conn: &Connection, op_id: &str) -> Result<bool> {
    let path: Option<String> = conn.query_row(
        "SELECT payload_path FROM operation_queue WHERE op_id = ?1",
        params![op_id],
        |row| row.get(0),
    )?;
    Ok(path.is_some_and(|path| payload_on_disk(&path)))
}

/// How far [`StateDb::release_refused_shared_changes`] is: the row number it looked at last, then [`SHARED_DONE`].
const SHARED_KEY: &str = "refused_shared_changes_released";
const SHARED_DONE: &str = "done";

/// The edits, renames and moves of items somebody else shared that rest because the server refused them (403): paused,
/// or parked with their class. Older versions sealed them with a key of this account, and the server takes no change of
/// such an item from a version that does not say what it is sealed with.
///
/// Never a delete: it can be the end of a save (rename the file away, write a new one, delete the old one) whose other
/// steps were refused as well, and would leave the owner without the file. It stays listed, with Try again. Nor a new
/// file or folder: [`stopped_sql`] has those.
const REFUSED_SHARED_SQL: &str = "origin IS NOT 'backup' AND claim_id IS NULL
    AND kind IN ('upload_version', 'upload_file', 'rename_file', 'move_file')
    AND COALESCE(CASE WHEN json_valid(metadata_json) THEN json_extract(metadata_json, '$.operation') END, '') != 'create_file'
    AND (paused_reason = 'permission'
         OR (paused_reason IS NULL AND last_error_class = 'permission_denied' AND attempts >= max_attempts))
    AND EXISTS (SELECT 1 FROM files WHERE files.file_id = operation_queue.file_id
                   AND files.namespace = 'shared_with_me' AND files.status != 'trashing')";

impl StateDb {
    /// Make the next `limit` changes of [`REFUSED_SHARED_SQL`] due again, each looked at as it is now: how many, or `None`
    /// when this database is done with it. A refusal that comes after that rests as any other.
    ///
    /// Once per change, also when the app is stopped halfway: how far it is, is written in the same transaction. What is
    /// sent is sealed at sending, so the name such a change was queued with is not used.
    pub fn release_refused_shared_changes(&self, limit: usize, now: i64) -> Result<Option<usize>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let at: Option<String> = tx
            .query_row("SELECT value FROM sync_state WHERE key = ?1", params![SHARED_KEY], |row| row.get(0))
            .optional()?;
        if at.as_deref() == Some(SHARED_DONE) {
            return Ok(None);
        }
        let after = at.and_then(|at| at.parse::<i64>().ok()).unwrap_or(i64::MIN);
        let batch: Vec<(i64, String, String)> = tx
            .prepare(&format!(
                "SELECT rowid, op_id, kind FROM operation_queue
                 WHERE rowid > ?1 AND {REFUSED_SHARED_SQL} ORDER BY rowid LIMIT ?2"
            ))?
            .query_map(params![after, i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<Result<_>>()?;
        let mut released = 0;
        for (_, op_id, kind) in &batch {
            let goes = match OperationKind::from_str(kind) {
                OperationKind::RenameFile | OperationKind::MoveFile => new_place_still_stands_conn(&tx, op_id)?,
                _ => may_be_sent_conn(&tx, op_id, REFUSED_SHARED_SQL, true)?,
            };
            if goes {
                released += usize::from(send_again_conn(&tx, op_id, now)?);
            }
        }
        let reached = match batch.last() {
            Some((last, ..)) if batch.len() == limit => last.to_string(),
            _ => SHARED_DONE.to_string(),
        };
        tx.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![SHARED_KEY, reached],
        )?;
        tx.commit()?;
        Ok(Some(released))
    }
}

/// Whether the rename or move `op_id` is still what the item needs. A name has no version to compare, so its place is
/// asked: the item is where this change put it, where it was before (an older version put it back, or never moved it), or
/// where a later change in the queue put it. Anywhere else it was renamed or moved by somebody since: that stands.
fn new_place_still_stands_conn(conn: &Connection, op_id: &str) -> Result<bool> {
    // A rename says nothing of the folder: the item may have been moved since.
    let at_target = |op: &str| {
        format!(
            "(substr('/' || TRIM(f.path, '/'), -(length(TRIM({op}.target_path, '/')) + 1)) = '/' || TRIM({op}.target_path, '/')
              AND ({op}.kind = 'rename_file' OR COALESCE({op}.parent_id, '') = COALESCE(f.parent_id, '')))"
        )
    };
    conn.query_row(
        &format!(
            "SELECT EXISTS(
                 SELECT 1 FROM operation_queue AS op JOIN files AS f ON f.file_id = op.file_id
                  WHERE op.op_id = ?1
                    AND ({here}
                         OR COALESCE(TRIM(CASE WHEN json_valid(op.metadata_json)
                                               THEN json_extract(op.metadata_json, '$.vacated_path') END, '/'),
                                     TRIM(f.path, '/')) = TRIM(f.path, '/')
                         OR EXISTS (SELECT 1 FROM operation_queue AS later
                                     WHERE later.file_id = op.file_id AND later.rowid > op.rowid
                                       AND later.kind IN ('rename_file', 'move_file') AND {later})))",
            here = at_target("op"),
            later = at_target("later"),
        ),
        params![op_id],
        |row| row.get(0),
    )
}
