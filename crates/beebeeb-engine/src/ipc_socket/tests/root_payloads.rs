//! Root enumeration, shared-root and 1694 add-subitems payload tests.

use super::*;
use crate::state_db::fp_shared::FP_SHARED_WITH_ME;

// ------------------------------------------------------------------
// One root in Finder: the person's REAL top-level tree and, while something
// is shared with them, the folder "Shared with me" (the mark
// `state_db::fp_shared`). The containers `My files`, `Offline` and
// `Conflicts` are never listed.
//
// `files.parent_id` stores the
// SERVER's parent UUID, or NULL for vault-root items — never a
// `namespace:` id (`normalize_parent_id` strips those from Finder
// writes). The namespace parentage existed ONLY at payload-assembly
// time, as the `file_entry_payload*` fallback identifier. So no state.db
// remap is needed: pointing the fallback at the root container presents
// top-level items as the root's children.
// ------------------------------------------------------------------

#[test]
fn test_1701_root_container_enumerates_real_files_and_the_shared_folder_only_with_its_mark() {
    let dir = tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    db.upsert_file(&FileEntry {
        file_id: "1701-file".into(),
        path: "/notes.txt".into(),
        status: FileStatus::Local,
        size_bytes: 3,
        modified_at: 1,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: ItemKind::File,
    })
    .unwrap();
    db.upsert_file(&FileEntry {
        file_id: "1701-folder".into(),
        path: "/Projects".into(),
        status: FileStatus::Local,
        size_bytes: 0,
        modified_at: 1,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: ItemKind::Folder,
    })
    .unwrap();
    seed_shared_root(&db, "1701-shared", "Shared with me/Team", PERMISSION_READ);

    // Nothing told Finder of the folder: what is shared stays in state.db and is listed nowhere.
    let items = list_file_provider_items(&db, FP_ROOT_APPLE);
    assert_own_top_level(&items);
    assert_eq!(
        items.len(),
        2,
        "without the mark the root holds the person's own files only"
    );
    assert!(list_file_provider_items(&db, FP_SHARED_WITH_ME).is_empty());

    // With the mark: the folder comes beside the person's own files, and what is shared is in it.
    assert!(db.settle_fp_shared(true).unwrap());
    let items = list_file_provider_items(&db, FP_ROOT_APPLE);
    assert_own_top_level(&items);
    assert_eq!(items.len(), 3, "with the mark the root holds one item more");
    let folder = items.iter().find(|i| i.identifier == FP_SHARED_WITH_ME).unwrap();
    assert_eq!(folder.filename, "Shared with me");
    assert_eq!(folder.kind, "folder");
    assert_eq!(folder.parent_identifier, FP_ROOT_APPLE);
    assert_eq!(folder.capabilities, CAP_READ);
    let shared = list_file_provider_items(&db, FP_SHARED_WITH_ME);
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].identifier, "1701-shared");
    assert_eq!(shared[0].parent_identifier, FP_SHARED_WITH_ME);
}

/// The root holds the person's own two items, none of the containers that are never listed, and no shared item itself.
fn assert_own_top_level(items: &[FileProviderItemPayload]) {
    let names: Vec<&str> = items.iter().map(|i| i.filename.as_str()).collect();
    for own in ["1701-file", "1701-folder"] {
        assert!(
            items.iter().any(|i| i.identifier == own),
            "{own} must be a child of the root container, got {names:?}"
        );
    }
    assert!(
        items.iter().all(|i| i.kind != "namespace"),
        "no namespace item may be listed at the root, got {names:?}"
    );
    for synthetic in ["My files", "Offline", "Conflicts"] {
        assert!(
            !names.contains(&synthetic),
            "{synthetic:?} must not be listed at the root"
        );
    }
    assert!(
        !items.iter().any(|i| i.identifier == "1701-shared"),
        "a shared item is never directly in the root"
    );
}

