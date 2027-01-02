//! What a folder backup still has to do, for the Backups page: how many files wait, and which could not be backed up
//! and why (`backup_failures`, one row per file), and how each backup's last pass ended (`backup_pass_marks`:
//! `finished_at_ms`, what it left, what is not on this device, and whether it could look at all). Kept here, not in
//! memory: a restart while sync is paused must not read as "Backed up".
//!
//! A row is written when an upload stops (the trigger below: every way the queue pauses or gives up a backup upload),
//! when the uploader drops one ([`StateDb::drop_backup_op_noted`]) and when a pass finds an item it cannot read
//! ([`StateDb::finish_backup_pass`]'s caller). It goes when the file is backed up, when the person tries it again, and
//! when a later pass that was through no longer finds it.
//!
//! Counts are read from two small indexes of the backup uploads alone, never from the operations: an account can have
//! hundreds of thousands of files waiting.
//!
//! Must not: log a key; touch a file; decide when a pass runs.

use super::backup::owner_key_conn;
use super::*;

/// Pause reasons nothing ends by itself: the file is not backed up until the person does something. (`auth` ends at
/// the next sign-in; `found_while_paused` waits for the person's answer in Sync.)
const STUCK_PAUSES_SQL: &str = "('quota', 'permission', 'locked', 'key_replaced', 'needs_review')";

/// A stopped upload that is dropped this often in a row is a failure, not something that waits.
const TRIES_BEFORE_LISTED: i64 = 3;

/// The server has every byte of this upload and only its end is missing: it is finished, never sent again as a new file.
/// One made ready with an earlier key is not.
const ALL_SENT_SQL: &str = "(operation_queue.paused_reason IS NULL OR operation_queue.paused_reason = 'locked')
     AND EXISTS (SELECT 1 FROM backup_upload_resume r
                 WHERE r.op_id = operation_queue.op_id AND r.chunk_count > 0 AND r.acked_chunks >= r.chunk_count
                   AND r.completion_name_encrypted IS NOT NULL)";

/// The upload in `row` ("" or `NEW.`) has stopped: given up after its tries, or paused for a reason that stays.
fn stuck_sql(row: &str) -> String {
    format!(
        "(({row}paused_reason IS NULL AND {row}attempts >= {row}max_attempts)
          OR {row}paused_reason IN {STUCK_PAUSES_SQL})"
    )
}

