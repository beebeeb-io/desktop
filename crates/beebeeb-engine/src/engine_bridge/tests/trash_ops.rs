//! `trash_ops` engine tests, split out of `engine_bridge.rs`.

use super::*;
#[tokio::test]
async fn test_process_due_operations_trash_retries_and_keeps_row_on_server_error() {
    // If the server trash fails, the op must be retried (not dropped) and the
    // row must be PRESERVED — recoverable rather than lost. (The row is left
    // in `Trashing`, so the placeholder still does not reappear meanwhile.)
    let dir = tempfile::tempdir().unwrap();
    let server = SyncMockServer::start(vec![(
        "500 Internal Server Error".into(),
        serde_json::json!({ "error": "boom" }),
    )]);
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), server.base_url.clone(), [9u8; 32]);

    bridge
        .db
        .upsert_file(&FileEntry {
            file_id: "d6b89687-3ec2-52ca-8ee7-4f5e8e9a22f8".into(),
            path: "doomed2.txt".into(),
            status: FileStatus::Trashing,
            size_bytes: 5,
            modified_at: 0,
            content_hash: None,
            remote_updated_at: 0,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
    bridge
        .db
        .enqueue_operation(&PendingOperation {
            op_id: "op-trash-2".into(),
            kind: OperationKind::TrashFile,
            file_id: Some("d6b89687-3ec2-52ca-8ee7-4f5e8e9a22f8".into()),
            parent_id: None,
            target_path: None,
            metadata_json: Some(serde_json::json!({ "operation": "trash" }).to_string()),
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts: 0,
            max_attempts: 25,
            next_retry_at: 0,
            last_error: None,
            backup_source_key: None,
            created_at: 100,
            updated_at: 100,
        })
        .unwrap();

    let outcome = bridge.process_due_operations(dir.path(), 200).await.unwrap();
    assert!(outcome.completed_op_ids.is_empty());
    assert_eq!(outcome.retried_op_ids, vec!["op-trash-2".to_string()]);
    // Row preserved (still Trashing) so a future retry can complete and the
    // file is recoverable from the server in the meantime.
    let row = bridge
        .db
        .get_file("d6b89687-3ec2-52ca-8ee7-4f5e8e9a22f8")
        .unwrap()
        .unwrap();
    assert_eq!(row.status, FileStatus::Trashing);

    let _ = server.finish();
}

/// Spec D7 (tasks 1888, 2226): a folder made here inside another new folder waits for that folder's create, and a
/// pass reads its due work once. A pass that lands a folder create lists again, so a new tree two levels deep goes
/// up in one pass, not one tick (`TICK_INTERVAL`, 30 s) per level.
#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn a_new_folder_and_the_folder_inside_it_are_created_in_one_pass() {
    let dir = tempfile::tempdir().unwrap();
    let server = SyncMockServer::start(vec![
        ("200 OK".into(), serde_json::json!({ "id": "folder-new" })),
        ("200 OK".into(), serde_json::json!({ "id": "folder-sub" })),
    ]);
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), server.base_url.clone(), [9u8; 32]);
    for (op_id, file_id, parent_id, created_at) in [
        ("op-new", "folder-new", None, 100),
        ("op-sub", "folder-sub", Some("folder-new"), 101),
    ] {
        bridge
            .db
            .enqueue_operation(&PendingOperation {
                op_id: op_id.into(),
                kind: OperationKind::CreateFolder,
                file_id: Some(file_id.into()),
                parent_id: parent_id.map(str::to_string),
                target_path: None,
                metadata_json: Some(serde_json::json!({ "name_encrypted": "sealed" }).to_string()),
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
    assert_eq!(
        bridge.db.list_due_operations(200).unwrap().len(),
        1,
        "the inner folder waits for its folder"
    );

    let outcome = bridge.process_due_operations(dir.path(), 200).await.unwrap();
    assert_eq!(
        outcome.completed_op_ids,
        vec!["op-new".to_string(), "op-sub".to_string()],
        "both in one pass"
    );
    assert!(outcome.retried_op_ids.is_empty());
    let requests = server.finish();
    assert_eq!(requests.len(), 2);
    let inner: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(inner["folder_id"], "folder-sub");
    assert_eq!(
        inner["parent_id"], "folder-new",
        "sent after its folder landed, under it"
    );
}

#[test]
fn test_recursive_pin_queues_hydration_for_cloud_only_descendants() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = test_bridge(&dir.path().join("state.db"));
    seed_bridge_row(
        &bridge,
        "14d2a297-b916-52d6-959d-7cc821b7a978",
        "/Projects",
        None,
        FileStatus::CloudOnly,
        0,
    );
    seed_bridge_row(
        &bridge,
        "cbdd4504-f0e0-59ee-b8e8-41468119fa68",
        "/Projects/report.txt",
        Some("14d2a297-b916-52d6-959d-7cc821b7a978"),
        FileStatus::CloudOnly,
        128,
    );
    seed_bridge_row(
        &bridge,
        "db107ee2-e80f-548e-9f13-94782d3a04a4",
        "/Projects/local.txt",
        Some("14d2a297-b916-52d6-959d-7cc821b7a978"),
        FileStatus::Local,
        256,
    );

    // `sync_root` is only used on Windows (to resolve placeholder paths for
    // CfSetPinState). On the non-Windows test host the hydrate-enqueue path
    // runs and `sync_root` is unused, so any path is fine here.
    let queued = bridge
        .set_recursive_pin(dir.path(), "14d2a297-b916-52d6-959d-7cc821b7a978", true)
        .unwrap();
    assert_eq!(queued.changed_item_ids.len(), 3);
    // hydrate_operations is the non-Windows materialise path; on Windows the
    // OS (CfSetPinState) hydrates pinned files, so this count is 0 there.
    #[cfg(not(target_os = "windows"))]
    assert_eq!(queued.hydrate_operations, 1);

    let due = bridge.db.list_due_operations(now_secs()).unwrap();
    assert!(due.iter().any(|op| {
        op.kind == OperationKind::PinTree
            && op.file_id.as_deref() == Some("14d2a297-b916-52d6-959d-7cc821b7a978")
            && op.metadata_json.as_deref().unwrap_or("").contains("\"pinned\":true")
    }));
    // On Windows the pin path calls CfSetPinState; the OS drives hydration
    // via FETCH_DATA rather than us enqueuing HydrateFile ops, so no
    // HydrateFile entries exist in the queue on that platform.
    #[cfg(not(target_os = "windows"))]
    {
        assert!(due.iter().any(|op| {
            op.kind == OperationKind::HydrateFile
                && op.file_id.as_deref() == Some("cbdd4504-f0e0-59ee-b8e8-41468119fa68")
        }));
        assert!(!due.iter().any(|op| {
            op.kind == OperationKind::HydrateFile
                && op.file_id.as_deref() == Some("db107ee2-e80f-548e-9f13-94782d3a04a4")
        }));
    }
}

// Win-16: on Windows the limit frees through Free up space's reclaim on its own thread and flips no row here
// (`free_up_space/windows_tests.rs`).
#[cfg(not(target_os = "windows"))]
#[test]
fn test_smart_cache_cleanup_never_evicts_effectively_pinned_files() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = test_bridge(&dir.path().join("state.db"));
    seed_bridge_row(
        &bridge,
        "006d694c-0e8f-5261-b04c-baf0ab999820",
        "/Pinned.txt",
        None,
        FileStatus::Local,
        700,
    );
    seed_bridge_row(
        &bridge,
        "deffd454-79ea-5661-aa89-ff6ed6e61936",
        "/Unpinned.txt",
        None,
        FileStatus::Local,
        600,
    );
    bridge
        .db
        .set_recursive_pin("006d694c-0e8f-5261-b04c-baf0ab999820", true, 1)
        .unwrap();
    bridge
        .db
        .mark_cached("006d694c-0e8f-5261-b04c-baf0ab999820", "/cache/pinned", 700, 10)
        .unwrap();
    bridge
        .db
        .mark_cached("deffd454-79ea-5661-aa89-ff6ed6e61936", "/cache/unpinned", 600, 20)
        .unwrap();

    let evicted = bridge
        .enforce_smart_cache(CachePolicy {
            max_unpinned_cache_bytes: 500,
            disk_pressure_min_free_bytes: 0,
        })
        .unwrap();

    assert_eq!(
        evicted.evicted_file_ids,
        vec!["deffd454-79ea-5661-aa89-ff6ed6e61936".to_string()]
    );
    assert_eq!(
        bridge
            .db
            .get_file("006d694c-0e8f-5261-b04c-baf0ab999820")
            .unwrap()
            .unwrap()
            .status,
        FileStatus::Local
    );
}

