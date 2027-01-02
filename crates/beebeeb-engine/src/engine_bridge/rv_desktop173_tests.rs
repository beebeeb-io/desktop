// Tests: the rv-desktop-173 engine-bridge cases.

include!("tests/fixture_rv173.rs");

#[test]
fn rv173_control_legacy_404_opens() {
    let (_server, _temp, bridge, _) = rv_folder_fixture(404);
    assert_eq!(
        &*runtime().block_on(bridge.do_hydrate(ID, None)).unwrap(),
        b"guest bytes!"
    );
}

#[test]
fn rv173_flag_off_501_keeps_legacy_folder_readable() {
    let (_server, _temp, bridge, _) = rv_folder_fixture(501);
    let read = runtime().block_on(bridge.do_hydrate(ID, None));
    assert!(
        read.is_ok(),
        "a flag-off invite-only folder must remain readable; got {read:?}"
    );
    assert_eq!(&*read.unwrap(), b"guest bytes!");
}

#[test]
fn rv173_custody_404_cannot_downgrade_to_replayed_unbound_child() {
    let (server, temp, bridge, root) = rv_folder_fixture(200);
    // The same bridge has already observed custody and opened an L7 child.
    assert_eq!(
        &*runtime().block_on(bridge.do_hydrate(ID, None)).unwrap(),
        b"guest bytes!"
    );
    let final_path = temp.path().join("rv-result.txt");
    runtime()
        .block_on(bridge.hydrate_file(ID, &final_path, &[temp.path()]))
        .unwrap();
    assert_eq!(std::fs::read(&final_path).unwrap(), b"guest bytes!");
    let other_id = "70000000-0000-4000-8000-000000000007";
    let other_key = FileKey::from_bytes([99; 32]);
    let folder = FileKey::from_bytes([55; 32]);
    // Replay an older legacy child A's valid wrap/name/v1 content as row B.
    let old_wrap = beebeeb_core::encrypt::encrypt_chunk_raw(&folder, other_key.as_bytes()).unwrap();
    {
        let mut w = server.state.lock().unwrap();
        w.rv_routes
            .insert(format!("/api/v1/shared-folders/{ROOT}"), (404, b"{}".to_vec()));
        w.rv_routes.insert(
            "/api/v1/shares/invites/rv-invite/folder-keys".into(),
            (
                200,
                serde_json::to_vec(&json!({"keys":[{"file_id":ID,
                "encrypted_file_key":base64::engine::general_purpose::STANDARD.encode(old_wrap)}]}))
                .unwrap(),
            ),
        );
        w.meta["name_encrypted"] = json!(named(&other_key, "other-file.txt", ExpectedChunkFormat::Unrecorded));
        w.frames = frames(&other_key, other_id, b"other bytes!", ExpectedChunkFormat::Unrecorded);
    }
    let result = runtime().block_on(bridge.hydrate_file(ID, &final_path, &[temp.path()]));
    if result.is_ok() {
        assert_eq!(std::fs::read(&final_path).unwrap(), b"other bytes!");
    }
    assert!(
        result.is_err(),
        "server 404 downgraded a previously observed custody folder and published another item's plaintext over its final file"
    );
    assert_eq!(result.err().unwrap().to_string(), "This folder's keys are unavailable");
    assert_eq!(std::fs::read(&final_path).unwrap(), b"guest bytes!");
    drop(bridge);
    // A new engine/DB connection has no in-memory custody history.
    let bridge = test_bridge_with_api(&temp.path().join("db"), server.base.clone(), [7; 32]);
    LEGACY_CHILD_READS.with(|n| n.set(0));
    for status in [404, 405, 501] {
        server
            .state
            .lock()
            .unwrap()
            .rv_routes
            .insert(format!("/api/v1/shared-folders/{ROOT}"), (status, b"{}".to_vec()));
        let error = runtime()
            .block_on(bridge.shared_folder_material(&root))
            .expect_err("durable custody cannot downgrade");
        assert_eq!(error.to_string(), "This folder's keys are unavailable");
        assert!(
            runtime()
                .block_on(bridge.hydrate_file(ID, &final_path, &[temp.path()]))
                .is_err()
        );
        assert_eq!(std::fs::read(&final_path).unwrap(), b"guest bytes!");
    }
    assert_eq!(LEGACY_CHILD_READS.with(|n| n.get()), 0);
}

