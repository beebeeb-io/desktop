//! 0.9.3: the rows of trashed items an older version left in a state the rules of this version do not expect, put right
//! once per database.
//!
//! Two kinds: an item that is live here inside a folder that is in the Trash (an older version marked only the folder;
//! such a row would answer for a file of a new folder of that name), and an item that is in the Trash here while the
//! server has it back (an older version did not take a restore made in the app into its rows). The first is marked at
//! once; the second only the server knows, so its list is asked once, and an item it lists is live again. What the others left in the sync folder goes then
//! (`engine_bridge/trashed_place.rs`).

use super::*;

/// No row: not settled yet. [`OWED`]: the marks are made and the next list says which items are back. Else: done.
const KEY: &str = "trashed_rows_settled";
const OWED: &str = "list_owed";

impl StateDb {
    /// The first of the two, at a start of the engine. `Some(marked)`: it ran now, and the server's list is asked for.
    /// `None`: it ran before, or nothing is in the Trash. While that list did not come whole (it failed, or the app
    /// ended during it), each start asks for it again.
    pub fn settle_trash_once(&self) -> Result<Option<usize>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (stored, any): (Option<String>, bool) = tx.query_row(
            "SELECT (SELECT value FROM sync_state WHERE key = ?1),
                    EXISTS(SELECT 1 FROM files WHERE status = 'trashing')",
            params![KEY],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if let Some(stored) = stored {
            if stored == OWED {
                Self::request_resnapshot_conn(&tx)?;
                tx.commit()?;
            }
            return Ok(None);
        }
        if !any {
            set_conn(&tx, "done")?;
            tx.commit()?;
            return Ok(None);
        }
        // Not under a folder whose own trash is still in the queue (that one may fail, or lands and marks what is in
        // it), and never a row this PC still has something to send for.
        let live: Vec<String> = {
            let mut stmt = tx.prepare(
                "WITH RECURSIVE sub(file_id) AS (
                     SELECT f.file_id FROM files p JOIN files f ON f.parent_id = p.file_id
                      WHERE p.status = 'trashing' AND p.item_kind = 'folder' AND p.namespace = 'my_files'
                        AND NOT EXISTS (SELECT 1 FROM operation_queue o
                                        WHERE o.file_id = p.file_id AND o.kind = 'trash_file')
                     UNION
                     SELECT f.file_id FROM files f JOIN sub ON f.parent_id = sub.file_id
                 )
                 SELECT file_id FROM files
                  WHERE file_id IN (SELECT file_id FROM sub)
                    AND namespace = 'my_files' AND status NOT IN ('trashing', 'uploading') AND remote_updated_at > 0
                    AND NOT EXISTS (SELECT 1 FROM operation_queue o WHERE o.file_id = files.file_id)",
            )?;
            stmt.query_map([], |row| row.get(0))?.collect::<Result<_>>()?
        };
        for id in &live {
            tx.execute("UPDATE files SET status = 'trashing' WHERE file_id = ?1", params![id])?;
            record_file_change_conn(&tx, id, FpChangeKind::Modified, None)?;
        }
        set_conn(&tx, OWED)?;
        Self::request_resnapshot_conn(&tx)?;
        tx.commit()?;
        Ok(Some(live.len()))
    }

    /// Whether the list being applied is the one [`Self::settle_trash_once`] asked for: an item in the Trash here that
    /// it lists is live. Any other list may be behind a trash just made (task 0802).
    pub fn trash_list_owed(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_state WHERE key = ?1 AND value = ?2)",
            params![KEY, OWED],
            |row| row.get(0),
        )
    }

    /// A whole list was applied.
    pub fn trash_list_applied(&self) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE sync_state SET value = 'done' WHERE key = ?1 AND value = ?2",
            params![KEY, OWED],
        )?;
        Ok(())
    }
}

fn set_conn(conn: &Connection, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![KEY, value],
    )?;
    Ok(())
}
