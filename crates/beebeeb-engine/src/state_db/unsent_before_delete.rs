//! 0.9.4: a folder that is deleted for good (the Trash was emptied, or its time ran out) can still hold files whose upload
//! waits here. The staged copy is the only one then, so its change leaves the queue only once the caller says that the
//! bytes are somewhere the person finds them (`engine_bridge/unsent_before_delete.rs`).

use super::*;
use serde::{Deserialize, Serialize};

/// The `sync_state` row of [`UnsentKeeping`].
const KEY: &str = "unsent_before_delete";

/// What is known of the copies between two tries, and across a restart.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnsentKeeping {
    /// The dated folder the copies go in.
    pub folder: Option<String>,
    /// A delete that copies into `folder` is not done yet: the next try goes on in the same one, on any day.
    pub busy: bool,
    /// The items whose delete waits, because a file in them could not be kept.
    pub waiting: Vec<String>,
    /// The second before which these are not tried again.
    pub next_at: i64,
}

/// A file with an upload that the server does not have, in an item that is deleted for good.
#[derive(Debug, Clone)]
pub struct UnsentFile {
    pub row: PrunedRow,
    /// Its queued uploads, the newest first.
    pub copies: Vec<UnsentCopy>,
}

#[derive(Debug, Clone)]
pub struct UnsentCopy {
    pub op_id: String,
    pub payload_path: String,
    pub metadata_json: Option<String>,
}

/// What [`StateDb::delete_file_subtree_once_kept`] did.
#[derive(Debug)]
pub enum SubtreeDelete {
    /// The rows are gone, with their changes.
    Done(Vec<PrunedRow>),
    /// Nothing was written: these have uploads whose staged copies are not in `kept`.
    Unsent(Vec<UnsentFile>),
}

/// An upload whose staged copy can be the only one.
const UPLOADS: &str = "kind IN ('upload_version', 'upload_file') AND write_id IS NULL AND origin IS NOT 'backup'
     AND backup_source_key IS NULL AND payload_path IS NOT NULL";

fn has_uploads_conn(conn: &Connection) -> Result<bool> {
    conn.query_row(&format!("SELECT EXISTS(SELECT 1 FROM operation_queue WHERE {UPLOADS})"), [], |row| row.get(0))
}

/// The files among `rows` with an upload that was not sent and whose staged copy is not in `kept` (a later save can keep
/// its change's id, never its copy). Not one of a File Provider write (its row
/// stays), and no backup (its source is the person's own file). The server has the bytes of one whose completion is
/// recorded.
pub(super) fn unsent_files_conn(
    conn: &Connection,
    rows: &[&PrunedRow],
    kept: &HashSet<String>,
) -> Result<Vec<UnsentFile>> {
    // For one row its own lookup below is the shorter one.
    if rows.len() > 1 && !has_uploads_conn(conn)? {
        return Ok(Vec::new());
    }
    let mut uploads = conn.prepare_cached(&format!(
        "SELECT op_id, payload_path, metadata_json FROM operation_queue
         WHERE file_id = ?1 AND {UPLOADS}
           AND NOT EXISTS (SELECT 1 FROM upload_resume r
                            WHERE r.op_id = operation_queue.op_id AND r.completed_version IS NOT NULL)
         ORDER BY rowid DESC"
    ))?;
    let mut unsent = Vec::new();
    for row in rows.iter().filter(|row| !row.is_dir) {
        let copies: Vec<UnsentCopy> = uploads
            .query_map(params![row.file_id], |op| {
                Ok(UnsentCopy {
                    op_id: op.get(0)?,
                    payload_path: op.get(1)?,
                    metadata_json: op.get(2)?,
                })
            })?
            .collect::<Result<_>>()?;
        if copies.iter().all(|copy| kept.contains(&copy.payload_path)) || has_finder_write_conn(&conn, &row.file_id)? {
            continue;
        }
        unsent.push(UnsentFile { row: (*row).clone(), copies });
    }
    Ok(unsent)
}

impl StateDb {
    /// Whether any file waits to be sent.
    pub fn has_unsent_uploads(&self) -> Result<bool> {
        has_uploads_conn(&self.0.lock().expect("state_db mutex poisoned"))
    }

    /// Whether an item is in the Trash here.
    pub fn has_trashed_rows(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row("SELECT EXISTS(SELECT 1 FROM files WHERE status = 'trashing')", [], |row| row.get(0))
    }

    pub fn unsent_keeping(&self) -> Result<UnsentKeeping> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let stored: Option<String> = conn
            .prepare_cached("SELECT value FROM sync_state WHERE key = ?1")?
            .query_row(params![KEY], |row| row.get(0))
            .optional()?;
        Ok(stored.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default())
    }

    pub fn set_unsent_keeping(&self, keeping: &UnsentKeeping) -> Result<()> {
        let text = serde_json::to_string(keeping).map_err(|error| rusqlite::Error::ToSqlConversionFailure(error.into()))?;
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![KEY, text],
        )?;
        Ok(())
    }

    /// Whether the content `hash` of the file `file_id` was kept as a copy in the sync folder when the file went.
    pub fn was_kept_as_a_copy(&self, file_id: &str, hash: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM kept_copies
                            WHERE original_file_id = ?1 AND copied_hash = ?2 AND reason = 'copy' AND copy_path != '')",
            params![file_id, hash],
            |row| row.get(0),
        )
    }
}
