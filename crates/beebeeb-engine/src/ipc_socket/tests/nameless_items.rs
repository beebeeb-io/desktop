//! A row with no name is never a Finder item.
//!
//! The File Provider framework ends the extension's process when it is handed an item with an empty file name
//! (`__FILEPROVIDER_BAD_ITEM_MISSING_FILENAME__`, an assert inside `-[FPItem initWithVendorItem:...]`): 25 crash
//! reports of the extension between 6 and 13 December 2026 on the owner's Mac, every one from
//! `FileProviderEnumerator.enumerateItems`. A row gets an empty path when the server's name for it could not be
//! read the first time it was seen (`engine_bridge::meta_2::read_server_name`: nothing readable to keep). The
//! root listing already left such a row out; a folder's listing, the trash listing, the change feed and the
//! one-item lookup did not.

use super::*;
use crate::state_db::FileContractState;

fn seed(db: &StateDb, id: &str, path: &str, parent: Option<&str>, kind: ItemKind, status: FileStatus) {
    db.upsert_file(&FileEntry {
        file_id: id.into(),
        path: path.into(),
        status,
        size_bytes: 7,
        modified_at: 5,
        content_hash: None,
        remote_updated_at: 5,
        parent_id: parent.map(str::to_string),
        item_kind: kind.clone(),
    })
    .unwrap();
    let mut contract: FileContractState = db.get_file_contract_state(id).unwrap().unwrap();
    contract.item_kind = kind;
    contract.parent_id = parent.map(str::to_string);
    db.set_file_contract_state(&contract).unwrap();
}

/// A folder with one named child and nameless ones (an empty path, and a path of slashes only), a nameless row
/// at the top of trash, and a nameless row at the root.
fn state_with_nameless_rows() -> (tempfile::TempDir, StateDb) {
    let dir = tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    seed(&db, "docs", "/Docs", None, ItemKind::Folder, FileStatus::Local);
    seed(&db, "named", "/Docs/n.txt", Some("docs"), ItemKind::File, FileStatus::Local);
    seed(&db, "nameless", "", Some("docs"), ItemKind::File, FileStatus::CloudOnly);
    seed(&db, "slashes", "//", Some("docs"), ItemKind::Folder, FileStatus::CloudOnly);
    seed(&db, "nameless-trash", "", None, ItemKind::File, FileStatus::Trashing);
    seed(&db, "nameless-root", "", None, ItemKind::File, FileStatus::CloudOnly);
    (dir, db)
}

fn names(items: &[FileProviderItemPayload]) -> Vec<(&str, &str)> {
    let mut names: Vec<(&str, &str)> = items
        .iter()
        .map(|item| (item.identifier.as_str(), item.filename.as_str()))
        .collect();
    names.sort();
    names
}

#[test]
fn no_listing_holds_an_item_without_a_file_name() {
    let (_dir, db) = state_with_nameless_rows();

    let folder = list_file_provider_items(&db, "docs");
    assert_eq!(names(&folder), vec![("named", "n.txt")], "the folder lists its named child only");

    let trash = list_file_provider_items(&db, FP_TRASH_APPLE);
    assert!(trash.iter().all(|item| !item.filename.is_empty()), "trash: {:?}", names(&trash));
    assert!(trash.iter().all(|item| item.identifier != "nameless-trash"));

    let root = list_file_provider_items(&db, FP_ROOT_APPLE);
    assert_eq!(names(&root), vec![("docs", "Docs")], "the root lists the named folder only");
}

#[test]
fn the_change_feed_never_carries_an_item_without_a_file_name() {
    let (_dir, db) = state_with_nameless_rows();
    let change = |id: &str| crate::state_db::FileChange {
        seq: 1,
        file_id: id.into(),
        kind: crate::state_db::FpChangeKind::Created,
        old_parent_id: None,
        new_parent_id: Some("docs".into()),
    };
    let payloads = file_provider_change_payloads(&db, vec![change("named"), change("nameless"), change("slashes")]);
    assert_eq!(payloads.len(), 3);
    assert_eq!(
        payloads[0].item.as_ref().map(|item| item.filename.as_str()),
        Some("n.txt"),
        "a named row rides along as before"
    );
    for nameless in &payloads[1..] {
        assert!(nameless.item.is_none(), "{}: no item payload for a nameless row", nameless.file_id);
        // As a hidden row: sent as a delete, so a Finder that somehow knew the id drops it instead of asking for it.
        assert_eq!(nameless.kind, crate::state_db::FpChangeKind::Deleted.as_str(), "{}", nameless.file_id);
    }
}

#[test]
fn the_one_item_lookup_answers_not_found_for_a_row_without_a_file_name() {
    let (_dir, db) = state_with_nameless_rows();
    assert!(
        matches!(file_status_response(&db, "named"), IpcResponse::FileStatus(item) if item.filename == "n.txt")
    );
    for id in ["nameless", "slashes", "nameless-trash", "nameless-root"] {
        assert!(
            matches!(file_status_response(&db, id), IpcResponse::Error { .. }),
            "{id}: a nameless row is not an item Finder can be given"
        );
    }
}