// Win-16: on Windows the limit frees through Free up space's reclaim on its own thread and flips no row here
// (`free_up_space/windows_tests.rs`).
#[cfg(not(target_os = "windows"))]
#[test]
fn test_local_cache_limit_counts_pinned_bytes_against_total_cap() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = test_bridge(&dir.path().join("state.db"));
    seed_bridge_row(
        &bridge,
        "006d694c-0e8f-5261-b04c-baf0ab999820",
        "/Pinned.txt",
        None,
        FileStatus::Local,
        700,
    );
    seed_bridge_row(
        &bridge,
        "1616b1d2-6fb7-52a7-a715-c3d4d70e207d",
        "/Old.txt",
        None,
        FileStatus::Local,
        400,
    );
    seed_bridge_row(
        &bridge,
        "17c07913-2906-59bd-be57-749303cdf8f3",
        "/New.txt",
        None,
        FileStatus::Local,
        300,
    );

    bridge
        .db
        .set_recursive_pin("006d694c-0e8f-5261-b04c-baf0ab999820", true, 1)
        .unwrap();
    bridge
        .db
        .mark_cached("006d694c-0e8f-5261-b04c-baf0ab999820", "/cache/pinned", 700, 10)
        .unwrap();
    bridge
        .db
        .mark_cached("1616b1d2-6fb7-52a7-a715-c3d4d70e207d", "/cache/old", 400, 20)
        .unwrap();
    bridge
        .db
        .mark_cached("17c07913-2906-59bd-be57-749303cdf8f3", "/cache/new", 300, 30)
        .unwrap();

    let evicted = bridge.enforce_local_cache_limit(Some(1_000)).unwrap();

    assert_eq!(
        evicted.evicted_file_ids,
        vec!["1616b1d2-6fb7-52a7-a715-c3d4d70e207d".to_string()]
    );
    assert_eq!(
        bridge
            .db
            .get_file("006d694c-0e8f-5261-b04c-baf0ab999820")
            .unwrap()
            .unwrap()
            .status,
        FileStatus::Local
    );
    assert_eq!(
        bridge
            .db
            .get_file("17c07913-2906-59bd-be57-749303cdf8f3")
            .unwrap()
            .unwrap()
            .status,
        FileStatus::Local
    );
    assert_eq!(
        bridge
            .db
            .get_file("1616b1d2-6fb7-52a7-a715-c3d4d70e207d")
            .unwrap()
            .unwrap()
            .status,
        FileStatus::CloudOnly
    );
}

