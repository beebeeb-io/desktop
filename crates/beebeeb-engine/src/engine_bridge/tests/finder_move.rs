//! A drag in Finder from one folder into another, as the extension hands it over: the item has its new place at once, the
//! server gets it once, and no order of changes leaves a file behind, in two places or in the Trash.

use super::*;
use crate::state_db::ClaimOutcome;

const FILE: &str = "0a930000-0000-4000-8000-000000000001";
/// The folders `seed_row_in_folder` makes: the file is in `Docs`.
const DOCS: &str = "14d2a297-b916-52d6-959d-7cc821b7a978";
const OTHER: &str = "4d64314e-c797-53d6-b683-0acfb4adc54a";
const THIRD: &str = "5879c118-ab77-5965-882b-ea6a03545476";

fn place(bridge: &EngineBridge, id: &str) -> (String, Option<String>) {
    let row = bridge.db.get_file(id).unwrap().unwrap();
    (row.path, row.parent_id)
}

fn at(path: &str, parent: Option<&str>) -> (String, Option<String>) {
    (path.into(), parent.map(str::to_string))
}

fn send(bridge: &EngineBridge, id: &str, name: &str, parent: Option<&str>, kind: FinderWriteItemKind) -> FpWrite {
    bridge
        .queue_file_provider_modify(FinderWriteTarget {
            file_id: Some(id.into()),
            parent_id: parent.map(str::to_string),
            filename: name.into(),
            rel_path: None,
            kind,
            contents_path: None,
            content_type: None,
            base_version_identifier: Some("1".into()),
        })
        .unwrap()
}

fn move_file(bridge: &EngineBridge, id: &str, name: &str, parent: Option<&str>) -> FpWrite {
    send(bridge, id, name, parent, FinderWriteItemKind::File)
}

fn ops(bridge: &EngineBridge, id: &str) -> Vec<PendingOperation> {
    bridge.db.list_operations_for_file(id).unwrap()
}

fn waits(bridge: &EngineBridge, op_id: &str) -> bool {
    matches!(
        bridge.db.claim_operation(op_id, now_secs()).unwrap(),
        ClaimOutcome::Wait
    )
}

