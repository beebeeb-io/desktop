//! An account switch's guard (w26-account-switch): what of the leaving account's still needs a person's answer.

use super::*;

/// One queued upload's staged copy ([`StateDb::staged_work_in_the_folder`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedWork {
    /// Where the item's entry in the sync folder is, as the database writes paths.
    pub place: String,
    pub op_id: String,
    pub staged: String,
    /// An older version's folder backup: the copy can be the person's own file, which nothing here deletes.
    pub of_a_backup: bool,
    pub metadata: Option<String>,
}

impl StateDb {
    /// The first kind of the previous account's work a person has not answered for, as a fixed word (never a name):
    /// a queued change, a staged copy, an upload to finish (held for review or not), a held edit, a placeholder left
    /// at another path with unknown bytes (sign-out's D11 rule: never deleted unasked), or a file in a state that is
    /// not at rest. A released staged copy (`completed = 1`: its upload is done, only its removal is left) is no work. Any of it keeps another account out of this data with nothing deleted; the account that owns it
    /// signs in and settles it. A file row of unknown content is not decided here: see [`Self::guarded_paths`].
    /// An item in the account's Trash is no work by itself. A move to the Trash that was not sent yet is a queued change,
    /// and so is a new file that went to the Trash with its folder before it was sent.
    pub fn work_waiting_for_a_person(&self) -> Result<Option<&'static str>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let kinds: [(&str, String); 6] = [
            ("queued change", "SELECT COUNT(*) FROM operation_queue".into()),
            ("staged copy", "SELECT COUNT(*) FROM staged_payloads WHERE completed = 0".into()),
            ("upload to finish", "SELECT COUNT(*) FROM upload_finalizations".into()),
            ("held edit", "SELECT COUNT(*) FROM held_edits".into()),
            ("file of unknown content", "SELECT COUNT(*) FROM unknown_orphans".into()),
            (
                "file not at rest",
                "SELECT COUNT(*) FROM files WHERE status IN ('uploading', 'conflict', 'error')".into(),
            ),
        ];
        for (word, sql) in kinds {
            if conn.query_row(&sql, [], |row| row.get::<_, i64>(0))? != 0 {
                return Ok(Some(word));
            }
        }
        Ok(None)
    }

    /// RC2-5: the waiting work of [`Self::work_waiting_for_a_person`] whose every byte is an item in the sync folder,
    /// by the path of that item: a new file or an edit queued while sync was paused, a new
    /// folder queued, an edit held for review (a rebuilt state.db holds every file of unknown content so), and the
    /// staged copies of those queued changes. A person's answer about those items (keep them aside, or discard them)
    /// settles all of it. `None` when any other work waits (another kind of change, an upload the server may already
    /// hold, a file of unknown content at another path, a conflict, an error, a change of an item in the Trash): that
    /// needs its account.
    pub fn work_in_the_folder(&self) -> Result<Option<Vec<String>>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        if other_work_waits(&conn)? {
            return Ok(None);
        }
        let mut items = conn.prepare(
            "SELECT f.path, f.file_id FROM operation_queue o JOIN files f ON f.file_id = o.file_id
             UNION SELECT f.path, f.file_id FROM held_edits h JOIN files f ON f.file_id = h.file_id
             ORDER BY 1",
        )?;
        let items = items.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<Vec<_>>>()?;
        places_on_disk_conn(&conn, items).map(Some)
    }

    /// The staged copies of the uploads of [`Self::work_in_the_folder`], the newest of a file first. An upload the
    /// server has confirmed is left out. The folder is not looked at: the caller compares.
    pub fn staged_work_in_the_folder(&self) -> Result<Vec<StagedWork>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut rows = conn.prepare(
            "SELECT f.path, f.file_id, o.op_id, o.payload_path, o.backup_source_key IS NOT NULL, o.metadata_json,
                    o.rowid AS queued
               FROM operation_queue o JOIN files f ON f.file_id = o.file_id
              WHERE o.payload_path IS NOT NULL
                AND NOT EXISTS (SELECT 1 FROM upload_resume r WHERE r.op_id = o.op_id AND r.completed_version IS NOT NULL)
             UNION ALL
             SELECT f.path, f.file_id, o.op_id, r.payload_path, o.backup_source_key IS NOT NULL, o.metadata_json,
                    o.rowid AS queued
               FROM upload_resume r JOIN operation_queue o ON o.op_id = r.op_id JOIN files f ON f.file_id = o.file_id
              WHERE r.completed_version IS NULL AND r.payload_path IS NOT o.payload_path
             ORDER BY queued DESC",
        )?;
        let rows = rows.query_map([], |row| {
            let work = StagedWork {
                place: row.get(0)?,
                op_id: row.get(2)?,
                staged: row.get(3)?,
                of_a_backup: row.get(4)?,
                metadata: row.get(5)?,
            };
            Ok((row.get::<_, String>(1)?, work))
        })?;
        rows.map(|row| {
            let (file_id, mut work) = row?;
            work.place = super::moved_places::disk_path_conn(&conn, &file_id, &work.place)?;
            Ok(work)
        })
        .collect()
    }

    /// The staged copies whose bytes may be unsent and that no queued change names any more (the share its file was in
    /// ended), the newest first, each with the file it was copied from. Nothing here says whether a person can open one:
    /// the caller looks at it, and leaves everything as it is when one of them is not theirs to answer for.
    pub fn staged_without_a_change(&self) -> Result<Vec<(String, Option<String>)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut rows = conn.prepare(
            "SELECT path, source_path FROM staged_payloads
              WHERE completed = 0
                AND path NOT IN (SELECT payload_path FROM operation_queue WHERE payload_path IS NOT NULL)
                AND path NOT IN (SELECT r.payload_path FROM upload_resume r JOIN operation_queue o ON o.op_id = r.op_id
                                  WHERE r.completed_version IS NULL)
              ORDER BY rowid DESC",
        )?;
        rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect()
    }

    /// RC3-1: forgets the waiting work of [`Self::work_in_the_folder`], in one transaction, once a person's answer
    /// took its items out of the folder (or they hold nothing) and every copy of [`Self::staged_without_a_change`] was
    /// kept: the queued changes, their staged copies' rows and
    /// upload sessions, and the edits held for review. A row this PC made and never sent goes with its queued
    /// create (its item is no longer the account's to send); a row the server knows stays, back at rest as an item
    /// with no bytes on this PC. The caller's removal of the synced items refuses while any of this is left (the
    /// Windows purge's first gate), which is what kept every answered switch out (the Windows test machine, rc3/f1).
    ///
    /// `true`: done. The payload paths the forgotten rows named are written down in the same transaction, for the caller
    /// to delete outside the sync folder ([`Self::copies_left_by_a_switch`]). `false`, nothing changed: other work waits (see [`Self::work_in_the_folder`]).
    pub fn forget_work_in_the_folder(&self) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if other_work_waits(&tx)? {
            return Ok(false);
        }
        let mut left = copies_left_conn(&tx)?;
        let payloads = {
            let mut paths = tx.prepare(
                "SELECT payload_path FROM operation_queue WHERE payload_path IS NOT NULL
                 UNION SELECT path FROM staged_payloads
                 UNION SELECT r.payload_path FROM upload_resume r JOIN operation_queue o ON o.op_id = r.op_id",
            )?;
            let paths = paths.query_map([], |row| row.get::<_, String>(0))?;
            paths.collect::<Result<Vec<_>>>()?
        };
        left.extend(payloads);
        left.sort_unstable();
        left.dedup();
        // Before the queue goes: the rows it made that the server never had.
        tx.execute(
            "DELETE FROM files WHERE current_version = 0 AND remote_updated_at = 0
               AND file_id IN (SELECT file_id FROM operation_queue WHERE file_id IS NOT NULL)",
            [],
        )?;
        tx.execute(
            "UPDATE files SET status = 'cloud_only' WHERE status = 'uploading'
               AND (file_id IN (SELECT file_id FROM operation_queue WHERE file_id IS NOT NULL)
                    OR file_id IN (SELECT file_id FROM held_edits))",
            [],
        )?;
        tx.execute(
            "DELETE FROM upload_resume WHERE op_id IN (SELECT op_id FROM operation_queue)",
            [],
        )?;
        tx.execute("DELETE FROM staged_payloads", [])?;
        tx.execute("DELETE FROM held_edits", [])?;
        tx.execute("DELETE FROM operation_queue", [])?;
        if !left.is_empty() {
            tx.execute(
                "INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![COPIES_LEFT_KEY, serde_json::json!(left).to_string()],
            )?;
        }
        tx.commit()?;
        self.1.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Ok(true)
    }

    /// The copies a switch forgot the rows of ([`Self::forget_work_in_the_folder`]) and did not delete yet, also when the
    /// app ended in between. One a row names (again) is that row's, and left out.
    pub fn copies_left_by_a_switch(&self) -> Result<Vec<String>> {
        let left = copies_left_conn(&self.0.lock().expect("state_db mutex poisoned"))?;
        if left.is_empty() {
            return Ok(left);
        }
        let named = self.local_state_file_paths()?;
        Ok(left.into_iter().filter(|path| !named.contains(path)).collect())
    }

    /// They are gone.
    pub fn forget_copies_left_by_a_switch(&self) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute("DELETE FROM sync_state WHERE key = ?1", params![COPIES_LEFT_KEY])?;
        Ok(())
    }

    /// Where each file row of unknown content is, as the database writes paths (w27). Such a row alone is no work of
    /// a person's: a document made in the app is one, with nothing of it in the folder. It keeps another account out
    /// only while the item there may hold bytes on this PC, which the OS answers (`SyncRootPort::may_hold_bytes`).
    /// 0.9.4: where the item is on disk, which its row's path is not while a rename made elsewhere waits here.
    pub fn guarded_paths(&self) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        // Also a file the account's list does not name (`only_here`): the copy here may be the last one.
        let mut rows = conn.prepare(&format!(
            "SELECT path, file_id FROM files
              WHERE ({GUARDED_SQL})
                 OR (item_kind = 'file' AND file_id IN (SELECT one.value FROM sync_state AS note, json_each(note.value) AS one
                                                         WHERE note.key = 'only_here_ids'))
              ORDER BY rowid"
        ))?;
        let paths = rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<Vec<_>>>()?;
        places_on_disk_conn(&conn, paths)
    }
}

