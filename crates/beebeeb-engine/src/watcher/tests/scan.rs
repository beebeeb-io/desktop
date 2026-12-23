//! `scan` tests: the page-cache sizing (task 2240), an explorer drop queued
//! as an `Uploading` row (direct and atomic temp rename), and the Windows Cloud
//! Files identity rules.

use super::*;

/// Task 2240 (T7, D1): every scan pass sizes the engine connection's page cache before it walks the tree, so the
/// row lookups of the pass hit memory instead of the file. A failure to size it is logged, and the pass goes on with
/// the cache it has.
#[test]
fn task_2240_every_scan_pass_fits_the_page_cache_first() {
    use crate::source_pin::body_between;
    use crate::source_pin::squeeze;
    let source = include_str!("../../watcher.rs").replace("\r\n", "\n");
    let body = squeeze(body_between(&source, "pub(crate) fn run_scan(", "\n}\n"));
    let fit = body
        .find("ifletErr(e)=bridge.db().fit_page_cache(){")
        .expect("the pass fits the page cache");
    let memo = body.find("memo.settled.clear()").expect("the memo reset");
    let walk = body.find("walk_dir(").expect("the walk");
    assert!(fit < memo && fit < walk, "the fit comes first:\n{body}");
}

fn test_bridge(db_path: &std::path::Path) -> (Arc<StateDb>, EngineBridge) {
    let db = Arc::new(StateDb::open(db_path).unwrap());
    // The account's first list is in: before it the scan sends no file (S14).
    db.set_sync_cursor(1).unwrap();
    let api = Arc::new(ApiClient::new(
        "https://api.beebeeb.io".into(),
        "token".into(),
        [17u8; 32],
    ));
    let bridge = EngineBridge::new(&crate::identity::TEST, db.clone(), api);
    (db, bridge)
}

fn assert_uploading_row(db: &StateDb, rel_path: &str, expected_bytes: i64) {
    let row = db
        .get_file_by_path(rel_path)
        .unwrap()
        .unwrap_or_else(|| panic!("expected Uploading state.db row for {rel_path}"));
    assert_eq!(row.path, rel_path);
    assert_eq!(row.status, FileStatus::Uploading);
    assert_eq!(row.size_bytes, expected_bytes);

    let queued = db.list_due_operations(i64::MAX).unwrap();
    assert!(
        queued
            .iter()
            .any(|op| { op.kind == OperationKind::UploadVersion && op.target_path.as_deref() == Some(rel_path) }),
        "expected queued upload_version operation for {rel_path}, got: {queued:?}"
    );
}

#[test]
fn scan_queues_direct_explorer_drop_as_uploading_row() {
    let temp = tempfile::tempdir().unwrap();
    let sync_root = temp.path().join("sync-root");
    let state_dir = temp.path().join("state");
    fs::create_dir_all(&sync_root).unwrap();
    fs::create_dir_all(&state_dir).unwrap();
    let (db, bridge) = test_bridge(&state_dir.join("state.db"));

    let file = sync_root.join("direct-write.txt");
    fs::write(&file, b"direct explorer payload").unwrap();

    run_one_scan(&bridge, &sync_root);

    assert_uploading_row(&db, "direct-write.txt", 23);
}

/// Not on a Mac: no scan runs there, and such a name is an ordinary one.
#[cfg(not(target_os = "macos"))]
#[test]
fn scan_queues_atomic_temp_rename_explorer_drop_as_uploading_row() {
    let temp = tempfile::tempdir().unwrap();
    let sync_root = temp.path().join("sync-root");
    let state_dir = temp.path().join("state");
    fs::create_dir_all(&sync_root).unwrap();
    fs::create_dir_all(&state_dir).unwrap();
    let (db, bridge) = test_bridge(&state_dir.join("state.db"));

    let temp_file = sync_root.join("renamed-write.txt.tmp");
    let final_file = sync_root.join("renamed-write.txt");
    fs::write(&temp_file, b"atomic rename explorer payload").unwrap();

    run_one_scan(&bridge, &sync_root);
    assert!(
        db.get_file_by_path("renamed-write.txt.tmp").unwrap().is_none(),
        "temporary Explorer copy name must not be queued"
    );

    fs::rename(&temp_file, &final_file).unwrap();
    run_one_scan(&bridge, &sync_root);

    assert_uploading_row(&db, "renamed-write.txt", 30);
}