#[test]
fn rv173_control_custody_200_rejects_unbound_child() {
    let (server, _temp, bridge, _) = rv_folder_fixture(200);
    let folder = FileKey::from_bytes([55; 32]);
    let wrap = beebeeb_core::encrypt::encrypt_chunk_raw(&folder, random_key().as_bytes()).unwrap();
    server.state.lock().unwrap().rv_routes.insert(
        "/api/v1/shares/invites/rv-invite/folder-keys".into(),
        (
            200,
            serde_json::to_vec(&json!({"keys":[{"file_id":ID,
            "encrypted_file_key":base64::engine::general_purpose::STANDARD.encode(wrap)}]}))
            .unwrap(),
        ),
    );
    assert!(runtime().block_on(bridge.do_hydrate(ID, None)).is_err());
}

#[tokio::test]
async fn rv173_deleted_before_sparse_update_does_not_pin_cursor() {
    let f = Convergence::new().await;
    let old_cursor = f.bridge.db.get_sync_cursor().unwrap().unwrap();
    f.event("file_update", json!({"id":ID,"version_number":2,"size_bytes":12}));
    f.event("file_delete", json!({"id":ID}));
    f.event("folder_rename", json!({"id":A,"new_name_encrypted":named(&hydration_test_key([7;32], A), "later", ExpectedChunkFormat::Unrecorded)}));
    f.server
        .state
        .lock()
        .unwrap()
        .rv_routes
        .insert(format!("/api/v1/files/{ID}"), (404, b"{}".to_vec()));
    let first = sync_tick_outcome(&f.bridge, &f.root).await;
    let second = sync_tick_outcome(&f.bridge, &f.root).await;
    let cursor = f.bridge.db.get_sync_cursor().unwrap().unwrap();
    assert!(
        first.is_ok() && second.is_ok(),
        "terminal 404 on a superseded event must not block the later delete; attempts {first:?} / {second:?}, cursor {old_cursor}->{cursor}"
    );
    assert_eq!(cursor, old_cursor + 3);
    assert!(f.bridge.db.get_file(ID).unwrap().is_none());
    assert_eq!(f.bridge.db.get_file(A).unwrap().unwrap().path, "later");
    let reopened = StateDb::open(f.dir.path().join("db")).unwrap();
    assert_eq!(reopened.get_sync_cursor().unwrap(), Some(cursor));
    assert!(reopened.get_file(ID).unwrap().is_none());
}

#[test]
fn rv173_l7c_invalid_member_custody_is_not_remembered() {
    let (server, _temp, bridge, root) = rv_folder_fixture(200);
    server.state.lock().unwrap().rv_routes.insert(format!("/api/v1/shared-folders/{ROOT}"),
        (200, serde_json::to_vec(&json!({"folder_id":ROOT,"role":"member","key_version":1,"wrapped_folder_key":base64::engine::general_purpose::STANDARD.encode([0;60])})).unwrap()));
    assert!(
        runtime().block_on(bridge.shared_folder_material(&root)).is_err(),
        "unopened custody must not become durable knowledge"
    );
    server
        .state
        .lock()
        .unwrap()
        .rv_routes
        .insert(format!("/api/v1/shared-folders/{ROOT}"), (405, b"{}".to_vec()));
    let (_, keys) = runtime().block_on(bridge.shared_folder_material(&root)).unwrap();
    assert_eq!(keys["desktop_has_custody"], false);
}