const UPSERT_SQL: &str = "ON CONFLICT(account_owner, category, key) DO UPDATE SET
     reason = excluded.reason, detail = excluded.detail, tries = backup_failures.tries + 1,
     listed = MAX(backup_failures.listed, excluded.listed, backup_failures.tries + 1 >= ";

/// The last column [`create_table`] adds.
const LAST_COLUMN: &str = "online_folders";

/// Whether this version has opened the database for writing yet. Until then (an app just updated whose sync has not
/// started) a read finds none of what this module keeps, and answers with nothing.
fn is_updated(conn: &Connection) -> Result<bool> {
    has_column(conn, "backup_pass_marks", LAST_COLUMN)
}

/// Create the table, the two indexes and the trigger (a re-open is a no-op), and take in the uploads an older version
/// left stopped.
pub(super) fn create_table(conn: &Connection) -> Result<()> {
    let fresh = !has_column(conn, "backup_failures", "key")?;
    ensure_column(conn, "backup_pass_marks", "finished_at_ms", "INTEGER")?;
    // NULL: no pass of it ended in a version that keeps this.
    ensure_column(conn, "backup_pass_marks", "left_count", "INTEGER")?;
    ensure_column(conn, "backup_pass_marks", "not_looked_at", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(conn, "backup_pass_marks", "online_files", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(conn, "backup_pass_marks", LAST_COLUMN, "INTEGER NOT NULL DEFAULT 0")?;
    let from_op = |row: &str| {
        format!(
            "INSERT INTO backup_failures (account_owner, category, key, reason, detail, tries, listed, queued, at_ms)
             SELECT json_extract({row}metadata_json, '$.backup.account_owner'), {row}backup_source_key,
                    json_extract({row}metadata_json, '$.backup.key'), COALESCE({row}paused_reason, 'gave_up'),
                    {row}last_error, 1, 1, 0, CAST(strftime('%s','now') AS INTEGER) * 1000"
        )
    };
    let named = |row: &str| {
        format!(
            "{row}backup_source_key IS NOT NULL
             AND json_extract({row}metadata_json, '$.backup.account_owner') IS NOT NULL
             AND json_extract({row}metadata_json, '$.backup.key') IS NOT NULL"
        )
    };
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS backup_failures (
             account_owner TEXT NOT NULL,
             category TEXT NOT NULL,
             key TEXT NOT NULL,
             reason TEXT NOT NULL,
             detail TEXT,
             tries INTEGER NOT NULL DEFAULT 1,
             listed INTEGER NOT NULL DEFAULT 0,
             queued INTEGER NOT NULL DEFAULT 0,
             at_ms INTEGER NOT NULL,
             PRIMARY KEY (account_owner, category, key)
         ) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS idx_operation_queue_backup_counts
             ON operation_queue(backup_source_key, paused_reason, attempts, max_attempts, origin)
             WHERE origin = 'backup';
         CREATE INDEX IF NOT EXISTS idx_operation_queue_backup_key
             ON operation_queue(backup_source_key, json_extract(metadata_json, '$.backup.key'))
             WHERE origin = 'backup';
         CREATE TRIGGER IF NOT EXISTS operation_queue_backup_stopped
         AFTER UPDATE OF attempts, paused_reason ON operation_queue
         WHEN NEW.origin = 'backup' AND json_valid(NEW.metadata_json) AND {stuck}
         BEGIN
             {insert} WHERE {named}
             {UPSERT_SQL} {TRIES_BEFORE_LISTED}), queued = 0, at_ms = excluded.at_ms;
         END;",
        stuck = stuck_sql("NEW."),
        insert = from_op("NEW."),
        named = named("NEW."),
    ))?;
    if fresh {
        conn.execute(
            &format!(
                "{} FROM operation_queue WHERE origin = 'backup' AND json_valid(metadata_json) AND {} AND {}
                 ON CONFLICT(account_owner, category, key) DO NOTHING",
                from_op(""),
                stuck_sql(""),
                named("")
            ),
            [],
        )?;
    }
    drop_rows_of_no_one(conn)?;
    Ok(())
}

/// Rows kept for an account that is not the one on this computer now: a version before 0.9.5 signed out or switched
/// accounts without knowing this table, and a row with no owner is nobody's. They are never shown or counted (`the
/// binding` would take them for another account's data), so they go. Every opening of the database comes here: without
/// a `WHERE`, SQLite empties the table by writing its first page again, also when nothing is in it, and that empties the
/// page cache of every other connection.
fn drop_rows_of_no_one(conn: &Connection) -> Result<()> {
    let owner = super::backup::owner_key_conn(conn)?;
    conn.execute(
        "DELETE FROM backup_failures WHERE ?1 IS NULL OR account_owner != ?1",
        params![owner],
    )?;
    Ok(())
}

/// What an upload that is dropped leaves behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupDropNote {
    /// It could not be backed up now, for this reason. `at_once`: said the first time; else only when it keeps
    /// happening (until then the file waits for the next pass).
    Failed { reason: &'static str, at_once: bool },
    /// Nothing is left to back up (the file is gone, or it is not on this device).
    Settled,
    /// Not this account's: nothing is noted.
    Nothing,
}

/// How many files of one backup wait, and how many could not be backed up. No file is in both.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackupUploadCounts {
    pub waiting: u64,
    pub failed: u64,
}

