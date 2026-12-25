//! 0.9.4: the rows of `engine_bridge/release_refused.rs`: which uploads and new folders an older version stopped, and
//! their release, once each time an older version ran; and the renames, moves and edits the server refused because that
//! version was too old, which are looked for at every start.

use super::files::held_name_in;
use super::*;

const KEY: &str = "old_stops_released";

/// A save an older version accepted, which does not say whether it renamed its file.
const OLD_SAVE_SQL: &str = "write_id IS NOT NULL AND kind IN ('upload_version', 'upload_file')
    AND CASE WHEN json_valid(metadata_json)
             THEN json_extract(metadata_json, '$.operation') IS NOT 'create_file'
                  AND json_type(metadata_json, '$.name_changed') IS NULL END";

/// An index the versions 0.9.1 to 0.9.3 make each time they open the database, on every system. This one never does (its own
/// has another name), so the index is there only when one of them ran since.
const OLDER_VERSION_RAN: &str = "idx_unknown_checks_mark_pending";

/// Whether an older version ran since the last open, asked at every open, in its transaction: the releases of this file
/// are owed again then, and the sign goes, so each run of an older version is answered once. A change that was parked
/// waits for a decision, so a release that ran to its end before leaves those alone from then on ([`SHARED_PARKS_KEY`]).
pub(super) fn note_an_older_version_conn(conn: &Connection) -> Result<()> {
    let ran: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1)",
        params![OLDER_VERSION_RAN],
        |row| row.get(0),
    )?;
    if !ran {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO sync_state (key, value) SELECT ?1, '1' FROM sync_state WHERE key = ?2 AND value = ?3
         ON CONFLICT(key) DO NOTHING",
        params![SHARED_PARKS_KEY, SHARED_KEY, SHARED_DONE],
    )?;
    conn.execute("DELETE FROM sync_state WHERE key IN (?1, ?2)", params![KEY, SHARED_KEY])?;
    conn.execute_batch(&format!("DROP INDEX {OLDER_VERSION_RAN};"))
}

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

    /// The saves an older version accepted do not say whether they renamed or moved their file. Not on macOS a save is
    /// always the app's own, which does neither: they say so from now on, so they go up under the name the server has and
    /// the pull may give their file a new name or folder. On macOS one can come from Finder with a new name:
    /// [`Self::mark_old_saves_of_as_edits`], for the files whose name tells.
    pub fn mark_old_saves_as_edits(&self) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            &format!(
                "UPDATE operation_queue
                    SET metadata_json = json_insert(metadata_json, '$.name_changed', json('false'),
                                                                   '$.parent_changed', json('false'))
                  WHERE {OLD_SAVE_SQL}"
            ),
            [],
        )
    }

    /// The next `limit` files behind `after` with a save that does not say whether it renamed its file.
    pub fn files_with_old_saves(&self, after: &str, limit: usize) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&format!(
            "SELECT DISTINCT file_id FROM operation_queue
             WHERE file_id > ?1 AND {OLD_SAVE_SQL} ORDER BY file_id LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![after, i64::try_from(limit).unwrap_or(i64::MAX)], |row| row.get(0))?;
        rows.collect()
    }

    /// The sealed name of every waiting save, rename and move of `file_id`, stopped ones included. `None`: one without.
    pub fn waiting_sealed_names(&self, file_id: &str) -> Result<Vec<Option<String>>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT CASE WHEN json_valid(metadata_json) THEN json_extract(metadata_json, '$.name_encrypted') END
             FROM operation_queue
             WHERE file_id = ?1 AND kind IN ('upload_version', 'upload_file', 'rename_file', 'move_file')",
        )?;
        let rows = stmt.query_map(params![file_id], |row| row.get(0))?;
        rows.collect()
    }

    /// The old saves of `file_id` say from now on that they did not rename it. Whether they moved it stays as recorded.
    pub fn mark_old_saves_of_as_edits(&self, file_id: &str) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            &format!(
                "UPDATE operation_queue SET metadata_json = json_insert(metadata_json, '$.name_changed', json('false'))
                  WHERE file_id = ?1 AND {OLD_SAVE_SQL}"
            ),
            params![file_id],
        )
    }

    /// The next `limit` stopped changes behind the row `after`, each with its row number.
    pub fn old_stopped_uploads(&self, after: i64, limit: usize) -> Result<Vec<(i64, PendingOperation)>> {
        self.old_stops(OldStops::All, after, limit)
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
            if !may_be_sent_conn(&tx, op_id, &stopped_sql(), false)? {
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
                // A backup's upload is in the queue again: listed as not backed up, and not counted as waiting too.
                tx.execute(
                    "UPDATE backup_failures SET queued = 1 WHERE (account_owner, category, key) IN (
                         SELECT json_extract(metadata_json, '$.backup.account_owner'), backup_source_key,
                                json_extract(metadata_json, '$.backup.key')
                         FROM operation_queue
                         WHERE op_id = ?1 AND origin = 'backup' AND paused_reason IS NULL AND json_valid(metadata_json))",
                    params![op_id],
                )?;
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
///
/// `stopped`: the condition of a change that was stopped. `saves_too`, for an item somebody else shared, which the server
/// always has: a save made in the app goes on a superseded version as well (it stops as a stale base then, with its own
/// ways out).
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
                 FROM operation_queue WHERE op_id = ?1 AND ({stopped})"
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
    if is_edit && !has_base && (server_known || saves_too) {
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
/// The parks were released once: [`REFUSED_SHARED_SQL`] names only the paused changes now.
const SHARED_PARKS_KEY: &str = "refused_shared_parks_released";

/// The edits, renames and moves of items somebody else shared that rest because the server refused them (403): paused,
/// or, until those were released once, parked with their class. They can go as they are: what is sent is sealed at sending.
///
/// Never a delete: it is taken back ([`resting_shared_trash_sql`]). Nor a new file or folder: [`stopped_sql`] has those.
const REFUSED_SHARED_SQL: &str = "origin IS NOT 'backup' AND claim_id IS NULL
    AND kind IN ('upload_version', 'upload_file', 'rename_file', 'move_file')
    AND COALESCE(CASE WHEN json_valid(metadata_json) THEN json_extract(metadata_json, '$.operation') END, '') != 'create_file'
    AND (paused_reason = 'permission'
         OR (paused_reason IS NULL AND last_error_class = 'permission_denied' AND attempts >= max_attempts
             AND NOT EXISTS (SELECT 1 FROM sync_state WHERE key = 'refused_shared_parks_released')))
    AND EXISTS (SELECT 1 FROM files WHERE files.file_id = operation_queue.file_id
                   AND files.namespace = 'shared_with_me' AND files.status != 'trashing')";

/// The deletes of items somebody else shared that rest: refused and paused, or out of tries. A delete is never sent long
/// after it was made: the owner's file would go to the Trash after all. It can also be the end of a save (rename the file
/// away, write a new one, delete the old one) whose other steps were refused. So it is taken back, once.
///
/// One that is due, waits its time or for a sign-in, or is being sent does not rest, and one held for the key or for a
/// decision has its own way out.
fn resting_shared_trash_sql() -> String {
    format!(
        "kind = 'trash_file' AND origin IS NOT 'backup' AND claim_id IS NULL
         AND (paused_reason IN {REFUSAL_PAUSES_SQL} OR (paused_reason IS NULL AND attempts >= max_attempts))
         AND (EXISTS (SELECT 1 FROM files WHERE files.file_id = operation_queue.file_id
                         AND files.namespace = 'shared_with_me')
              OR (NOT EXISTS (SELECT 1 FROM files WHERE files.file_id = operation_queue.file_id)
                  AND COALESCE(CASE WHEN json_valid(metadata_json)
                                    THEN COALESCE(NULLIF(json_extract(metadata_json, '$.shared_root_id'), ''),
                                                  json_extract(metadata_json, '$.share_id')) END, '') != ''))"
    )
}

/// Whether `op_id` is a delete that [`StateDb::release_refused_shared_changes`] still has to take back: it stays where it
/// is until then, and Try again does not send it.
pub(super) fn is_taken_back_first_conn(conn: &Connection, op_id: &str) -> Result<bool> {
    conn.query_row(
        &format!(
            "SELECT NOT EXISTS (SELECT 1 FROM sync_state WHERE key = ?2 AND value = ?3)
                AND EXISTS (SELECT 1 FROM operation_queue WHERE op_id = ?1 AND {})",
            resting_shared_trash_sql()
        ),
        params![op_id, SHARED_KEY, SHARED_DONE],
        |row| row.get(0),
    )
}

/// What one step of [`StateDb::release_refused_shared_changes`] did. Counts only.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RefusedShared {
    /// Changes that are due again.
    pub released: usize,
    /// Deletes that were taken back.
    pub taken_back: usize,
    /// Those of them the person made, so they are listed ([`StateDb::refused_deletes`]).
    pub listed: usize,
}

impl StateDb {
    /// Make the next `limit` changes of [`REFUSED_SHARED_SQL`] due again, each looked at as it is now, and after the last
    /// of them take the deletes that rest ([`resting_shared_trash_sql`]) out of the queue, `limit` at a time, their items
    /// only online again. `None` when this database is done with it: what comes to rest after that rests as any other.
    /// `gone`: nothing is at this path of the sync folder. `ordinary`: a file that is no placeholder is.
    ///
    /// A rename that was a step of a save is never sent: it leaves the queue ([`take_back_a_save_rename_conn`]). One that
    /// stays where it is no longer holds the item's name against what the owner's list says.
    ///
    /// Once per change, also when the app is stopped halfway: how far it is, is written in the same transaction. What is
    /// sent is sealed at sending, so the name such a change was queued with is not used.
    pub fn release_refused_shared_changes(
        &self,
        limit: usize,
        now: i64,
        gone: &dyn Fn(&str) -> bool,
        ordinary: &dyn Fn(&str) -> bool,
    ) -> Result<Option<RefusedShared>> {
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
        let mut put_back = false;
        for (_, op_id, kind) in &batch {
            let goes = match OperationKind::from_str(kind) {
                OperationKind::RenameFile | OperationKind::MoveFile => {
                    // Its item's delete is taken back below, and it with it.
                    if has_resting_trash_conn(&tx, op_id)? {
                        continue;
                    }
                    if take_back_a_save_rename_conn(&tx, op_id, gone, Some(ordinary), None)? {
                        put_back = true;
                        continue;
                    }
                    let stands = new_place_still_stands_conn(&tx, op_id)?;
                    if !stands && cfg!(not(target_os = "macos")) {
                        tx.execute(
                            "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.local_rename', json('false'))
                             WHERE op_id = ?1 AND json_valid(metadata_json)",
                            params![op_id],
                        )?;
                    }
                    stands
                }
                _ => may_be_sent_conn(&tx, op_id, REFUSED_SHARED_SQL, true)?,
            };
            if goes {
                released += usize::from(send_again_conn(&tx, op_id, now)?);
            }
        }
        let (mut taken_back, mut listed) = (0, 0);
        let reached = match batch.last() {
            Some((last, ..)) if batch.len() == limit => last.to_string(),
            // The deletes last: a change of an item that is in the Trash here is not sent, also not when it comes back.
            _ => {
                (taken_back, listed) = take_back_resting_trashes_conn(&tx, limit, now, gone)?;
                if taken_back == limit { i64::MAX.to_string() } else { SHARED_DONE.to_string() }
            }
        };
        tx.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![SHARED_KEY, reached],
        )?;
        tx.commit()?;
        if put_back {
            note_places_freed();
        }
        Ok(Some(RefusedShared { released, taken_back, listed }))
    }
}

