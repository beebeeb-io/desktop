//! 0.9.4: the rows of `engine_bridge/release_refused.rs`: which uploads and new folders an older version stopped, and
//! their release, once per database; and the renames, moves and edits the server refused because that version was too
//! old, which are looked for at every start.

use super::*;

const KEY: &str = "old_stops_released";

/// A rename or move the server refused only because the app was too old (0.8.25), in the words that version kept
/// (reqwest's own: "HTTP status client error (426 Upgrade Required) for url (...)"), given up or still tried.
const TOO_OLD_RENAME_SQL: &str = "kind IN ('rename_file', 'move_file') AND paused_reason IS NULL
     AND last_error_class IS NULL AND COALESCE(last_error, '') LIKE '%426 Upgrade Required%'";

/// An edit 0.8.25 gave up that the server refused with a 400 at its start: that version cannot write the version's own
/// record, which a file saved by a newer app needs. Or with a 426, as a rename. Once for each edit (`sent_again`): a 400 has other reasons too.
const TOO_OLD_EDIT_SQL: &str = "paused_reason IS NULL AND attempts >= max_attempts AND kind = 'upload_version'
     AND last_error_class IS NULL AND origin != 'backup'
     AND (COALESCE(last_error, '') LIKE '%(400 Bad Request)%/uploads/init%'
          OR COALESCE(last_error, '') LIKE '%426 Upgrade Required%')
     AND CASE WHEN json_valid(metadata_json) THEN json_extract(metadata_json, '$.sent_again') IS NULL ELSE 0 END";

/// What [`StateDb::old_stops`] looks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OldStops {
    /// [`TOO_OLD_RENAME_SQL`]: read from the index of the renames alone.
    TooOldRenames,
    /// [`TOO_OLD_EDIT_SQL`]: only the changes that are given up are read.
    TooOldEdits,
    /// Everything [`stopped_sql`] has: the whole queue is read.
    All,
}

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

    /// The next `limit` of these stopped changes behind the row `after`, each with its row number.
    pub fn old_stops(&self, stops: OldStops, after: i64, limit: usize) -> Result<Vec<(i64, PendingOperation)>> {
        let (queue, stopped) = match stops {
            OldStops::TooOldRenames => (RENAMES_IN_QUEUE, TOO_OLD_RENAME_SQL.to_string()),
            OldStops::TooOldEdits => (
                "operation_queue INDEXED BY idx_operation_queue_unsent",
                TOO_OLD_EDIT_SQL.to_string(),
            ),
            OldStops::All => ("operation_queue", format!("({})", stopped_sql())),
        };
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&format!(
            "SELECT {PENDING_OPERATION_COLUMNS}, rowid AS queue_row FROM {queue}
             WHERE {stopped} AND rowid > ?1 ORDER BY rowid LIMIT ?2"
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
                // A rename still being tried is sent by the queue all the same: the account is asked first for it too.
                tx.execute(
                    "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.too_old_rename', json('true'))
                     WHERE op_id = ?1 AND kind IN ('rename_file', 'move_file') AND attempts < max_attempts
                       AND paused_reason IS NULL AND json_valid(metadata_json)",
                    params![op_id],
                )?;
                // One given up that no longer says where the item is here is listed as one that lost to a newer name:
                // "Stopped after 5 tries" beside the item's present name does not say that Try again renames it.
                if !still_said_conn(&tx, op_id)? {
                    tx.execute(
                        "UPDATE operation_queue SET last_error = ?2
                         WHERE op_id = ?1 AND kind IN ('rename_file', 'move_file') AND attempts >= max_attempts
                           AND paused_reason IS NULL AND EXISTS (SELECT 1 FROM files f WHERE f.file_id = operation_queue.file_id)",
                        params![op_id, STOPPED_RENAMED_ELSEWHERE],
                    )?;
                    // Nor does it hold the item's name here against the account's any more, as one that is put back
                    // (`revert_app_rename`); what it kept out comes with a full list.
                    let held = tx.execute(
                        "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.local_rename', json('false'))
                         WHERE op_id = ?1 AND last_error = ?2 AND kind IN ('rename_file', 'move_file')
                           AND CASE WHEN json_valid(metadata_json)
                                    THEN json_extract(metadata_json, '$.local_rename') END = 1",
                        params![op_id, STOPPED_RENAMED_ELSEWHERE],
                    )?;
                    if held > 0 {
                        Self::request_resnapshot_conn(&tx)?;
                    }
                }
                continue;
            }
            if *opens {
                released += usize::from(send_again_conn(&tx, op_id, now)?);
                tx.execute(
                    "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.sent_again', json('true'))
                     WHERE op_id = ?1 AND kind = 'upload_version' AND json_valid(metadata_json)",
                    params![op_id],
                )?;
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
/// - a rename or move still says where the item is here ([`still_said_conn`]);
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
    if matches!(kind.as_str(), "rename_file" | "move_file") && !still_said_conn(conn, op_id)? {
        return Ok(false);
    }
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

/// Whether the queued renames and moves of this one's item end where the item is here now: the newest one gives the name
/// it has, and, for a move, the newest move the folder. If not, the person renamed or moved it again and that was sent
/// already: this older one would undo it.
fn still_said_conn(conn: &Connection, op_id: &str) -> Result<bool> {
    type Row = (String, String, String, Option<String>, Option<String>);
    let row: Option<Row> = conn
        .query_row(
            "SELECT op.kind, f.path,
                        COALESCE((SELECT q.target_path FROM operation_queue AS q INDEXED BY idx_operation_queue_renames
                                   WHERE q.file_id = op.file_id AND q.kind IN ('rename_file', 'move_file')
                                   ORDER BY q.created_at DESC, q.rowid DESC LIMIT 1), ''),
                        NULLIF(f.parent_id, ''),
                        (SELECT NULLIF(q.parent_id, '') FROM operation_queue AS q INDEXED BY idx_operation_queue_renames
                          WHERE q.file_id = op.file_id AND q.kind IN ('rename_file', 'move_file')
                            AND q.kind = 'move_file'
                          ORDER BY q.created_at DESC, q.rowid DESC LIMIT 1)
                 FROM operation_queue op JOIN files f ON f.file_id = op.file_id WHERE op.op_id = ?1",
            params![op_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()?;
    let leaf = |path: &str| path.trim_matches('/').rsplit('/').next().unwrap_or_default().to_string();
    Ok(row.is_some_and(|(kind, path, name, parent, moved_to)| {
        leaf(&path) == leaf(&name) && (kind != "move_file" || parent == moved_to)
    }))
}