#[test]
fn rv173_l7c_owner_custody_is_remembered_only_after_l6_open() {
    let (server, temp, bridge, _) = rv_folder_fixture(404);
    server.state.lock().unwrap().rv_routes.insert(
        format!("/api/v1/shared-folders/{ROOT}"),
        (
            200,
            serde_json::to_vec(&json!({"folder_id":ROOT,"role":"owner","key_version":1,
            "owner_wrapped_folder_key":base64::engine::general_purpose::STANDARD.encode([0;60])}))
            .unwrap(),
        ),
    );
    assert!(runtime().block_on(bridge.shared_folder_custody_key(ROOT)).is_err());
    server
        .state
        .lock()
        .unwrap()
        .rv_routes
        .insert(format!("/api/v1/shared-folders/{ROOT}"), (405, b"{}".to_vec()));
    assert_eq!(
        runtime()
            .block_on(bridge.shared_folder_custody_key(ROOT))
            .err()
            .unwrap()
            .to_string(),
        "This folder has no custody key here."
    );
    let owner_wrap = beebeeb_sync::key_resolution::wrap_folder_custody(
        &MasterKey::from_bytes([7; 32]),
        ROOT,
        &FileKey::from_bytes([55; 32]),
    )
    .unwrap();
    let record = json!({"folder_id":ROOT,"role":"owner","key_version":1,"owner_wrapped_folder_key":base64::engine::general_purpose::STANDARD.encode(owner_wrap)});
    server.state.lock().unwrap().rv_routes.insert(
        format!("/api/v1/shared-folders/{ROOT}"),
        (200, serde_json::to_vec(&record).unwrap()),
    );
    assert_eq!(
        runtime()
            .block_on(bridge.shared_folder_custody_key(ROOT))
            .unwrap()
            .as_bytes(),
        &[55; 32]
    );
    drop(bridge);
    let bridge = test_bridge_with_api(&temp.path().join("db"), server.base.clone(), [7; 32]);
    for status in [404, 405, 501] {
        server
            .state
            .lock()
            .unwrap()
            .rv_routes
            .insert(format!("/api/v1/shared-folders/{ROOT}"), (status, b"{}".to_vec()));
        let error = runtime()
            .block_on(bridge.shared_folder_custody_key(ROOT))
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "This folder's keys are unavailable");
    }
}

#[tokio::test]
async fn rv173_canonical_auth_and_server_errors_still_retry() {
    for status in [401, 403, 500] {
        let f = Convergence::new().await;
        let cursor = f.bridge.db.get_sync_cursor().unwrap();
        f.event("file_update", json!({"id":ID,"version_number":2,"size_bytes":12}));
        f.event("file_delete", json!({"id":ID}));
        f.server
            .state
            .lock()
            .unwrap()
            .rv_routes
            .insert(format!("/api/v1/files/{ID}"), (status, b"{}".to_vec()));
        // A refused sign-in stops the pull. What the server refuses to say of one item leaves that item for a later try,
        // and the changes of other items go on (0.9.6).
        assert_eq!(sync_tick_outcome(&f.bridge, &f.root).await.is_err(), status == 401);
        assert_eq!(
            f.bridge.db.get_sync_cursor().unwrap(),
            cursor,
            "retryable enrichment never acknowledges later events"
        );
        assert!(f.bridge.db.get_file(ID).unwrap().is_some());
        f.server
            .state
            .lock()
            .unwrap()
            .rv_routes
            .insert(format!("/api/v1/files/{ID}"), (404, b"{}".to_vec()));
        crate::engine_bridge::syncflow::expire_sync_op_backoff_for_test(&f.root);
        sync_tick_outcome(&f.bridge, &f.root).await.unwrap();
        assert_eq!(f.bridge.db.get_sync_cursor().unwrap(), cursor.map(|n| n + 2));
        assert!(f.bridge.db.get_file(ID).unwrap().is_none());
    }
}

#[test]
fn rv173_l7c_late_custody_write_cannot_cross_account_reset() {
    let (_server, _temp, bridge, _) = rv_folder_fixture(200);
    for full_reset in [false, true] {
        let revision = bridge.db.account_revision();
        let scope = bridge.owner_key_scope();
        if full_reset {
            bridge.db.clear_account_data(false).unwrap();
        } else {
            bridge.db.purge_all_local_state().unwrap();
        }
        assert!(scope.remember_custody(ROOT).is_err());
        assert!(
            bridge.db.remember_folder_custody_at_revision(ROOT, revision).is_err(),
            "final database write checks the captured account while locked"
        );
        assert!(!bridge.db.has_seen_folder_custody(ROOT).unwrap());
    }
}