/// Desktop 0.8.15 (deliverable 1): cache eviction is freeing work, so it waits for the
/// start-up guard's pass, which now runs beside the engine instead of before it; and every
/// caller goes through the process's one guard state.
// Win-16: on Windows the limit frees through Free up space's reclaim on its own thread and flips no row here
// (`free_up_space/windows_tests.rs`).
#[cfg(not(target_os = "windows"))]
#[test]
fn desktop_0815_cache_eviction_waits_for_the_start_up_pass() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = test_bridge(&dir.path().join("state.db"));
    seed_bridge_row(
        &bridge,
        "1616b1d2-6fb7-52a7-a715-c3d4d70e207d",
        "/Old.txt",
        None,
        FileStatus::Local,
        400,
    );
    seed_bridge_row(
        &bridge,
        "17c07913-2906-59bd-be57-749303cdf8f3",
        "/New.txt",
        None,
        FileStatus::Local,
        300,
    );
    bridge
        .db
        .mark_cached("1616b1d2-6fb7-52a7-a715-c3d4d70e207d", "/cache/old", 400, 20)
        .unwrap();
    bridge
        .db
        .mark_cached("17c07913-2906-59bd-be57-749303cdf8f3", "/cache/new", 300, 30)
        .unwrap();
    let guard = crate::unknown_check::StartupGuard::new();
    let pass = guard.begin();
    let held = bridge.enforce_local_cache_limit_after_guard(Some(500), &guard).unwrap();
    assert!(
        held.evicted_file_ids.is_empty(),
        "nothing is evicted while the pass is owed"
    );
    assert_eq!(
        bridge
            .db
            .get_file("1616b1d2-6fb7-52a7-a715-c3d4d70e207d")
            .unwrap()
            .unwrap()
            .status,
        FileStatus::Local
    );
    guard.finish(pass);
    let evicted = bridge.enforce_local_cache_limit_after_guard(Some(500), &guard).unwrap();
    assert_eq!(
        evicted.evicted_file_ids,
        vec!["1616b1d2-6fb7-52a7-a715-c3d4d70e207d".to_string()],
        "evicted once the pass walked every row"
    );
    // The checkout may carry CRLF line endings (the Windows gate clones with core.autocrlf=true).
    let source = include_str!("../../engine_bridge/local_layout.rs").replace("\r\n", "\n");
    let production = source.split("\n#[cfg(test)]\nmod tests {").next().unwrap();
    let body = &production[production.find("pub fn enforce_local_cache_limit(").unwrap()..];
    let body = &body[..body.find("\n    }\n").unwrap()];
    assert!(
        crate::source_pin::squeeze(body).contains(&crate::source_pin::squeeze(
            "self.enforce_local_cache_limit_after_guard(max_local_cache_bytes, &crate::unknown_check::STARTUP_GUARD)"
        )),
        "{body}"
    );
}

