//! 0.9.4: the rows of `engine_bridge/release_refused.rs`: which uploads and new folders an older version stopped
//! (and the renames and moves the server refused because that version was too old), and their release, once per database.

use super::*;

const KEY: &str = "old_stops_released";

/// A rename or move the server refused only because the app was too old (0.8.25), in the words that version kept
/// (reqwest's own: "HTTP status client error (426 Upgrade Required) for url (...)"), given up or still tried.
const TOO_OLD_RENAME_SQL: &str = "kind IN ('rename_file', 'move_file') AND paused_reason IS NULL
     AND last_error_class IS NULL AND COALESCE(last_error, '') LIKE '%426 Upgrade Required%'";

/// The changes an older version stopped that are sent again: paused for a reason waiting or the person cures, or out of
/// tries. Never a park (its class is recorded and the bytes wait for a decision), a change held for the person, the
/// session or the key, or one whose folder is in the Trash. A backup's that is out of tries is queued afresh by the
/// next pass; a paused one held its file for good.
fn stopped_sql() -> String {
    format!(
        "({TOO_OLD_RENAME_SQL}) OR kind IN ('upload_version', 'upload_file', 'create_folder')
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
             WHERE rowid > ?1 AND ({}) ORDER BY rowid LIMIT ?2",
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
            if !may_be_sent_conn(&tx, op_id)? {
                continue;
            }
            if *opens {
                released += usize::from(send_again_conn(&tx, op_id, now)?);
                // Checked against the account's name and place when it is sent.
                tx.execute(
                    "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.too_old_rename', json('true'))
                     WHERE op_id = ?1 AND kind IN ('rename_file', 'move_file') AND json_valid(metadata_json)",
                    params![op_id],
                )?;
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

    /// A released rename or move was not sent: the account has a newer name or place. From here on it is as any other
    /// that stopped: Try again is the person's word, and sends it.
    pub fn too_old_rename_stopped(&self, op_id: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE operation_queue SET metadata_json = json_remove(metadata_json, '$.too_old_rename')
             WHERE op_id = ?1 AND json_valid(metadata_json)",
            params![op_id],
        )?;
        Ok(())
    }
}

/// Whether a stopped change can still be sent without a loss:
/// - its item is here and not in the Trash (a backup's item needs no row);
/// - spec D8's checks pass. One exception: an edit of the sync folder made on a version that is not the newest any more
///   goes, because it names that version, so the server refuses it and both copies are kept. Never when the file reads as
///   synced since: a later save of it landed, and the old one would come back as a second copy;
/// - an edit of a file the server has names the version it was made on: without one it would go over a newer version.
fn may_be_sent_conn(conn: &Connection, op_id: &str) -> Result<bool> {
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
                 FROM operation_queue WHERE op_id = ?1 AND ({})",
                stopped_sql()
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
    let is_edit = kind.starts_with("upload_") && !creates_file;
    if is_edit && server_known && !has_base {
        return Ok(false);
    }
    Ok(match presend_block_conn(conn, op_id)? {
        None => true,
        Some(crate::held_queue::PresendBlock::Superseded) => {
            is_edit
                && has_base
                && !has_write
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