#[test]
fn rv173_l7c_stale_inventory_cannot_reenable_legacy_reader() {
    let (_server, _temp, bridge, mut root) = rv_folder_fixture(200);
    let (folder, mut keys) = runtime().block_on(bridge.shared_folder_material(&root)).unwrap();
    // An earlier request's 404/inventory may finish after this valid custody
    // response. Its stale format flag cannot authorize an unbound read.
    keys["desktop_has_custody"] = json!(false);
    keys["keys"] = json!([{"file_id":ROOT,"encrypted_file_key":
        base64::engine::general_purpose::STANDARD.encode(
            beebeeb_core::encrypt::encrypt_chunk_raw(&FileKey::from_bytes(*folder), random_key().as_bytes()).unwrap())}]);
    root.file_name_encrypted = Some(named(&random_key(), "replayed-root", ExpectedChunkFormat::Unrecorded));
    LEGACY_CHILD_READS.with(|n| n.set(0));
    assert!(bridge.decrypted_folder_root_name(&root, &folder, &keys).is_none());
    assert_eq!(
        LEGACY_CHILD_READS.with(|n| n.get()),
        0,
        "every dispatch rechecks durable custody, including stale in-flight inventories"
    );
}

/// fix-all C1 follow-up: a thumbnail of a file in a shared-with-me folder is read through the kept READ-ONLY handle.
/// The key path remembers the folder's custody; on a read-only handle that write failed ("attempt to write a
/// readonly database") and every such tile was refused. Fresh DB and custody-row-present, no read-write open.
#[test]
fn c1_followup_a_shared_folder_thumbnail_opens_on_the_read_only_handle() {
    let (server, temp, writer, _root) = rv_folder_fixture(200);
    let child = FileKey::from_bytes([77; 32]);
    let folder = FileKey::from_bytes([55; 32]);
    {
        let mut w = server.state.lock().unwrap();
        let wrap = beebeeb_sync::key_resolution::wrap_child_key(&folder, ROOT, ID, 1, &child).unwrap();
        w.rv_routes.insert(
            "/api/v1/shares/invites/rv-invite/folder-keys".into(),
            (
                200,
                serde_json::to_vec(&json!({"keys":[{"file_id":ID,
                "encrypted_file_key":base64::engine::general_purpose::STANDARD.encode(wrap)}]}))
                .unwrap(),
            ),
        );
        w.rv_routes.insert(
            format!("/api/v1/files/{ID}/thumbnail/medium"),
            (
                200,
                beebeeb_core::encrypt::encrypt_chunk_raw(&child, b"thumbnail").unwrap(),
            ),
        );
    }
    let reader = |n: usize| {
        let db = Arc::new(StateDb::open_read_only(temp.path().join("db")).unwrap());
        let bridge = EngineBridge::new(&crate::identity::TEST, db, writer.api.clone());
        for _ in 0..n {
            let got = runtime().block_on(bridge.fetch_thumbnail_to_memory(ID, "medium"));
            assert_eq!(
                &*got.expect("a shared-folder thumbnail on the read handle"),
                b"thumbnail"
            );
        }
    };
    assert!(!writer.db.has_seen_folder_custody(ROOT).unwrap());
    reader(3);
    // The custody row exists (the change handle's one write), then only reads.
    writer
        .db
        .remember_folder_custody_at_revision(ROOT, writer.db.account_revision())
        .unwrap();
    reader(3);
    // (The handle is opened read-only above: no tile can open a read-write one; the process-wide open counter is
    // shared by parallel tests, so the budget test in the native crate does that count.)
    // Which fetch needs the one write: a missing row or a deferred repair; never a remembered folder.
    writer.db.defer_shared_index_until_custody(ROOT).unwrap();
    assert!(crate::app::photos_api::custody_write_due(&writer.db, ID));
    writer.db.revive_deferred_shared_index(ROOT).unwrap();
    assert!(!crate::app::photos_api::custody_write_due(&writer.db, ID));
}
