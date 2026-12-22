//! An edit in the sync folder that the server refused because the file moved on: which parked operations may be ended
//! by keeping both, and the one transaction that ends them (`engine_bridge/keep_both_edit.rs` makes the copy first).
//!
//! Such an operation has no write id, so none of the ways out of a parked save (`parked_exit`, `superseded`, the
//! review feed) names it: it stayed parked for ever, also the ones an older version parked. The rule is ONE
//! condition, read when the pass lists and again inside the transaction, so whatever came in between (a retry, a
//! later save, a move, a trash) wins and nothing is written.
//!
//! What the place holds after the copy was made is recorded as the content agreed at the edit's OLD base, never at
//! the new version: the stale-copy pass then brings exactly those bytes to the current version, and any later change
//! goes up as an edit on the old base, is refused again and is kept both again.

use super::*;

/// The class of operation, on an `operation_queue` row under the alias `$op`: a sync-folder edit (no write id, never
/// a backup) parked on a stale base, not claimed and not paused.
macro_rules! parked_edit {
    ($op:literal) => {
        concat!(
            $op, ".kind = 'upload_version' AND ", $op, ".write_id IS NULL AND ", $op, ".last_error_class = 'stale_base' AND ",
            $op, ".attempts >= ", $op, ".max_attempts AND ", $op, ".claim_id IS NULL AND ", $op, ".paused_reason IS NULL AND ",
            $op, ".base_version > 0 AND ", $op, ".origin = 'sync' AND ", $op, ".backup_source_key IS NULL"
        )
    };
}

/// The rule, as the alias `this`: the newest such operation of its file, and
/// - nothing else queued for the file but a download, or older ones of the same class (they go with it);
/// - no completion recorded (then the server has the bytes) and no save of this PC's own in the place;
/// - the file's row is a plain one, not in the Trash and not in the older conflict flow;
/// - no folder above it is being trashed or moved on this PC (as `DECIDABLE_PARKED_SQL`).
const KEEPABLE_SQL: &str = concat!(
    parked_edit!("this"),
    " AND NOT EXISTS (SELECT 1 FROM operation_queue AS other
                      WHERE other.file_id = this.file_id AND other.op_id != this.op_id
                        AND other.kind NOT IN ('hydrate_file', 'pin_tree')
                        AND NOT (other.rowid < this.rowid AND ",
    parked_edit!("other"),
    "))
    AND NOT EXISTS (SELECT 1 FROM upload_resume AS resume JOIN operation_queue AS sent ON sent.op_id = resume.op_id
                    WHERE sent.file_id = this.file_id AND resume.completed_version IS NOT NULL)
    AND NOT EXISTS (SELECT 1 FROM place_writes AS own WHERE own.file_id = this.file_id)
    AND file.item_kind = 'file' AND file.path != '' AND file.status IN ('error', 'uploading', 'local', 'cloud_only')
    AND NOT EXISTS (
        WITH RECURSIVE above(id, depth) AS (
            SELECT parent_id, 1 FROM files WHERE file_id = this.file_id
            UNION ALL
            SELECT folder.parent_id, above.depth + 1 FROM files AS folder JOIN above ON folder.file_id = above.id
             WHERE above.depth < 512)
        SELECT 1 FROM above
         WHERE above.depth >= 512
            OR EXISTS (SELECT 1 FROM files AS folder WHERE folder.file_id = above.id AND folder.status = 'trashing')
            OR EXISTS (SELECT 1 FROM operation_queue AS moving
                       WHERE moving.file_id = above.id AND moving.kind IN ('trash_file', 'move_file', 'rename_file')))"
);

/// One edit the rule names, as it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedEdit {
    pub op_id: String,
    pub file_id: String,
    pub path: String,
    pub parent_id: Option<String>,
    pub payload_path: Option<String>,
    pub base_version: i64,
    pub created_at: i64,
    pub current_version: i64,
    /// The content this PC and the server agreed on last, or the fetched candidate when none is recorded.
    pub agreed_hash: Option<String>,
}

/// What the file's place holds, now that the edit is safe elsewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceHolds<'a> {
    /// These bytes, which the copy beside it has too: agreed at the edit's old base.
    Copied(&'a str),
    /// The content agreed before the edit.
    Agreed,
    /// The server's own version: the edit had arrived after all.
    Current(&'a str),
    /// Nothing: the file is gone, or its placeholder holds no bytes.
    Nothing,
}

/// The version that refused the edit, as the server describes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefusingVersion<'a> {
    pub version: i64,
    pub size_bytes: i64,
    pub modified_at: Option<i64>,
    pub object_version_id: Option<&'a str>,
    /// The file has another name or folder there. The pull passed over the row, so a full list is asked for.
    pub moved: bool,
}

/// The refused edits by their own index, then each one's row: without it every tick reads the whole queue. That index is
/// not made on a Mac (`schema.rs`), which never asks this.
const REFUSED_EDITS_SQL: &str = if cfg!(target_os = "macos") {
    "operation_queue AS this JOIN files AS file ON file.file_id = this.file_id"
} else {
    "operation_queue AS this INDEXED BY idx_operation_queue_refused_edit
             CROSS JOIN files AS file ON file.file_id = this.file_id"
};

