//! Which version the bytes in a Windows placeholder are of, as the row records it, for the whole-file fetch
//! (`windows_cf::fill_guard`): a placeholder that holds bytes of one version is never filled with another's.
//!
//! The record is `minted_object_version_id` (task 2180): the version the placeholder was minted from, and, from the
//! first byte a whole-file fetch puts in, the version that fetch serves. [`STALE_RANGES`] in its place says the bytes
//! are not of the version the server serves now (or nobody can say which they are): nothing more goes in until the
//! stale-ranges pass has emptied the placeholder (`state_db/stale_ranges.rs`).

use super::*;

/// No version id: the bytes on disk are to be emptied before anything is fetched into the placeholder again.
pub const STALE_RANGES: &str = "stale";

/// What the row records of the bytes in its placeholder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilledVersion {
    pub minted_object_version_id: Option<String>,
    /// The fetch candidate's version (`> 0`) and hash (`None`: more than one version, or not one that can be named).
    pub candidate: Option<(i64, Option<String>)>,
    /// The version of the agreed content, when there is any.
    pub agreed_version: Option<i64>,
}

fn mark_ranges_stale_conn(conn: &Connection, file_id: &str) -> Result<()> {
    super::sql::fold_agreed_into_candidate_conn(conn, file_id)?;
    conn.execute(
        "UPDATE files SET minted_object_version_id = ?2 WHERE file_id = ?1 AND item_kind = 'file'",
        params![file_id, STALE_RANGES],
    )?;
    Ok(())
}

/// `sync_state`: this and the id of a file the person asked for again ([`StateDb::ask_for_it_again`]). The value is the
/// file's last write then. It goes with the row (`new_in_share::create_trigger`) and with the account.
pub(super) const ASKED_AGAIN_KEY: &str = "asked_again:";