#[test]
fn test_local_cache_usage_bytes_sums_pinned_and_unpinned_cache() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = test_bridge(&dir.path().join("state.db"));
    seed_bridge_row(
        &bridge,
        "006d694c-0e8f-5261-b04c-baf0ab999820",
        "/Pinned.txt",
        None,
        FileStatus::Local,
        700,
    );
    seed_bridge_row(
        &bridge,
        "deffd454-79ea-5661-aa89-ff6ed6e61936",
        "/Unpinned.txt",
        None,
        FileStatus::Local,
        600,
    );

    bridge
        .db
        .set_recursive_pin("006d694c-0e8f-5261-b04c-baf0ab999820", true, 1)
        .unwrap();
    bridge
        .db
        .mark_cached("006d694c-0e8f-5261-b04c-baf0ab999820", "/cache/pinned", 700, 10)
        .unwrap();
    bridge
        .db
        .mark_cached("deffd454-79ea-5661-aa89-ff6ed6e61936", "/cache/unpinned", 600, 20)
        .unwrap();

    assert_eq!(bridge.local_cache_usage_bytes().unwrap(), 1_300);
}

#[test]
fn test_shared_invite_mapping_filters_approved_and_permissions() {
    let body = serde_json::json!({
        "invites": [
            {
                "id": "invite-read",
                "file_id": "root-read",
                "status": "approved",
                "display_name": "Client dropbox",
                "is_folder_share": true,
                "can_reshare": true
            },
            {
                "id": "invite-write",
                "file_id": "root-write",
                "status": "approved",
                "decrypted_name": "Editorial",
                "is_folder": true,
                "capability": "write"
            },
            {
                "id": "invite-pending",
                "file_id": "root-pending",
                "status": "claimed",
                "is_folder_share": true
            }
        ]
    });

    let roots = shared_roots_from_invite_response(&body);
    assert_eq!(roots.len(), 3);
    assert_eq!(roots[2].display_name, "Opening shared folder…");
    assert!(roots[2].claimed && !roots[0].claimed);
    assert_eq!(roots[0].display_name, "Encrypted folder");
    assert_eq!(roots[0].permission_bits, PERMISSION_READ | PERMISSION_SHARE);
    assert_eq!(roots[1].permission_bits, PERMISSION_READ | PERMISSION_WRITE);
}

#[test]
fn shared_invite_id_match_does_not_match_same_root_wrong_invite() {
    let wrong_invite_same_root = serde_json::json!({
        "id": "invite-wrong",
        "file_id": "root-folder",
        "status": "approved"
    });
    let right_invite_different_root = serde_json::json!({
        "invite_id": "invite-target",
        "file_id": "other-root",
        "status": "approved"
    });

    assert!(!shared_invite_id_matches(&wrong_invite_same_root, "invite-target"));
    assert!(shared_invite_id_matches(&right_invite_different_root, "invite-target"));
}

