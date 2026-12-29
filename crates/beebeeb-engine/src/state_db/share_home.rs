//! What stays here of a share that ended goes to the account's own top level (`engine_bridge::share_home` decides and
//! orders it).
//! Owns: the reads that go before it, and the parts of the transaction that puts the new file in the place of the change.
//! Must not: log a name or a path.

use super::*;

/// The newest change of a file, resting with Keep both as a way out, and the version its file is at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestingSave {
    pub op_id: String,
    pub shown_version: i64,
}

impl StateDb {
    /// The newest change of `file_id` that has a write id, when Keep both may settle it now.
    pub fn resting_save_of(&self, file_id: &str) -> Result<Option<RestingSave>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let newest: Option<(String, i64)> = conn
            .prepare_cached(
                "SELECT q.op_id, file.current_version
                 FROM operation_queue AS q JOIN files AS file ON file.file_id = q.file_id
                 WHERE q.file_id = ?1 AND q.write_id IS NOT NULL AND q.kind IN ('upload_version', 'upload_file')
                 ORDER BY q.rowid DESC LIMIT 1",
            )?
            .query_row(params![file_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        let Some((op_id, shown_version)) = newest else {
            return Ok(None);
        };
        Ok(settleable_at_conn(&conn, &op_id, shown_version, ParkedSettle::KeepBoth)?
            .then_some(RestingSave { op_id, shown_version }))
    }

    /// The names at the account's own top level, lowercased: a share and an item in the Trash take none.
    pub fn names_at_the_top(&self) -> Result<HashSet<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(
            "SELECT path FROM files
             WHERE parent_id IS NULL AND status != 'trashing' AND namespace != 'shared_with_me'
               AND TRIM(path, '/') NOT LIKE '%/%'",
        )?;
        let mut names = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .map(|path| path.map(|path| path_leaf(&path).to_lowercase()))
            .collect::<Result<HashSet<String>>>()?;
        names.insert(crate::shared_container::NAME.to_lowercase());
        Ok(names)
    }
}

/// The change `op_id` and the earlier ones it names one after the other: each holds the words of the one before it. An
/// earlier change it does not name may hold others and stays, and so does the create of a new item. They go in the
/// caller's transaction ([`retire_parked_conn`]). `row_goes`: the row of the file goes right after this. Returns their
/// staged copies, that of `op_id` first, for the caller to unlink after the commit.
pub(super) fn retire_with_its_chain_conn<C: std::ops::Deref<Target = Connection>>(
    tx: &C,
    op_id: &str,
    row_goes: bool,
) -> Result<Vec<String>> {
    let file_id: Option<String> =
        tx.query_row("SELECT file_id FROM operation_queue WHERE op_id = ?1", params![op_id], |row| row.get(0))?;
    let chain: Vec<(String, Option<String>)> = tx
        .prepare_cached(&format!(
            "WITH RECURSIVE chain(op_id, write_id, after_write_id, depth) AS (
                 SELECT op_id, write_id, after_write_id, 0 FROM operation_queue WHERE op_id = ?1
                 UNION ALL
                 SELECT o.op_id, o.write_id, o.after_write_id, chain.depth + 1
                   FROM chain CROSS JOIN operation_queue AS o ON o.file_id = ?2 AND o.write_id = chain.after_write_id
                  WHERE chain.depth < 512 AND o.claim_id IS NULL AND o.kind IN ('upload_version', 'upload_file')
                    AND NOT {CREATE_OP_SQL}
                    AND NOT EXISTS (SELECT 1 FROM upload_resume r WHERE r.op_id = o.op_id AND r.completed_version IS NOT NULL))
             SELECT op_id, write_id FROM chain ORDER BY depth"
        ))?
        .query_map(params![op_id, file_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_>>()?;
    if row_goes {
        // The entry in the sync folder has the bytes of this save already: with its row it goes without a second copy.
        for write_id in chain.iter().filter_map(|(_, write_id)| write_id.as_ref()) {
            tx.execute(
                "UPDATE files SET local_hash = (SELECT p.hash FROM place_writes p WHERE p.file_id = files.file_id),
                                  fetched_min_version = 0, fetched_hash = NULL
                 WHERE file_id = ?1 AND EXISTS (SELECT 1 FROM place_writes p WHERE p.file_id = ?1 AND p.write_id = ?2)",
                params![file_id, write_id],
            )?;
        }
    }
    let mut copies = Vec::new();
    for (op_id, _) in &chain {
        copies.extend(retire_parked_conn(tx, op_id)?);
    }
    Ok(copies)
}
