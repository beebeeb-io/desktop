//! 1697/1698 item payload, reparent/trash and contract tests.

use super::*;

// ------------------------------------------------------------------
// Task 1697: capabilities completion + item metadata. RED-first: these
// were seen failing before the CAP_REPARENT/CAP_TRASH bits and the
// dates/childItemCount/version-split fields existed.
// ------------------------------------------------------------------

fn live_file_entry(status: FileStatus) -> FileEntry {
    FileEntry {
        file_id: "1697-item".into(),
        path: "/docs/report.txt".into(),
        status,
        size_bytes: 120,
        modified_at: 1_700_000_100,
        content_hash: None,
        remote_updated_at: 1_700_000_200,
        parent_id: None,
        item_kind: ItemKind::File,
    }
}

fn live_contract() -> crate::state_db::FileContractState {
    crate::state_db::FileContractState {
        file_id: "1697-item".into(),
        namespace: crate::state_db::Namespace::MyFiles,
        parent_id: None,
        shared_root_id: None,
        share_id: None,
        owner_email: None,
        permission_bits: 0,
        item_kind: crate::state_db::ItemKind::File,
        content_type: None,
        current_version: 7,
        current_object_version_id: None,
        local_base_version: 0,
        local_hash: None,
        cache_path: None,
        cache_bytes: 0,
        pin_state: crate::state_db::PinState::Inherit,
        inherited_pin_state: crate::state_db::PinState::Unpinned,
        last_sync_at: 0,
    }
}

#[test]
fn a_live_item_may_be_moved_and_put_in_the_trash() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let entry = live_file_entry(FileStatus::Local);
    db.upsert_file(&entry).unwrap();
    db.set_file_contract_state(&live_contract()).unwrap();
    let payload = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
    assert_eq!(
        payload.capabilities & CAP_REPARENT,
        CAP_REPARENT,
        "a live item must advertise reparenting (drag-move), got {:#b}",
        payload.capabilities
    );
    assert_eq!(
        payload.capabilities & CAP_TRASH,
        CAP_TRASH,
        "a live item must advertise the Trash, or Finder deletes it at once, got {:#b}",
        payload.capabilities
    );
}

/// An item with the permission bits a server list gives it, which is every real one: a drag moves it, whether it is on
/// this Mac or online only, and folders too. The metadata version of each says so, the content version does not change.
#[test]
fn an_item_the_person_may_write_may_be_moved_and_no_other() {
    use crate::state_db::{Namespace, PERMISSION_OWNER, PERMISSION_READ, PERMISSION_WRITE};
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let own = PERMISSION_READ | PERMISSION_WRITE | PERMISSION_OWNER;
    let payload = |status: FileStatus, kind: ItemKind, bits, namespace: Namespace| {
        let entry = FileEntry {
            item_kind: kind.clone(),
            ..live_file_entry(status)
        };
        db.upsert_file(&entry).unwrap();
        db.set_file_contract_state(&crate::state_db::FileContractState {
            permission_bits: bits,
            item_kind: kind,
            namespace: namespace.clone(),
            ..live_contract()
        })
        .unwrap();
        let payload = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
        // The Trash takes exactly what is not in it, may be deleted and is the person's own.
        let may_trash = payload.capabilities & CAP_TRASH != 0;
        let expected = entry.status != FileStatus::Trashing
            && payload.capabilities & CAP_DELETE != 0
            && namespace == Namespace::MyFiles;
        let version = payload.metadata_version.as_deref().unwrap();
        assert_eq!(may_trash, expected, "{version}");
        assert_eq!(version.contains(":trashable"), may_trash, "{version}");
        payload
    };
    let may_move = |payload: &FileProviderItemPayload| {
        let may = payload.capabilities & CAP_REPARENT != 0;
        let version = payload.metadata_version.as_deref().unwrap();
        assert_eq!(version.ends_with(":movable"), may, "{version}");
        may
    };
    for status in [FileStatus::Local, FileStatus::Uploading, FileStatus::CloudOnly] {
        for kind in [ItemKind::File, ItemKind::Folder] {
            assert!(
                may_move(&payload(status.clone(), kind, own, Namespace::MyFiles)),
                "{status:?}"
            );
        }
    }
    // Out of the Trash: that puts it back.
    assert!(may_move(&payload(FileStatus::Trashing, ItemKind::File, own, Namespace::MyFiles)));
    for status in [
        FileStatus::Conflict,
        FileStatus::Error,
        FileStatus::Downloading,
    ] {
        assert!(
            !may_move(&payload(status.clone(), ItemKind::File, own, Namespace::MyFiles)),
            "{status:?}"
        );
    }
    assert!(!may_move(&payload(
        FileStatus::CloudOnly,
        ItemKind::File,
        PERMISSION_READ,
        Namespace::MyFiles
    )));
    assert!(!may_move(&payload(
        FileStatus::CloudOnly,
        ItemKind::File,
        own,
        Namespace::SharedWithMe
    )));

    let readable = payload(FileStatus::CloudOnly, ItemKind::File, own, Namespace::MyFiles);
    db.set_name_unreadable("1697-item", true).unwrap();
    let entry = db.get_file("1697-item").unwrap().unwrap();
    let unreadable = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
    assert!(!may_move(&unreadable), "its newest name could not be read");
    assert_eq!(
        unreadable.content_version, readable.content_version,
        "nothing is downloaded again"
    );
    let listed = list_file_provider_items(&db, FP_ROOT_APPLE);
    assert_eq!(
        listed[0].capabilities, unreadable.capabilities,
        "a listing says the same"
    );
    assert_eq!(listed[0].metadata_version, unreadable.metadata_version);
}

