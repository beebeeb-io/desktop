//! `shared_2` engine tests, split out of `engine_bridge.rs`.

use super::*;
#[test]
fn test_read_only_shared_item_rejects_finder_writes() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = test_bridge(&dir.path().join("state.db"));
    seed_bridge_row(
        &bridge,
        "9fbd4545-08ef-5963-b5c4-854dcf0a2696",
        "/Shared with me/Readonly.txt",
        None,
        FileStatus::Local,
        100,
    );
    let mut contract = bridge
        .db
        .get_file_contract_state("9fbd4545-08ef-5963-b5c4-854dcf0a2696")
        .unwrap()
        .unwrap();
    contract.namespace = Namespace::SharedWithMe;
    contract.shared_root_id = Some("9fbd4545-08ef-5963-b5c4-854dcf0a2696".into());
    contract.share_id = Some("invite-1".into());
    contract.permission_bits = PERMISSION_READ;
    bridge.db.set_file_contract_state(&contract).unwrap();

    let err = bridge
        .queue_finder_delete("9fbd4545-08ef-5963-b5c4-854dcf0a2696", Some("1:1:100".into()))
        .unwrap_err()
        .to_string();
    assert!(err.contains("read-only shared item"));
    assert!(bridge.db.list_due_operations(now_secs()).unwrap().is_empty());
}

#[test]
fn test_editable_shared_write_queues_actor_and_share_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("shared.txt");
    std::fs::write(&source, b"shared payload").unwrap();
    let bridge = test_bridge(&dir.path().join("state.db"));
    seed_bridge_row(
        &bridge,
        "7abab15f-3dc4-52fd-a52f-57e1ca48b22d",
        "/Shared with me/Editable.txt",
        None,
        FileStatus::Local,
        100,
    );
    let mut contract = bridge
        .db
        .get_file_contract_state("7abab15f-3dc4-52fd-a52f-57e1ca48b22d")
        .unwrap()
        .unwrap();
    contract.namespace = Namespace::SharedWithMe;
    contract.shared_root_id = Some("shared-root".into());
    contract.share_id = Some("invite-2".into());
    contract.permission_bits = PERMISSION_READ | PERMISSION_WRITE;
    contract.current_object_version_id = Some("object-1".into());
    bridge.db.set_file_contract_state(&contract).unwrap();

    bridge
        .queue_finder_modify(FinderWriteTarget {
            file_id: Some("7abab15f-3dc4-52fd-a52f-57e1ca48b22d".into()),
            parent_id: None,
            filename: "Editable.txt".into(),
            rel_path: None,
            kind: FinderWriteItemKind::File,
            contents_path: Some(source.to_string_lossy().into_owned()),
            content_type: Some("text/plain".into()),
            base_version_identifier: Some("3:2:100".into()),
        })
        .unwrap();

    let queued = bridge.db.list_due_operations(now_secs()).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].kind, OperationKind::UploadVersion);
    assert_eq!(queued[0].base_version, Some(3));
    assert_eq!(queued[0].base_object_version_id.as_deref(), Some("object-1"));
    let metadata: serde_json::Value = serde_json::from_str(queued[0].metadata_json.as_deref().unwrap()).unwrap();
    assert_eq!(metadata["shared_root_id"], "shared-root");
    assert_eq!(metadata["share_id"], "invite-2");
    assert_eq!(metadata["uploaded_by"], "authenticated_desktop_user");
}

