//! mac-253: the marks a folder's listing needs, asked for the folder alone.
//!
//! The whole-table reads ([`StateDb::unreadable_name_ids`], [`StateDb::sync_folder_upload_queued_ids`],
//! [`StateDb::doubled_live_places`]) cost a scan of every row (300k on a big account) for each folder opened, so the
//! cost did not depend on the folder. These answer the same questions for the children of one folder, through
//! `idx_files_parent_id`, `idx_operation_queue_file_id` and `idx_files_trimmed_path`. For a listed row the answer is
//! the one the whole-table read gives; ids outside the folder are simply not in the set.

use super::*;
use std::collections::HashSet;

/// `idx_files_trimmed_path`: without it the doubled-place question would scan the table once per listed row.
const TRIMMED_PATH_INDEX: &str = "idx_files_trimmed_path";

impl StateDb {
    /// mac-267: run `read` holding the connection lock once. The calls it makes on this thread take the lock again
    /// at once (it is re-entrant for the thread that holds it), so a folder read waits behind the other threads'
    /// reads one time, not at each of its steps.
    pub fn with_lock_held<T>(&self, read: impl FnOnce() -> T) -> T {
        let _hold = self.0.hold();
        read()
    }

    /// [`Self::unreadable_name_ids`] for the children of `parent_id` (root when `None`).
    pub fn unreadable_name_ids_in_folder(&self, parent_id: Option<&str>) -> Result<HashSet<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn
            .prepare_cached("SELECT file_id FROM files WHERE parent_id IS ?1 AND COALESCE(name_unreadable, 0) <> 0")?;
        stmt.query_map(params![parent_id], |r| r.get::<_, String>(0))?.collect()
    }

    /// [`Self::newer_not_opened`] for the children of `parent_id` (root when `None`).
    pub fn newer_not_opened_ids_in_folder(&self, parent_id: Option<&str>) -> Result<HashSet<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT f.file_id FROM files AS f WHERE f.parent_id IS ?1 AND {}",
            super::name_unreadable::NEWER_NOT_OPENED_SQL
        ))?;
        stmt.query_map(params![parent_id], |r| r.get::<_, String>(0))?.collect()
    }

    /// [`Self::sync_folder_upload_queued_ids`] for the children of `parent_id` (root when `None`).
    pub fn sync_folder_upload_queued_ids_in_folder(&self, parent_id: Option<&str>) -> Result<HashSet<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT q.file_id FROM files f
               JOIN operation_queue q ON q.file_id = f.file_id
              WHERE f.parent_id IS ?1 AND q.write_id IS NULL AND q.kind IN ('upload_version', 'upload_file')",
        )?;
        stmt.query_map(params![parent_id], |r| r.get::<_, String>(0))?.collect()
    }

    /// [`Self::doubled_live_places`] restricted to the places the children of `parent_id` hold (a twin may be a row of
    /// any folder). `Err` while the index that makes it cheap is not there yet (a state a writer has not migrated):
    /// the caller then asks the whole table, as before.
    pub fn doubled_live_places_in_folder(&self, parent_id: Option<&str>) -> Result<HashSet<(String, bool)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let indexed: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1)",
            params![TRIMMED_PATH_INDEX],
            |r| r.get(0),
        )?;
        if !indexed {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT TRIM(a.path, '/'), a.item_kind = 'folder' FROM files a
              WHERE a.parent_id IS ?1 AND a.status != 'trashing' AND a.remote_updated_at > 0
                AND TRIM(a.path, '/') != ''
                AND (SELECT COUNT(*) FROM files b
                      WHERE TRIM(b.path, '/') = TRIM(a.path, '/')
                        AND b.status != 'trashing' AND b.remote_updated_at > 0
                        AND (b.item_kind = 'folder') = (a.item_kind = 'folder')) > 1",
        )?;
        stmt.query_map(params![parent_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?))
        })?
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(db: &StateDb, id: &str, path: &str, parent: Option<&str>, folder: bool, remote: i64) {
        let entry = FileEntry {
            file_id: id.to_string(),
            path: path.to_string(),
            status: FileStatus::Local,
            size_bytes: 1,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: remote,
            parent_id: parent.map(str::to_string),
            item_kind: if folder { ItemKind::Folder } else { ItemKind::File },
        };
        db.upsert_file_with_contract(&entry, |contract| {
            contract.parent_id = parent.map(str::to_string);
            contract.item_kind = entry.item_kind.clone();
        })
        .unwrap();
    }

    fn upload(db: &StateDb, op: &str, file: &str, kind: OperationKind) {
        db.enqueue_operation(&PendingOperation {
            op_id: op.into(),
            kind,
            file_id: Some(file.into()),
            parent_id: None,
            target_path: None,
            metadata_json: None,
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts: 0,
            max_attempts: 5,
            next_retry_at: 0,
            last_error: None,
            backup_source_key: None,
            created_at: 1,
            updated_at: 1,
        })
        .unwrap();
    }

    /// The scoped marks of every folder, put together, equal the whole-table ones; and a folder's set holds only
    /// its own rows' marks.
    #[test]
    fn scoped_marks_equal_the_whole_table_ones() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        row(&db, "d1", "/a", None, true, 5);
        row(&db, "d2", "/b", None, true, 5);
        // Doubled places: two files at one path (one under another folder's parent), a stored-with/without-slash
        // pair, a folder and a file at one path (not doubled), a trashing twin and an unsynced twin (not live).
        row(&db, "f1", "/a/x.txt", Some("d1"), false, 5);
        row(&db, "f2", "a/x.txt", Some("d2"), false, 5);
        row(&db, "f3", "/a/dir", Some("d1"), true, 5);
        row(&db, "f4", "/a/dir", Some("d1"), false, 5);
        row(&db, "f5", "/a/y.txt", Some("d1"), false, 5);
        row(&db, "f6", "/a/y.txt", Some("d1"), false, 0);
        row(&db, "f7", "/b/z.txt", Some("d2"), false, 5);
        db.set_status("f7", FileStatus::Trashing).unwrap();
        row(&db, "f8", "/b/z.txt", Some("d2"), false, 5);
        row(&db, "f9", "/b/dir/", Some("d2"), true, 5);
        row(&db, "f10", "b/dir", Some("d2"), true, 5);
        // Unreadable names and queued uploads.
        db.set_name_unreadable("f1", true).unwrap();
        db.set_name_unreadable("f8", true).unwrap();
        upload(&db, "o1", "f1", OperationKind::UploadFile);
        upload(&db, "o2", "f8", OperationKind::UploadVersion);
        upload(&db, "o3", "f5", OperationKind::RenameFile);

        let parents = [None, Some("d1"), Some("d2")];
        let (mut unreadable, mut queued, mut doubled) = (HashSet::new(), HashSet::new(), HashSet::new());
        for parent in parents {
            unreadable.extend(db.unreadable_name_ids_in_folder(parent).unwrap());
            queued.extend(db.sync_folder_upload_queued_ids_in_folder(parent).unwrap());
            doubled.extend(db.doubled_live_places_in_folder(parent).unwrap());
        }
        assert_eq!(unreadable, db.unreadable_name_ids().unwrap());
        assert_eq!(queued, db.sync_folder_upload_queued_ids().unwrap());
        assert_eq!(doubled, db.doubled_live_places().unwrap());
        assert!(!doubled.is_empty() && !queued.is_empty() && !unreadable.is_empty());
        // Scoped: d2's folder knows nothing of d1's rows.
        assert_eq!(db.unreadable_name_ids_in_folder(Some("d2")).unwrap().len(), 1);
        assert!(db
            .sync_folder_upload_queued_ids_in_folder(Some("d1"))
            .unwrap()
            .contains("f1"));
        assert!(!db
            .sync_folder_upload_queued_ids_in_folder(Some("d1"))
            .unwrap()
            .contains("f8"));
    }
}
