//! Items an earlier version listed in Finder without the right to be moved, told to the system again: once per
//! database, a batch at a time.
//!
//! Their metadata version changed (`ipc_socket/payloads.rs`), but the system asks for a change only when the change
//! log names the item. Named are the items it holds: those at the top level and in a folder it has listed. A folder it
//! lists later is read as it then is.
//!
//! Owns: the place this got to (`sync_state`).
//! Must not: write anything but the change log and that place.
//! Tests: this file.

use super::*;

/// No row: not begun. A number: the last `files` row that was read. [`DONE`]: every folder was told. [`DONE_TOP`]: only
/// the top level was, because no folder was known to be listed; it begins again once one is.
const KEY: &str = "fp_movable_told";
const DONE: &str = "done";
const DONE_TOP: &str = "done_top";

impl StateDb {
    /// The next `most` items, logged as modified; their ids, for the working-set signal. Empty: nothing is left.
    pub fn tell_movable_items(&self, most: usize) -> Result<Vec<String>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let stored: Option<String> = tx
            .query_row("SELECT value FROM sync_state WHERE key = ?1", params![KEY], |row| {
                row.get(0)
            })
            .optional()?;
        if stored.as_deref() == Some(DONE) {
            return Ok(Vec::new());
        }
        let folders_known: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM fp_materialized)", [], |row| row.get(0))?;
        if stored.as_deref() == Some(DONE_TOP) && !folders_known {
            return Ok(Vec::new());
        }
        let after: i64 = stored.and_then(|value| value.parse().ok()).unwrap_or(0);
        let rows: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT rowid, file_id FROM files
                  WHERE rowid > ?1 AND status != 'trashing' AND namespace = 'my_files'
                    AND (parent_id IS NULL OR parent_id IN (SELECT container_id FROM fp_materialized))
                  ORDER BY rowid LIMIT ?2",
            )?;
            stmt.query_map(params![after, i64::try_from(most).unwrap_or(i64::MAX)], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<Result<_>>()?
        };
        for (_, file_id) in &rows {
            record_file_change_conn(&tx, file_id, FpChangeKind::Modified, None)?;
        }
        let place = match rows.last() {
            Some((rowid, _)) if rows.len() == most => rowid.to_string(),
            _ if folders_known => DONE.to_string(),
            _ => DONE_TOP.to_string(),
        };
        tx.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![KEY, place],
        )?;
        tx.commit()?;
        Ok(rows.into_iter().map(|(_, file_id)| file_id).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(db: &StateDb, id: &str, parent: Option<&str>, status: FileStatus) {
        db.upsert_file(&FileEntry {
            file_id: id.into(),
            path: format!("/{id}"),
            status,
            size_bytes: 1,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
        let mut contract = db.get_file_contract_state(id).unwrap().unwrap();
        contract.parent_id = parent.map(str::to_string);
        db.set_file_contract_state(&contract).unwrap();
    }

    /// Each item the system holds is told once, a batch at a time, over a restart too; one it does not hold never is.
    #[test]
    fn the_items_the_system_holds_are_told_once_in_batches() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let db = StateDb::open(&path).unwrap();
        for id in ["top-1", "top-2"] {
            seed(&db, id, None, FileStatus::CloudOnly);
        }
        for id in ["in-1", "in-2"] {
            seed(&db, id, Some("listed"), FileStatus::Local);
        }
        seed(&db, "never", Some("not-listed"), FileStatus::CloudOnly);
        seed(&db, "gone", None, FileStatus::Trashing);
        db.set_materialized_containers(&["listed".into()]).unwrap();
        let before = db.fp_change_tip().unwrap();
        assert_eq!(db.tell_movable_items(3).unwrap(), ["top-1", "top-2", "in-1"]);
        drop(db);
        let db = StateDb::open(&path).unwrap();
        assert_eq!(db.tell_movable_items(3).unwrap(), ["in-2"]);
        assert!(db.tell_movable_items(3).unwrap().is_empty(), "once");
        assert_eq!(db.fp_change_tip().unwrap() - before, 4, "one change each");
    }

    /// With no folder known to be listed only the top level is told; the rest follows once the system names its folders.
    #[test]
    fn it_begins_again_once_the_system_names_its_folders() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        seed(&db, "top", None, FileStatus::CloudOnly);
        seed(&db, "in", Some("listed"), FileStatus::CloudOnly);
        assert_eq!(db.tell_movable_items(10).unwrap(), ["top"]);
        assert!(db.tell_movable_items(10).unwrap().is_empty());
        db.set_materialized_containers(&["listed".into()]).unwrap();
        assert_eq!(db.tell_movable_items(10).unwrap(), ["top", "in"]);
        assert!(db.tell_movable_items(10).unwrap().is_empty());
    }
}