impl StateDb {
    /// Where the entry of its file was before the rename or move `op_id`, made here, that waits in the queue. Empty: it is
    /// none, it is a folder's, or the entry is there still (the item was renamed in the app, or only in its letter case).
    pub fn places_a_rename_left(&self, op_id: &str) -> Result<Vec<String>> {
        let (line, places, own) = {
            let conn = self.0.lock().expect("state_db mutex poisoned");
            let Some(rename) = WaitingRename::read_conn(&conn, op_id)?.filter(|rename| !rename.is_dir) else {
                return Ok(Vec::new());
            };
            let line = rename.line_conn(&conn, op_id)?;
            let mut places = vec![rename.vacated_path.clone()];
            places.extend(rename.old_path_conn(&conn)?.filter(|old| *old != rename.vacated_path));
            let own = super::moved_places::disk_path_conn(&conn, &rename.file_id, &rename.path)?;
            (line, places, own)
        };
        let places: Vec<String> = match line {
            Some((folder, name)) => self.line_on_disk(folder.as_deref(), &name)?.into_iter().collect(),
            None => places.iter().map(|place| self.disk_path_at(place)).collect::<Result<_>>()?,
        };
        // Windows reads names whatever their case.
        let name = |place: &str| place.trim_matches('/').to_lowercase();
        if places.iter().any(|place| name(place) == name(&own)) {
            return Ok(Vec::new());
        }
        Ok(places)
    }