/// [`StateDb::mark_unwritten_ranges_stale`], in the caller's transaction.
fn mark_unwritten_ranges_stale_conn(tx: &Connection, file_id: &str) -> Result<Option<bool>> {
    let marked: Option<bool> = tx
        .query_row(
            "SELECT minted_object_version_id IS ?2 FROM files
             WHERE file_id = ?1 AND item_kind = 'file' AND status IN ('local', 'cloud_only', 'error')
               AND NOT EXISTS (SELECT 1 FROM operation_queue q WHERE q.file_id = files.file_id)
               AND NOT EXISTS (SELECT 1 FROM cf_poison p WHERE p.file_id = files.file_id)",
            params![file_id, STALE_RANGES],
            |row| row.get(0),
        )
        .optional()?;
    let Some(marked) = marked else {
        return Ok(None);
    };
    if !marked {
        mark_ranges_stale_conn(tx, file_id)?;
    }
    tx.execute("DELETE FROM held_edits WHERE file_id = ?1", params![file_id])?;
    Ok(Some(!marked))
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
impl StateDb {
    /// What `file_id`'s row records of its placeholder's bytes; empty when there is no row.
    pub fn filled_version(&self, file_id: &str) -> Result<FilledVersion> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn
            .query_row(
                "SELECT minted_object_version_id, fetched_min_version, fetched_hash, local_base_version,
                        local_hash IS NOT NULL
                 FROM files WHERE file_id = ?1",
                params![file_id],
                |row| {
                    let (fetched, hash): (i64, Option<String>) = (row.get(1)?, row.get(2)?);
                    let (base, agreed): (i64, bool) = (row.get(3)?, row.get(4)?);
                    Ok(FilledVersion {
                        minted_object_version_id: row.get(0)?,
                        candidate: (fetched > 0).then_some((fetched, hash)),
                        agreed_version: (agreed && base > 0).then_some(base),
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    /// The placeholder holds nothing and is about to be filled with the version `object_version_id` (`None`: the
    /// server names none).
    pub fn record_filling_version(&self, file_id: &str, object_version_id: Option<&str>) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE files SET minted_object_version_id = ?2
             WHERE file_id = ?1 AND minted_object_version_id IS NOT ?2",
            params![file_id, object_version_id],
        )?;
        Ok(())
    }

    /// Whether `file_id`'s row names another version than `object_version_id` for its placeholder, or none. No row (its
    /// listing is still to come) names nothing: `false`.
    pub fn names_another_version(&self, file_id: &str, object_version_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM files WHERE file_id = ?1 AND minted_object_version_id IS NOT ?2)",
            params![file_id, object_version_id],
            |row| row.get(0),
        )
    }

    /// The bytes on disk are not of the version the server serves: the stale-ranges pass empties them. Bytes that are
    /// only part of the file are no agreed content, so a recorded one joins the candidate (the rule names only rows
    /// without agreed content).
    pub fn mark_ranges_stale(&self, file_id: &str) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;
        mark_ranges_stale_conn(&tx, file_id)?;
        tx.commit()
    }

    /// [`Self::mark_ranges_stale`] for a file that only the engine marked as changed
    /// (`windows_cf::fill_guard::marked_by_the_engine`); the edit held for it is released in the same transaction, since
    /// the pass skips a file with one. A row that is marked already is not written again, so its `content_seq` stays.
    /// `Some`: marked, `true` when it was not yet. `None`: nothing was written, since an operation waits for the file, a
    /// failed fetch wrote into it (the poison sweep's), or its row is mid-transfer, in conflict or gone.
    pub fn mark_unwritten_ranges_stale(&self, file_id: &str) -> Result<Option<bool>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let marked = mark_unwritten_ranges_stale_conn(&tx, file_id)?;
        tx.commit()?;
        Ok(marked)
    }

    /// The person wants `file_id`'s partly downloaded file again, as Beebeeb has it: the part on disk, last written at
    /// `written`, is given up. It is marked for the stale-ranges pass, and a write after this makes it a change again
    /// ([`Self::asked_again_at`]). `false`: nothing was written, since the file is not held for that any more.
    pub fn ask_for_it_again(&self, file_id: &str, written: u64) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if !super::held_overview::download_again_conn(&tx, file_id)?
            || mark_unwritten_ranges_stale_conn(&tx, file_id)?.is_none()
        {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1 || ?2, ?3) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![ASKED_AGAIN_KEY, file_id, written.to_string()],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// The last write of `file_id`'s file when the person asked for it again, if they did.
    pub fn asked_again_at(&self, file_id: &str) -> Result<Option<u64>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let at: Option<String> = conn
            .prepare_cached("SELECT value FROM sync_state WHERE key = ?1 || ?2")?
            .query_row(params![ASKED_AGAIN_KEY, file_id], |row| row.get(0))
            .optional()?;
        Ok(at.and_then(|at| at.parse().ok()))
    }

    /// Whether the placeholder of an online-only file may hold bytes: a fetch recorded some, or nobody can say.
    pub fn may_hold_fetched_bytes(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM files WHERE file_id = ?1 AND fetched_min_version != 0)",
            params![file_id],
            |row| row.get(0),
        )
    }

    /// A streamed download ended whole: its candidate, recorded under `placeholder_hash` before its first byte, gets
    /// the hash its bytes turned out to have. Only while the candidate is still that download's.
    pub fn name_streamed_candidate(
        &self,
        file_id: &str,
        version: i64,
        placeholder_hash: &str,
        hash: &str,
    ) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn.execute(
            "UPDATE files SET fetched_hash = ?4
             WHERE file_id = ?1 AND local_hash IS NULL AND fetched_min_version = ?2 AND fetched_hash = ?3",
            params![file_id, version, placeholder_hash, hash],
        )? == 1)
    }

    /// The files whose download failed or was refused, and which may have become whole on disk since (a program wrote
    /// the rest): in error, or online-only with a held edit. Nothing queued for them, not poisoned.
    pub fn list_ended_downloads_to_settle(&self) -> Result<Vec<(String, String, FileStatus, i64)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT file_id, path, status, size_bytes FROM (
                 SELECT file_id, path, status, size_bytes FROM files WHERE status = 'error' AND item_kind = 'file'
                 UNION ALL
                 SELECT f.file_id, f.path, f.status, f.size_bytes
                 FROM held_edits h CROSS JOIN files f ON f.file_id = h.file_id
                 WHERE f.status = 'cloud_only' AND f.item_kind = 'file'
             ) AS ended
             WHERE NOT EXISTS (SELECT 1 FROM operation_queue q WHERE q.file_id = ended.file_id)
               AND NOT EXISTS (SELECT 1 FROM cf_poison p WHERE p.file_id = ended.file_id)",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                FileStatus::from_str(&row.get::<_, String>(2)?),
                row.get(3)?,
            ))
        })?;
        rows.collect()
    }
}
