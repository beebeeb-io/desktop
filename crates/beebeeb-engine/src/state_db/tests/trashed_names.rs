//! `trashed_names` tests (0.9.3): a row in the Trash keeps its old path; it never stands in the way of a live item of
//! that name, and a trash or a restore of one of two folders at one path changes only what is in that folder.

use super::*;

fn put(db: &StateDb, id: &str, path: &str, parent: Option<&str>, folder: bool, status: FileStatus) {
    let kind = if folder { ItemKind::Folder } else { ItemKind::File };
    db.upsert_file_with_contract(
        &FileEntry {
            file_id: id.into(),
            path: path.into(),
            status,
            size_bytes: 5,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: kind.clone(),
        },
        |contract| {
            contract.namespace = Namespace::MyFiles;
            contract.parent_id = parent.map(str::to_string);
            contract.item_kind = kind.clone();
        },
    )
    .unwrap();
}

fn db() -> (tempfile::TempDir, StateDb) {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    (dir, db)
}

fn status(db: &StateDb, id: &str) -> FileStatus {
    db.get_file(id).unwrap().unwrap().status
}

#[test]
fn a_live_row_answers_for_its_path_whatever_the_age_or_slash_shape_of_a_trashed_one() {
    let (_dir, db) = db();
    put(&db, "old-a", "a.txt", None, false, FileStatus::Trashing);
    put(&db, "new-a", "a.txt", None, false, FileStatus::Local);
    put(&db, "old-b", "b.txt", None, false, FileStatus::Trashing);
    put(&db, "new-b", "/b.txt", None, false, FileStatus::Local);
    for (path, id) in [("a.txt", "new-a"), ("b.txt", "new-b"), ("/b.txt", "new-b")] {
        assert_eq!(db.get_file_by_path(path).unwrap().unwrap().file_id, id, "{path}");
        assert!(db.file_rows_at_path(path).unwrap().iter().any(|row| row.file_id == id), "{path}");
    }
    db.set_status("new-a", FileStatus::Trashing).unwrap();
    assert!(db.get_file_by_path("a.txt").unwrap().is_some(), "a trashed row alone still answers");
}

#[test]
fn a_trashed_items_name_is_free() {
    let (_dir, db) = db();
    put(&db, "docs", "Docs", None, true, FileStatus::Local);
    put(&db, "old", "Docs/Report.txt", Some("docs"), false, FileStatus::Trashing);
    put(&db, "live", "Docs/Plan.txt", Some("docs"), false, FileStatus::Local);
    let names = db.child_names_lowercase(Some("docs")).unwrap();
    assert!(names.contains("plan.txt"));
    assert!(!names.contains("report.txt"), "{names:?}");
}

#[test]
fn a_trash_or_restore_of_one_of_two_folders_at_a_path_stays_in_that_folder() {
    let (_dir, db) = db();
    put(&db, "old", "Reports", None, true, FileStatus::Trashing);
    put(&db, "old-child", "Reports/a.txt", Some("old"), false, FileStatus::Local);
    put(&db, "old-deep", "Reports/Q1/b.txt", Some("old-q1"), false, FileStatus::Local);
    put(&db, "old-q1", "Reports/Q1", Some("old"), true, FileStatus::Local);
    put(&db, "new", "Reports", None, true, FileStatus::Local);
    put(&db, "new-child", "Reports/a.txt", Some("new"), false, FileStatus::Local);

    let marked: Vec<String> = db.mark_subtree_trashing("old").unwrap().into_iter().map(|r| r.file_id).collect();
    assert_eq!(marked, ["old-deep", "old-child", "old-q1"], "children before parents");
    assert_eq!(status(&db, "new-child"), FileStatus::Local);

    db.set_status("new-child", FileStatus::Trashing).unwrap();
    db.untrash_subtree("old").unwrap();
    assert_eq!(status(&db, "old-child"), FileStatus::CloudOnly);
    assert_eq!(status(&db, "old-deep"), FileStatus::CloudOnly);
    assert_eq!(status(&db, "new-child"), FileStatus::Trashing, "the other folder's own trash");
}

/// Rows written before a parent was recorded are placed by their path, as long as one folder holds it.
#[test]
fn a_row_with_no_parent_follows_the_only_folder_at_its_path() {
    let (_dir, db) = db();
    put(&db, "docs", "/Docs", None, true, FileStatus::Local);
    put(&db, "orphan", "Docs/a.txt", None, false, FileStatus::Local);
    assert_eq!(db.mark_subtree_trashing("docs").unwrap().len(), 2);
    assert_eq!(status(&db, "orphan"), FileStatus::Trashing);
    assert_eq!(db.untrash_subtree("docs").unwrap().len(), 2);
    assert_eq!(status(&db, "orphan"), FileStatus::CloudOnly);
}

const LONGEST: i64 = 7_200;