#[test]
fn test_version_center_feed_maps_conflicts_and_review_operations() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = test_bridge(&dir.path().join("state.db"));
    bridge
        .db
        .upsert_file(&FileEntry {
            file_id: "4d8a88a2-2b0b-5998-a927-e86d618fd2cd".into(),
            path: "/Work/conflict.md".into(),
            status: FileStatus::Conflict,
            size_bytes: 64,
            modified_at: 100,
            content_hash: Some("local".into()),
            remote_updated_at: 90,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
    bridge
        .db
        .enqueue_operation(&PendingOperation {
            op_id: "op-quota".into(),
            kind: OperationKind::UploadVersion,
            file_id: Some("bae2f5bc-4334-5bda-b126-8b9da6b0392f".into()),
            parent_id: None,
            target_path: Some("/Work/quota.png".into()),
            metadata_json: Some(r#"{"operation":"upload_version"}"#.into()),
            payload_path: Some("/tmp/quota".into()),
            base_version: None,
            base_object_version_id: None,
            attempts: 3,
            max_attempts: 3,
            next_retry_at: 100,
            last_error: Some("quota exceeded".into()),
            backup_source_key: None,
            created_at: 101,
            updated_at: 101,
        })
        .unwrap();
    bridge
        .db
        .enqueue_operation(&PendingOperation {
            op_id: "op-permission".into(),
            kind: OperationKind::MoveFile,
            file_id: Some("368fe66c-62cc-5fbe-a437-bde9e491ffa9".into()),
            parent_id: Some("daaa7805-8904-54fd-9a6b-6f4ddf86520d".into()),
            target_path: Some("/Shared/blocked.txt".into()),
            metadata_json: Some(r#"{"operation":"metadata_update"}"#.into()),
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts: 1,
            max_attempts: 5,
            next_retry_at: 100,
            last_error: Some("403 forbidden: permission denied".into()),
            backup_source_key: None,
            created_at: 102,
            updated_at: 102,
        })
        .unwrap();
    bridge
        .db
        .enqueue_operation(&PendingOperation {
            op_id: "op-stale".into(),
            kind: OperationKind::UploadVersion,
            file_id: Some("9f036aec-d506-5a8b-a7a7-d10f1d9299db".into()),
            parent_id: None,
            target_path: Some("/Work/stale.txt".into()),
            metadata_json: Some(r#"{"operation":"upload_version","base_version_identifier":"7:1700:12"}"#.into()),
            payload_path: Some("/tmp/stale".into()),
            base_version: Some(7),
            base_object_version_id: None,
            attempts: 0,
            max_attempts: 25,
            next_retry_at: 100,
            last_error: Some("stale base version rejected".into()),
            backup_source_key: None,
            created_at: 103,
            updated_at: 103,
        })
        .unwrap();

    let feed = bridge.version_conflict_feed().unwrap();
    assert!(feed.iter().any(|entry| {
        entry.kind == "conflict"
            && entry.file_id == "4d8a88a2-2b0b-5998-a927-e86d618fd2cd"
            && entry.file_name == "conflict.md"
            && entry.action == "open_conflict"
    }));
    assert!(
        feed.iter()
            .any(|entry| entry.kind == "quota_failure" && entry.file_name == "quota.png")
    );
    assert!(
        feed.iter()
            .any(|entry| entry.kind == "permission_failure" && entry.file_name == "blocked.txt")
    );
    assert!(feed.iter().any(|entry| {
        entry.kind == "stale_base"
            && entry.file_name == "stale.txt"
            && entry.base_version == Some(7)
            && entry.detail.contains("preserved")
    }));
}

#[test]
fn test_restore_version_routes_to_durable_operation_for_review() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = test_bridge(&dir.path().join("state.db"));

    let queued = bridge
        .queue_restore_version(
            "9caae7f4-8a43-57d1-836d-1a661efac518",
            "version-2",
            Some("direct restore failed: network offline".into()),
        )
        .unwrap();

    assert_eq!(queued.kind, OperationKind::RestoreVersion);
    assert_eq!(queued.file_id.as_deref(), Some("9caae7f4-8a43-57d1-836d-1a661efac518"));
    assert_eq!(queued.base_object_version_id.as_deref(), Some("version-2"));
    let metadata: serde_json::Value = serde_json::from_str(queued.metadata_json.as_deref().unwrap()).unwrap();
    assert_eq!(metadata["operation"], "restore_version");
    assert_eq!(metadata["version_id"], "version-2");

    let feed = bridge.version_conflict_feed().unwrap();
    assert!(feed.iter().any(|entry| {
        entry.kind == "restore"
            && entry.file_id == "9caae7f4-8a43-57d1-836d-1a661efac518"
            && entry.version_id.as_deref() == Some("version-2")
            && entry.last_error.as_deref() == Some("direct restore failed: network offline")
    }));
}

include!("fixture_seed.rs");

pub(super) fn seed_bridge_entry(
    bridge: &EngineBridge,
    file_id: &str,
    path: &str,
    parent_id: Option<&str>,
    status: FileStatus,
    is_folder: bool,
    remote_updated_at: i64,
) {
    let item_kind = if is_folder { ItemKind::Folder } else { ItemKind::File };
    bridge
        .db
        .upsert_file(&FileEntry {
            file_id: file_id.into(),
            path: path.into(),
            status,
            size_bytes: if is_folder { 0 } else { 10 },
            modified_at: remote_updated_at,
            content_hash: None,
            remote_updated_at,
            parent_id: parent_id.map(str::to_string),
            item_kind: item_kind.clone(),
        })
        .unwrap();
    let mut contract = bridge.db.get_file_contract_state(file_id).unwrap().unwrap();
    contract.namespace = Namespace::MyFiles;
    contract.parent_id = parent_id.map(str::to_string);
    contract.item_kind = item_kind;
    contract.permission_bits = PERMISSION_READ | PERMISSION_WRITE | PERMISSION_OWNER;
    bridge.db.set_file_contract_state(&contract).unwrap();
}

pub(super) fn enqueue_test_operation(
    bridge: &EngineBridge,
    op_id: &str,
    kind: OperationKind,
    file_id: &str,
    created_at: i64,
) {
    bridge
        .db
        .enqueue_operation(&PendingOperation {
            op_id: op_id.into(),
            kind,
            file_id: Some(file_id.into()),
            parent_id: None,
            target_path: Some(format!("{file_id}.txt")),
            metadata_json: None,
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts: 0,
            max_attempts: 25,
            next_retry_at: 0,
            last_error: None,
            backup_source_key: None,
            created_at,
            updated_at: created_at,
        })
        .unwrap();
}

/// The queued create of the new folder `file_id` in `parent_id`.
fn queue_new_folder(bridge: &EngineBridge, op_id: &str, file_id: &str, parent_id: Option<&str>) {
    bridge
        .db
        .enqueue_operation(&PendingOperation {
            op_id: op_id.into(),
            kind: OperationKind::CreateFolder,
            file_id: Some(file_id.into()),
            parent_id: parent_id.map(str::to_string),
            target_path: None,
            metadata_json: Some(r#"{"name_encrypted":"x"}"#.into()),
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts: 0,
            max_attempts: 25,
            next_retry_at: 0,
            last_error: None,
            backup_source_key: None,
            created_at: 1,
            updated_at: 1,
        })
        .unwrap();
}

/// The id the create `op_id` has now; it waits for nothing, and the row has that id too.
fn id_of_waiting_create(bridge: &EngineBridge, op_id: &str) -> String {
    let op = bridge.db.get_operation(op_id).unwrap().unwrap();
    assert_eq!(op.last_error, None);
    let id = op.file_id.unwrap();
    assert!(bridge.db.get_file(&id).unwrap().is_some());
    id
}

#[tokio::test]
async fn a_new_folder_moved_into_a_share_is_sent() {
    let (_dir, sync_root, _server, bridge) = rule3_setup([61u8; 32]);
    let shared = "9fbd4545-08ef-5963-b5c4-854dcf0a2696";
    let own = "7abab15f-3dc4-52fd-a52f-57e1ca48b22d";
    seed_bridge_entry(&bridge, shared, "/Shared with me/Team", None, FileStatus::Local, true, 100);
    let mut contract = bridge.db.get_file_contract_state(shared).unwrap().unwrap();
    contract.namespace = Namespace::SharedWithMe;
    contract.shared_root_id = Some(shared.into());
    contract.share_id = Some("invite-1".into());
    contract.permission_bits = PERMISSION_READ | PERMISSION_WRITE;
    bridge.db.set_file_contract_state(&contract).unwrap();
    seed_bridge_entry(&bridge, own, "/Shared with me/Team/Plans", Some(shared), FileStatus::Local, true, 0);
    queue_new_folder(&bridge, "make", own, Some(shared));

    bridge.process_due_operations(&sync_root, now_secs()).await.unwrap();

    let id = id_of_waiting_create(&bridge, "make");
    assert_eq!(
        beebeeb_core::item_id::item_class(&id).ok(),
        Some(beebeeb_core::item_id::ItemClass::Foreign)
    );
    assert!(bridge.db.get_file(own).unwrap().is_none());
}

/// The folder was made in an own folder, and its answer was lost, before it was moved into the share: no second folder is
/// made, and the create ends.
#[tokio::test]
async fn a_new_folder_that_is_online_already_is_not_made_again() {
    let (_dir, sync_root, _server, bridge) = rule3_setup([63u8; 32]);
    let shared = "9fbd4545-08ef-5963-b5c4-854dcf0a2696";
    let own = "7abab15f-3dc4-52fd-a52f-57e1ca48b22d";
    seed_bridge_entry(&bridge, shared, "/Shared with me/Team", None, FileStatus::Local, true, 100);
    let mut contract = bridge.db.get_file_contract_state(shared).unwrap().unwrap();
    contract.namespace = Namespace::SharedWithMe;
    contract.shared_root_id = Some(shared.into());
    contract.share_id = Some("invite-1".into());
    contract.permission_bits = PERMISSION_READ | PERMISSION_WRITE;
    bridge.db.set_file_contract_state(&contract).unwrap();
    // The account's list named it, at the top level.
    seed_bridge_entry(&bridge, own, "/Plans", None, FileStatus::Local, true, 100);
    queue_new_folder(&bridge, "make", own, Some(shared));

    for _ in 0..2 {
        bridge.process_due_operations(&sync_root, now_secs()).await.unwrap();
    }

    assert!(bridge.db.get_operation("make").unwrap().is_none(), "the create is over");
    let contract = bridge.db.get_file_contract_state(own).unwrap().unwrap();
    assert_eq!(contract.namespace, Namespace::MyFiles);
}

#[tokio::test]
async fn a_new_folder_moved_out_is_sent_as_an_own_one() {
    let master_key = [62u8; 32];
    let (_dir, sync_root, _server, bridge) = rule3_setup(master_key);
    let master = beebeeb_core::kdf::MasterKey::from_bytes(master_key);
    let foreign = beebeeb_core::item_id::NewItemId::foreign(&master).unwrap().as_str().to_string();
    seed_bridge_entry(&bridge, &foreign, "/Plans", None, FileStatus::Local, true, 0);
    queue_new_folder(&bridge, "make", &foreign, None);

    bridge.process_due_operations(&sync_root, now_secs()).await.unwrap();

    let id = id_of_waiting_create(&bridge, "make");
    assert_eq!(
        beebeeb_core::item_id::item_class(&id).ok(),
        Some(beebeeb_core::item_id::ItemClass::Owner)
    );
    assert!(bridge.db.get_file(&foreign).unwrap().is_none());
}

/// The share it was made in ended: the refresh takes it to the top level, and it is sent as an own folder.
#[tokio::test]
async fn a_new_folder_of_an_ended_share_is_sent_as_an_own_one() {
    let master_key = [65u8; 32];
    let (_dir, sync_root, _server, bridge) = rule3_setup(master_key);
    let master = beebeeb_core::kdf::MasterKey::from_bytes(master_key);
    let foreign = beebeeb_core::item_id::NewItemId::foreign(&master).unwrap().as_str().to_string();
    let shared = "9fbd4545-08ef-5963-b5c4-854dcf0a2696";
    seed_bridge_entry(&bridge, shared, "/Shared with me/Team", None, FileStatus::Local, true, 100);
    let mut contract = bridge.db.get_file_contract_state(shared).unwrap().unwrap();
    contract.namespace = Namespace::SharedWithMe;
    contract.shared_root_id = Some(shared.into());
    contract.share_id = Some("invite-1".into());
    bridge.db.set_file_contract_state(&contract).unwrap();
    seed_bridge_entry(&bridge, &foreign, "/Shared with me/Team/Plans", Some(shared), FileStatus::Local, true, 0);
    queue_new_folder(&bridge, "make", &foreign, Some(shared));

    bridge.take_home_and_purge(&[], &[], now_secs()).unwrap();
    assert!(bridge.db.get_file(shared).unwrap().is_none());
    bridge.process_due_operations(&sync_root, now_secs()).await.unwrap();

    let id = id_of_waiting_create(&bridge, "make");
    assert_eq!(beebeeb_core::item_id::item_class(&id).ok(), Some(beebeeb_core::item_id::ItemClass::Owner));
    let row = bridge.db.get_file(&id).unwrap().unwrap();
    assert_eq!(row.path.trim_matches('/'), "Plans");
    assert_eq!(bridge.db.get_file_contract_state(&id).unwrap().unwrap().parent_id, None);
}

/// Moved out of the share and then on to another own folder before anything was sent: it goes to the last one, at once.
#[tokio::test]
async fn a_new_folder_moved_out_and_on_is_sent_to_the_last_folder() {
    let master_key = [64u8; 32];
    let (_dir, sync_root, _server, bridge) = rule3_setup(master_key);
    let master = beebeeb_core::kdf::MasterKey::from_bytes(master_key);
    let foreign = beebeeb_core::item_id::NewItemId::foreign(&master).unwrap().as_str().to_string();
    let first = "9fbd4545-08ef-5963-b5c4-854dcf0a2696";
    let last = "7abab15f-3dc4-52fd-a52f-57e1ca48b22d";
    seed_bridge_entry(&bridge, first, "/First", None, FileStatus::Local, true, 1);
    seed_bridge_entry(&bridge, last, "/Last", None, FileStatus::Local, true, 1);
    seed_bridge_entry(&bridge, &foreign, "/Last/Plans", Some(last), FileStatus::Local, true, 0);
    queue_new_folder(&bridge, "make", &foreign, Some(first));

    bridge.process_due_operations(&sync_root, now_secs()).await.unwrap();

    let id = id_of_waiting_create(&bridge, "make");
    assert_eq!(beebeeb_core::item_id::item_class(&id).ok(), Some(beebeeb_core::item_id::ItemClass::Owner));
    assert_eq!(bridge.db.get_operation("make").unwrap().unwrap().parent_id.as_deref(), Some(last));
}

// ------------------------------------------------------------------
// the remote ingestion path must collect the
// item ids it APPLIED so the runner can signal the File Provider working
// set about REMOTE changes — before this, only local ops signaled
// (`operations_applied`), so Finder stayed blind to server-side
// creates/modifies/moves/deletes until an unrelated signal. RED-first:
// written against the plumbed-but-empty collectors and seen failing (an
// applied op returned an empty id list) before the collection landed.
// ------------------------------------------------------------------