/// The app's own folder for what others shared is never made in the account, also under other capitals and while no
/// share is known; a file put directly in it is not queued.
#[test]
fn the_container_of_shared_items_is_never_queued() {
    for name in ["Shared with me", "shared With Me"] {
        let temp = tempfile::tempdir().unwrap();
        let sync_root = temp.path().join("sync-root");
        let state_dir = temp.path().join("state");
        let container = sync_root.join(name);
        fs::create_dir_all(&container).unwrap();
        fs::create_dir_all(&state_dir).unwrap();
        let (db, bridge) = test_bridge(&state_dir.join("state.db"));
        let dropped = container.join("dropped.txt");
        fs::write(&dropped, b"kept here").unwrap();

        run_one_scan(&bridge, &sync_root);
        dispatch_local_create(&bridge, &sync_root, &dropped, "notify");
        run_one_scan(&bridge, &sync_root);

        assert!(bridge.ensure_local_folder(&sync_root, &container).is_none(), "{name}");
        assert_eq!(db.list_due_operations(i64::MAX).unwrap().len(), 0, "{name}");
        assert!(db.list_files().unwrap().is_empty(), "{name}");
        assert_eq!(fs::read(&dropped).unwrap(), b"kept here", "{name}");
    }
}

#[cfg(target_os = "windows")]
#[test]
fn round6_real_watcher_uses_queued_file_identity() {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{Foundation::HANDLE, Storage::CloudFilters::*};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");
    fs::create_dir(&root).unwrap();
    crate::windows_cf::register_test_sync_root(&root).unwrap();
    let (db, bridge) = test_bridge(&temp.path().join("state.db"));
    let path = root.join("local.txt");
    fs::write(&path, b"watcher upload bytes").unwrap();
    assert!(dispatch_local_create(&bridge, &root, &path, "scan"));
    let ops = db.list_due_operations(i64::MAX).unwrap();
    assert_eq!(ops.len(), 1);
    let expected = ops[0].file_id.as_ref().unwrap();
    assert_eq!(&db.get_file_by_path("local.txt").unwrap().unwrap().file_id, expected);
    let file = fs::File::open(&path).unwrap();
    let mut buffer = vec![0u64; 1024];
    unsafe {
        CfGetPlaceholderInfo(
            HANDLE(file.as_raw_handle()),
            CF_PLACEHOLDER_INFO_STANDARD,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            None,
        )
        .unwrap();
    }
    let info = unsafe { &*buffer.as_ptr().cast::<CF_PLACEHOLDER_STANDARD_INFO>() };
    let actual =
        unsafe { std::slice::from_raw_parts(info.FileIdentity.as_ptr(), info.FileIdentityLength as usize) }.to_vec();
    drop(file);
    crate::windows_cf::unregister_any_sync_root(&root).unwrap();
    for op in ops.iter() {
        if let Some(payload) = &op.payload_path {
            fs::remove_file(payload).unwrap();
        }
    }
    assert_eq!(
        String::from_utf8(actual).unwrap(),
        *expected,
        "watcher identity must belong to its queued DB row"
    );
}