/// `sync_state`: the paths of [`StateDb::copies_left_by_a_switch`], a JSON list. It goes with the account.
const COPIES_LEFT_KEY: &str = "copies_left_by_a_switch";

fn copies_left_conn(conn: &rusqlite::Connection) -> Result<Vec<String>> {
    let left: Option<String> = conn
        .query_row("SELECT value FROM sync_state WHERE key = ?1", params![COPIES_LEFT_KEY], |row| row.get(0))
        .optional()?;
    Ok(left.and_then(|left| serde_json::from_str(&left).ok()).unwrap_or_default())
}

/// Where each of `rows` (its path and its id) has its entry in the sync folder.
fn places_on_disk_conn(conn: &rusqlite::Connection, rows: Vec<(String, String)>) -> Result<Vec<String>> {
    rows.iter().map(|(path, id)| super::moved_places::disk_path_conn(conn, id, path)).collect()
}

/// Whether any waiting work is more than items in the sync folder (see [`StateDb::work_in_the_folder`]): another
/// kind of change, a change with no row, an upload to finish, a file of unknown
/// content at another path, a conflict, an error, a file sending with nothing queued or held for it, or a change of an
/// item in the Trash. A staged copy no queued change names is the caller's to look at
/// ([`StateDb::staged_without_a_change`]).
fn other_work_waits(conn: &rusqlite::Connection) -> Result<bool> {
    let other_work = [
        "SELECT COUNT(*) FROM operation_queue WHERE kind NOT IN ('upload_file', 'upload_version', 'create_folder')",
        "SELECT COUNT(*) FROM operation_queue o WHERE NOT EXISTS (SELECT 1 FROM files f WHERE f.file_id = o.file_id)",
        // A save made in the app: its bytes are only the staged copy outside the folder, so it is no item there.
        "SELECT COUNT(*) FROM operation_queue WHERE write_id IS NOT NULL",
        "SELECT COUNT(*) FROM upload_finalizations",
        "SELECT COUNT(*) FROM unknown_orphans",
        "SELECT COUNT(*) FROM files WHERE status IN ('conflict', 'error')",
        // A new file whose folder went to the Trash before it was sent: the server never had it, and nothing of it is in
        // the folder any more. Its staged copy is the only one.
        "SELECT COUNT(*) FROM files f WHERE f.status = 'trashing'
           AND (EXISTS (SELECT 1 FROM operation_queue o WHERE o.file_id = f.file_id)
                OR EXISTS (SELECT 1 FROM held_edits h WHERE h.file_id = f.file_id))",
        "SELECT COUNT(*) FROM files f WHERE f.status = 'uploading'
           AND NOT EXISTS (SELECT 1 FROM operation_queue o WHERE o.file_id = f.file_id)
           AND NOT EXISTS (SELECT 1 FROM held_edits h WHERE h.file_id = f.file_id)",
    ];
    for sql in other_work {
        if conn.query_row(sql, [], |row| row.get::<_, i64>(0))? != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}