    /// The rename or move `op_id` of a shared file, about to be sent, was a step of a save when nothing is where it took
    /// the file: the caller saw new bytes at a place of [`Self::places_a_rename_left`]. The item is at its old place again
    /// ([`take_back_a_save_rename_conn`]), with the line its entry had. `tried`: an earlier try may have reached the server.
    /// `false`: nothing is written.
    pub fn take_back_a_save_rename(
        &self,
        op_id: &str,
        tried: bool,
        now: i64,
        gone: &dyn Fn(&str) -> bool,
    ) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let taken_back = take_back_a_save_rename_conn(&tx, op_id, gone, None, tried.then_some(now))?;
        tx.commit()?;
        Ok(taken_back)
    }
}

/// Whether the item of `op_id` has a delete that rests ([`resting_shared_trash_sql`]): its row can be a live one again.
fn has_resting_trash_conn(conn: &Connection, op_id: &str) -> Result<bool> {
    conn.prepare_cached(&format!(
        "SELECT EXISTS(SELECT 1 FROM operation_queue
                        WHERE file_id = (SELECT file_id FROM operation_queue WHERE op_id = ?1) AND {})",
        resting_shared_trash_sql()
    ))?
    .query_row(params![op_id], |row| row.get(0))
}

/// A rename or move made in the sync folder that waits in the queue, with where its item is by its row.
struct WaitingRename {
    file_id: String,
    is_dir: bool,
    name_only: bool,
    /// The name it gives, and the folder a move takes the item to.
    name: String,
    into: Option<String>,
    vacated_path: String,
    vacated_parent_id: Option<String>,
    /// The item was moved elsewhere since, and its entry was not: what is on disk at `vacated_path` says nothing.
    has_line: bool,
    path: String,
    parent_id: Option<String>,
}