/// How the last pass of one backup ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackupPassEnd {
    /// Files it found and left for the next pass.
    pub left: u64,
    /// The last try could not look at the folder as a whole.
    pub not_looked_at: bool,
    /// What is not on this device and has no copy in the backup: files, and folders with all that is in them.
    pub online_files: u64,
    pub online_folders: u64,
}

/// One file (or folder) that could not be backed up.
#[derive(Clone, PartialEq, Eq)]
pub struct BackupFailure {
    pub category: String,
    /// Its path inside the backed-up folder, `/`-joined.
    pub key: String,
    pub reason: String,
    /// The error the queue kept (may name a file: never logged).
    pub detail: Option<String>,
}

/// Never a name or the error's text.
impl std::fmt::Debug for BackupFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupFailure").field("reason", &self.reason).finish()
    }
}

fn note_conn(
    conn: &Connection,
    (owner, category, key): (&str, &str, &str),
    reason: &str,
    at_once: bool,
    at_ms: i64,
) -> Result<()> {
    conn.execute(
        &format!(
            "INSERT INTO backup_failures (account_owner, category, key, reason, detail, tries, listed, queued, at_ms)
             VALUES (?1, ?2, ?3, ?4, NULL, 1, ?5, 0, ?6)
             {UPSERT_SQL} {TRIES_BEFORE_LISTED}), queued = 0, at_ms = excluded.at_ms"
        ),
        params![owner, category, key, reason, at_once, at_ms],
    )?;
    Ok(())
}

/// `key` is backed up, or nothing is left of it to back up.
pub(super) fn settle_conn(conn: &Connection, owner: &str, category: &str, key: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM backup_failures WHERE account_owner = ?1 AND category = ?2 AND key = ?3",
        params![owner, category, key],
    )?;
    Ok(())
}

/// `key` is in the queue again: while it is tried it stays on the list of what could not be backed up.
pub(super) fn queued_again_conn(conn: &Connection, owner: &str, category: &str, key: &str) -> Result<()> {
    conn.execute(
        "UPDATE backup_failures SET queued = 1 WHERE account_owner = ?1 AND category = ?2 AND key = ?3",
        params![owner, category, key],
    )?;
    Ok(())
}

fn count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

