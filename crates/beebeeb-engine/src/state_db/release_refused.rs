//! 0.9.4: the rows of `engine_bridge/release_refused.rs`: which uploads and new folders an older version stopped, and
//! their release, once each time an older version ran.

use super::*;

const KEY: &str = "old_stops_released";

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
}

impl StateDb {
    /// Make the next `limit` changes of [`REFUSED_SHARED_SQL`] due again, each looked at as it is now, and after the last
    /// of them take the deletes that rest ([`resting_shared_trash_sql`]) out of the queue, `limit` at a time, their items
    /// only online again. `None` when this database is done with it: what comes to rest after that rests as any other.
    /// `gone`: nothing is at this path of the sync folder.
    ///
    /// Once per change, also when the app is stopped halfway: how far it is, is written in the same transaction. What is
    /// sent is sealed at sending, so the name such a change was queued with is not used.
    pub fn release_refused_shared_changes(
        &self,
        limit: usize,
        now: i64,
        gone: &dyn Fn(&str) -> bool,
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
        for (_, op_id, kind) in &batch {
            let goes = match OperationKind::from_str(kind) {
                OperationKind::RenameFile | OperationKind::MoveFile => new_place_still_stands_conn(&tx, op_id)?,
                _ => may_be_sent_conn(&tx, op_id, REFUSED_SHARED_SQL, true)?,
            };
            if goes {
                released += usize::from(send_again_conn(&tx, op_id, now)?);
            }
        }
        let mut taken_back = 0;
        let reached = match batch.last() {
            Some((last, ..)) if batch.len() == limit => last.to_string(),
            // The deletes last: a change of an item that is in the Trash here is not sent, also not when it comes back.
            _ => {
                taken_back = take_back_resting_trashes_conn(&tx, limit, gone)?;
                if taken_back == limit { i64::MAX.to_string() } else { SHARED_DONE.to_string() }
            }
        };
        tx.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![SHARED_KEY, reached],
        )?;
        tx.commit()?;
        Ok(Some(RefusedShared { released, taken_back }))
    }
}

/// Take the next `limit` deletes of [`resting_shared_trash_sql`] out of the queue. Any other change of the item keeps its
/// place there. Returns how many.
fn take_back_resting_trashes_conn(tx: &Connection, limit: usize, gone: &dyn Fn(&str) -> bool) -> Result<usize> {
    let resting: Vec<(String, Option<String>, String)> = tx
        .prepare(&format!(
            "SELECT op_id, file_id, COALESCE(CASE WHEN json_valid(metadata_json)
                                                  THEN json_extract(metadata_json, '$.trashed_before') END, '[]')
             FROM operation_queue WHERE {} ORDER BY rowid LIMIT ?1",
            resting_shared_trash_sql()
        ))?
        .query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<Result<_>>()?;
    for (op_id, file_id, before) in &resting {
        tx.execute("DELETE FROM operation_queue WHERE op_id = ?1", params![op_id])?;
        if let Some(file_id) = file_id {
            shared_item_is_back_conn(tx, file_id, before, gone)?;
        }
    }
    Ok(resting.len())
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
        // Moved to the Trash again it is a new trash.
        tx.execute("DELETE FROM settling_trash WHERE file_id = ?1", params![id])?;
        record_file_change_conn(&tx, id, FpChangeKind::Modified, None)?;
    }
    Ok(())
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
        while db.release_refused_shared_changes(10, 1, &|_| false).unwrap().is_some() {}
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
            assert!(db.release_refused_shared_changes(10, 1, &|_| false).unwrap().is_some());
            assert!(db.release_refused_shared_changes(10, 1, &|_| false).unwrap().is_none());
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