/// The copy here may be the only one: the system hears that it is not sent, by both ways, and only while the bytes are here.
#[test]
fn a_file_the_account_does_not_have_is_told_as_not_sent() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let entry = live_file_entry(FileStatus::Local);
    db.upsert_file(&entry).unwrap();
    db.set_file_contract_state(&live_contract()).unwrap();
    let before = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
    assert_eq!(before.send_trouble, None);

    db.stay_without_the_list(&std::collections::HashSet::new(), &[], true).unwrap();
    let noted = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
    assert_eq!(noted.send_trouble.as_deref(), Some("only_here"));
    assert_eq!(
        noted.metadata_version,
        Some(format!("only_here:{}", before.metadata_version.unwrap()))
    );
    assert_eq!(noted.content_version, before.content_version, "nothing is fetched again");
    let listed = list_file_provider_items(&db, FP_ROOT_APPLE);
    assert_eq!(listed[0].send_trouble, noted.send_trouble, "a listing says the same");
    assert_eq!(listed[0].metadata_version, noted.metadata_version);

    let online = live_file_entry(FileStatus::CloudOnly);
    db.upsert_file(&online).unwrap();
    assert_eq!(file_entry_payload_for_db(&db, &online, FP_ROOT_APPLE).send_trouble, None);
    assert_eq!(list_file_provider_items(&db, FP_ROOT_APPLE)[0].send_trouble, None);
}

/// What the person did not change is taken from the row: another device's rename or move is not undone by a tag.
#[test]
fn a_modify_keeps_the_place_the_person_did_not_change() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    db.upsert_file(&live_file_entry(FileStatus::Local)).unwrap();
    db.set_file_contract_state(&crate::state_db::FileContractState {
        parent_id: Some("docs".into()),
        ..live_contract()
    })
    .unwrap();
    let kept = |name_changed, parent_changed| {
        let mut target = crate::engine_bridge::FinderWriteTarget {
            file_id: Some("1697-item".into()),
            parent_id: Some("old-folder".into()),
            filename: "old.txt".into(),
            rel_path: None,
            kind: crate::engine_bridge::FinderWriteItemKind::File,
            contents_path: None,
            content_type: None,
            base_version_identifier: None,
        };
        keep_unchanged_place(&db, &mut target, name_changed, parent_changed).unwrap();
        (target.filename, target.parent_id.unwrap())
    };
    assert_eq!(
        kept(None, None),
        ("old.txt".into(), "old-folder".into()),
        "an older extension"
    );
    assert_eq!(kept(Some(false), Some(false)), ("report.txt".into(), "docs".into()));
    assert_eq!(
        kept(Some(false), Some(true)),
        ("report.txt".into(), "old-folder".into())
    );
    assert_eq!(kept(Some(true), Some(false)), ("old.txt".into(), "docs".into()));
}

