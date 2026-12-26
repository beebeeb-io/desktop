//! 0.9.3: what is on disk at the path of an item in the Trash is removed for that item only when it is that item's, a
//! restored item comes back, and an older database's trashed rows are settled once.

use super::sync::snap_node;
use super::*;
use crate::unknown_check::identity_for_tests::names;

const OLD: &str = "33333333-0000-4000-8000-0000000093a1";
const NEW: &str = "33333333-0000-4000-8000-0000000093b1";
const CHILD: &str = "33333333-0000-4000-8000-0000000093a2";

fn put(db: &StateDb, id: &str, path: &str, parent: Option<&str>, kind: ItemKind, status: FileStatus) {
    db.upsert_file_with_contract(
        &FileEntry {
            file_id: id.into(),
            path: path.into(),
            status,
            size_bytes: 5,
            modified_at: 10,
            content_hash: None,
            remote_updated_at: 10,
            parent_id: None,
            item_kind: kind.clone(),
        },
        |contract| {
            contract.namespace = Namespace::MyFiles;
            contract.item_kind = kind.clone();
            contract.parent_id = parent.map(str::to_string);
        },
    )
    .unwrap();
}

fn place() -> (tempfile::TempDir, StateDb, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let root = dir.path().join("sync-root");
    std::fs::create_dir_all(&root).unwrap();
    (dir, db, root)
}

fn remove(db: &StateDb, root: &Path, rows: &[crate::state_db::PrunedRow]) {
    remove_pruned_entries(db, root, rows, &|_, _| LocalEntry::InSync);
}

/// Deleted for good on another device: the new file at that path is not the trashed one.
#[test]
fn a_trashed_item_deleted_for_good_leaves_the_new_file_at_its_path() {
    let (_dir, db, root) = place();
    put(&db, OLD, "a.txt", None, ItemKind::File, FileStatus::Trashing);
    std::fs::write(root.join("a.txt"), b"a person's new file").unwrap();
    let rows = db.delete_file_subtree(OLD).unwrap();
    remove(&db, &root, &rows);
    assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"a person's new file");
    assert!(db.list_kept_copies().unwrap().is_empty(), "nothing is copied aside either");
}

#[test]
fn a_trashed_folder_deleted_for_good_leaves_the_new_folder_at_its_path() {
    let (_dir, db, root) = place();
    put(&db, OLD, "Reports", None, ItemKind::Folder, FileStatus::Trashing);
    put(&db, CHILD, "Reports/a.txt", Some(OLD), ItemKind::File, FileStatus::Trashing);
    std::fs::create_dir(root.join("Reports")).unwrap();
    std::fs::write(root.join("Reports/a.txt"), b"new").unwrap();
    let rows = db.delete_file_subtree(OLD).unwrap();
    assert_eq!(rows.len(), 2);
    remove(&db, &root, &rows);
    assert_eq!(std::fs::read(root.join("Reports/a.txt")).unwrap(), b"new");
    assert!(db.list_removed_folders().unwrap().is_empty(), "the new folder may be made on the server");
}

#[test]
fn a_leftover_that_names_the_trashed_item_goes_with_it() {
    let (_dir, db, root) = place();
    put(&db, OLD, "a.txt", None, ItemKind::File, FileStatus::Trashing);
    std::fs::write(root.join("a.txt"), b"hello").unwrap();
    names(&root.join("a.txt"), OLD);
    let rows = db.delete_file_subtree(OLD).unwrap();
    remove(&db, &root, &rows);
    assert!(!root.join("a.txt").exists());
}

/// One of two live items at a path is trashed elsewhere; the file on disk is the one made on this PC.
#[test]
fn a_trash_of_one_item_leaves_the_file_of_another_at_its_path() {
    let (_dir, db, root) = place();
    put(&db, OLD, "a.txt", None, ItemKind::File, FileStatus::CloudOnly);
    put(&db, NEW, "a.txt", None, ItemKind::File, FileStatus::Local);
    std::fs::write(root.join("a.txt"), b"the other file").unwrap();
    let rows = db.mark_subtree_trashing(OLD).unwrap();
    remove(&db, &root, &rows);
    assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"the other file");
    assert!(db.list_kept_copies().unwrap().is_empty());
}

#[test]
fn a_trash_of_one_folder_leaves_the_folder_of_another_at_its_path() {
    let (_dir, db, root) = place();
    put(&db, OLD, "Reports", None, ItemKind::Folder, FileStatus::CloudOnly);
    put(&db, NEW, "Reports", None, ItemKind::Folder, FileStatus::Local);
    std::fs::create_dir(root.join("Reports")).unwrap();
    let rows = db.mark_subtree_trashing(OLD).unwrap();
    remove(&db, &root, &rows);
    assert!(root.join("Reports").exists());
}

// Restore.

/// The server puts an item whose folder is still in the Trash at the top level.
#[test]
fn an_item_restored_out_of_a_trashed_folder_is_at_the_top_level() {
    let (_dir, db, _root) = place();
    put(&db, OLD, "Reports", None, ItemKind::Folder, FileStatus::Trashing);
    put(&db, NEW, "Reports/Q1", Some(OLD), ItemKind::Folder, FileStatus::Trashing);
    put(&db, CHILD, "Reports/Q1/a.txt", Some(NEW), ItemKind::File, FileStatus::Trashing);
    let back = db.untrash_restored(NEW).unwrap();
    assert_eq!(
        back.iter().map(|row| row.path.as_str()).collect::<Vec<_>>(),
        ["Reports/Q1/a.txt", "Reports/Q1"],
        "where the entries of the trashed items may still be"
    );
    let row = |id: &str| db.get_file(id).unwrap().unwrap();
    assert_eq!((row(NEW).path.as_str(), row(NEW).parent_id, row(NEW).status), ("Q1", None, FileStatus::CloudOnly));
    assert_eq!((row(CHILD).path.as_str(), row(CHILD).status), ("Q1/a.txt", FileStatus::CloudOnly));
    assert_eq!(row(OLD).status, FileStatus::Trashing);
}