fn trash_op(id: &str, attempts: i64, due: i64) -> PendingOperation {
    PendingOperation {
        op_id: format!("trash-{id}"),
        kind: OperationKind::TrashFile,
        file_id: Some(id.into()),
        parent_id: None,
        target_path: None,
        metadata_json: None,
        payload_path: None,
        base_version: None,
        base_object_version_id: None,
        attempts,
        max_attempts: 25,
        next_retry_at: due,
        last_error: None,
        backup_source_key: None,
        created_at: 0,
        updated_at: 0,
    }
}

fn has_trash(db: &StateDb, id: &str) -> bool {
    db.list_operations_for_file(id).unwrap().iter().any(|op| op.kind == OperationKind::TrashFile)
}

#[test]
fn held_deletes_in_a_folder_that_is_back_are_taken_back() {
    let (_dir, db) = db();
    let now = now_secs();
    put(&db, "a", "A", None, true, FileStatus::CloudOnly);
    put(&db, "s", "A/S", Some("a"), true, FileStatus::CloudOnly);
    put(&db, "f1", "A/1.txt", Some("a"), false, FileStatus::Trashing);
    put(&db, "f2", "A/S/2.txt", Some("s"), false, FileStatus::Trashing);
    put(&db, "f3", "A/S/3.txt", Some("s"), false, FileStatus::Trashing);
    put(&db, "f4", "A/S/4.txt", Some("s"), false, FileStatus::CloudOnly);
    for id in ["f1", "f2", "f3"] {
        db.enqueue_operation(&trash_op(id, 0, now + 3600)).unwrap();
    }
    let rows = db.rows_of_held_trashes_inside("a", now, LONGEST).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].file_id, "f1", "the nearest to the folder first");
    assert!(has_trash(&db, "f1"), "asking writes nothing");

    assert_eq!(db.take_back_held_trashes_inside("a", now, LONGEST, &HashSet::new()).unwrap(), 3);
    for id in ["f1", "f2", "f3", "f4"] {
        assert_eq!(status(&db, id), FileStatus::CloudOnly, "{id}");
        assert!(!has_trash(&db, id), "{id}");
    }
}

#[test]
fn a_delete_that_is_due_tried_or_outside_stays() {
    let (_dir, db) = db();
    let now = now_secs();
    put(&db, "a", "A", None, true, FileStatus::CloudOnly);
    put(&db, "b", "B", None, true, FileStatus::CloudOnly);
    put(&db, "due", "A/due.txt", Some("a"), false, FileStatus::Trashing);
    put(&db, "tried", "A/tried.txt", Some("a"), false, FileStatus::Trashing);
    put(&db, "outside", "B/outside.txt", Some("b"), false, FileStatus::Trashing);
    db.enqueue_operation(&trash_op("due", 0, now)).unwrap();
    db.enqueue_operation(&trash_op("tried", 1, now + 3600)).unwrap();
    db.enqueue_operation(&trash_op("outside", 0, now + 3600)).unwrap();

    assert_eq!(db.take_back_held_trashes_inside("a", now, LONGEST, &HashSet::new()).unwrap(), 0);
    for id in ["due", "tried", "outside"] {
        assert_eq!(status(&db, id), FileStatus::Trashing, "{id}");
        assert!(has_trash(&db, id), "{id}");
    }
}

#[test]
fn a_folder_in_the_trash_takes_nothing_back() {
    let (_dir, db) = db();
    let now = now_secs();
    put(&db, "a", "A", None, true, FileStatus::Trashing);
    put(&db, "f", "A/f.txt", Some("a"), false, FileStatus::Trashing);
    db.enqueue_operation(&trash_op("f", 0, now + 3600)).unwrap();

    assert!(db.rows_of_held_trashes_inside("a", now, LONGEST).unwrap().is_empty());
    assert_eq!(db.take_back_held_trashes_inside("a", now, LONGEST, &HashSet::new()).unwrap(), 0);
    assert_eq!(status(&db, "f"), FileStatus::Trashing);
    assert!(has_trash(&db, "f"));
}

#[test]
fn a_folder_is_found_by_its_number_for_a_day() {
    let (_dir, db) = db();
    let now = now_secs();
    for (id, path) in [("a", "A"), ("b", "B")] {
        put(&db, id, path, None, true, FileStatus::CloudOnly);
        db.enqueue_finder_change(&trash_op(id, 0, now + 3600), QueuedRow::TrashedWithContents { file_id: id }).unwrap();
    }
    // Above what a signed number of SQLite holds.
    let number = u64::MAX - 1;
    db.note_trash_folder_disk_id("a", number).unwrap();
    assert_eq!(db.folder_of_trash_disk_id(number, now + 3600).unwrap().as_deref(), Some("a"));
    assert_eq!(db.folder_of_trash_disk_id(number, now + 25 * 3600).unwrap(), None);
    assert_eq!(db.folder_of_trash_disk_id(7, now + 3600).unwrap(), None);

    db.note_trash_folder_disk_id("b", number).unwrap();
    assert_eq!(db.folder_of_trash_disk_id(number, now + 3600).unwrap(), None, "two folders have the number");
}
