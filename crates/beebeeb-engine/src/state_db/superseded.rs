//! A save made in the app that the server refused because the file moved on stays parked until something replaces it
//! (finding S5): the person's answer in the open window, or a later save of the same window that landed. This retires
//! such a save in the SAME transaction as what replaces it (review-169 #3, as Keep both retires a parked write).
//!
//! Which saves a write may replace: only the ones the caller names, which are the saves its own window queued
//! (`app/viewer_edit_api.rs`, per opening). Of those, one is retired only while all of this holds, read here:
//! - it is a content write of that file with a write id, not being sent (unclaimed), with no completion recorded;
//! - the file is past its base (someone else saved first). A save that chains on an earlier one of the same base
//!   passes nothing here and retires nothing;
//! - nothing the caller did not name was queued for the file after any named one (a save from Explorer or Finder, a
//!   move, a trash): then nothing at all is retired.
//!
//! Each staged copy is released in the journal ([`retire_parked_conn`]); the caller unlinks the returned paths after
//! its commit. Op ids only: no name, path or byte is logged.

use super::*;

/// The window's own saves of `file_id` that a write replaces.
#[derive(Debug, Clone, Copy)]
pub struct Superseded<'a> {
    /// The file the saves were made of (for Keep both, the original: not the new copy).
    pub file_id: &'a str,
    pub op_ids: &'a [String],
}

/// Named (`?1`, a JSON list of op ids) content writes of the file `?2` that a write may replace, as the alias `this`.
const REPLACEABLE_SQL: &str = "this.op_id IN (SELECT value FROM json_each(?1)) AND this.file_id = ?2
    AND this.kind = 'upload_version' AND this.write_id IS NOT NULL AND this.claim_id IS NULL
    AND this.base_version IS NOT NULL
    AND this.base_version < (SELECT current_version FROM files WHERE file_id = this.file_id)
    AND NOT EXISTS (SELECT 1 FROM upload_resume AS resume
                    WHERE resume.op_id = this.op_id AND resume.completed_version IS NOT NULL)";

fn ids_json(op_ids: &[String]) -> Result<String> {
    serde_json::to_string(op_ids).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

/// Retire the replaceable saves of `superseded` that also match `extra`, newest first, in the caller's transaction.
/// Returns the staged copies released.
fn retire_matching_conn<C: std::ops::Deref<Target = Connection>>(
    tx: &C,
    superseded: &Superseded<'_>,
    extra: &str,
) -> Result<Vec<String>> {
    if superseded.op_ids.is_empty() {
        return Ok(Vec::new());
    }
    let named = ids_json(superseded.op_ids)?;
    let unnamed_newer: bool = tx.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM operation_queue AS other
             WHERE other.file_id = ?2 AND other.kind NOT IN ('hydrate_file', 'pin_tree')
               AND other.op_id NOT IN (SELECT value FROM json_each(?1))
               AND other.rowid > (SELECT MIN(named.rowid) FROM operation_queue AS named
                                  WHERE named.file_id = ?2 AND named.op_id IN (SELECT value FROM json_each(?1))))",
        params![named, superseded.file_id],
        |row| row.get(0),
    )?;
    if unnamed_newer {
        return Ok(Vec::new());
    }
    let replaced: Vec<String> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT this.op_id FROM operation_queue AS this WHERE {REPLACEABLE_SQL}{extra} ORDER BY this.rowid DESC"
        ))?;
        let rows = stmt.query_map(params![named, superseded.file_id], |row| row.get(0))?;
        rows.collect::<Result<Vec<_>>>()?
    };
    let mut released = Vec::new();
    for op_id in replaced {
        released.extend(retire_parked_conn(tx, &op_id)?);
    }
    Ok(released)
}

/// The retirement inside the transaction of the write that replaces the saves (the person's answer).
pub(super) fn retire_superseded_conn<C: std::ops::Deref<Target = Connection>>(
    tx: &C,
    superseded: &Superseded<'_>,
) -> Result<Vec<String>> {
    retire_matching_conn(tx, superseded, "")
}

impl StateDb {
    /// Keep theirs: the person drops the edit, and nothing replaces it. One transaction. Returns the staged copies
    /// released, for the caller to unlink.
    pub fn retire_dropped_saves(&self, superseded: &Superseded<'_>) -> Result<Vec<String>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let released = retire_superseded_conn(&tx, superseded)?;
        if !released.is_empty() {
            // The row still has the dropped save's size and time, and the pull passed over the version that refused it.
            Self::request_resnapshot_conn(&tx)?;
        }
        tx.commit()?;
        Ok(released)
    }

    /// The files whose refused save (parked on a stale base) has no choices yet, because this PC has not seen the
    /// version that refused it. At most 20, any of them: one the server never answers for does not hold up the rest.
    #[cfg(not(target_os = "macos"))]
    pub fn refused_saves_without_newer_version(&self) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT DISTINCT op.file_id FROM operation_queue AS op JOIN files AS file ON file.file_id = op.file_id
             WHERE op.kind = 'upload_version' AND op.write_id IS NOT NULL AND op.claim_id IS NULL
               AND op.last_error_class = 'stale_base' AND op.attempts >= op.max_attempts
               AND file.current_version <= op.base_version AND file.status != 'trashing'
             ORDER BY RANDOM() LIMIT 20",
        )?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.collect()
    }

    /// A later save of the same window landed: its version holds the earlier ones, so those still parked on a stale
    /// base go (one that was being sent when the answer was given is caught here). `earlier`: the window's saves
    /// queued before the landed one. Returns the staged copies released, for the caller to unlink.
    pub fn retire_overtaken_saves(&self, earlier: &Superseded<'_>) -> Result<Vec<String>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let parked = " AND this.last_error_class = 'stale_base' AND this.attempts >= this.max_attempts";
        let released = retire_matching_conn(&tx, earlier, parked)?;
        tx.commit()?;
        Ok(released)
    }
}
