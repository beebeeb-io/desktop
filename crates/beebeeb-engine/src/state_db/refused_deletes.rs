//! 0.9.4: the deletes that are not done. The server refused one, or its tries are used up: it leaves the queue, and the
//! item is here again with all that went with it ([`StateDb::drop_refused_trash`]). It is never asked again by itself, so
//! nothing of it is in the queue; one line per item in `sync_state` lists it for the person until they take it off the
//! list, or delete the item after all.

use super::*;

const KEY: &str = "refused_delete:";
/// The first key behind all of [`KEY`]: a range, so the read goes by the primary key.
const KEY_END: &str = "refused_delete;";

/// How a delete ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeleteEnd {
    /// The server refused it. `false`: its tries are used up.
    pub refused: bool,
    /// The item is what somebody else shared itself, not something in a shared folder.
    pub share_root: bool,
    pub at: i64,
}

/// One delete that was not done, of an item that is here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedDelete {
    pub file_id: String,
    /// Where the item is now.
    pub path: String,
    pub is_dir: bool,
    pub end: DeleteEnd,
}

/// The lines whose item is here. One that is in the Trash again has a new delete, and one without a row is gone.
const LISTED: &str = "FROM sync_state CROSS JOIN files ON files.file_id = substr(sync_state.key, length(?1) + 1)
     WHERE sync_state.key >= ?1 AND sync_state.key < ?2 AND files.status != 'trashing'";

pub(super) fn note_refused_delete_conn(conn: &Connection, file_id: &str, end: DeleteEnd) -> Result<()> {
    conn.execute(
        "INSERT INTO sync_state (key, value) VALUES (?1 || ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![
            KEY,
            file_id,
            serde_json::json!({ "refused": end.refused, "share_root": end.share_root, "at": end.at }).to_string()
        ],
    )?;
    Ok(())
}

impl StateDb {
    /// The deletes that were not done, at most `limit`.
    pub fn refused_deletes(&self, limit: usize) -> Result<Vec<RefusedDelete>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(&format!(
            "SELECT files.file_id, files.path, files.item_kind = 'folder', sync_state.value {LISTED}
              ORDER BY sync_state.key LIMIT ?3"
        ))?
        .query_map(params![KEY, KEY_END, i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
            let end: serde_json::Value = serde_json::from_str(&row.get::<_, String>(3)?).unwrap_or_default();
            Ok(RefusedDelete {
                file_id: row.get(0)?,
                path: row.get(1)?,
                is_dir: row.get(2)?,
                end: DeleteEnd {
                    refused: end["refused"].as_bool().unwrap_or(true),
                    share_root: end["share_root"].as_bool().unwrap_or(false),
                    at: end["at"].as_i64().unwrap_or(0),
                },
            })
        })?
        .collect()
    }

    /// How many [`Self::refused_deletes`] lists.
    pub fn refused_delete_count(&self) -> Result<u32> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(&format!("SELECT COUNT(*) {LISTED}"))?
            .query_row(params![KEY, KEY_END], |row| row.get(0))
    }

    /// The person took it off the list, or the item went to the Trash after all. `false`: it was not listed.
    pub fn forget_refused_delete(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn.execute("DELETE FROM sync_state WHERE key = ?1 || ?2", params![KEY, file_id])? > 0)
    }

    /// The deletes an older version left at rest: refused, or out of tries, with the item hidden here while it is still
    /// in the account. The next `limit` of them end as a refused delete does now. Not one that waits for its folder,
    /// which is in the Trash itself, nor one of an item the server does not have. Returns how many: fewer than `limit`
    /// means that was all. Nothing that is due, waits its time or for a sign-in is among them.
    pub fn take_back_stopped_deletes(&self, limit: usize, now: i64) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let stopped: Vec<(String, String, bool, bool)> = tx
            .prepare(&format!(
                "SELECT q.op_id, q.file_id, q.paused_reason IS NOT NULL,
                        COALESCE(f.namespace = 'shared_with_me' AND f.shared_root_id = f.file_id, 0)
                   FROM operation_queue q LEFT JOIN files f ON f.file_id = q.file_id
                  WHERE q.kind = 'trash_file' AND q.origin IS NOT 'backup' AND q.claim_id IS NULL
                    AND q.file_id IS NOT NULL
                    AND (q.paused_reason = 'permission'
                         OR (q.paused_reason IS NULL AND q.attempts >= q.max_attempts
                             AND COALESCE(q.last_error, '') != '{STOPPED_PARENT_TRASHED}'
                             AND COALESCE(q.last_error, '') NOT LIKE '%404 Not Found%'))
                  ORDER BY q.rowid LIMIT ?1"
            ))?
            .query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<Result<_>>()?;
        for (op_id, file_id, refused, share_root) in &stopped {
            let end = DeleteEnd { refused: *refused, share_root: *share_root, at: now };
            super::trash_fold::end_trash_conn(&tx, op_id, file_id, Some(end))?;
        }
        tx.commit()?;
        Ok(stopped.len())
    }
}
