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