/// Tasks 1888 + 2226 (spec §4 "Windows Cloud Files identity", plan Task 1 Step 6b): a folder made on this PC gets a
/// row and a create, but no Cloud Files identity on disk. So when the reconcile pass re-points its row to the
/// server twin and deletes the ghost's id, nothing on disk still names that id.
#[cfg(target_os = "windows")]
#[test]
fn a_folder_made_on_this_pc_gets_no_cloud_files_identity() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{Foundation::HANDLE, Storage::CloudFilters::*};
    // FILE_FLAG_BACKUP_SEMANTICS: needed to open a directory.
    const OPEN_A_DIRECTORY: u32 = 0x0200_0000;
    const ERROR_NOT_A_CLOUD_FILE: u32 = 0x8007_0178;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");
    fs::create_dir(&root).unwrap();
    crate::windows_cf::register_test_sync_root(&root).unwrap();
    let (_db, bridge) = test_bridge(&temp.path().join("state.db"));
    let dir = root.join("new");
    fs::create_dir(&dir).unwrap();
    let id = bridge.ensure_local_folder(&root, &dir);
    let handle = fs::OpenOptions::new()
        .read(true)
        .custom_flags(OPEN_A_DIRECTORY)
        .open(&dir)
        .unwrap();
    let mut buffer = vec![0u64; 1024];
    let info = unsafe {
        CfGetPlaceholderInfo(
            HANDLE(handle.as_raw_handle()),
            CF_PLACEHOLDER_INFO_STANDARD,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            None,
        )
    };
    drop(handle);
    crate::windows_cf::unregister_any_sync_root(&root).unwrap();
    assert!(id.is_some(), "the folder gets a row and a create");
    let error = info.expect_err("a folder made on this PC is no Cloud Files placeholder");
    assert_eq!(error.code().0 as u32, ERROR_NOT_A_CLOUD_FILE, "{error}");
}

/// RE-e (11-24, 16:02:02-04Z: 12 POST /files/folder on the maintainer's account right after the first load): a folder
/// the engine minted from a server row (a Cloud Files placeholder) that the scan finds with no row at its path is
/// never created on the server again, by the walk or by a path the change journal names. A folder made on this PC
/// still is.
#[test]
fn re_e_a_placeholder_folder_is_never_created_on_the_server() {
    use crate::watcher::scan::placeholder_dirs_for_tests::mark;
    let temp = tempfile::tempdir().unwrap();
    let sync_root = temp.path().join("sync-root");
    fs::create_dir_all(sync_root.join("Photos").join("2024")).unwrap();
    fs::create_dir_all(sync_root.join("Mine")).unwrap();
    let (db, bridge) = test_bridge(&temp.path().join("state.db"));
    // The first pull is in: the scaffold is no longer held back for it.
    db.set_sync_cursor(1).unwrap();
    mark(&sync_root.join("Photos"));
    mark(&sync_root.join("Photos").join("2024"));

    let folder_creates = |db: &StateDb| -> Vec<Option<String>> {
        let mut paths: Vec<Option<String>> = db
            .list_due_operations(i64::MAX)
            .unwrap()
            .into_iter()
            .filter(|op| op.kind == OperationKind::CreateFolder)
            .map(|op| op.target_path)
            .collect();
        paths.sort();
        paths
    };

    // The walk.
    let mut memo = ScanMemo::default();
    scan_tick(&bridge, &sync_root, &mut memo, &mut crate::watcher::NoFeed);
    assert_eq!(
        folder_creates(&db),
        vec![Some("Mine".to_string())],
        "only the folder made on this PC"
    );
    assert!(
        db.get_file_by_path("Photos").unwrap().is_none(),
        "no row is made for a placeholder"
    );

    // A path the change journal names.
    struct Once(Option<crate::watcher::Changes>);
    impl crate::watcher::ChangeFeed for Once {
        fn take(&mut self) -> crate::watcher::Changes {
            self.0.take().unwrap_or(crate::watcher::Changes::Nothing)
        }
    }
    let named: std::collections::BTreeSet<std::path::PathBuf> = [sync_root.join("Photos")].into();
    scan_tick(
        &bridge,
        &sync_root,
        &mut memo,
        &mut Once(Some(crate::watcher::Changes::Paths(named))),
    );
    assert_eq!(
        folder_creates(&db),
        vec![Some("Mine".to_string())],
        "a named placeholder is not created either"
    );
}