#[test]
fn test_1697_cloud_only_item_keeps_reparent_and_trash_unset() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let entry = live_file_entry(FileStatus::CloudOnly);
    db.upsert_file(&entry).unwrap();
    db.set_file_contract_state(&live_contract()).unwrap();
    let payload = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
    assert_eq!(
        payload.capabilities & CAP_REPARENT,
        0,
        "read-only terminal states stay read-only"
    );
    assert_eq!(
        payload.capabilities & CAP_TRASH,
        0,
        "read-only terminal states stay read-only"
    );
}

#[test]
fn an_item_at_the_top_of_the_trash_may_only_be_read_and_moved_out() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let entry = live_file_entry(FileStatus::Trashing);
    db.upsert_file(&entry).unwrap();
    db.set_file_contract_state(&live_contract()).unwrap();
    let payload = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
    assert_eq!(
        payload.capabilities,
        CAP_READ | CAP_REPARENT,
        "a move puts it back; it is not changed or trashed again there"
    );
}

/// macOS moves a folder only when the folder itself may be written. What is in a folder in the Trash stays read only.
#[test]
fn a_folder_at_the_top_of_the_trash_may_be_moved_whole_and_a_file_there_only_moved() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let trashed = |id: &str, kind: ItemKind, parent: Option<&str>| {
        let entry = FileEntry {
            file_id: id.into(),
            path: format!("/{id}"),
            item_kind: kind.clone(),
            ..live_file_entry(FileStatus::Trashing)
        };
        db.upsert_file_with_contract(&entry, |contract| {
            contract.item_kind = kind;
            contract.parent_id = parent.map(str::to_string);
            contract.current_version = 7;
        })
        .unwrap();
        let entry = db.get_file(id).unwrap().unwrap();
        file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE)
    };
    let folder = trashed("trashed-folder", ItemKind::Folder, None);
    assert_eq!(folder.capabilities, CAP_READ | CAP_WRITE | CAP_REPARENT);
    let version = folder.metadata_version.unwrap();
    assert!(version.ends_with(":trashing:whole:movable"), "{version}");

    let file = trashed("trashed-file", ItemKind::File, None);
    assert_eq!(file.capabilities, CAP_READ | CAP_REPARENT);
    let version = file.metadata_version.unwrap();
    assert!(version.ends_with(":trashing:movable"), "{version}");

    let inside = trashed("inside", ItemKind::Folder, Some("trashed-folder"));
    assert_eq!(inside.capabilities, CAP_READ, "it comes back with its folder");
}

#[test]
fn test_1697_payload_carries_dates_and_folder_child_count() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    db.upsert_file(&FileEntry {
        file_id: "folder-1697".into(),
        path: "/docs".into(),
        status: FileStatus::Local,
        size_bytes: 0,
        modified_at: 1,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: ItemKind::Folder,
    })
    .unwrap();
    // item_kind is contract-owned (upsert_file never writes it) — the
    // contract write is what makes this row a folder.
    db.set_file_contract_state(&crate::state_db::FileContractState {
        file_id: "folder-1697".into(),
        item_kind: ItemKind::Folder,
        ..live_contract()
    })
    .unwrap();
    for (id, path) in [("c-1", "/docs/a.txt"), ("c-2", "/docs/b.txt")] {
        db.upsert_file(&FileEntry {
            file_id: id.into(),
            path: path.into(),
            status: FileStatus::CloudOnly,
            size_bytes: 1,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
        db.set_file_contract_state(&crate::state_db::FileContractState {
            file_id: id.into(),
            parent_id: Some("folder-1697".into()),
            ..live_contract()
        })
        .unwrap();
    }
    let folder = db.get_file("folder-1697").unwrap().unwrap();
    let payload = file_entry_payload_for_db(&db, &folder, FP_ROOT_APPLE);
    assert_eq!(
        payload.child_item_count,
        Some(2),
        "childItemCount must be the real child count, was hardcoded 0 before 1697"
    );
    assert!(payload.modified_at.is_some(), "modification date must be populated");
    assert!(payload.created_at.is_some(), "creation date must be populated");
    let file = db.get_file("c-1").unwrap().unwrap();
    let file_payload = file_entry_payload_for_db(&db, &file, "folder-1697");
    assert_eq!(file_payload.child_item_count, None, "files have no child count");
}

/// The system takes a new content policy only with a new item version: keeping an item, and releasing it, changes the
/// metadata version and never the content version. A released item has the version it had before the keep.
#[test]
fn a_keep_and_its_release_change_the_metadata_version_alone() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let entry = live_file_entry(FileStatus::Local);
    db.upsert_file(&entry).unwrap();
    db.set_file_contract_state(&live_contract()).unwrap();
    let read = || file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
    let before = read();
    db.set_recursive_pin(&entry.file_id, true, 1).unwrap();
    let kept = read();
    db.set_recursive_pin(&entry.file_id, false, 2).unwrap();
    let released = read();
    assert!(kept.pinned && !released.pinned);
    assert_ne!(kept.metadata_version, before.metadata_version);
    assert_eq!(kept.content_version, before.content_version);
    assert_eq!(released.metadata_version, before.metadata_version);
}