fn folder_of(path: &str) -> &str {
    path.trim_matches('/').rsplit_once('/').map_or("", |(folder, _)| folder)
}

impl WaitingRename {
    /// `None`: it does not say where the item was.
    fn read_conn(conn: &Connection, op_id: &str) -> Result<Option<Self>> {
        conn.prepare_cached(
            "SELECT f.file_id, f.item_kind = 'folder', o.kind = 'rename_file', o.target_path, NULLIF(o.parent_id, ''),
                    json_extract(o.metadata_json, '$.vacated_path'),
                    NULLIF(json_extract(o.metadata_json, '$.vacated_parent_id'), ''),
                    json_type(o.metadata_json, '$.vacated_line') IS 'object', f.path, NULLIF(f.parent_id, '')
               FROM operation_queue o JOIN files f ON f.file_id = o.file_id
              WHERE o.op_id = ?1 AND o.kind IN ('rename_file', 'move_file') AND o.target_path IS NOT NULL
                AND CASE WHEN json_valid(o.metadata_json)
                         THEN json_extract(o.metadata_json, '$.local_rename') = 1
                              AND json_type(o.metadata_json, '$.vacated_path') = 'text' END",
        )?
        .query_row(params![op_id], |row| {
            Ok(Self {
                file_id: row.get(0)?,
                is_dir: row.get(1)?,
                name_only: row.get(2)?,
                name: path_leaf(&row.get::<_, String>(3)?).to_string(),
                into: row.get(4)?,
                vacated_path: row.get(5)?,
                vacated_parent_id: row.get(6)?,
                has_line: row.get(7)?,
                path: row.get(8)?,
                parent_id: row.get(9)?,
            })
        })
        .optional()
    }