/// Task 2526 (declared Verification): the automatic per-tick budget path flips rows and drops thumbnails, and
/// deletes no file: an un-kept sync-folder copy over the budget is still on disk afterwards.
// Win-16: on Windows the limit frees through Free up space's reclaim on its own thread and flips no row here
// (`free_up_space/windows_tests.rs`).
#[cfg(not(target_os = "windows"))]
#[test]
fn test_smart_cache_cleanup_deletes_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = test_bridge(&dir.path().join("state.db"));
    let copy = dir.path().join("Unkept.txt");
    std::fs::write(&copy, b"an edit nobody detected").unwrap();
    seed_bridge_row(
        &bridge,
        "5b0a3c1e-7a1d-5f0e-9a55-2d6f3f5c0a11",
        "/Unkept.txt",
        None,
        FileStatus::Local,
        23,
    );
    bridge
        .db
        .mark_cached("5b0a3c1e-7a1d-5f0e-9a55-2d6f3f5c0a11", &copy.to_string_lossy(), 23, 10)
        .unwrap();

    let outcome = bridge
        .enforce_smart_cache(CachePolicy {
            max_unpinned_cache_bytes: 0,
            disk_pressure_min_free_bytes: 0,
        })
        .unwrap();

    assert_eq!(outcome.evicted_file_ids.len(), 1, "the row was over budget and flipped");
    assert_eq!(
        std::fs::read(&copy).unwrap(),
        b"an edit nobody detected",
        "the file stays"
    );
}

