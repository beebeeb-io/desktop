//! New files as the extension hands them over: under a name that is never sent, and under the name of a file an app has
//! not finished.

use super::*;

#[cfg(target_os = "macos")]
fn rename(bridge: &EngineBridge, id: &str, name: &str) {
    bridge
        .queue_file_provider_modify(FinderWriteTarget {
            file_id: Some(id.into()),
            parent_id: None,
            filename: name.into(),
            rel_path: None,
            kind: FinderWriteItemKind::File,
            contents_path: None,
            content_type: None,
            base_version_identifier: None,
        })
        .unwrap();
}

/// A new item with a name that is never sent queues nothing; the extension answers it as excluded from sync.
#[test]
fn a_new_item_with_a_name_that_is_never_sent_queues_nothing() {
    let (dir, _sync_root, server, bridge) = rule3_setup([150u8; 32]);
    let contents = dir.path().join("lock");
    std::fs::write(&contents, b"lock").unwrap();
    let write = bridge
        .queue_file_provider_create(finder_file_target(None, "~$notes.docx", &contents, None))
        .unwrap();
    assert!(matches!(write.outcome, FinderWriteOutcome::Ignored { .. }));
    assert!(bridge.db.list_due_operations(i64::MAX).unwrap().is_empty());
    drop(server.finish());
}

/// The copy the app keeps beside a file is a new file: its name is one that is sent, whatever the file is called.
#[test]
fn a_kept_copy_never_has_a_name_that_is_not_sent() {
    let taken = std::collections::HashSet::new();
    for name in ["gear.part", "budget.tmp", "letter.txt~", ".report.swp", "notes.txt"] {
        let copy = keep_both_name(name, "PC", "12.34", &taken);
        assert!(!is_ignored_finder_name(&copy), "{copy}");
        let next = keep_both_name(name, "PC", "12.34", &[copy.to_lowercase()].into());
        assert!(next != copy && !is_ignored_finder_name(&next), "{next}");
        let long = keep_both_name(&format!("{}{name}", "a".repeat(250)), "PC", "12.34", &taken);
        assert!(long.len() <= 255 && !is_ignored_finder_name(&long), "{long}");
    }
    assert_eq!(keep_both_name("notes.txt", "PC", "12.34", &taken), "notes (PC, 12.34).txt");
    let part = if cfg!(target_os = "macos") { "gear (PC, 12.34).part" } else { "gear.part (PC, 12.34)" };
    assert_eq!(keep_both_name("gear.part", "PC", "12.34", &taken), part);

    let dir = tempfile::tempdir().unwrap();
    for name in ["gear.part", "budget.tmp", "letter.txt~"] {
        let original = dir.path().join(name);
        std::fs::write(&original, b"mine").unwrap();
        for _ in 0..2 {
            let copy = copy_as_this_pc(&original, dir.path()).unwrap().0;
            let copy = copy.file_name().unwrap().to_str().unwrap().to_string();
            assert!(!is_ignored_finder_name(&copy), "{copy}");
        }
    }
}

/// A Mac: a download still being written is one waiting create, and the rename to its final name sends it.
#[cfg(target_os = "macos")]
#[test]
fn a_download_still_being_written_is_sent_once_it_has_its_name() {
    let (dir, _sync_root, server, bridge) = rule3_setup([151u8; 32]);
    let contents = dir.path().join("piece");
    std::fs::write(&contents, b"first").unwrap();
    let write = bridge
        .queue_file_provider_create(finder_file_target(None, "Film.zip.crdownload", &contents, None))
        .unwrap();
    let FinderWriteOutcome::Queued { file_id: Some(id), .. } = write.outcome else {
        panic!("an ordinary file");
    };
    std::fs::write(&contents, b"first and second").unwrap();
    bridge
        .queue_file_provider_modify(finder_file_target(Some(&id), "Film.zip.crdownload", &contents, write.token))
        .unwrap();
    let queued = bridge.db.list_operations_for_file(&id).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(
        std::fs::read(queued[0].payload_path.as_deref().unwrap()).unwrap(),
        b"first and second"
    );
    assert!(bridge.db.list_due_operations(now_secs()).unwrap().is_empty());
    rename(&bridge, &id, "Film.zip");
    assert_eq!(bridge.db.get_file(&id).unwrap().unwrap().path, "Film.zip");
    let due = bridge.db.list_due_operations(now_secs()).unwrap();
    assert_eq!(due.len(), 2, "the file, then its name");
    assert_eq!(due[0].op_id, queued[0].op_id);
    drop(server.finish());
}