#[test]
fn test_1701_top_level_items_are_presented_as_children_of_the_root() {
    let dir = tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    db.upsert_file(&FileEntry {
        file_id: "1701-file".into(),
        path: "/notes.txt".into(),
        status: FileStatus::Local,
        size_bytes: 3,
        modified_at: 1,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: ItemKind::File,
    })
    .unwrap();
    // With a contract whose parent is the server root (`parent_id` NULL —
    // exactly what snapshot ingest writes for top-level rows).
    let mut contract = db.get_file_contract_state("1701-file").unwrap().unwrap();
    contract.namespace = Namespace::MyFiles;
    contract.item_kind = ItemKind::File;
    db.set_file_contract_state(&contract).unwrap();

    let items = list_file_provider_items(&db, FP_ROOT_APPLE);
    let item = items.iter().find(|i| i.identifier == "1701-file").unwrap();
    assert_eq!(
        item.parent_identifier, FP_ROOT_APPLE,
        "a top-level item must be presented as a child of the ROOT container, not of a synthetic namespace"
    );
}

/// Spec 2026-10-09 §7.2 (final review): the root lists the rows with no parent, as a
/// folder lists its children and as every reply names the parent, whatever the path
/// says. A row with no name is still left out.
#[test]
fn the_root_lists_the_rows_without_a_parent_whatever_their_path() {
    let dir = tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let row = |file_id: &str, path: &str, parent: Option<&str>| {
        db.upsert_file(&FileEntry {
            file_id: file_id.into(),
            path: path.into(),
            status: FileStatus::Uploading,
            size_bytes: 3,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
        let mut contract = db.get_file_contract_state(file_id).unwrap().unwrap();
        contract.parent_id = parent.map(str::to_string);
        db.set_file_contract_state(&contract).unwrap();
    };
    // A Finder create in a folder this Mac has no row for keeps its name alone as the path.
    row("named-alone-in-a-folder", "n1.txt", Some("folder-1"));
    row("top-level", "top.txt", None);
    row("no-name", "", None);

    let root: Vec<String> = list_file_provider_items(&db, FP_ROOT_APPLE)
        .into_iter()
        .map(|item| item.identifier)
        .collect();
    assert_eq!(root, vec!["top-level".to_string()]);
    let folder: Vec<String> = list_file_provider_items(&db, "folder-1")
        .into_iter()
        .map(|item| item.identifier)
        .collect();
    assert_eq!(folder, vec!["named-alone-in-a-folder".to_string()]);
}

#[test]
fn test_1701_change_feed_top_level_item_parents_onto_the_root() {
    let dir = tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    db.upsert_file(&FileEntry {
        file_id: "1701-file".into(),
        path: "/notes.txt".into(),
        status: FileStatus::Local,
        size_bytes: 3,
        modified_at: 1,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: ItemKind::File,
    })
    .unwrap();
    db.record_file_change("1701-file", crate::state_db::FpChangeKind::Modified, None)
        .unwrap();

    let (changes, _) = db.list_file_changes_paged(None, 100).unwrap().unwrap();
    let payloads = file_provider_change_payloads(&db, changes);
    let payload = payloads.iter().find(|p| p.file_id == "1701-file").unwrap();
    let item = payload
        .item
        .as_ref()
        .expect("a modified row carries the full item payload");
    assert_eq!(
        item.parent_identifier, FP_ROOT_APPLE,
        "the change feed must present a top-level item as a child of the ROOT container — the Swift materialized-set filter keys off this parent"
    );
}

#[test]
fn test_1701_change_feed_gives_no_item_for_a_shared_row_without_the_folder_in_finder() {
    // Without the mark of the folder "Shared with me" a shared row rides the
    // change feed with NO item payload: the extension skips a line without an
    // item, and the line itself still reports and advances the anchor. An item
    // would name a folder Finder doesn't have, or land beneath the root. With
    // the mark: tests/shared_items.rs.
    let dir = tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    seed_shared_root(&db, "shared-live", "Shared with me/Docs", PERMISSION_READ);
    db.record_file_change("shared-live", crate::state_db::FpChangeKind::Modified, None)
        .unwrap();
    db.upsert_file(&FileEntry {
        file_id: "mine-live".into(),
        path: "/mine.txt".into(),
        status: FileStatus::Local,
        size_bytes: 3,
        modified_at: 1,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: ItemKind::File,
    })
    .unwrap();
    db.record_file_change("mine-live", crate::state_db::FpChangeKind::Modified, None)
        .unwrap();

    let (changes, _) = db.list_file_changes_paged(None, 100).unwrap().unwrap();
    let payloads = file_provider_change_payloads(&db, changes);
    let shared = payloads.iter().find(|p| p.file_id == "shared-live").unwrap();
    assert!(
        shared.item.is_none(),
        "a shared row carries no item while the folder is not in Finder"
    );
    let mine = payloads.iter().find(|p| p.file_id == "mine-live").unwrap();
    assert!(mine.item.is_some(), "a live MyFiles row keeps its ride-along payload");
}

/// A shared folder is only looked at in Finder, whatever its rights are: adding to it is not offered either.
#[test]
fn test_1701_shared_root_folder_payload_is_read_only_whatever_its_rights() {
    let dir = tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    seed_shared_root(&db, "read-root", "Shared with me/Read only", PERMISSION_READ);
    seed_shared_root(
        &db,
        "write-root",
        "Shared with me/Editable",
        PERMISSION_READ | PERMISSION_WRITE,
    );
    for id in ["read-root", "write-root"] {
        let entry = db.get_file(id).unwrap().unwrap();
        let payload = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
        assert_eq!(payload.kind, "folder");
        assert_eq!(payload.capabilities, CAP_READ, "{id}");
    }
}

#[test]
fn test_is_authorized_peer_matches_only_same_uid() {
    // The real cross-UID rejection cannot be exercised end-to-end in a
    // sandboxed test runner (it needs root/setuid to connect as a different
    // real UID), so this pins the exact comparison the live peer-cred check
    // uses (task 1247).
    assert!(is_authorized_peer(1000, 1000));
    assert!(!is_authorized_peer(1000, 1001));
    assert!(!is_authorized_peer(0, 1000));
    assert!(is_authorized_peer(0, 0));
}

// ── Task 1694: Finder blocks adding files to folders — add-subitems
// capability bit ─────────────────────────────────────────────────────────

// Task 1701: the namespace-payload variant of this test
// (`test_1694_namespace_payload_grants_add_subitems`) died WITH
// `namespace_payload` — the synthetic containers are no longer built, and
// dead code does not ship. The 1694 intent lives on in the folder payload
// tests below and in the 1701 shared-root test above.

#[test]
fn test_1694_local_folder_payload_grants_add_subitems() {
    let dir = tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    seed_1694_item(
        &db,
        "1694-local-folder",
        FileStatus::Local,
        PERMISSION_READ | PERMISSION_WRITE,
        ItemKind::Folder,
    );
    let entry = db.get_file("1694-local-folder").unwrap().unwrap();
    let payload = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
    assert_eq!(payload.kind, "folder");
    assert!(
        payload.capabilities & CAP_ADD_SUBITEMS != 0,
        "a live Local folder must grant ADD_SUBITEMS (task 1694), got {:#b}",
        payload.capabilities
    );
}

#[test]
fn test_1694_cloud_only_folder_payload_grants_add_subitems() {
    // The majority real-world case: CloudOnly entries dominate the tree
    // (the owner's vault: 8195 cloud_only files), so the fix is worthless
    // unless a CloudOnly folder also accepts drops.
    let dir = tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    seed_1694_item(
        &db,
        "1694-cloud-folder",
        FileStatus::CloudOnly,
        PERMISSION_READ | PERMISSION_WRITE,
        ItemKind::Folder,
    );
    let entry = db.get_file("1694-cloud-folder").unwrap().unwrap();
    let payload = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
    assert_eq!(payload.kind, "folder");
    assert!(
        payload.capabilities & CAP_ADD_SUBITEMS != 0,
        "a live CloudOnly folder must grant ADD_SUBITEMS (task 1694), got {:#b}",
        payload.capabilities
    );
}

#[test]
fn test_1694_trashing_folder_payload_does_not_grant_add_subitems() {
    // `Trashing` is the read-only terminal state (a locally-deleted item
    // whose server-trash is pending); a folder on its way out must NOT
    // accept new sub-items — in either payload branch.
    let dir = tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    seed_1694_item(
        &db,
        "1694-trashing-folder",
        FileStatus::Trashing,
        PERMISSION_READ | PERMISSION_WRITE,
        ItemKind::Folder,
    );
    let entry = db.get_file("1694-trashing-folder").unwrap().unwrap();
    let contract_payload = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
    assert_eq!(contract_payload.kind, "folder");
    assert!(
        contract_payload.capabilities & CAP_ADD_SUBITEMS == 0,
        "a Trashing folder must NOT grant ADD_SUBITEMS, got {:#b}",
        contract_payload.capabilities
    );

    let no_contract_payload = file_entry_payload_without_contract(&entry, FP_ROOT_APPLE);
    assert!(
        no_contract_payload.capabilities & CAP_ADD_SUBITEMS == 0,
        "a Trashing folder must NOT grant ADD_SUBITEMS in the no-contract fallback either, got {:#b}",
        no_contract_payload.capabilities
    );
}

#[test]
fn test_1694_file_payload_does_not_grant_add_subitems() {
    // Only folders accept sub-items; a file payload must never carry the
    // bit, whatever its status.
    let dir = tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    seed_1694_item(
        &db,
        "1694-local-file",
        FileStatus::Local,
        PERMISSION_READ | PERMISSION_WRITE,
        ItemKind::File,
    );
    let entry = db.get_file("1694-local-file").unwrap().unwrap();
    let payload = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
    assert_eq!(payload.kind, "file");
    assert!(
        payload.capabilities & CAP_ADD_SUBITEMS == 0,
        "a file payload must NOT grant ADD_SUBITEMS, got {:#b}",
        payload.capabilities
    );
}

#[test]
fn test_1694_no_contract_folder_payload_grants_add_subitems_and_reports_folder_kind() {
    // The no-contract fallback used to hardcode kind "file". It must
    // derive the kind from FileEntry.item_kind (the files.item_kind
    // column) — otherwise a contract-less folder is mis-reported as a
    // file AND loses the folder ADD grant.
    let entry = FileEntry {
        file_id: "1694-nc-folder".into(),
        path: "My files/1694-nc-folder".into(),
        status: FileStatus::Local,
        size_bytes: 0,
        modified_at: 1,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: ItemKind::Folder,
    };
    let payload = file_entry_payload_without_contract(&entry, FP_ROOT_APPLE);
    assert_eq!(
        payload.kind, "folder",
        "no-contract fallback must derive kind from FileEntry.item_kind, not hardcode \"file\""
    );
    assert!(
        payload.capabilities & CAP_ADD_SUBITEMS != 0,
        "a no-contract live folder must grant ADD_SUBITEMS, got {:#b}",
        payload.capabilities
    );
}

#[test]
fn test_1694_no_contract_file_payload_does_not_grant_add_subitems() {
    let entry = FileEntry {
        file_id: "1694-nc-file".into(),
        path: "My files/1694-nc-file.txt".into(),
        status: FileStatus::Local,
        size_bytes: 0,
        modified_at: 1,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: ItemKind::File,
    };
    let payload = file_entry_payload_without_contract(&entry, FP_ROOT_APPLE);
    assert_eq!(payload.kind, "file");
    assert!(
        payload.capabilities & CAP_ADD_SUBITEMS == 0,
        "a no-contract file payload must NOT grant ADD_SUBITEMS, got {:#b}",
        payload.capabilities
    );
}

fn seed_shared_root(db: &StateDb, file_id: &str, path: &str, permissions: i64) {
    db.upsert_file(&FileEntry {
        file_id: file_id.into(),
        path: path.into(),
        status: FileStatus::Local,
        size_bytes: 0,
        modified_at: 1,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: ItemKind::File,
    })
    .unwrap();
    let mut contract = db.get_file_contract_state(file_id).unwrap().unwrap();
    contract.namespace = Namespace::SharedWithMe;
    contract.shared_root_id = Some(file_id.into());
    contract.share_id = Some(format!("invite-{file_id}"));
    contract.permission_bits = permissions;
    contract.item_kind = ItemKind::Folder;
    contract.content_type = Some("public.folder".into());
    db.set_file_contract_state(&contract).unwrap();
}

// ------------------------------------------------------------------
// mac-258: the `.mayAlreadyExist` check asks for ONE child by name and
// kind (`FindFileProviderChild`) instead of listing the whole parent. It
// must find exactly the item the listing would have matched, or a replayed
// create is answered with the wrong item (data lost) or created twice.
// ------------------------------------------------------------------

fn seed_258(db: &StateDb, file_id: &str, path: &str, parent: Option<&str>, kind: ItemKind, status: FileStatus) {
    db.upsert_file(&FileEntry {
        file_id: file_id.into(),
        path: path.into(),
        status,
        size_bytes: 3,
        modified_at: 1,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: kind.clone(),
    })
    .unwrap();
    let mut contract = db.get_file_contract_state(file_id).unwrap().unwrap();
    contract.parent_id = parent.map(str::to_string);
    contract.item_kind = kind;
    db.set_file_contract_state(&contract).unwrap();
}

#[test]
fn mac258_find_child_matches_what_the_listing_matches() {
    let dir = tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    seed_258(&db, "r-file", "/notes.txt", None, ItemKind::File, FileStatus::Local);
    seed_258(&db, "r-folder", "/Projects", None, ItemKind::Folder, FileStatus::Local);
    // A folder and a file with the same name under one parent: the kind picks one.
    seed_258(
        &db,
        "p-twin-folder",
        "/Projects/twin",
        Some("r-folder"),
        ItemKind::Folder,
        FileStatus::Local,
    );
    seed_258(
        &db,
        "p-twin-file",
        "/Projects/twin",
        Some("r-folder"),
        ItemKind::File,
        FileStatus::CloudOnly,
    );
    seed_258(
        &db,
        "p-file",
        "/Projects/a.txt",
        Some("r-folder"),
        ItemKind::File,
        FileStatus::CloudOnly,
    );
    // Going to the trash: neither listed nor found.
    seed_258(
        &db,
        "p-gone",
        "/Projects/gone.txt",
        Some("r-folder"),
        ItemKind::File,
        FileStatus::Trashing,
    );
    // Shared content is not a Finder surface at the root.
    seed_shared_root(&db, "r-shared", "Team", PERMISSION_READ);

    let containers = [FP_ROOT_APPLE, "r-folder", "no-such-folder"];
    let names = [
        "notes.txt",
        "Projects",
        "twin",
        "a.txt",
        "gone.txt",
        "Team",
        "A.TXT",
        "",
        "missing",
    ];
    let mut found = 0;
    for container in containers {
        let listed = list_file_provider_items(&db, container);
        for name in names {
            for kind in ["file", "folder"] {
                let expected = listed
                    .iter()
                    .find(|item| item.filename == name && item.kind == kind)
                    .map(|item| {
                        (
                            item.identifier.clone(),
                            item.parent_identifier.clone(),
                            item.content_version.clone(),
                        )
                    });
                let got = find_file_provider_child(&db, container, name, kind)
                    .unwrap()
                    .map(|item| (item.identifier, item.parent_identifier, item.content_version));
                assert_eq!(got, expected, "{container} / {name:?} / {kind}");
                found += usize::from(got.is_some());
            }
        }
    }
    // The trash lists the trashed file, but nothing is created there: no child to match.
    assert!(
        list_file_provider_items(&db, FP_TRASH_APPLE)
            .iter()
            .any(|item| item.filename == "gone.txt")
    );
    assert!(
        find_file_provider_child(&db, FP_TRASH_APPLE, "gone.txt", "file")
            .unwrap()
            .is_none()
    );
    // It checked something: root file + folder, both twins and the folder's file.
    assert_eq!(found, 5, "five children are found");
    assert_eq!(
        find_file_provider_child(&db, "r-folder", "twin", "file")
            .unwrap()
            .map(|item| item.identifier),
        Some("p-twin-file".to_string())
    );
}

#[test]
fn mac258_find_child_request_and_reply_wire_shape() {
    // The Swift bridge sends exactly this; the reply is an object, `item` null when not found.
    let request: IpcRequest =
        serde_json::from_str(r#"{"FindFileProviderChild":{"container_id":"x","filename":"a.txt","kind":"file"}}"#)
            .unwrap();
    assert!(matches!(
        request,
        IpcRequest::FindFileProviderChild { ref container_id, ref filename, ref kind }
            if container_id == "x" && filename == "a.txt" && kind == "file"
    ));
    let reply = serde_json::to_string(&IpcResponse::FileProviderChild { item: None }).unwrap();
    assert_eq!(reply, r#"{"FileProviderChild":{"item":null}}"#);
}