#[test]
fn test_1697_version_split_content_vs_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let mut entry = live_file_entry(FileStatus::Local);
    entry.content_hash = Some("abc123".into());
    db.upsert_file(&entry).unwrap();
    db.set_file_contract_state(&live_contract()).unwrap();

    let before = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
    // A rename: metadata changes, content does not.
    let mut renamed = entry.clone();
    renamed.path = "/docs/report-renamed.txt".into();
    db.upsert_file(&renamed).unwrap();
    let after = file_entry_payload_for_db(&db, &renamed, FP_ROOT_APPLE);
    assert_eq!(
        after.content_version, before.content_version,
        "a rename must not change the content version (it would force a re-download)"
    );
    assert_ne!(
        after.metadata_version, before.metadata_version,
        "a rename must change the metadata version"
    );
    assert_ne!(
        before.content_version, before.metadata_version,
        "the two versions are distinct identities"
    );
}

/// A row as a completed desktop upload leaves it: server version 1, and
/// `remote_updated_at` / `modified_at` set to the wall-clock second of
/// the upload.
fn uploaded_row() -> (FileEntry, crate::state_db::FileContractState) {
    let entry = FileEntry {
        file_id: "uploaded-item".into(),
        path: "/t.txt".into(),
        status: FileStatus::Local,
        size_bytes: 28,
        modified_at: 1_791_550_250,
        content_hash: None,
        remote_updated_at: 1_791_550_250,
        parent_id: None,
        item_kind: ItemKind::File,
    };
    let contract = crate::state_db::FileContractState {
        file_id: "uploaded-item".into(),
        current_version: 1,
        ..live_contract()
    };
    (entry, contract)
}

#[test]
fn version_identifiers_lead_with_the_server_version_after_an_upload() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let (entry, contract) = uploaded_row();
    db.upsert_file(&entry).unwrap();
    db.set_file_contract_state(&contract).unwrap();

    let payload = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
    assert_eq!(
        payload.content_version.as_deref(),
        Some("1"),
        "the content version (the extension's write base) must be the server version"
    );
    assert_eq!(payload.version_identifier.as_deref(), Some("1:1791550250:28"));
    assert_eq!(
        crate::engine_bridge::parse_base_version_number(payload.content_version.as_deref()),
        Some(1)
    );
}

#[test]
fn an_op_echo_leaves_the_content_version_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let (entry, contract) = uploaded_row();
    for hash in [None, Some("abc123".to_string())] {
        let mut entry = entry.clone();
        entry.content_hash = hash.clone();
        db.upsert_file(&entry).unwrap();
        db.set_file_contract_state(&contract).unwrap();
        let before = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);

        // The `/sync/ops` echo of the same upload: a later wall-clock
        // second, the same server version.
        let mut echoed = entry.clone();
        echoed.remote_updated_at += 30;
        echoed.modified_at = echoed.remote_updated_at;
        db.upsert_file(&echoed).unwrap();
        let after = file_entry_payload_for_db(&db, &echoed, FP_ROOT_APPLE);
        assert_eq!(
            after.content_version, before.content_version,
            "an op echo is not a content change (hash {hash:?})"
        );
    }
}