/// W22 (c): a rename of an item in the account to a name that ends in `.part`, `.tmp`, `.crdownload` or `~`, and a
/// move of such a file, is sent; a new item with such a name is still left out.
#[tokio::test]
async fn a_rename_to_an_unfinished_name_and_a_move_of_such_a_file_are_sent_once_it_is_in_the_account() {
    const KEY: [u8; 32] = [152u8; 32];
    const OTHER: &str = "a2210000-0000-4000-8000-000000000001";
    const GEAR: &str = "a2210000-0000-4000-8000-000000000002";
    let (dir, sync_root, server, bridge) = rule3_setup(KEY);
    let names = [
        ("report.txt", "report.part"),
        ("temp.txt", "temp.tmp"),
        ("down.txt", "down.crdownload"),
        ("back.txt", "back.txt~"),
    ];
    for (from, _) in names {
        std::fs::write(sync_root.join(from), b"bytes").unwrap();
    }
    // The account's first list is in: before it the scan sends no file (S14).
    bridge.db.set_sync_cursor(1).unwrap();
    crate::watcher::run_one_scan(&bridge, &sync_root);
    drain_upload_queue(&bridge, &sync_root).await;
    for (from, to) in names {
        let (a, b) = (sync_root.join(from), sync_root.join(to));
        let id = bridge.db.get_file_by_path(from).unwrap().unwrap().file_id;
        std::fs::rename(&a, &b).unwrap();
        crate::watcher::handle_rename(&bridge, &sync_root, &a, &b).await;
        let row = bridge.db.get_file(&id).unwrap().unwrap();
        assert_eq!(row.path, to, "the row took the new name");
        let ops = bridge.db.list_operations_for_file(&id).unwrap();
        assert_eq!(ops.len(), 1, "{to}: the rename is sent");
        assert_eq!(ops[0].kind, OperationKind::RenameFile, "{to}");
        assert_eq!(ops[0].target_path.as_deref(), Some(to), "{to}");
        let metadata: serde_json::Value =
            serde_json::from_str(ops[0].metadata_json.as_deref().unwrap()).unwrap();
        assert_eq!(metadata["local_rename"], true, "{to}");
        assert!(metadata["name_encrypted"].is_string(), "{to}: the new name is sent: {metadata}");
        assert!(bridge.db.has_queued_local_rename(&id).unwrap(), "{to}");
    }

    // A move of a file the account has under such a name: the folder changes, the name stays.
    use crate::file_ops::{queued, resolve, resolve_folder};
    seed_folder_row(&bridge, OTHER, "Other");
    seed_bridge_row(&bridge, GEAR, "gear.part", None, FileStatus::CloudOnly, 0);
    let gear = resolve(bridge.db(), GEAR).unwrap();
    let other = resolve_folder(bridge.db(), Some(OTHER)).unwrap();
    let mut ids = Vec::new();
    queued::move_items(&bridge, &[gear], other.as_ref(), &mut ids).unwrap();
    assert_eq!(ids, vec![GEAR.to_string()]);
    assert_eq!(bridge.db.get_file(GEAR).unwrap().unwrap().path, "Other/gear.part");
    let ops = bridge.db.list_operations_for_file(GEAR).unwrap();
    assert_eq!(ops.len(), 1, "the move is sent");
    assert_eq!(ops[0].kind, OperationKind::MoveFile);
    assert_eq!(ops[0].parent_id.as_deref(), Some(OTHER));
    assert_eq!(ops[0].target_path.as_deref(), Some("gear.part"));
    let metadata: serde_json::Value = serde_json::from_str(ops[0].metadata_json.as_deref().unwrap()).unwrap();
    assert_eq!(metadata["name_changed"], false);
    assert!(metadata["name_encrypted"].is_null());
    assert!(bridge.db.has_queued_local_rename(GEAR).unwrap());

    // A new item with such a name is still left out (on a Mac such a name is an ordinary one).
    if !cfg!(target_os = "macos") {
        let contents = dir.path().join("fresh");
        std::fs::write(&contents, b"fresh").unwrap();
        for name in ["fresh.part", "fresh.tmp", "fresh.crdownload", "fresh~"] {
            let write = bridge
                .queue_file_provider_create(finder_file_target(None, name, &contents, None))
                .unwrap();
            assert!(matches!(write.outcome, FinderWriteOutcome::Ignored { .. }), "{name}: never sent when new");
        }
    }
    drop(server.finish());
}

