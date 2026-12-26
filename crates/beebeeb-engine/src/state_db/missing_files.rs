//! 0.9.4: the synced files whose entry in the sync folder is gone without a delete this app saw
//! (`watcher/missing_files.rs`): the rows to compare with the folder, and the step back to "only online".

use super::*;

/// A row of a file, or of a folder made here, that should be on this PC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFile {
    pub rowid: i64,
    pub file_id: String,
    /// As the row stores it.
    pub path: String,
    pub size_bytes: i64,
    /// The content this PC last agreed on with the server.
    pub local_hash: Option<String>,
    pub is_dir: bool,
}

/// Nothing of the file `?1` is on its way: no operation of any kind or state, no landed upload still to settle, no save
/// still to be put in its place, no placeholder set aside as unsafe. (A held edit was the file that is gone.)
const NOTHING_OPEN_SQL: &str = "NOT EXISTS (SELECT 1 FROM operation_queue WHERE file_id = ?1)
       AND NOT EXISTS (SELECT 1 FROM upload_finalizations WHERE local_file_id = ?1 OR server_file_id = ?1)
       AND NOT EXISTS (SELECT 1 FROM place_writes WHERE file_id = ?1)
       AND NOT EXISTS (SELECT 1 FROM cf_poison WHERE file_id = ?1)";

/// Whether nothing of the item `file_id` is open: [`NOTHING_OPEN_SQL`], and no edit of it is held.
pub(super) fn nothing_open_conn(tx: &Connection, file_id: &str) -> Result<bool> {
    tx.prepare_cached(&format!(
        "SELECT {NOTHING_OPEN_SQL} AND NOT EXISTS (SELECT 1 FROM held_edits WHERE file_id = ?1)"
    ))?
    .query_row(params![file_id], |row| row.get(0))
}

/// Whether the item, or a folder it is in, has its entry at another place than its row says (`moved_places`, which a
/// database of this version may not have): then "not at the row's place" says nothing.
pub(super) fn placed_elsewhere_conn(tx: &Connection, file_id: &str) -> Result<bool> {
    let known: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'moved_places')",
        [],
        |row| row.get(0),
    )?;
    if !known {
        return Ok(false);
    }
    tx.query_row(
        "WITH RECURSIVE up(id) AS (
             SELECT ?1
             UNION
             SELECT f.parent_id FROM files f JOIN up ON f.file_id = up.id
              WHERE f.parent_id IS NOT NULL AND f.parent_id != '')
         SELECT EXISTS(SELECT 1 FROM moved_places WHERE file_id IN (SELECT id FROM up))",
        params![file_id],
        |row| row.get(0),
    )
}

impl StateDb {
    /// The person's own files that are on this PC by their rows, and the folders made here that the account has, `limit` at a
    /// time, after `after` (a [`LocalFile::rowid`]).
    pub fn local_files_after(&self, after: i64, limit: usize) -> Result<Vec<LocalFile>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        // `+`: through `idx_status`, which gives the rowids in order; the namespace's index would read every row.
        conn.prepare_cached(
            "SELECT rowid, file_id, path, size_bytes, local_hash, item_kind = 'folder' FROM files
              WHERE status = 'local' AND rowid > ?1 AND +namespace = 'my_files'
                AND (item_kind = 'file' OR (item_kind = 'folder' AND remote_updated_at > 0))
              ORDER BY rowid LIMIT ?2",
        )?
        .query_map(params![after, limit as i64], |row| {
            Ok(LocalFile {
                rowid: row.get(0)?,
                file_id: row.get(1)?,
                path: row.get(2)?,
                size_bytes: row.get(3)?,
                local_hash: row.get(4)?,
                is_dir: row.get(5)?,
            })
        })?
        .collect()
    }

    /// Each of `files` whose entry is gone is only online again, so the placeholder pass makes it. Decided here, in one
    /// transaction: only a row that still is on this PC at that same path, with nothing open for it
    /// ([`NOTHING_OPEN_SQL`]) and no folder of it in the Trash. Returns how many.
    pub fn missing_files_back_online(&self, files: &[LocalFile]) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut back = 0;
        for file in files {
            if placed_elsewhere_conn(&tx, &file.file_id)? {
                continue;
            }
            // As `set_status`: a row made online only has no bytes here.
            let changed = tx
                .prepare_cached(&format!(
                    "UPDATE files SET status = 'cloud_only', cache_path = NULL, cache_bytes = 0
                      WHERE file_id = ?1 AND path = ?2 AND status = 'local' AND item_kind = 'file'
                        AND namespace = 'my_files' AND {NOTHING_OPEN_SQL}
                        AND NOT EXISTS (SELECT 1 FROM files p WHERE p.file_id = files.parent_id AND p.status = 'trashing')"
                ))?
                .execute(params![file.file_id, file.path])?;
            if changed == 1 {
                tx.prepare_cached("DELETE FROM held_edits WHERE file_id = ?1")?
                    .execute(params![file.file_id])?;
                record_file_change_conn(&tx, &file.file_id, FpChangeKind::Modified, None)?;
                back += 1;
            }
        }
        tx.commit()?;
        Ok(back)
    }
}