/// After the storage limit evicts a file, Finder's payload says "not downloaded" (the status, which the metadata
/// version carries) with the file's own date and the same content version: nothing to re-read as changed content.
#[test]
fn an_eviction_changes_the_status_and_neither_the_date_nor_the_content_version() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let entry = live_file_entry(FileStatus::Local);
    db.upsert_file(&entry).unwrap();
    db.set_file_contract_state(&live_contract()).unwrap();
    db.mark_cached(&entry.file_id, "/cache/report", entry.size_bytes, 30)
        .unwrap();
    let before = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);

    let evicted = db.evict_unpinned_cache_until_under(0).unwrap();
    assert_eq!(evicted, vec![entry.file_id.clone()]);
    let row = db.get_file(&entry.file_id).unwrap().unwrap();
    let after = file_entry_payload_for_db(&db, &row, FP_ROOT_APPLE);

    assert_eq!(after.status, "cloud_only");
    assert_eq!(after.modified_at, before.modified_at);
    assert_eq!(after.content_version, before.content_version);
    assert_eq!(after.version_identifier, before.version_identifier);
    assert_ne!(after.metadata_version, before.metadata_version);
}

#[test]
fn the_payload_without_a_contract_carries_no_base_version() {
    let (entry, _) = uploaded_row();
    let payload = file_entry_payload_without_contract(&entry, FP_ROOT_APPLE);
    assert_eq!(
        crate::engine_bridge::parse_base_version_number(payload.content_version.as_deref()),
        None,
        "no contract means no known server version: {:?}",
        payload.content_version
    );
    assert_eq!(
        crate::engine_bridge::parse_base_version_number(payload.version_identifier.as_deref()),
        None,
        "{:?}",
        payload.version_identifier
    );
}

// ── Task 1698 part 1: contentPolicy pin mapping ─────────────────────────

#[test]
fn test_1698_pinned_payload_carries_effective_pin_state() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    // Own pin: the row's own pin_state = Pinned.
    let entry = live_file_entry(FileStatus::Local);
    db.upsert_file(&entry).unwrap();
    let mut contract = live_contract();
    contract.pin_state = crate::state_db::PinState::Pinned;
    db.set_file_contract_state(&contract).unwrap();
    let payload = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
    assert!(
        payload.pinned,
        "a row whose OWN pin_state is Pinned must report pinned=true"
    );

    // Inherited pin: own state Inherit + inherited_pin_state = Pinned.
    let child = FileEntry {
        file_id: "1698-child".into(),
        path: "/docs/report.txt".into(),
        status: FileStatus::CloudOnly,
        size_bytes: 10,
        modified_at: 1_700_000_100,
        content_hash: None,
        remote_updated_at: 1_700_000_200,
        parent_id: Some("1697-item".into()),
        item_kind: ItemKind::File,
    };
    db.upsert_file(&child).unwrap();
    let mut child_contract = live_contract();
    child_contract.file_id = "1698-child".into();
    child_contract.parent_id = Some("1697-item".into());
    child_contract.pin_state = crate::state_db::PinState::Inherit;
    child_contract.inherited_pin_state = crate::state_db::PinState::Pinned;
    db.set_file_contract_state(&child_contract).unwrap();
    let child_payload = file_entry_payload_for_db(&db, &child, FP_ROOT_APPLE);
    assert!(
        child_payload.pinned,
        "the EFFECTIVE pin state (inherit resolution) must drive pinned=true"
    );

    // Unpinned: own Inherit + inherited Unpinned (the default).
    let mut unpinned_contract = live_contract();
    unpinned_contract.pin_state = crate::state_db::PinState::Inherit;
    unpinned_contract.inherited_pin_state = crate::state_db::PinState::Unpinned;
    db.set_file_contract_state(&unpinned_contract).unwrap();
    let unpinned_payload = file_entry_payload_for_db(&db, &entry, FP_ROOT_APPLE);
    assert!(!unpinned_payload.pinned, "an unpinned row must report pinned=false");
}

// ── Task 1698 part 2: trash container payloads ───────────────────────────

#[test]
fn test_1698_trash_container_enumerates_trashing_items_with_trash_parent() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    // A locally-trashed item parked in `Trashing` (the trash-view row).
    let mut entry = live_file_entry(FileStatus::Trashing);
    entry.path = "/doomed.txt".into();
    db.upsert_file(&entry).unwrap();
    db.set_file_contract_state(&live_contract()).unwrap();

    // The trash container lists it, parented at the trash container.
    let items = list_file_provider_items(&db, FP_TRASH_APPLE);
    assert_eq!(
        items.len(),
        1,
        "the trash container must enumerate the Trashing row: {:?}",
        items.iter().map(|i| i.filename.clone()).collect::<Vec<_>>()
    );
    assert_eq!(
        items[0].parent_identifier, FP_TRASH_APPLE,
        "a trash-container child must be parented at the trash container"
    );

    // The ROOT must NOT surface it (it moved out of "Beebeeb").
    let root_items = list_file_provider_items(&db, FP_ROOT_APPLE);
    assert!(
        !root_items.iter().any(|i| i.identifier == "1697-item"),
        "a Trashing item must not be enumerated under the root"
    );
}

