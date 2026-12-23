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
