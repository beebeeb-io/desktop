//! A new folder that was not sent and was moved into a folder somebody else shared, or out of one, gets another id: an
//! item has another kind of id there than in one's own folders. A file gets its new id when it is sent; a folder gets it
//! here, before its create is sent, because what is in it names it.
//!
//! Owns: every place in the local state the folder's id is written. Must not: choose the id or seal the name
//! (`engine_bridge/shared_create.rs`), or write where the create goes (`state_db/new_in_share.rs`).

use super::*;

impl StateDb {
    /// The new folder `old`, whose create is `op_id`, is `new` from now on: its row, what is in it, its changes in the
    /// queue and the notes about it. The create carries `name_encrypted` and is due at `now`.
    /// `row_parent` and `row_path`: the folder and the name the caller read. Another by now: `false`, and nothing is
    /// written; the next try reads again. `own`: `row_parent` is an own folder; then the create takes the folder of the
    /// row, wherever the row went since the create was queued.
    /// `false` too, and nothing is written: the create or the row is gone, in a share the create names another folder than
    /// the row is in, the row is no folder or is one the service has, or `new` is taken.
    #[allow(clippy::too_many_arguments)] // one call site
    pub fn give_new_folder_its_id(
        &self,
        op_id: &str,
        old: &str,
        new: &str,
        name_encrypted: &str,
        row_parent: Option<&str>,
        row_path: &str,
        own: bool,
        now: i64,
    ) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // The row's folder and name are compared with what the caller read: a move or a rename made a moment ago is not
        // lost with those below. In a share the create has to name that folder too.
        let row: Option<Option<String>> = tx
            .prepare_cached(
                "SELECT NULLIF(f.parent_id, '') FROM files f
                   JOIN operation_queue o ON o.file_id = f.file_id
                  WHERE f.file_id = ?1 AND f.item_kind = 'folder'
                    AND NOT (f.current_version > 0 OR f.remote_updated_at > 0)
                    AND o.op_id = ?2 AND o.kind = 'create_folder'
                    AND NULLIF(f.parent_id, '') IS NULLIF(?4, '')
                    AND f.path = ?6
                    AND (?5 OR NULLIF(o.parent_id, '') IS NULLIF(f.parent_id, ''))
                    AND NOT EXISTS (SELECT 1 FROM files taken WHERE taken.file_id = ?3)",
            )?
            .query_row(params![old, op_id, new, row_parent, own, row_path], |row| row.get(0))
            .optional()?;
        let Some(parent) = row else {
            return Ok(false);
        };
        // What is in it goes first: while the folder still has its row, its new id reads as the same folder and not as a
        // move (`moved_places`, the trigger).
        tx.execute("UPDATE files SET parent_id = ?2 WHERE parent_id = ?1", params![old, new])?;
        tx.execute("UPDATE files SET file_id = ?2 WHERE file_id = ?1", params![old, new])?;
        // Its lines in `files_touched` name the old id, and a row that only gets another id leaves none: without this one
        // nobody would look at the folder again (is it in a folder that is kept?).
        tx.execute("INSERT INTO files_touched (file_id) VALUES (?1)", params![new])?;
        // Without its claim: the attempt that asked for this writes nothing over it.
        tx.execute(
            "UPDATE operation_queue
                SET file_id = ?2, parent_id = ?5,
                    metadata_json = json_set(metadata_json, '$.name_encrypted', ?3), attempts = 0,
                    next_retry_at = ?4, last_error = NULL, last_error_class = NULL, claim_id = NULL, claimed_at = NULL,
                    updated_at = ?4
              WHERE op_id = ?1",
            params![op_id, new, name_encrypted, now, parent],
        )?;
        // The create sends the name and the place the row has now.
        tx.execute(
            "DELETE FROM operation_queue
              WHERE file_id = ?1 AND kind IN ('rename_file', 'move_file') AND claim_id IS NULL",
            params![old],
        )?;
        tx.execute("UPDATE operation_queue SET file_id = ?2 WHERE file_id = ?1", params![old, new])?;
        tx.execute("UPDATE operation_queue SET parent_id = ?2 WHERE parent_id = ?1", params![old, new])?;
        // Where a change took its item from (`vacated_parent_id`, `vacated_line`): a move out of this folder.
        tx.execute(
            "UPDATE operation_queue SET metadata_json = replace(metadata_json, ?1, ?2)
              WHERE instr(metadata_json, ?1) > 0",
            params![old, new],
        )?;
        super::place_writes::move_place_write_conn(&tx, old, new)?;
        super::moved_places::move_place_id_conn(&tx, old, new)?;
        super::share_keys::move_share_key_notes_conn(&tx, old, new)?;
        // Finder, the scan of the sync folder and the moves a delete ended (`queue_ended_moves_again_conn`) can still
        // know the folder by its old id, or by the one it had before that.
        tx.execute("UPDATE id_aliases SET server_id = ?2 WHERE server_id = ?1", params![old, new])?;
        tx.execute(
            "INSERT INTO id_aliases (provisional_id, server_id, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(provisional_id) DO UPDATE SET server_id = excluded.server_id",
            params![old, new, now],
        )?;
        record_file_change_conn(&tx, old, FpChangeKind::Deleted, parent.clone())?;
        record_file_change_conn(&tx, new, FpChangeKind::Created, parent)?;
        tx.commit()?;
        Ok(true)
    }

    /// The service has the new folder of the create `op_id` already, in the own folder `parent_id`: the create names that
    /// folder, counts as tried and is due at `now`, so the next attempt finds the folder there and ends. The row follows
    /// with the account's own list.
    pub fn new_folder_landed_in(&self, op_id: &str, parent_id: Option<&str>, now: i64) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        // Without its claim, as above. Tried: a create that was tried does not go to another folder with its row.
        conn.execute(
            "UPDATE operation_queue
                SET parent_id = NULLIF(?2, ''), attempts = MAX(attempts, 1), next_retry_at = ?3, last_error = NULL,
                    metadata_json = json_remove(metadata_json, '$.shared_root_id', '$.share_id', '$.permission_bits'),
                    last_error_class = NULL, claim_id = NULL, claimed_at = NULL, updated_at = ?3
              WHERE op_id = ?1 AND kind = 'create_folder'",
            params![op_id, parent_id, now],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "5b0a4a0e-6d53-4c1b-8c38-0f5c1d2e3a41";
    const NEW: &str = "5b0a4a0e-6d53-4c1b-8c38-0f5c1d2e3a42";

    fn seed(db: &StateDb, id: &str, path: &str, parent: Option<&str>, kind: ItemKind, remote_updated_at: i64) {
        db.upsert_file_with_contract(
            &FileEntry {
                file_id: id.into(),
                path: path.into(),
                status: FileStatus::Local,
                size_bytes: 0,
                modified_at: 1,
                content_hash: None,
                remote_updated_at,
                parent_id: parent.map(str::to_string),
                item_kind: kind.clone(),
            },
            |contract| {
                contract.parent_id = parent.map(str::to_string);
                contract.item_kind = kind;
            },
        )
        .unwrap();
    }

    fn queue(db: &StateDb, op_id: &str, kind: OperationKind, id: &str, parent: Option<&str>) {
        db.enqueue_operation(&PendingOperation {
            op_id: op_id.into(),
            kind,
            file_id: Some(id.into()),
            parent_id: parent.map(str::to_string),
            target_path: None,
            metadata_json: Some(r#"{"name_encrypted":"x"}"#.into()),
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts: 3,
            max_attempts: 25,
            next_retry_at: 9_000,
            last_error: Some(WAITS_FOR_ITEM_KEY.into()),
            backup_source_key: None,
            created_at: 1,
            updated_at: 1,
        })
        .unwrap();
    }

    /// The new folder `OLD` with a file and a folder in it, each with its create.
    fn folder_with_two(db: &StateDb) {
        seed(db, OLD, "/Plans", None, ItemKind::Folder, 0);
        seed(db, "file-in-it", "/Plans/a.txt", Some(OLD), ItemKind::File, 0);
        seed(db, "folder-in-it", "/Plans/Old", Some(OLD), ItemKind::Folder, 0);
        queue(db, "make", OperationKind::CreateFolder, OLD, None);
        queue(db, "make-file", OperationKind::UploadFile, "file-in-it", Some(OLD));
        queue(db, "make-folder", OperationKind::CreateFolder, "folder-in-it", Some(OLD));
    }

    #[test]
    fn the_folder_what_is_in_it_and_its_changes_follow() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        folder_with_two(&db);
        queue(&db, "rename", OperationKind::RenameFile, OLD, None);
        queue(&db, "trash", OperationKind::TrashFile, OLD, None);
        queue(&db, "left", OperationKind::MoveFile, "left-it", None);
        db.0.lock()
            .unwrap()
            .execute(
                "UPDATE operation_queue SET metadata_json = json_object('vacated_parent_id', ?1) WHERE op_id = 'left'",
                params![OLD],
            )
            .unwrap();

        assert!(db.give_new_folder_its_id("make", OLD, NEW, "sealed", None, "/Plans", true, 50).unwrap());

        assert!(db.get_file(OLD).unwrap().is_none());
        let folder = db.get_file(NEW).unwrap().unwrap();
        assert_eq!((folder.path.as_str(), folder.item_kind), ("/Plans", ItemKind::Folder));
        for id in ["file-in-it", "folder-in-it"] {
            assert_eq!(db.get_file(id).unwrap().unwrap().parent_id.as_deref(), Some(NEW));
        }
        for op_id in ["make-file", "make-folder"] {
            assert_eq!(db.get_operation(op_id).unwrap().unwrap().parent_id.as_deref(), Some(NEW));
        }
        let make = db.get_operation("make").unwrap().unwrap();
        assert_eq!(make.file_id.as_deref(), Some(NEW));
        assert_eq!((make.attempts, make.next_retry_at, make.last_error), (0, 50, None));
        let metadata: serde_json::Value = serde_json::from_str(make.metadata_json.as_deref().unwrap()).unwrap();
        assert_eq!(metadata["name_encrypted"], "sealed");
        assert!(db.get_operation("rename").unwrap().is_none(), "the create sends the name");
        assert_eq!(db.get_operation("trash").unwrap().unwrap().file_id.as_deref(), Some(NEW));
        let left = db.get_operation("left").unwrap().unwrap().metadata_json.unwrap();
        assert!(left.contains(NEW) && !left.contains(OLD), "a move out of it started in the same folder");
        assert_eq!(db.resolve_alias(OLD).unwrap().as_deref(), Some(NEW));
        let conn = db.0.lock().unwrap();
        let count = |sql: &str| conn.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM files WHERE path = '/Plans'"), 1);
        assert_eq!(count("SELECT COUNT(*) FROM moved_places"), 0, "nothing moved on disk");
    }

    #[test]
    fn a_folder_the_service_has_keeps_its_id() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        seed(&db, OLD, "/Plans", None, ItemKind::Folder, 7);
        queue(&db, "make", OperationKind::CreateFolder, OLD, None);

        assert!(!db.give_new_folder_its_id("make", OLD, NEW, "sealed", None, "/Plans", true, 50).unwrap());

        assert!(db.get_file(OLD).unwrap().is_some());
        assert!(db.get_file(NEW).unwrap().is_none());
        assert_eq!(db.get_operation("make").unwrap().unwrap().file_id.as_deref(), Some(OLD));
    }

    #[test]
    fn a_folder_moved_since_its_create_was_queued_goes_where_it_is_now() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        seed(&db, "other", "/Other", None, ItemKind::Folder, 7);
        seed(&db, OLD, "/Other/Plans", Some("other"), ItemKind::Folder, 0);
        queue(&db, "make", OperationKind::CreateFolder, OLD, None);
        queue(&db, "move", OperationKind::MoveFile, OLD, Some("other"));

        // In a share the create has to name the row's folder; and a row that moved a moment ago is read again.
        assert!(!db.give_new_folder_its_id("make", OLD, NEW, "sealed", Some("other"), "/Other/Plans", false, 50).unwrap());
        assert!(!db.give_new_folder_its_id("make", OLD, NEW, "sealed", None, "/Other/Plans", true, 50).unwrap());
        assert!(db.get_operation("move").unwrap().is_some());

        assert!(db.give_new_folder_its_id("make", OLD, NEW, "sealed", Some("other"), "/Other/Plans", true, 50).unwrap());
        let make = db.get_operation("make").unwrap().unwrap();
        assert_eq!((make.file_id.as_deref(), make.parent_id.as_deref()), (Some(NEW), Some("other")));
        assert!(db.get_operation("move").unwrap().is_none(), "the create sends the place");
    }

    #[test]
    fn a_folder_renamed_since_it_was_read_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        seed(&db, OLD, "/Plans 2027", None, ItemKind::Folder, 0);
        queue(&db, "make", OperationKind::CreateFolder, OLD, None);
        queue(&db, "rename", OperationKind::RenameFile, OLD, None);

        assert!(!db.give_new_folder_its_id("make", OLD, NEW, "sealed", None, "/Plans", true, 50).unwrap());

        assert_eq!(db.get_file(OLD).unwrap().unwrap().path, "/Plans 2027");
        assert!(db.get_file(NEW).unwrap().is_none());
        assert_eq!(db.get_operation("make").unwrap().unwrap().file_id.as_deref(), Some(OLD));
        assert_eq!(db.get_operation("rename").unwrap().unwrap().file_id.as_deref(), Some(OLD));
    }

    #[test]
    fn twice_changes_nothing_more() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        folder_with_two(&db);

        assert!(db.give_new_folder_its_id("make", OLD, NEW, "sealed", None, "/Plans", true, 50).unwrap());
        assert!(!db.give_new_folder_its_id("make", OLD, NEW, "sealed again", None, "/Plans", true, 60).unwrap());

        let make = db.get_operation("make").unwrap().unwrap();
        assert_eq!((make.file_id.as_deref(), make.next_retry_at), (Some(NEW), 50));
        assert!(make.metadata_json.unwrap().contains("\"sealed\""));
    }

    /// Moved out of a kept folder before it was sent: with its new id it is looked at again, and kept no more.
    #[test]
    fn a_new_folder_moved_out_of_a_kept_one_is_kept_no_more() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        seed(&db, "kept", "/Kept", None, ItemKind::Folder, 7);
        seed(&db, OLD, "/Kept/Plans", Some("kept"), ItemKind::Folder, 0);
        queue(&db, "make", OperationKind::CreateFolder, OLD, Some("kept"));
        let pin = |id: &str| -> String {
            let conn = db.0.lock().unwrap();
            conn.query_row("SELECT inherited_pin_state FROM files WHERE file_id = ?1", params![id], |row| row.get(0))
                .unwrap()
        };
        crate::file_provider_port::with_finder_copies(Default::default(), || {
            db.set_recursive_pin("kept", true, 5).unwrap();
            db.settle_inherited_pins().unwrap();
            assert_eq!(pin(OLD), "pinned");

            db.0.lock()
                .unwrap()
                .execute("UPDATE files SET parent_id = NULL, path = '/Plans' WHERE file_id = ?1", params![OLD])
                .unwrap();
            assert!(db.give_new_folder_its_id("make", OLD, NEW, "sealed", None, "/Plans", true, 50).unwrap());
            db.settle_inherited_pins().unwrap();
            assert_ne!(pin(NEW), "pinned");
        });
    }
}
