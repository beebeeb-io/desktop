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
        metadata["name_encrypted"].is_null(),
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

fn metadata(op: &PendingOperation) -> serde_json::Value {
    serde_json::from_str(op.metadata_json.as_deref().unwrap()).unwrap()
}

fn status(bridge: &EngineBridge, id: &str) -> FileStatus {
    bridge.db.get_file(id).unwrap().unwrap().status
}

/// The folder a file was moved into went to the Trash on another device before the server heard of the move, and the
/// server refuses it: the file is live again in its old folder, not in this device's Trash.
#[test]
fn a_move_refused_because_its_folder_went_to_the_trash_brings_the_file_back_live() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([148u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    move_file(&bridge, FILE, "notes.txt", Some(OTHER));
    bridge.db.mark_subtree_trashing(OTHER).unwrap();
    assert_eq!(status(&bridge, FILE), FileStatus::Trashing);
    let op = ops(&bridge, FILE).remove(0);
    assert!(bridge.db.revert_app_rename(&op).unwrap());
    assert_eq!(place(&bridge, FILE), at("Docs/notes.txt", Some(DOCS)));
    assert_eq!(status(&bridge, FILE), FileStatus::CloudOnly);
    assert_eq!(status(&bridge, OTHER), FileStatus::Trashing);
    assert!(
        ops(&bridge, FILE).is_empty(),
        "nothing keeps the row from the server's list"
    );
    assert!(bridge.db.peek_resnapshot_request().unwrap().is_some());
    drop(server.finish());
}

/// The same for a folder and what is in it; what the person deleted themselves stays in the Trash.
#[test]
fn a_folder_that_comes_back_live_leaves_what_was_deleted_in_the_trash() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([149u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    send(&bridge, THIRD, "Third", Some(DOCS), FinderWriteItemKind::Folder);
    send(&bridge, DOCS, "Docs", Some(OTHER), FinderWriteItemKind::Folder);
    bridge.queue_finder_delete(FILE, None).unwrap();
    bridge.db.mark_subtree_trashing(OTHER).unwrap();
    let op = ops(&bridge, DOCS).remove(0);
    assert!(bridge.db.revert_app_rename(&op).unwrap());
    assert_eq!(place(&bridge, DOCS), at("Docs", None));
    assert_eq!(status(&bridge, DOCS), FileStatus::CloudOnly);
    assert_eq!(status(&bridge, THIRD), FileStatus::CloudOnly);
    assert_eq!(status(&bridge, FILE), FileStatus::Trashing);
    drop(server.finish());
}

/// The server says the file itself is in its Trash: it goes back to its folder and stays in the Trash.
#[test]
fn a_file_the_server_has_in_its_trash_is_not_made_live() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([150u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    move_file(&bridge, FILE, "notes.txt", Some(OTHER));
    bridge.db.mark_subtree_trashing(OTHER).unwrap();
    let op = ops(&bridge, FILE).remove(0);
    assert!(bridge.db.put_back_refused_rename(&op, true).unwrap());
    assert_eq!(place(&bridge, FILE), at("Docs/notes.txt", Some(DOCS)));
    assert_eq!(status(&bridge, FILE), FileStatus::Trashing);
    drop(server.finish());
}

/// A refused move ends where it is put back, and the next move of the file takes its place: the old one can not be sent
/// after it.
#[test]
fn a_refused_move_ends_and_a_later_one_replaces_it() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([151u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    move_file(&bridge, FILE, "notes.txt", Some(OTHER));
    let refused = ops(&bridge, FILE).remove(0);
    assert!(bridge.db.revert_app_rename(&refused).unwrap());
    let ended = ops(&bridge, FILE).remove(0);
    assert_eq!(ended.attempts, ended.max_attempts, "never sent again by itself");
    move_file(&bridge, FILE, "notes.txt", Some(THIRD));
    let left = ops(&bridge, FILE);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].parent_id.as_deref(), Some(THIRD));
    drop(server.finish());
}

/// A file dragged into a folder, and the folder deleted right after: the delete does not wait. The server refuses a move
/// into a folder in the Trash, and the file is back where it was.
#[test]
fn the_trash_of_a_folder_does_not_wait_for_what_was_moved_into_it() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([152u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    move_file(&bridge, FILE, "notes.txt", Some(OTHER));
    bridge.queue_finder_delete(OTHER, None).unwrap();
    assert!(!waits(&bridge, &ops(&bridge, OTHER)[0].op_id));
    let move_op = ops(&bridge, FILE).remove(0);
    assert!(bridge.db.revert_app_rename(&move_op).unwrap());
    assert_eq!(place(&bridge, FILE), at("Docs/notes.txt", Some(DOCS)));
    drop(server.finish());
}

/// A save of a file that waits for space, the file moved, and then deleted: the delete is what makes room, so it waits
/// for neither.
#[cfg(unix)] // `fp_save`
#[test]
fn a_delete_does_not_wait_for_a_move_behind_a_save_the_account_refused() {
    let (dir, _sync_root, server, bridge) = rule3_setup([157u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", DOCS, b"edited", "1");
    move_file(&bridge, FILE, "notes.txt", Some(OTHER));
    bridge.queue_finder_delete(FILE, None).unwrap();
    let queued = ops(&bridge, FILE);
    assert_eq!(queued.len(), 3);
    assert!(waits(&bridge, &queued[2].op_id), "the save is on its way: the changes go in their order");
    bridge
        .db
        .record_operation_attempt(&queued[0].op_id, 1, 0, Some(crate::state_db::WAITS_FOR_SPACE))
        .unwrap();
    assert!(waits(&bridge, &queued[1].op_id));
    assert!(!waits(&bridge, &queued[2].op_id));
    drop(server.finish());
}

/// Taken out of a folder that was then deleted, and the new folder refuses it: the file goes to the top level, not into
/// the Trash, and the deleted folder waits until the server has it there. Refused there too: back in its old folder.
#[test]
fn a_refused_move_out_of_a_deleted_folder_goes_to_the_top_level() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([153u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    move_file(&bridge, FILE, "notes.txt", Some(OTHER));
    bridge.queue_finder_delete(DOCS, None).unwrap();
    let op = ops(&bridge, FILE).remove(0);
    assert!(bridge.db.revert_app_rename(&op).unwrap());
    assert_eq!(place(&bridge, FILE), at("notes.txt", None));
    let again = ops(&bridge, FILE).remove(0);
    assert_eq!((again.op_id.as_str(), again.parent_id.as_deref(), again.attempts), (op.op_id.as_str(), None, 0));
    assert_eq!(again.kind, OperationKind::MoveFile);
    assert!(waits(&bridge, &ops(&bridge, DOCS)[0].op_id));
    assert!(bridge.db.revert_app_rename(&again).unwrap());
    assert_eq!(place(&bridge, FILE), at("Docs/notes.txt", Some(DOCS)));
    let ended = ops(&bridge, FILE).remove(0);
    assert_eq!(ended.attempts, ended.max_attempts);
    assert!(!waits(&bridge, &ops(&bridge, DOCS)[0].op_id));
    drop(server.finish());
}

/// An edit that comes with a move into a folder that is gone or in the Trash: the edit is kept, the file stays where it
/// is, and the server gets no move.
#[tokio::test]
async fn an_edit_with_a_move_that_cannot_be_keeps_the_edit_in_place() {
    let (dir, sync_root, server, bridge) = rule3_setup([154u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    bridge.db.mark_subtree_trashing(THIRD).unwrap();
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", THIRD, b"edited", "1");
    assert_eq!(place(&bridge, FILE), at("Docs/notes.txt", Some(DOCS)));
    let op = ops(&bridge, FILE).remove(0);
    assert_eq!(op.parent_id.as_deref(), Some(DOCS));
    assert_eq!(metadata(&op)["parent_changed"], false);
    drain_upload_queue(&bridge, &sync_root).await;
    assert!(ops(&bridge, FILE).is_empty(), "the edit was sent");
    assert!(patched_parents(&server.finish(), FILE).iter().all(Option::is_none));
}

/// The server refuses the move of an edit for good: the file goes back to its folder, and the edit is still to be sent,
/// there.
#[tokio::test]
async fn the_refused_move_of_an_edit_leaves_the_edit_to_be_sent() {
    let (dir, sync_root, server, bridge) = rule3_setup([155u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", OTHER, b"edited", "1");
    assert_eq!(place(&bridge, FILE), at("Other/notes.txt", Some(OTHER)));
    let op = ops(&bridge, FILE).remove(0);
    assert!(bridge.db.put_back_move_of_save(&op).unwrap());
    assert_eq!(place(&bridge, FILE), at("Docs/notes.txt", Some(DOCS)));
    let op = ops(&bridge, FILE).remove(0);
    assert_eq!(op.parent_id.as_deref(), Some(DOCS));
    assert_eq!(metadata(&op)["parent_changed"], false);
    assert!(!bridge.db.put_back_move_of_save(&op).unwrap(), "no move is left");
    drain_upload_queue(&bridge, &sync_root).await;
    assert!(ops(&bridge, FILE).is_empty(), "the edit was sent");
    assert_eq!(place(&bridge, FILE), at("Docs/notes.txt", Some(DOCS)));
    drop(server.finish());
}

/// Which answers put a move back at once: the ones that pass by themselves do not.
#[tokio::test]
async fn only_a_final_answer_puts_a_move_back() {
    let refusal = |code: &str| ("409 Conflict".to_string(), serde_json::json!({ "error": code }));
    let codes = [
        ("share_busy", false),
        ("item_moved", false),
        ("item_trashed", true),
        ("parent_trashed", true),
        ("nested_share", true),
    ];
    let server = SyncMockServer::start(codes.iter().map(|(code, _)| refusal(code)).collect());
    let api = crate::api_client::ApiClient::new(server.base_url.clone(), "token".into(), [156u8; 32]);
    for (code, last) in codes {
        let error = api
            .update_metadata(FILE, None, crate::api_client::ParentChange::to(Some(OTHER)))
            .await
            .unwrap_err();
        assert_eq!(error_http_status(&error), Some(409), "{code}");
        let class = classify_operation_error(&error.to_string());
        assert_eq!(lifecycle::is_final_refusal(class, &error), last, "{code}");
    }
    server.finish();
}