/// RE-e, the Windows-native half: a real Cloud Files folder placeholder (minted as the placeholder pass mints a server
/// folder) with no row at its path is never created on the server; a plain folder made next to it is.
#[cfg(target_os = "windows")]
#[test]
fn re_e_a_real_placeholder_folder_is_never_created_on_the_server() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");
    fs::create_dir(&root).unwrap();
    crate::windows_cf::register_test_sync_root(&root).unwrap();
    let (db, bridge) = test_bridge(&temp.path().join("state.db"));
    db.set_sync_cursor(1).unwrap();
    let minted = crate::windows_cf::placeholders::create_placeholder(
        &root,
        "00000000-0000-4000-8000-00000000e001",
        "Photos",
        0,
        0,
        true,
    );
    fs::create_dir(root.join("Mine")).unwrap();
    let mut memo = ScanMemo::default();
    scan_tick(&bridge, &root, &mut memo, &mut crate::watcher::NoFeed);
    let creates: Vec<Option<String>> = db
        .list_due_operations(i64::MAX)
        .unwrap()
        .into_iter()
        .filter(|op| op.kind == OperationKind::CreateFolder)
        .map(|op| op.target_path)
        .collect();
    crate::windows_cf::unregister_any_sync_root(&root).unwrap();
    assert!(minted.is_ok(), "the folder placeholder is minted: {minted:?}");
    assert_eq!(creates, vec![Some("Mine".to_string())], "only the folder made on this PC");
}

/// Win-32 (rig-repair-5, 12-18): a document deleted in the sync folder waits for the server's trash as a `Trashing`
/// row; a new file written at its path 7 s later, of the same size, was judged by that row and settled. The trash
/// landing and the row's prune name no path in the change journal, so the scan did not ask again until its hourly
/// walk. Now the path is asked again every pass while the row is `Trashing`, and the file is sent once it is gone.
#[test]
fn win32_a_file_written_over_a_path_deleted_here_is_sent_once_the_trash_lands() {
    let temp = tempfile::tempdir().unwrap();
    let sync_root = temp.path().join("sync-root");
    fs::create_dir_all(&sync_root).unwrap();
    let (db, bridge) = test_bridge(&temp.path().join("state.db"));
    db.set_sync_cursor(1).unwrap();
    db.upsert_file(&crate::state_db::FileEntry {
        file_id: "00000000-0000-4000-8000-0000000032aa".into(),
        path: "Edit me.docx".into(),
        status: FileStatus::Trashing,
        size_bytes: 17,
        modified_at: 1,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: crate::state_db::ItemKind::File,
    })
    .unwrap();
    db.enqueue_operation(&crate::state_db::PendingOperation {
        op_id: "trash-op".into(),
        kind: OperationKind::TrashFile,
        file_id: Some("00000000-0000-4000-8000-0000000032aa".into()),
        parent_id: None,
        target_path: None,
        metadata_json: None,
        payload_path: None,
        base_version: None,
        base_object_version_id: None,
        attempts: 0,
        max_attempts: 8,
        next_retry_at: 0,
        last_error: None,
        backup_source_key: None,
        created_at: 1,
        updated_at: 1,
    })
    .unwrap();
    let path = sync_root.join("Edit me.docx");
    fs::write(&path, b"seventeen bytes!!").unwrap();

    struct Feed(Vec<crate::watcher::Changes>);
    impl crate::watcher::ChangeFeed for Feed {
        fn take(&mut self) -> crate::watcher::Changes {
            if self.0.is_empty() {
                crate::watcher::Changes::Nothing
            } else {
                self.0.remove(0)
            }
        }
    }
    let named: std::collections::BTreeSet<std::path::PathBuf> = [path.clone()].into();
    let mut feed = Feed(vec![crate::watcher::Changes::Paths(named)]);
    let mut memo = ScanMemo::default();
    let uploads = |db: &StateDb| {
        db.list_due_operations(i64::MAX)
            .unwrap()
            .into_iter()
            .filter(|op| op.target_path.as_deref() == Some("Edit me.docx"))
            .count()
    };

    // The journal names the new file while the deleted row still holds the path: nothing is sent yet.
    scan_tick(&bridge, &sync_root, &mut memo, &mut feed);
    assert_eq!(uploads(&db), 0, "judged by the row waiting for its trash");

    // The trash lands and the row is pruned; the journal names nothing more.
    db.remove_operation("trash-op").unwrap();
    db.delete_file("00000000-0000-4000-8000-0000000032aa").unwrap();
    scan_tick(&bridge, &sync_root, &mut memo, &mut feed);

    assert_uploading_row(&db, "Edit me.docx", 17);
}