#[test]
fn test_1698_children_of_a_trashed_folder_stay_inside_the_folder() {
    // The ruling: the trash view mirrors the server trash. A trashed
    // FOLDER's children (also trashed server-side by the cascade) must
    // still enumerate INSIDE the folder (their parent row is Trashing),
    // not as siblings of the folder at the trash root.
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let mut folder = live_file_entry(FileStatus::Trashing);
    folder.file_id = "1698-folder".into();
    folder.path = "/Trashed-Project".into();
    folder.item_kind = ItemKind::Folder;
    db.upsert_file(&folder).unwrap();
    let mut folder_contract = live_contract();
    folder_contract.file_id = "1698-folder".into();
    folder_contract.item_kind = ItemKind::Folder;
    db.set_file_contract_state(&folder_contract).unwrap();

    let mut child = live_file_entry(FileStatus::Trashing);
    child.file_id = "1698-child".into();
    child.path = "/Trashed-Project/leaf.txt".into();
    db.upsert_file(&child).unwrap();
    let mut child_contract = live_contract();
    child_contract.file_id = "1698-child".into();
    child_contract.parent_id = Some("1698-folder".into());
    db.set_file_contract_state(&child_contract).unwrap();

    // Top-of-trash: only the FOLDER (the child's parent row is Trashing).
    let items = list_file_provider_items(&db, FP_TRASH_APPLE);
    assert_eq!(
        items.iter().map(|i| i.identifier.clone()).collect::<Vec<_>>(),
        vec!["1698-folder"],
        "only the top-of-trash folder is a direct trash-container child, got {:?}",
        items.iter().map(|i| i.identifier.clone()).collect::<Vec<_>>()
    );
    // The folder's own enumeration (the system enumerates the trashed
    // folder's container) still lists the child.
    let children = list_file_provider_items(&db, "1698-folder");
    assert_eq!(
        children.len(),
        1,
        "a trashed folder's children must still enumerate inside it"
    );
    assert_eq!(
        children[0].parent_identifier, "1698-folder",
        "the child stays parented inside the trashed folder"
    );
    assert_eq!(items[0].capabilities & CAP_REPARENT, CAP_REPARENT, "the folder can be put back");
    assert_eq!(children[0].capabilities & CAP_REPARENT, 0, "the child comes back with its folder");
}

#[test]
fn test_1698_live_container_enumeration_excludes_trashing_children() {
    // A LIVE folder must not list its just-trashed child (the item moved
    // to the trash container); the trash container lists it instead.
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let mut folder = live_file_entry(FileStatus::Local);
    folder.file_id = "1698-folder".into();
    folder.path = "/Projects".into();
    folder.item_kind = ItemKind::Folder;
    db.upsert_file(&folder).unwrap();
    let mut folder_contract = live_contract();
    folder_contract.file_id = "1698-folder".into();
    folder_contract.item_kind = ItemKind::Folder;
    db.set_file_contract_state(&folder_contract).unwrap();

    let mut child = live_file_entry(FileStatus::Trashing);
    child.file_id = "1698-child".into();
    child.path = "/Projects/leaf.txt".into();
    db.upsert_file(&child).unwrap();
    let mut child_contract = live_contract();
    child_contract.file_id = "1698-child".into();
    child_contract.parent_id = Some("1698-folder".into());
    db.set_file_contract_state(&child_contract).unwrap();

    let children = list_file_provider_items(&db, "1698-folder");
    assert!(
        children.is_empty(),
        "a LIVE folder must not enumerate its Trashing children, got {:?}",
        children.iter().map(|i| i.identifier.clone()).collect::<Vec<_>>()
    );
    let items = list_file_provider_items(&db, FP_TRASH_APPLE);
    assert_eq!(items.len(), 1, "the trashed child is enumerated in the trash container");
    assert_eq!(items[0].parent_identifier, FP_TRASH_APPLE);
}