#[test]
fn an_item_restored_into_its_live_folder_stays_in_it() {
    let (_dir, db, _root) = place();
    put(&db, OLD, "Reports", None, ItemKind::Folder, FileStatus::CloudOnly);
    put(&db, CHILD, "Reports/a.txt", Some(OLD), ItemKind::File, FileStatus::Trashing);
    db.untrash_restored(CHILD).unwrap();
    let row = db.get_file(CHILD).unwrap().unwrap();
    assert_eq!((row.path.as_str(), row.parent_id.as_deref()), ("Reports/a.txt", Some(OLD)));
}

// An older version's database.

/// A child an older version left live in a trashed folder answered for a file of the folder made again.
#[test]
fn what_an_older_version_left_live_in_a_trashed_folder_goes_with_it_once() {
    let (_dir, db, _root) = place();
    db.set_sync_cursor(3).unwrap();
    put(&db, OLD, "Reports", None, ItemKind::Folder, FileStatus::Trashing);
    put(&db, CHILD, "Reports/a.txt", Some(OLD), ItemKind::File, FileStatus::Local);
    put(&db, NEW, "b.txt", None, ItemKind::File, FileStatus::Local);
    assert_eq!(db.settle_trash_once().unwrap(), Some(1));
    assert_eq!(db.get_file(CHILD).unwrap().unwrap().status, FileStatus::Trashing);
    assert_eq!(db.get_file(NEW).unwrap().unwrap().status, FileStatus::Local);
    assert!(db.resnapshot_reason().unwrap().is_some(), "the server's list is asked once");
    assert_eq!(db.settle_trash_once().unwrap(), None, "once per database");
}

#[test]
fn a_database_without_trashed_rows_asks_for_no_list() {
    let (_dir, db, _root) = place();
    db.set_sync_cursor(3).unwrap();
    put(&db, NEW, "b.txt", None, ItemKind::File, FileStatus::Local);
    assert_eq!(db.settle_trash_once().unwrap(), None);
    assert!(db.resnapshot_reason().unwrap().is_none());
}

/// Restored in the app under an older version: the row stayed in the Trash here while the server lists the item.
#[test]
fn an_item_the_server_lists_comes_back_with_the_first_list_after_the_update() {
    let (_dir, _db, root) = place();
    let mk = [7u8; 32];
    let bridge = test_bridge_with_api(&root.parent().unwrap().join("bridge.db"), "http://127.0.0.1:9".into(), mk);
    put(bridge.db(), OLD, "a.txt", None, ItemKind::File, FileStatus::Trashing);
    put(bridge.db(), NEW, "b.txt", None, ItemKind::File, FileStatus::Trashing);
    let list = || crate::api_client::SyncSnapshot {
        seq_id: 9,
        nodes: vec![snap_node(&mk, OLD, "a.txt", None, false, 10)],
    };
    let apply = || {
        apply_snapshot(&bridge, &root, &list(), now_secs(), now_secs(), &mut Vec::new()).unwrap();
    };
    let status = |id: &str| bridge.db().get_file(id).unwrap().unwrap().status;
    apply();
    assert_eq!(status(OLD), FileStatus::Trashing, "a list may be behind a trash just made");
    bridge.db().settle_trash_once().unwrap();
    apply();
    assert_eq!(status(OLD), FileStatus::CloudOnly);
    assert_eq!(status(NEW), FileStatus::Trashing, "not in the list: still in the Trash");
    bridge.db().set_status(OLD, FileStatus::Trashing).unwrap();
    apply();
    assert_eq!(status(OLD), FileStatus::Trashing, "only that one list");
}

/// Of what its owner deleted, and of a share that ended: the copy with the person's change is a file of their own.
#[test]
fn a_changed_copy_of_a_shared_file_goes_to_the_top_of_the_sync_folder() {
    let (_dir, db, root) = place();
    let folder = root.join("Shared with me").join("Team");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.txt"), b"changed here").unwrap();
    std::fs::write(root.join("Shared with me").join("b.txt"), b"changed too").unwrap();
    let row = |id: &str, path: &str| crate::state_db::PrunedRow {
        file_id: id.into(),
        path: path.into(),
        is_dir: false,
        local_hash: Some(sha256_hex(b"as it was given")),
        fetched_hash: None,
        was_trashing: false,
        disk: None,
    };
    let rows = [row(OLD, "Shared with me/Team/a.txt"), row(CHILD, "Shared with me/b.txt")];
    remove_pruned_entries(&db, &root, &rows, &|_, _| LocalEntry::WhollyLocal);
    let copy = |name: &str| std::fs::read(root.join(format!("{name} ({}).txt", device_word!()))).unwrap();
    assert_eq!(copy("a"), b"changed here");
    assert_eq!(copy("b"), b"changed too");
    assert!(std::fs::read_dir(&folder).unwrap().next().is_none(), "nothing is added to the shared folder");
}