/// Task 2230: a lone `Trashing` row at a path must not hide a file re-created there with other
/// bytes before the trash landed.
#[test]
fn local_classify_trashing_row_does_not_hide_a_recreated_file() {
    let dir = tempfile::tempdir().unwrap();
    let sync_root = dir.path().join("sync-root");
    std::fs::create_dir_all(&sync_root).unwrap();
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), "http://127.0.0.1:1".into(), [9u8; 32]);
    let old = b"old bytes";
    bridge
        .db
        .upsert_file(&FileEntry {
            file_id: "d6b89687-3ec2-52ca-8ee7-4f5e8e9a2230".into(),
            path: "again.txt".into(),
            status: FileStatus::Trashing,
            size_bytes: old.len() as i64,
            modified_at: 0,
            content_hash: Some(sha256_hex(old)),
            remote_updated_at: 0,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
    let local = sync_root.join("again.txt");
    std::fs::write(&local, b"brand new content, re-created").unwrap();
    let verdict = bridge.classify_local_path_verdict(&sync_root, &local);
    assert!(
        !matches!(verdict, LocalPathVerdict::Settled),
        "a re-created file must not be settled by the Trashing row"
    );
}

/// 0.9.10: a bridge with one item in `Trashing` at `path`, whose trash is due, a server that accepts it, and the sync
/// folder (made, and empty).
#[cfg(not(target_os = "macos"))]
fn a_due_delete(dir: &Path, path: &str, kind: ItemKind) -> (SyncMockServer, EngineBridge, PathBuf) {
    let root = dir.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let server = SyncMockServer::start(vec![("200 OK".into(), serde_json::json!({}))]);
    let bridge = test_bridge_with_api(&dir.join("state.db"), server.base_url.clone(), [9u8; 32]);
    a_row_at(&bridge, PUT_BACK, path, kind, FileStatus::Trashing);
    bridge
        .db
        .enqueue_operation(&PendingOperation {
            op_id: "op-back".into(),
            kind: OperationKind::TrashFile,
            file_id: Some(PUT_BACK.into()),
            parent_id: None,
            target_path: None,
            metadata_json: Some(serde_json::json!({ "operation": "trash" }).to_string()),
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts: 0,
            max_attempts: 25,
            next_retry_at: 0,
            last_error: None,
            backup_source_key: None,
            created_at: 100,
            updated_at: 100,
        })
        .unwrap();
    (server, bridge, root)
}

#[cfg(not(target_os = "macos"))]
const PUT_BACK: &str = "d6b89687-3ec2-52ca-8ee7-4f5e8e9a2240";

#[cfg(not(target_os = "macos"))]
fn a_row_at(bridge: &EngineBridge, id: &str, path: &str, kind: ItemKind, status: FileStatus) {
    bridge
        .db
        .upsert_file_with_contract(
            &FileEntry {
                file_id: id.into(),
                path: path.into(),
                status,
                size_bytes: 5,
                modified_at: 0,
                content_hash: None,
                remote_updated_at: 0,
                parent_id: None,
                item_kind: kind.clone(),
            },
            |contract| contract.item_kind = kind.clone(),
        )
        .unwrap();
}

/// One queue step left the delete as it was, and asked the server nothing.
#[cfg(not(target_os = "macos"))]
async fn the_delete_waits(server: &SyncMockServer, bridge: &EngineBridge, root: &Path) {
    let outcome = bridge.process_due_operations(root, 200).await.unwrap();
    assert!(outcome.completed_op_ids.is_empty());
    assert!(outcome.retried_op_ids.is_empty());
    assert_eq!(bridge.db.get_operation("op-back").unwrap().unwrap().attempts, 0);
    assert!(server.requests.lock().unwrap().is_empty());
}

/// One queue step sent the delete.
#[cfg(not(target_os = "macos"))]
async fn the_delete_goes(bridge: &EngineBridge, root: &Path) {
    let outcome = bridge.process_due_operations(root, 200).await.unwrap();
    assert_eq!(outcome.completed_op_ids, vec!["op-back".to_string()]);
}

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn a_delete_waits_until_a_scan_looked_at_what_is_at_its_place() {
    let dir = tempfile::tempdir().unwrap();
    let (server, bridge, root) = a_due_delete(dir.path(), "back.txt", ItemKind::File);
    std::fs::write(root.join("back.txt"), b"hello").unwrap();
    bridge.trash_hold.scans_run(true);
    the_delete_waits(&server, &bridge, &root).await;
    bridge.trash_hold.look_ended(std::time::Instant::now(), Default::default());
    the_delete_goes(&bridge, &root).await;
    let _ = server.finish();
}

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn a_scan_that_began_before_does_not_count() {
    let dir = tempfile::tempdir().unwrap();
    let (server, bridge, root) = a_due_delete(dir.path(), "back.txt", ItemKind::File);
    std::fs::write(root.join("back.txt"), b"hello").unwrap();
    bridge.trash_hold.scans_run(true);
    let began = std::time::Instant::now();
    std::thread::sleep(std::time::Duration::from_millis(5));
    the_delete_waits(&server, &bridge, &root).await;
    bridge.trash_hold.look_ended(began, Default::default());
    the_delete_waits(&server, &bridge, &root).await;
    let _ = server.finish();
}

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn a_delete_with_nothing_at_its_place_goes_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let (server, bridge, root) = a_due_delete(dir.path(), "back.txt", ItemKind::File);
    bridge.trash_hold.scans_run(true);
    the_delete_goes(&bridge, &root).await;
    let _ = server.finish();
}

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn a_delete_whose_place_another_item_has_goes_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let (server, bridge, root) = a_due_delete(dir.path(), "back.txt", ItemKind::File);
    let other = "d6b89687-3ec2-52ca-8ee7-4f5e8e9a2241";
    a_row_at(&bridge, other, "back.txt", ItemKind::File, FileStatus::CloudOnly);
    std::fs::write(root.join("back.txt"), b"hello").unwrap();
    bridge.trash_hold.scans_run(true);
    the_delete_goes(&bridge, &root).await;
    let _ = server.finish();
}

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn without_a_scan_a_delete_never_waits() {
    let dir = tempfile::tempdir().unwrap();
    let (server, bridge, root) = a_due_delete(dir.path(), "back.txt", ItemKind::File);
    std::fs::write(root.join("back.txt"), b"hello").unwrap();
    the_delete_goes(&bridge, &root).await;
    let _ = server.finish();
}

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn a_folder_that_is_back_waits_as_well() {
    let dir = tempfile::tempdir().unwrap();
    let (server, bridge, root) = a_due_delete(dir.path(), "back", ItemKind::Folder);
    std::fs::create_dir(root.join("back")).unwrap();
    bridge.trash_hold.scans_run(true);
    the_delete_waits(&server, &bridge, &root).await;
    let _ = server.finish();
}