#[tokio::test]
async fn a_move_places_the_item_at_once_and_reaches_the_server_once() {
    let (_dir, sync_root, server, bridge) = rule3_setup([141u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    move_file(&bridge, FILE, "notes.txt", Some(OTHER));
    assert_eq!(
        place(&bridge, FILE),
        at("Other/notes.txt", Some(OTHER)),
        "in the reply already"
    );
    let op = ops(&bridge, FILE).remove(0);
    let metadata: serde_json::Value = serde_json::from_str(op.metadata_json.as_deref().unwrap()).unwrap();
    assert!(
        metadata.get("name_encrypted").is_none(),
        "the name did not change and is not sent"
    );
    drain_upload_queue(&bridge, &sync_root).await;
    assert_eq!(
        patched_parents(&server.finish(), FILE),
        vec![Some(serde_json::json!(OTHER))]
    );
    assert_eq!(place(&bridge, FILE), at("Other/notes.txt", Some(OTHER)));
}

#[test]
fn a_tag_or_a_date_queues_nothing() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([142u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    move_file(&bridge, FILE, "notes.txt", Some(DOCS));
    assert!(ops(&bridge, FILE).is_empty());
    drop(server.finish());
}

/// Into itself, into a folder inside it, into a folder that is gone or in the Trash: the item stays where it is, and the
/// reply says so.
#[test]
fn a_move_that_cannot_be_leaves_the_item_where_it_is() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([143u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    send(&bridge, OTHER, "Other", Some(DOCS), FinderWriteItemKind::Folder);
    assert_eq!(place(&bridge, OTHER), at("Docs/Other", Some(DOCS)));
    for into in [DOCS, OTHER] {
        send(&bridge, DOCS, "Docs", Some(into), FinderWriteItemKind::Folder);
        assert_eq!(place(&bridge, DOCS), at("Docs", None));
    }
    assert!(ops(&bridge, DOCS).is_empty());
    bridge.queue_finder_delete(THIRD, None).unwrap();
    for into in [THIRD, "0a930000-0000-4000-8000-0000000000ff", FILE] {
        move_file(&bridge, FILE, "notes.txt", Some(into));
        assert_eq!(place(&bridge, FILE), at("Docs/notes.txt", Some(DOCS)));
    }
    assert!(ops(&bridge, FILE).is_empty());
    drop(server.finish());
}

/// Moved while its first upload waits: one file on the server, in the folder it was moved to, and the landing of the
/// upload does not put it back.
#[cfg(unix)] // `fp_create_in`
#[tokio::test]
async fn a_file_moved_before_its_upload_landed_ends_in_the_new_folder() {
    let (dir, sync_root, server, bridge) = rule3_setup([144u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    let id = fp_create_in(&bridge, dir.path(), DOCS, "new.txt", b"new").outcome_file_id();
    move_file(&bridge, &id, "new.txt", Some(OTHER));
    let move_op = ops(&bridge, &id).pop().unwrap();
    assert_eq!(move_op.kind, OperationKind::MoveFile);
    assert!(waits(&bridge, &move_op.op_id), "the upload is sent first");
    drain_upload_queue(&bridge, &sync_root).await;
    assert!(ops(&bridge, &id).is_empty(), "both were sent");
    assert_eq!(place(&bridge, &id), at("Other/new.txt", Some(OTHER)));
    let state = server.finish();
    let mut held = state.files_with_content();
    held.retain(|file| file != FILE);
    assert_eq!(held, vec![id.clone()], "one file");
    assert_eq!(
        patched_parents(&state, &id).last(),
        Some(&Some(serde_json::json!(OTHER)))
    );
}

/// Two moves right after each other are sent in the order they were made.
#[test]
fn a_second_move_waits_for_the_first() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([145u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    move_file(&bridge, FILE, "notes.txt", Some(OTHER));
    move_file(&bridge, FILE, "notes.txt", Some(THIRD));
    assert_eq!(place(&bridge, FILE), at("Third/notes.txt", Some(THIRD)));
    let queued = ops(&bridge, FILE);
    assert!(waits(&bridge, &queued[1].op_id));
    assert!(!waits(&bridge, &queued[0].op_id));
    drop(server.finish());
}

/// A file dragged out of a folder, and the folder deleted right after: the server hears of the move first, so the file
/// does not go to the Trash with the folder.
#[test]
fn the_trash_of_a_folder_waits_for_what_was_moved_out_of_it() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([146u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    move_file(&bridge, FILE, "notes.txt", Some(OTHER));
    bridge.queue_finder_delete(DOCS, None).unwrap();
    bridge.queue_finder_delete(THIRD, None).unwrap();
    assert!(waits(&bridge, &ops(&bridge, DOCS)[0].op_id));
    assert!(
        !waits(&bridge, &ops(&bridge, THIRD)[0].op_id),
        "another folder does not wait"
    );
    let move_op = ops(&bridge, FILE).remove(0);
    bridge.db.remove_operation(&move_op.op_id).unwrap();
    assert!(
        !waits(&bridge, &ops(&bridge, DOCS)[0].op_id),
        "sent: the folder follows"
    );
    drop(server.finish());
}

/// The first of two changes is refused for good: only what it changed goes back, and the refusal of the second goes back
/// to where the server has the file.
#[test]
fn a_refused_move_goes_back_to_the_servers_place_through_a_later_rename() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([147u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    move_file(&bridge, FILE, "notes.txt", Some(OTHER));
    move_file(&bridge, FILE, "renamed.txt", Some(OTHER));
    let first = ops(&bridge, FILE).remove(0);
    assert!(bridge.db.revert_app_rename(&first).unwrap());
    assert_eq!(
        place(&bridge, FILE),
        at("Docs/renamed.txt", Some(DOCS)),
        "the new name stays"
    );
    let second = ops(&bridge, FILE).remove(1);
    let metadata: serde_json::Value = serde_json::from_str(second.metadata_json.as_deref().unwrap()).unwrap();
    assert_eq!(metadata["vacated_path"], "Docs/notes.txt");
    assert_eq!(metadata["vacated_parent_id"], DOCS);
    drop(server.finish());
}

/// An item of the account renamed to a name a new item is ignored under: the name is the person's choice. An answer
/// without an item would delete it on disk.
#[test]
fn a_rename_to_a_name_that_is_never_sent_for_a_new_item_is_taken() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([148u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    for name in ["notes.txt~", "notes.tmp", "~$notes.docx", ".DS_Store"] {
        let write = move_file(&bridge, FILE, name, Some(DOCS));
        assert!(
            matches!(&write.outcome, FinderWriteOutcome::Queued { file_id: Some(id), ignored: false, .. } if id == FILE),
            "{name}: {:?}",
            write.outcome
        );
        assert_eq!(place(&bridge, FILE), at(&format!("Docs/{name}"), Some(DOCS)));
    }
    let folder = send(&bridge, THIRD, "Third.tmp", None, FinderWriteItemKind::Folder);
    assert!(matches!(folder.outcome, FinderWriteOutcome::Queued { ignored: false, .. }));
    assert_eq!(place(&bridge, THIRD), at("Third.tmp", None));
    drop(server.finish());
}

/// An edit handed over with such a rename, and a later one under that name, are queued with their bytes.
#[test]
fn an_edit_under_a_name_that_is_never_sent_for_a_new_item_is_queued() {
    let (dir, _sync_root, server, bridge) = rule3_setup([149u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    let mut base = "1".to_string();
    for (n, bytes) in [b"renamed and edited".as_slice(), b"edited again"].into_iter().enumerate() {
        let write = fp_save_moved(&bridge, dir.path(), FILE, "~$notes.docx", DOCS, bytes, &base);
        assert!(matches!(write.outcome, FinderWriteOutcome::Queued { ignored: false, .. }));
        let queued = ops(&bridge, FILE);
        assert_eq!(queued.len(), n + 1);
        assert_eq!(std::fs::read(queued[n].payload_path.as_deref().unwrap()).unwrap(), bytes);
        base = write.token.unwrap();
    }
    assert_eq!(place(&bridge, FILE), at("Docs/~$notes.docx", Some(DOCS)));
    drop(server.finish());
}

/// A new item with such a name queues nothing; the extension answers it as excluded from sync.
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
    let queued = ops(&bridge, &id);
    assert_eq!(queued.len(), 1);
    assert_eq!(
        std::fs::read(queued[0].payload_path.as_deref().unwrap()).unwrap(),
        b"first and second"
    );
    assert!(bridge.db.list_due_operations(now_secs()).unwrap().is_empty());
    move_file(&bridge, &id, "Film.zip", None);
    assert_eq!(place(&bridge, &id), at("Film.zip", None));
    let due = bridge.db.list_due_operations(now_secs()).unwrap();
    assert_eq!(due.len(), 2, "the file, then its name");
    assert_eq!(due[0].op_id, queued[0].op_id);
    drop(server.finish());
}