impl StateDb {
    /// Drop the claimed backup upload and its session with no record (its source changed, vanished or cannot be read
    /// now, ...) and note why, in one transaction: the next pass plans the file again. `false`: the op moved since the
    /// claim and nothing was written.
    pub fn drop_backup_op_noted(&self, op_id: &str, claim_id: &str, note: BackupDropNote) -> Result<bool> {
        let claim = ClaimId::parse(claim_id).map_err(StateDbError::into_sql)?;
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        type Named = (Option<String>, Option<String>, Option<String>);
        let named: Option<Named> = tx
            .query_row(
                "SELECT json_extract(metadata_json, '$.backup.account_owner'), backup_source_key,
                        json_extract(metadata_json, '$.backup.key')
                 FROM operation_queue WHERE op_id = ?1 AND origin = 'backup'",
                params![op_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let n = tx.execute(
            "DELETE FROM operation_queue WHERE op_id = ?1 AND claim_id = ?2 AND origin = 'backup'",
            params![op_id, claim.as_str()],
        )?;
        if n == 1 {
            tx.execute("DELETE FROM backup_upload_resume WHERE op_id = ?1", params![op_id])?;
            if let Some((Some(owner), Some(category), Some(key))) = named {
                match note {
                    BackupDropNote::Failed { reason, at_once } => {
                        let now = chrono::Utc::now().timestamp_millis();
                        note_conn(&tx, (&owner, &category, &key), reason, at_once, now)?;
                    }
                    BackupDropNote::Settled => settle_conn(&tx, &owner, &category, &key)?,
                    BackupDropNote::Nothing => {}
                }
            }
        }
        tx.commit()?;
        Ok(n == 1)
    }

    /// Items of `category` a pass could not back up (`(key, reason)`), said at once.
    pub fn note_backup_failures(&self, category: &str, items: &[(String, &'static str)], at_ms: i64) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some(owner) = owner_key_conn(&tx)? else {
            return Ok(());
        };
        for (key, reason) in items {
            note_conn(&tx, (&owner, category, key), reason, true, at_ms)?;
        }
        tx.commit()
    }

    /// A pass of `category` was through: every file it found is backed up, queued, or on the list of what could not
    /// be. `checked_at_ms` (server clock, when the pass began) is what the page says as the last backup: a file changed
    /// after it is not in it. What the list still holds from before `began_at_ms` (this device's clock) and has no
    /// upload was not found again (deleted, moved, or backed up meanwhile): it goes.
    pub fn finish_backup_pass(&self, category: &str, checked_at_ms: i64, began_at_ms: i64) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some(owner) = owner_key_conn(&tx)? else {
            return Ok(());
        };
        tx.execute(
            "INSERT INTO backup_pass_marks (account_owner, category, finished_at_ms) VALUES (?1, ?2, ?3)
             ON CONFLICT(account_owner, category) DO UPDATE SET finished_at_ms = excluded.finished_at_ms",
            params![owner, category, checked_at_ms],
        )?;
        // This pass queued every file it found again that had given up: one that is still given up was not found.
        tx.execute(
            "DELETE FROM operation_queue
             WHERE origin = 'backup' AND backup_source_key = ?2 AND claim_id IS NULL AND paused_reason IS NULL
               AND attempts >= max_attempts
               AND EXISTS (SELECT 1 FROM backup_failures f
                           WHERE f.account_owner = ?1 AND f.category = ?2 AND f.at_ms < ?3
                             AND f.key = json_extract(operation_queue.metadata_json, '$.backup.key'))",
            params![owner, category, began_at_ms],
        )?;
        super::reconcile::drop_orphaned_upload_resumes(&tx)?;
        tx.execute(
            "DELETE FROM backup_failures
             WHERE account_owner = ?1 AND category = ?2 AND at_ms < ?3
               AND NOT EXISTS (SELECT 1 FROM operation_queue q
                               WHERE q.origin = 'backup' AND q.backup_source_key = ?2
                                 AND json_extract(q.metadata_json, '$.backup.key') = +backup_failures.key)",
            params![owner, category, began_at_ms],
        )?;
        tx.commit()
    }

    /// A pass of `category` looked at the whole folder; what it left and what is not on this device.
    pub fn note_backup_pass_ran(&self, category: &str, end: &BackupPassEnd) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let Some(owner) = owner_key_conn(&conn)? else {
            return Ok(());
        };
        let number = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        conn.execute(
            "INSERT INTO backup_pass_marks (account_owner, category, left_count, not_looked_at, online_files, online_folders)
             VALUES (?1, ?2, ?3, 0, ?4, ?5)
             ON CONFLICT(account_owner, category) DO UPDATE SET left_count = excluded.left_count, not_looked_at = 0,
                 online_files = excluded.online_files, online_folders = excluded.online_folders",
            params![owner, category, number(end.left), number(end.online_files), number(end.online_folders)],
        )?;
        Ok(())
    }

    /// A pass of `category` could not look at the folder. What the pass before it left still waits.
    pub fn note_backup_not_looked_at(&self, category: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let Some(owner) = owner_key_conn(&conn)? else {
            return Ok(());
        };
        conn.execute(
            "INSERT INTO backup_pass_marks (account_owner, category, not_looked_at) VALUES (?1, ?2, 1)
             ON CONFLICT(account_owner, category) DO UPDATE SET not_looked_at = 1",
            params![owner, category],
        )?;
        Ok(())
    }

    /// How each backup's last pass ended.
    pub fn backup_pass_ends(&self) -> Result<BTreeMap<String, BackupPassEnd>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let Some(owner) = owner_key_conn(&conn)?.filter(|_| is_updated(&conn).unwrap_or(false)) else {
            return Ok(BTreeMap::new());
        };
        let mut stmt = conn.prepare(
            "SELECT category, COALESCE(left_count, 0), not_looked_at, online_files, online_folders
             FROM backup_pass_marks WHERE account_owner = ?1",
        )?;
        let rows = stmt.query_map(params![owner], |row| {
            let end = BackupPassEnd {
                left: count(row.get(1)?),
                not_looked_at: row.get(2)?,
                online_files: count(row.get(3)?),
                online_folders: count(row.get(4)?),
            };
            Ok((row.get(0)?, end))
        })?;
        rows.collect()
    }