/// The test's own step on disk. Windows refuses it while another process (a virus scanner) has the file for a moment.
#[cfg(not(target_os = "macos"))]
fn when_free(step: impl Fn() -> std::io::Result<()>) {
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while let Err(error) = step() {
        assert!(error.raw_os_error() == Some(32) && std::time::Instant::now() < until, "{error}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A program that keeps the old file under a backup name, for longer than a rename waits: the item keeps its name, what was
/// saved is its next version, and the delete of that backup at the next save deletes nothing.
#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn a_backup_a_program_keeps_never_takes_the_item_along() {
    const KEY: [u8; 32] = [153u8; 32];
    let (_dir, sync_root, server, bridge) = rule3_setup(KEY);
    crate::unknown_check::identity_for_tests::ordinary_in(&sync_root);
    let (notes, backup) = (sync_root.join("notes.txt"), sync_root.join("notes.txt~"));
    when_free(|| std::fs::write(&notes, b"first"));
    // The account's first list is in: before it the scan sends no file (S14).
    bridge.db.set_sync_cursor(1).unwrap();
    crate::watcher::run_one_scan(&bridge, &sync_root);
    drain_upload_queue(&bridge, &sync_root).await;
    let id = bridge.db.get_file_by_path("notes.txt").unwrap().unwrap().file_id;
    for text in ["the second save", "the third save, longer"] {
        when_free(|| std::fs::rename(&notes, &backup));
        crate::watcher::handle_rename(&bridge, &sync_root, &notes, &backup).await;
        when_free(|| std::fs::write(&notes, text.as_bytes()));
        // The rename is due by now, and the backup is still there.
        drain_upload_queue(&bridge, &sync_root).await;
        assert_eq!(bridge.db.get_file(&id).unwrap().unwrap().path, "notes.txt", "{text}");
        crate::watcher::run_one_scan(&bridge, &sync_root);
        drain_upload_queue(&bridge, &sync_root).await;
        when_free(|| std::fs::remove_file(&backup));
        crate::watcher::handle_delete(&bridge, &sync_root, &backup).await;
        drain_upload_queue(&bridge, &sync_root).await;
    }
    let state = server.finish();
    assert!(state.trashes.is_empty(), "nothing trashed");
    assert!(
        !state.requests.iter().any(|(method, path)| method == "PATCH" && path.ends_with(&id)),
        "the name in between is never sent"
    );
    assert_eq!(state.files_with_content(), vec![id.clone()], "one file on the server");
    assert_eq!(state.files[&id].versions.len(), 3, "each save is a version of it");
    assert_eq!(state.latest_plaintext(&id, KEY), b"the third save, longer");
}

/// A program saves over a file that is only online, by way of a temporary name: the item stays, whatever is known of its
/// content.
#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn a_quick_save_over_an_online_only_file_deletes_nothing() {
    const DOC: &str = "a2210000-0000-4000-8000-000000000003";
    let (_dir, sync_root, server, bridge) = rule3_setup([154u8; 32]);
    crate::unknown_check::identity_for_tests::ordinary_in(&sync_root);
    bridge.db.set_sync_cursor(1).unwrap();
    seed_bridge_row(&bridge, DOC, "doc.docx", None, FileStatus::CloudOnly, 4);
    let (doc, aside) = (sync_root.join("doc.docx"), sync_root.join("~WRL0001.tmp"));
    when_free(|| std::fs::write(&doc, b"kept"));
    when_free(|| std::fs::rename(&doc, &aside));
    crate::watcher::handle_rename(&bridge, &sync_root, &doc, &aside).await;
    assert_eq!(bridge.db.get_file(DOC).unwrap().unwrap().path, "~WRL0001.tmp", "precondition: the rename waits");
    when_free(|| std::fs::write(&doc, b"what was saved"));
    when_free(|| std::fs::remove_file(&aside));
    crate::watcher::handle_delete(&bridge, &sync_root, &aside).await;
    let row = bridge.db.get_file(DOC).unwrap().unwrap();
    assert_eq!(row.path, "doc.docx", "the item has its name again");
    assert_ne!(row.status, FileStatus::Trashing);
    let ops = bridge.db.list_operations_for_file(DOC).unwrap();
    assert!(
        !ops.iter().any(|op| matches!(op.kind, OperationKind::TrashFile | OperationKind::RenameFile)),
        "no delete and no rename is sent"
    );
    drop(server.finish());
}