#[test]
fn test_1698_change_payload_maps_trashing_status_to_trash_container() {
    // Ruling step 3: the change feed presents a Trashing item as a child
    // of the trash container, so the working set moves it into macOS
    // Trash without a content re-download.
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let entry = live_file_entry(FileStatus::Local);
    db.upsert_file(&entry).unwrap();
    db.set_file_contract_state(&live_contract()).unwrap();
    // The trash: a status flip records a `Modified` change (set_status).
    db.set_status("1697-item", FileStatus::Trashing).unwrap();

    let changes = db.list_file_changes_paged(None, 100).unwrap().unwrap().0;
    let payloads = file_provider_change_payloads(&db, changes);
    // The LAST change is the status flip (set_status); its payload must
    // carry the Trashing status under the trash container.
    let payload = payloads
        .last()
        .and_then(|change| change.item.as_ref())
        .expect("the status-flip change carries the item");
    assert_eq!(
        payload.status, "trashing",
        "the flip's payload carries the Trashing status"
    );
    assert_eq!(
        payload.parent_identifier, FP_TRASH_APPLE,
        "the change feed must present a Trashing item under the trash container"
    );
    assert_eq!(payload.identifier, "1697-item");
}

#[test]
fn review_p2_6_a_foreign_item_is_marked_added_by_someone_else() {
    let entry = |file_id: &str| FileEntry {
        file_id: file_id.into(),
        path: "/added.txt".into(),
        status: FileStatus::Local,
        size_bytes: 0,
        modified_at: 0,
        content_hash: None,
        remote_updated_at: 0,
        parent_id: None,
        item_kind: ItemKind::File,
    };
    let foreign = entry("20000000-0000-8000-8000-0000000000e1");
    let owner = entry("40000000-0000-4000-8000-0000000000e2");
    assert!(
        file_entry_payload_without_contract(&foreign, FP_ROOT_APPLE).added_by_someone_else,
        "an F id says the item was added by someone else"
    );
    assert!(
        !file_entry_payload_without_contract(&owner, FP_ROOT_APPLE).added_by_someone_else,
        "an owner id does not"
    );
    // P3-4: both payload constructors carry the mark, not just the
    // contract-less one.
    let mut contract = live_contract();
    contract.parent_id = Some(FP_ROOT_APPLE.into());
    assert!(
        file_entry_payload(&foreign, &contract, FP_ROOT_APPLE).added_by_someone_else,
        "the with-contract constructor marks an F id too"
    );
    assert!(
        !file_entry_payload(&owner, &contract, FP_ROOT_APPLE).added_by_someone_else,
        "and does not mark an owner id"
    );
}

// ── RC6 (dm-58): the root lists every top-level row ───────────────────────

#[test]
fn dm58_root_lists_empty_folders_and_rows_whose_contract_has_no_parent() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let add = |id: &str, path: &str, kind: ItemKind, files_parent: Option<&str>, contract_parent: Option<&str>| {
        let mut entry = live_file_entry(FileStatus::CloudOnly);
        entry.file_id = id.into();
        entry.path = path.into();
        entry.item_kind = kind.clone();
        entry.parent_id = files_parent.map(String::from);
        db.upsert_file(&entry).unwrap();
        let mut contract = live_contract();
        contract.file_id = id.into();
        contract.item_kind = kind;
        contract.parent_id = contract_parent.map(String::from);
        db.set_file_contract_state(&contract).unwrap();
    };
    add("empty-folder", "/testfolder", ItemKind::Folder, None, None);
    add(
        "stale-files-parent",
        "/Scaniverse 2026",
        ItemKind::Folder,
        Some("gone-folder"),
        None,
    );
    add(
        "orphan",
        "/alright",
        ItemKind::Folder,
        Some("gone-folder"),
        Some("gone-folder"),
    );
    add("parent", "/real", ItemKind::Folder, None, None);
    add(
        "child",
        "/real/inner.txt",
        ItemKind::File,
        Some("parent"),
        Some("parent"),
    );

    let mut root: Vec<String> = list_file_provider_items(&db, FP_ROOT_APPLE)
        .into_iter()
        .map(|i| i.identifier)
        .collect();
    root.sort();
    assert_eq!(root, vec!["empty-folder", "parent", "stale-files-parent"]);
    let inner: Vec<String> = list_file_provider_items(&db, "parent")
        .into_iter()
        .map(|i| i.identifier)
        .collect();
    assert_eq!(inner, vec!["child"]);
}
