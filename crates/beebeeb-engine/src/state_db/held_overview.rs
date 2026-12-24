//! Task 2524: what the engine holds back from sending, as This PC lists it: the held edits whose base is not known one
//! row each (capped), and the files whose agreed content is not recorded (`content_unknown`) as ONE count with the
//! first few names. That reason is the hydrated-before-0.8.13 population (task 2191): one PC held 28,224 files, mostly
//! untouched, so a row each would bury the few real problems (the review feed collapses them the same way).

use super::*;

/// How many `content_unknown` names the summary carries.
pub const HELD_UNCHECKED_NAMES: u32 = 5;

/// `(file_id, path, reason, detected_at, version)`. `version` (0.9.4): the file's version Keep both is chosen against,
/// only where it can be ([`KEEP_BOTH_HELD_SQL`]).
pub type HeldRow = (String, String, String, i64, Option<i64>);

/// 0.9.4: a held edit (`held`, its row `file`) that Keep both can end: its base is not known, nothing is queued for the
/// file, and the account has a version after the first, so the bytes here can be put on record as older than it
/// ([`StateDb::held_edit_kept_beside`]). Not on macOS, where Finder's copy is the File Provider's.
const KEEP_BOTH_HELD_SQL: &str = "held.reason = 'base_unknown' AND file.status = 'local' AND file.item_kind = 'file'
     AND file.current_version > 1
     AND NOT EXISTS (SELECT 1 FROM operation_queue AS q WHERE q.file_id = file.file_id)";

/// The held edits as This PC lists them ([`StateDb::held_edit_overview`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeldEdits {
    /// Every held edit but a `content_unknown` one, oldest first, at most the read's limit.
    pub each: Vec<HeldRow>,
    /// How many `content_unknown` files are held (all of them, whatever the limit).
    pub unchecked: i64,
    /// The first [`HELD_UNCHECKED_NAMES`] of them, oldest first: `(file_id, path, detected_at)`.
    pub unchecked_first: Vec<(String, String, i64)>,
}

impl HeldEdits {
    /// When the scan first found the held edit a problem row stands for (`held:<file id>`, or the summary's
    /// `held:content_unknown`: the oldest `content_unknown` one); 0 when not known.
    pub fn detected_at(&self, problem_id: &str) -> i64 {
        match problem_id.strip_prefix("held:") {
            Some("content_unknown") => self.unchecked_first.first().map_or(0, |f| f.2),
            Some(file_id) => self.each.iter().find(|h| h.0 == file_id).map_or(0, |h| h.3),
            None => 0,
        }
    }
}

impl StateDb {
    /// Task 2524: the held edits whose file still has a row, split as [`HeldEdits`] says; `limit` caps `each`.
    /// One read transaction, so the count and the names are the same moment's.
    pub fn held_edit_overview(&self, limit: u32) -> Result<HeldEdits> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;
        let each = {
            let mut stmt = tx.prepare(&format!(
                "SELECT held.file_id, file.path, held.reason, held.detected_at,
                        CASE WHEN {KEEP_BOTH_HELD_SQL} THEN file.current_version END
                 FROM held_edits AS held JOIN files AS file ON file.file_id = held.file_id
                 WHERE held.reason != 'content_unknown'
                 ORDER BY held.detected_at, held.file_id LIMIT ?1"
            ))?;
            stmt.query_map(params![i64::from(limit)], |row| {
                let version: Option<i64> = row.get(4)?;
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    version.filter(|_| cfg!(not(target_os = "macos"))),
                ))
            })?
            .collect::<Result<Vec<_>>>()?
        };
        let unchecked: i64 = tx.query_row(
            "SELECT COUNT(*) FROM held_edits AS held JOIN files AS file ON file.file_id = held.file_id
             WHERE held.reason = 'content_unknown'",
            [],
            |row| row.get(0),
        )?;
        let unchecked_first = {
            let mut stmt = tx.prepare(
                "SELECT held.file_id, file.path, held.detected_at
                 FROM held_edits AS held JOIN files AS file ON file.file_id = held.file_id
                 WHERE held.reason = 'content_unknown'
                 ORDER BY held.detected_at, held.file_id LIMIT ?1",
            )?;
            stmt.query_map(params![i64::from(HELD_UNCHECKED_NAMES)], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<Result<Vec<_>>>()?
        };
        tx.commit()?;
        Ok(HeldEdits {
            each,
            unchecked,
            unchecked_first,
        })
    }
    /// 0.9.4: how many held edits This PC lists one by one (all but the `content_unknown` ones), for the tray.
    pub fn held_edit_count(&self) -> Result<i64> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "SELECT COUNT(*) FROM held_edits AS held JOIN files AS file ON file.file_id = held.file_id
             WHERE held.reason != 'content_unknown'",
        )?
        .query_row([], |row| row.get(0))
    }

    /// 0.9.4: Keep both may be chosen for `file_id`'s held edit now, its file still at `shown`.
    pub fn held_edit_can_be_kept_beside(&self, file_id: &str, shown: i64) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        kept_beside_conn(&conn, file_id, shown)
    }

    /// 0.9.4 (Keep both on a held edit): the bytes at the file's place, which hash to `hash`, are in a new file beside it
    /// now. In one transaction the edit is no longer held and those bytes are on record as older than the account's
    /// version, so the stale-copy pass brings the entry to that version, and only while it still holds exactly them; an
    /// edit made after this is sent on the older version, which asks the two-versions question. `false`: it moved since
    /// `shown`; nothing was written and the edit stays held.
    pub fn held_edit_kept_beside(&self, file_id: &str, shown: i64, hash: &str) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if !kept_beside_conn(&tx, file_id, shown)? {
            return Ok(false);
        }
        tx.execute(
            "UPDATE files SET local_base_version = ?2, local_hash = ?3, fetched_min_version = 0, fetched_hash = NULL
             WHERE file_id = ?1",
            params![file_id, shown - 1, hash],
        )?;
        tx.execute("DELETE FROM held_edits WHERE file_id = ?1", params![file_id])?;
        tx.commit()?;
        Ok(true)
    }
}

fn kept_beside_conn(conn: &Connection, file_id: &str, shown: i64) -> Result<bool> {
    conn.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM held_edits AS held JOIN files AS file ON file.file_id = held.file_id
             WHERE held.file_id = ?1 AND file.current_version = ?2 AND {KEEP_BOTH_HELD_SQL})"
        ),
        params![file_id, shown],
        |row| row.get(0),
    )
}