impl StateDb {
    /// Up to `limit` edits the rule names, oldest first.
    pub fn list_refused_edits(&self, limit: usize) -> Result<Vec<RefusedEdit>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&format!(
            "SELECT this.op_id, this.file_id, file.path, file.parent_id, this.payload_path, this.base_version,
                    this.created_at, file.current_version, COALESCE(file.local_hash, file.fetched_hash)
             FROM {REFUSED_EDITS_SQL}
             WHERE {KEEPABLE_SQL} ORDER BY this.rowid LIMIT ?1"
        ))?;
        let rows = stmt.query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
            Ok(RefusedEdit {
                op_id: row.get(0)?,
                file_id: row.get(1)?,
                path: row.get(2)?,
                parent_id: row.get(3)?,
                payload_path: row.get(4)?,
                base_version: row.get(5)?,
                created_at: row.get(6)?,
                current_version: row.get(7)?,
                agreed_hash: row.get(8)?,
            })
        })?;
        rows.collect()
    }

    /// M13: nothing of the refused edit `op_id` can be kept, as its staged copy is damaged: it is parked for that.
    pub fn refused_edit_is_damaged(&self, op_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn.execute(
            &format!(
                "UPDATE operation_queue SET last_error_class = ?2
                 WHERE op_id IN (SELECT this.op_id FROM operation_queue AS this WHERE this.op_id = ?1 AND {})",
                parked_edit!("this")
            ),
            params![op_id, ParkReason::PayloadDamaged.as_str()],
        )? > 0)
    }

    /// End `edit` and the older ones of its file, in one transaction: the operations go, the row reads what the place
    /// holds and the server's version, size and time. The caller has the edit's bytes in a flushed copy first (or knows
    /// that the server has them). Returns the staged copies released, to unlink after this; `None`: the rule no longer
    /// names the edit as it was read, and nothing was written.
    pub fn retire_refused_edit(
        &self,
        edit: &RefusedEdit,
        place: PlaceHolds<'_>,
        server: &RefusingVersion<'_>,
    ) -> Result<Option<Vec<String>>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let same: bool = tx.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM operation_queue AS this JOIN files AS file ON file.file_id = this.file_id
                 WHERE this.op_id = ?1 AND this.file_id = ?2 AND file.path = ?3 AND file.current_version <= ?4
                   AND COALESCE(file.local_hash, file.fetched_hash) IS ?5 AND {KEEPABLE_SQL})"
            ),
            params![edit.op_id, edit.file_id, edit.path, server.version, edit.agreed_hash],
            |row| row.get(0),
        )?;
        if !same {
            return Ok(None);
        }
        let ops: Vec<String> = {
            let mut stmt = tx.prepare(&format!(
                "SELECT this.op_id FROM operation_queue AS this WHERE this.file_id = ?1 AND {}",
                parked_edit!("this")
            ))?;
            let rows = stmt.query_map(params![edit.file_id], |row| row.get(0))?;
            rows.collect::<Result<_>>()?
        };
        let mut released = Vec::new();
        for op_id in ops {
            released.extend(retire_parked_conn(&tx, &op_id)?);
        }
        tx.execute("DELETE FROM held_edits WHERE file_id = ?1", params![edit.file_id])?;
        // `remote_updated_at` stays: the list asked for below applies a missed name or folder by it.
        tx.execute(
            "UPDATE files SET current_version = ?2, size_bytes = ?3, modified_at = COALESCE(?4, modified_at),
                              current_object_version_id = ?5, version_filled = 0
             WHERE file_id = ?1",
            params![
                edit.file_id,
                server.version,
                server.size_bytes,
                server.modified_at,
                server.object_version_id
            ],
        )?;
        let agreed = match place {
            PlaceHolds::Copied(hash) => Some((edit.base_version, Some(hash))),
            PlaceHolds::Current(hash) => Some((server.version, Some(hash))),
            // Its version as recorded; content of an unknown one is never newer than the edit's base.
            PlaceHolds::Agreed => Some((edit.base_version, None)),
            PlaceHolds::Nothing => None,
        };
        match agreed {
            Some((version, Some(hash))) => tx.execute(
                "UPDATE files SET status = 'local', local_base_version = ?2, local_hash = ?3,
                                  fetched_min_version = 0, fetched_hash = NULL
                 WHERE file_id = ?1",
                params![edit.file_id, version, hash],
            )?,
            Some((version, None)) => tx.execute(
                "UPDATE files SET status = 'local', local_hash = COALESCE(local_hash, fetched_hash),
                        local_base_version = CASE WHEN local_hash IS NULL AND fetched_min_version > 0 THEN fetched_min_version
                                                  WHEN local_hash IS NOT NULL AND local_base_version > 0 THEN local_base_version
                                                  ELSE ?2 END,
                        fetched_min_version = 0, fetched_hash = NULL
                 WHERE file_id = ?1",
                params![edit.file_id, version],
            )?,
            // The trigger folds the agreed content into the fetch candidate, as for any emptied placeholder.
            None => tx.execute(
                "UPDATE files SET status = 'cloud_only', cache_path = NULL, cache_bytes = 0 WHERE file_id = ?1",
                params![edit.file_id],
            )?,
        };
        if server.moved {
            Self::request_resnapshot_conn(&tx)?;
        }
        tx.commit()?;
        Ok(Some(released))
    }
}