    /// The backups that had a pass, none of which is known to have ended: an older version's, before the first pass of
    /// this one.
    pub fn backups_passed_before(&self) -> Result<std::collections::BTreeSet<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let Some(owner) = owner_key_conn(&conn)? else {
            return Ok(Default::default());
        };
        let not_ended = if is_updated(&conn)? {
            "AND finished_at_ms IS NULL AND left_count IS NULL"
        } else {
            ""
        };
        let mut stmt = conn.prepare(&format!(
            "SELECT category FROM backup_pass_marks
             WHERE account_owner = ?1 AND last_pass_at_ms IS NOT NULL {not_ended}"
        ))?;
        let rows = stmt.query_map(params![owner], |row| row.get(0))?;
        rows.collect()
    }

    /// `category` is read from another folder now: what waits from the old one goes (one being sent is left to end).
    pub fn drop_waiting_backup_uploads(&self, category: &str) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM operation_queue WHERE origin = 'backup' AND backup_source_key = ?1 AND claim_id IS NULL",
            params![category],
        )?;
        super::reconcile::drop_orphaned_upload_resumes(&tx)?;
        tx.commit()
    }

    /// When the last pass that was through began (server clock), by backup.
    pub fn backup_finished_at(&self) -> Result<BTreeMap<String, i64>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let Some(owner) = owner_key_conn(&conn)?.filter(|_| is_updated(&conn).unwrap_or(false)) else {
            return Ok(BTreeMap::new());
        };
        let mut stmt = conn.prepare(
            "SELECT category, finished_at_ms FROM backup_pass_marks
             WHERE account_owner = ?1 AND finished_at_ms IS NOT NULL",
        )?;
        let rows = stmt.query_map(params![owner], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect()
    }

    /// `category` is switched on or off, or read from another folder: no pass of it is through yet, and what could not
    /// be backed up before is found again by its next pass.
    pub fn forget_backup_outcome(&self, category: &str) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some(owner) = owner_key_conn(&tx)? else {
            return Ok(());
        };
        tx.execute(
            "UPDATE backup_pass_marks SET finished_at_ms = NULL, left_count = NULL, not_looked_at = 0, online_files = 0,
                 online_folders = 0
             WHERE account_owner = ?1 AND category = ?2",
            params![owner, category],
        )?;
        tx.execute(
            "DELETE FROM backup_failures WHERE account_owner = ?1 AND category = ?2",
            params![owner, category],
        )?;
        tx.commit()
    }

    /// Per backup, how many files wait and how many could not be backed up. Counts alone, from the indexes.
    pub fn backup_upload_counts(&self) -> Result<BTreeMap<String, BackupUploadCounts>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let Some(owner) = owner_key_conn(&conn)? else {
            return Ok(BTreeMap::new());
        };
        let mut waiting: BTreeMap<String, i64> = BTreeMap::new();
        let mut failed: BTreeMap<String, i64> = BTreeMap::new();
        let mut live = conn.prepare(&format!(
            "SELECT backup_source_key, SUM(attempts < max_attempts OR paused_reason IS NOT NULL)
             FROM operation_queue
             WHERE origin = 'backup' AND backup_source_key IS NOT NULL
               AND (paused_reason IS NULL OR paused_reason NOT IN {STUCK_PAUSES_SQL})
             GROUP BY backup_source_key"
        ))?;
        let rows = live.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?;
        for row in rows {
            let (category, n) = row?;
            waiting.insert(category, n);
        }
        if is_updated(&conn)? {
            let mut noted = conn.prepare(
                "SELECT category, SUM(listed), SUM(listed AND queued), SUM(NOT listed AND NOT queued)
                 FROM backup_failures WHERE account_owner = ?1 GROUP BY category",
            )?;
            let rows = noted.query_map(params![owner], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?;
            for row in rows {
                let (category, listed, listed_in_queue, waits_for_a_pass) = row?;
                *waiting.entry(category.clone()).or_default() += waits_for_a_pass - listed_in_queue;
                failed.insert(category, listed);
            }
        }
        let mut counts: BTreeMap<String, BackupUploadCounts> = BTreeMap::new();
        for (category, n) in waiting {
            counts.entry(category).or_default().waiting = count(n);
        }
        for (category, n) in failed {
            counts.entry(category).or_default().failed = count(n);
        }
        Ok(counts)
    }

    /// The first `limit` files that could not be backed up, by backup and path.
    pub fn backup_failures(&self, limit: u32) -> Result<Vec<BackupFailure>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let Some(owner) = owner_key_conn(&conn)?.filter(|_| is_updated(&conn).unwrap_or(false)) else {
            return Ok(Vec::new());
        };
        let mut stmt = conn.prepare(
            "SELECT category, key, reason, detail FROM backup_failures
             WHERE account_owner = ?1 AND listed = 1 ORDER BY category, key LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![owner, limit], |row| {
            Ok(BackupFailure {
                category: row.get(0)?,
                key: row.get(1)?,
                reason: row.get(2)?,
                detail: row.get(3)?,
            })
        })?;
        rows.collect()
    }

    /// "Try again" on one file (`(category, key)`), or on every file that could not be backed up (`None`): its stopped
    /// upload goes, so the next pass reads the file as it is now and queues it afresh; one that is in the queue already,
    /// or that the server has every byte of, is tried at once. The caller asks for that pass. An upload being sent right now is left alone.
    pub fn retry_backup_failures(&self, only: Option<(&str, &str)>) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some(owner) = owner_key_conn(&tx)? else {
            return Ok(());
        };
        let stuck = stuck_sql("");
        let finish = format!(
            "UPDATE operation_queue SET attempts = 0, next_retry_at = 0, paused_reason = NULL
             WHERE {stuck} AND {ALL_SENT_SQL} AND "
        );
        match only {
            Some((category, key)) => {
                let this = "origin = 'backup' AND claim_id IS NULL AND backup_source_key = ?1
                            AND json_extract(metadata_json, '$.backup.key') = ?2";
                tx.execute(&format!("{finish} {this}"), params![category, key])?;
                tx.execute(
                    &format!("DELETE FROM operation_queue WHERE {this} AND {stuck}"),
                    params![category, key],
                )?;
                tx.execute(
                    &format!(
                        "UPDATE operation_queue SET attempts = 0, next_retry_at = 0
                         WHERE {this} AND paused_reason IS NULL"
                    ),
                    params![category, key],
                )?;
                settle_conn(&tx, &owner, category, key)?;
            }
            None => {
                tx.execute(&format!("{finish} origin = 'backup' AND claim_id IS NULL"), [])?;
                tx.execute(
                    &format!("DELETE FROM operation_queue WHERE origin = 'backup' AND claim_id IS NULL AND {stuck}"),
                    [],
                )?;
                tx.execute(
                    "UPDATE operation_queue SET attempts = 0, next_retry_at = 0
                     WHERE origin = 'backup' AND claim_id IS NULL AND paused_reason IS NULL AND attempts > 0",
                    [],
                )?;
                tx.execute(
                    "DELETE FROM backup_failures WHERE account_owner = ?1 AND listed = 1",
                    params![owner],
                )?;
            }
        }
        super::reconcile::drop_orphaned_upload_resumes(&tx)?;
        tx.commit()
    }
}