    /// Where its entry was before this change, as a line of `moved_places` has it, when that was not the row's place.
    fn line_conn(&self, conn: &Connection, op_id: &str) -> Result<Option<(Option<String>, String)>> {
        if !self.has_line {
            return Ok(None);
        }
        conn.query_row(
            "SELECT json_extract(metadata_json, '$.vacated_line.parent_id'),
                    json_extract(metadata_json, '$.vacated_line.name') FROM operation_queue WHERE op_id = ?1",
            params![op_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
    }

    /// Whether the row is where this change put it.
    fn is_at_target(&self) -> bool {
        path_leaf(&self.path) == self.name && (self.name_only || self.parent_id == self.into)
    }

    /// Where the item was before this change, as that folder is called now. A rename says nothing of the folder: it is the
    /// one the item is in. `None`: the folder a move took it from has no row any more.
    fn old_path_conn(&self, conn: &Connection) -> Result<Option<String>> {
        if self.name_only {
            return Ok(Some(held_name_in(&self.vacated_path, folder_of(&self.path))));
        }
        let Some(folder) = &self.vacated_parent_id else {
            return Ok(Some(self.vacated_path.clone()));
        };
        Ok(get_file_conn(&conn, folder)?.map(|folder| held_name_in(&self.vacated_path, &folder.path)))
    }

    /// The places its entry can be at after this change. None when the folder of a move has no row any more.
    fn new_paths_conn(&self, conn: &Connection) -> Result<Vec<String>> {
        if self.name_only {
            // The folder can have another name, or the item another folder, since.
            return Ok([&self.vacated_path, &self.path].map(|path| held_name_in(&self.name, folder_of(path))).into());
        }
        let folder = match &self.into {
            Some(into) => get_file_conn(&conn, into)?.map(|folder| folder.path),
            None => Some(String::new()),
        };
        Ok(folder.map(|folder| held_name_in(&self.name, &folder)).into_iter().collect())
    }

    /// This change is not in the queue any more: the row, when it is where the change put it, goes back to where it was.
    /// So do edits made in the folder a move took it to. An entry that is still at the new place gets a line, and is
    /// moved back. A row whose old folder is gone stays: nothing holds it, so the owner's list says where it is.
    fn put_back_conn(&self, conn: &Connection, gone: &dyn Fn(&str) -> bool) -> Result<()> {
        use super::moved_places::{FOLLOWS_PLACES, disk_path_conn, forget_place_conn, place_conn};
        if !self.is_at_target() {
            return Ok(());
        }
        let Some(path) = self.old_path_conn(conn)? else {
            return Ok(());
        };
        let parent_id = if self.name_only { &self.parent_id } else { &self.vacated_parent_id };
        let entry_stays = FOLLOWS_PLACES && !gone(&disk_path_conn(conn, &self.file_id, &self.path)?);
        let has_line = place_conn(conn, &self.file_id)?.is_some();
        move_row_with_entry_conn(conn, &self.file_id, &self.path, &path, parent_id.as_deref())?;
        if !entry_stays {
            forget_place_conn(conn, &self.file_id)?;
        } else if !has_line {
            let name = if self.parent_id.is_some() { path_leaf(&self.path) } else { self.path.trim_matches('/') };
            entry_is_at_conn(conn, &self.file_id, self.parent_id.as_deref(), name, 0)?;
        }
        if self.is_dir {
            vacated_paths_follow_conn(conn, &self.path, &path, "")?;
        }
        if !self.name_only {
            conn.execute(
                "UPDATE operation_queue SET parent_id = ?3
                  WHERE file_id = ?1 AND parent_id IS ?2 AND kind IN ('upload_version', 'upload_file')
                    AND COALESCE(CASE WHEN json_valid(metadata_json)
                                      THEN json_extract(metadata_json, '$.operation') END, '') != 'create_file'",
                params![self.file_id, self.into, parent_id],
            )?;
        }
        let (kind, left) = if self.parent_id == *parent_id {
            (FpChangeKind::Modified, None)
        } else {
            (FpChangeKind::Reparented, self.parent_id.clone().or_else(|| Some(FP_LOG_TOP.to_string())))
        };
        record_file_change_conn(&conn, &self.file_id, kind, left)
    }
}

/// The rename or move `op_id` of a file was a step of a save when the place it left has a file again, an ordinary one or a
/// new item whose create is in the queue, and nothing is where it took the item: the program deleted that. It is not sent
/// and leaves the queue, and the item is at its old place again, where the new bytes are. `false`: it was none.
///
/// A later rename that went on from there starts at the old place then, and is looked at in its turn.
///
/// `ordinary`: a file that is no placeholder is at this path. `None`: the caller saw the new bytes where the entry was; a
/// change that says where that was in place of the row (`vacated_line`) is taken back then as well, and the line is written
/// again.
///
/// `sent_before`: the time now, when the server may have the new name already, the answer lost. The change stays in the
/// queue then, due at once, as the one that gives the item its old name and folder again. It says which name it takes back
/// (`takes_back`): one somebody gave the item since stands.
fn take_back_a_save_rename_conn(
    tx: &Connection,
    op_id: &str,
    gone: &dyn Fn(&str) -> bool,
    ordinary: Option<&dyn Fn(&str) -> bool>,
    sent_before: Option<i64>,
) -> Result<bool> {
    if !cfg!(any(target_os = "windows", test)) {
        return Ok(false);
    }
    let Some(rename) = WaitingRename::read_conn(tx, op_id)?
        .filter(|rename| !rename.is_dir && (ordinary.is_none() || !rename.has_line))
    else {
        return Ok(false);
    };
    let line = rename.line_conn(tx, op_id)?;
    let on_disk = |path: &str| super::moved_places::disk_path_conn(tx, &rename.file_id, path);
    let mut old_place_taken = ordinary.is_none();
    if let Some(ordinary) = ordinary {
        for place in rename.old_path_conn(tx)?.iter().chain([&rename.vacated_path]) {
            old_place_taken = old_place_taken
                || ordinary(&on_disk(place)?)
                || super::new_in_share::new_item_is_at_conn(tx, place, &rename.file_id)?;
        }
    }
    let new_places = rename.new_paths_conn(tx)?;
    if !old_place_taken || new_places.is_empty() {
        return Ok(false);
    }
    for place in &new_places {
        if !gone(&on_disk(place)?) {
            return Ok(false);
        }
    }
    let goes_on: Option<String> = tx
        .prepare_cached(
            "SELECT later.op_id FROM operation_queue AS this JOIN operation_queue AS later ON later.file_id = this.file_id
              WHERE this.op_id = ?1 AND later.rowid > this.rowid AND later.kind IN ('rename_file', 'move_file')
                AND later.claim_id IS NULL
                AND CASE WHEN json_valid(later.metadata_json)
                         THEN json_extract(later.metadata_json, '$.local_rename') = 1
                              AND TRIM(json_extract(later.metadata_json, '$.vacated_path'), '/') IN (?2, ?3) END
              ORDER BY later.rowid LIMIT 1",
        )?
        .query_row(
            params![op_id, new_places[0].trim_matches('/'), new_places[new_places.len() - 1].trim_matches('/')],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(later) = goes_on {
        // The later one does not say that the item is in another folder than before.
        if !rename.name_only {
            return Ok(false);
        }
        tx.execute(
            "UPDATE operation_queue
                SET metadata_json = json_set(metadata_json, '$.vacated_path', ?2, '$.vacated_parent_id', ?3)
              WHERE op_id = ?1",
            params![later, rename.vacated_path, rename.vacated_parent_id],
        )?;
        if let Some((folder, name)) = &line {
            tx.execute(
                "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.vacated_line', json(?2)) WHERE op_id = ?1",
                params![later, serde_json::json!({ "parent_id": folder, "name": name }).to_string()],
            )?;
        }
    }
    match (sent_before, rename.old_path_conn(tx)?) {
        // The name is sealed as it is sent.
        (Some(now), Some(old)) => {
            tx.execute(
                "UPDATE operation_queue
                    SET target_path = ?2, parent_id = CASE WHEN kind = 'move_file' THEN ?3 ELSE parent_id END,
                        metadata_json = json_remove(json_set(metadata_json,
                            '$.takes_back', COALESCE(json_extract(metadata_json, '$.display_name'), ?7),
                            '$.display_name', ?2, '$.vacated_path', ?4, '$.vacated_parent_id', ?5,
                            '$.name_encrypted', NULL), '$.name_changed', '$.vacated_line'),
                        attempts = 0, next_retry_at = ?6, last_error = NULL, last_error_class = NULL, claim_id = NULL,
                        claimed_at = NULL, updated_at = ?6
                  WHERE op_id = ?1",
                params![op_id, path_leaf(&old), rename.vacated_parent_id, new_places[0], rename.into, now, rename.name],
            )?;
        }
        _ => {
            tx.execute("DELETE FROM operation_queue WHERE op_id = ?1", params![op_id])?;
        }
    }
    rename.put_back_conn(tx, gone)?;
    if let Some((folder, name)) = line.filter(|_| rename.is_at_target()) {
        entry_is_at_conn(tx, &rename.file_id, folder.as_deref(), &name, 0)?;
    }
    tracing::info!(op_id = %op_id, "a rename of a shared item was a step of a save; it is not sent");
    Ok(true)
}

/// The delete of `file_id` is not sent, so its renames and moves that rest, whatever for, are not either: they leave the
/// queue, and the item is where the first of them took it from. `true`: there was one.
fn take_back_resting_renames_conn(tx: &Connection, file_id: &str, gone: &dyn Fn(&str) -> bool) -> Result<bool> {
    let resting: Vec<String> = tx
        .prepare_cached(
            "SELECT op_id FROM operation_queue
              WHERE file_id = ?1 AND kind IN ('rename_file', 'move_file') AND claim_id IS NULL
                AND (paused_reason IS NOT NULL OR attempts >= max_attempts)
              ORDER BY created_at DESC, rowid DESC",
        )?
        .query_map(params![file_id], |row| row.get(0))?
        .collect::<Result<_>>()?;
    let mut taken_back = false;
    for op_id in resting {
        // Read one by one: the row went back a step each time.
        if let Some(rename) = WaitingRename::read_conn(tx, &op_id)? {
            tx.execute("DELETE FROM operation_queue WHERE op_id = ?1", params![op_id])?;
            rename.put_back_conn(tx, gone)?;
            taken_back = true;
        }
    }
    Ok(taken_back)
}

/// Take the next `limit` deletes of [`resting_shared_trash_sql`] out of the queue, with the renames of the item that rest
/// too. Any other change of the item keeps its place there. A delete with such a rename was a step of a save; any other is
/// listed for the person. Returns how many, and how many of them are listed.
fn take_back_resting_trashes_conn(
    tx: &Connection,
    limit: usize,
    now: i64,
    gone: &dyn Fn(&str) -> bool,
) -> Result<(usize, usize)> {
    let resting: Vec<(String, Option<String>, String, bool)> = tx
        .prepare(&format!(
            "SELECT op_id, file_id, COALESCE(CASE WHEN json_valid(metadata_json)
                                                  THEN json_extract(metadata_json, '$.trashed_before') END, '[]'),
                    paused_reason IS NOT NULL
             FROM operation_queue WHERE {} ORDER BY rowid LIMIT ?1",
            resting_shared_trash_sql()
        ))?
        .query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<Result<_>>()?;
    let mut listed = 0;
    for (op_id, file_id, before, refused) in &resting {
        tx.execute("DELETE FROM operation_queue WHERE op_id = ?1", params![op_id])?;
        if let Some(file_id) = file_id {
            let of_a_save = take_back_resting_renames_conn(tx, file_id, gone)?;
            shared_item_is_back_conn(tx, file_id, before, gone)?;
            let share_root: Option<bool> = tx
                .prepare_cached(
                    "SELECT shared_root_id IS file_id FROM files
                      WHERE file_id = ?1 AND namespace = 'shared_with_me' AND status != 'trashing'",
                )?
                .query_row(params![file_id], |row| row.get(0))
                .optional()?;
            if let Some(share_root) = share_root.filter(|_| !of_a_save) {
                let end = super::DeleteEnd { refused: *refused, share_root, at: now };
                super::refused_deletes::note_refused_delete_conn(tx, file_id, end)?;
                listed += 1;
            }
        }
    }
    Ok((resting.len(), listed))
}

/// The shared item `file_id`, whose delete is not sent (and that has no other one in the queue), is only online again,
/// so the placeholder pass makes its entry. With what is below it in the same share, found by `parent_id`, never an own
/// row: what is in the Trash here, but not an item with a delete of its own in the queue or one of `before` (a JSON list
/// of ids: there before the folder's delete); and what is no longer on this PC because the folder went, unless something
/// of it is open.
fn shared_item_is_back_conn(tx: &Connection, file_id: &str, before: &str, gone: &dyn Fn(&str) -> bool) -> Result<()> {
    // `CROSS JOIN` and `+` fix the plan: by `parent_id`.
    let rows: Vec<(String, String, String)> = tx
        .prepare_cached(
            "WITH RECURSIVE inside(id) AS (
                 SELECT file_id FROM files WHERE file_id = ?1 AND namespace = 'shared_with_me'
                    AND NOT EXISTS (SELECT 1 FROM operation_queue o WHERE o.file_id = ?1 AND o.kind = 'trash_file')
                 UNION
                 SELECT f.file_id FROM inside CROSS JOIN files f ON f.parent_id = inside.id
                  WHERE +f.namespace = 'shared_with_me'
                    AND +f.shared_root_id IS (SELECT shared_root_id FROM files WHERE file_id = ?1)
                    AND NOT EXISTS (SELECT 1 FROM operation_queue o WHERE o.file_id = f.file_id AND o.kind = 'trash_file')
                    AND f.file_id NOT IN (SELECT value FROM json_each(?2))
             )
             SELECT f.file_id, f.path, f.status FROM inside CROSS JOIN files f ON f.file_id = inside.id
              WHERE f.status IN ('trashing', 'local')",
        )?
        .query_map(params![file_id, before], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<_>>()?;
    for (id, path, status) in &rows {
        if status == FileStatus::Local.as_str()
            && (!gone(path)
                || super::missing_files::placed_elsewhere_conn(tx, id)?
                || !super::missing_files::nothing_open_conn(tx, id)?)
        {
            continue;
        }
        // As `set_status`: a row made online only has no bytes here. A new file that was not sent yet is an upload again,
        // and such a folder is only here.
        tx.execute(
            "UPDATE files SET content_hash = NULL, cache_path = NULL, cache_bytes = 0,
                 status = CASE WHEN EXISTS (
                     SELECT 1 FROM operation_queue o WHERE o.file_id = files.file_id AND o.kind = 'create_folder')
                 THEN 'local' WHEN EXISTS (
                     SELECT 1 FROM operation_queue o
                      WHERE o.file_id = files.file_id AND o.kind IN ('upload_version', 'upload_file')
                        AND CASE WHEN json_valid(o.metadata_json)
                                 THEN json_extract(o.metadata_json, '$.operation') END = 'create_file')
                 THEN 'uploading' ELSE 'cloud_only' END
             WHERE file_id = ?1",
            params![id],
        )?;
        // What was in a folder has its own: they rested in the Trash with it.
        if id != file_id {
            take_back_resting_renames_conn(tx, id, gone)?;
        }
        // Moved to the Trash again it is a new trash.
        tx.execute("DELETE FROM settling_trash WHERE file_id = ?1", params![id])?;
        record_file_change_conn(&tx, id, FpChangeKind::Modified, None)?;
    }
    Ok(())
}

/// Whether the rename or move `op_id` is still what the item needs. A name has no version to compare, so its place is
/// asked: the item is where this change put it, where it was before (an older version put it back, or never moved it), or
/// where a later change in the queue put it. Anywhere else it was renamed or moved by somebody since: that stands. So it
/// does when only its entry stayed where it was (`vacated_line`).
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
                    AND CASE WHEN json_valid(op.metadata_json)
                             THEN json_type(op.metadata_json, '$.vacated_line') IS 'object' ELSE 0 END = 0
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

#[cfg(test)]
mod tests {
    use super::*;

    const PAUSED: &str = "INSERT INTO operation_queue (op_id, kind, file_id, attempts, paused_reason, last_error_class)
         VALUES ('op', 'create_folder', 'd', 1, 'quota', 'quota')";

    fn stopped(db: &StateDb) -> usize {
        db.old_stopped_uploads(i64::MIN, 10).unwrap().len()
    }

    /// A release is owed again each time an older version opened the database, once, and never by this version's opens.
    #[test]
    fn a_release_is_owed_once_for_each_run_of_an_older_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let db = StateDb::open(&path).unwrap();
        db.set_old_stops_released().unwrap();
        while db.release_refused_shared_changes(10, 1, &|_| false, &|_| true).unwrap().is_some() {}
        db.test_execute(PAUSED).unwrap();
        drop(db);
        let db = StateDb::open(&path).unwrap();
        assert!(db.old_stops_released().unwrap(), "this version opened it");
        for _ in 0..2 {
            // What 0.9.3 runs at every open.
            db.test_execute(
                "CREATE INDEX IF NOT EXISTS idx_unknown_checks_mark_pending ON unknown_checks(mark_pending)
                 WHERE mark_pending = 1",
            )
            .unwrap();
            let db = StateDb::open(&path).unwrap();
            assert!(!db.old_stops_released().unwrap());
            assert_eq!(stopped(&db), 1);
            db.set_old_stops_released().unwrap();
            assert!(db.release_refused_shared_changes(10, 1, &|_| false, &|_| true).unwrap().is_some());
            assert!(db.release_refused_shared_changes(10, 1, &|_| false, &|_| true).unwrap().is_none());
            assert!(StateDb::open(&path).unwrap().old_stops_released().unwrap(), "and once");
        }
    }

    /// The parks of shared items go once per database; what an older version paused goes after each of its runs.
    #[test]
    fn a_parked_change_is_not_released_after_a_later_run_of_an_older_version() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        let named = || -> i64 {
            let sql = format!("SELECT COUNT(*) FROM operation_queue WHERE {REFUSED_SHARED_SQL}");
            db.0.lock().unwrap().query_row(&sql, [], |row| row.get(0)).unwrap()
        };
        for sql in [
            "INSERT INTO files (file_id, path, status, size_bytes, modified_at, remote_updated_at, namespace)
             VALUES ('s', 'Shared/s.txt', 'local', 1, 1, 1, 'shared_with_me')",
            "INSERT INTO operation_queue (op_id, kind, file_id, attempts, max_attempts, last_error_class)
             VALUES ('parked', 'upload_version', 's', 25, 25, 'permission_denied')",
            "INSERT INTO operation_queue (op_id, kind, file_id, attempts, max_attempts, paused_reason)
             VALUES ('paused', 'rename_file', 's', 1, 25, 'permission')",
        ] {
            db.test_execute(sql).unwrap();
        }
        assert_eq!(named(), 2);
        db.test_execute("INSERT INTO sync_state (key, value) VALUES ('refused_shared_changes_released', 'done')")
            .unwrap();
        db.test_execute("CREATE INDEX idx_unknown_checks_mark_pending ON unknown_checks(mark_pending)").unwrap();
        note_an_older_version_conn(&db.0.lock().unwrap()).unwrap();
        assert_eq!(named(), 1);
    }
}
