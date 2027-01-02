//! A drag in Finder from one folder into another, as the extension hands it over: the item has its new place at once, the
//! server gets it once, and no order of changes leaves a file behind, in two places or in the Trash.

// The tests that say `not(windows)` are of what a refused move does where the entries are the system's own (a Mac): on
// Windows the entry is moved back instead, by `windows_cf/follow_places.rs`.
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
#[cfg(not(target_os = "windows"))]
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
#[cfg(not(target_os = "windows"))]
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
#[cfg(not(target_os = "windows"))]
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
#[cfg(not(target_os = "windows"))]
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

/// The account has no room for `op_id`: it waits, and is asked again.
fn no_room_for(bridge: &EngineBridge, op_id: &str) {
    bridge
        .db
        .record_operation_attempt(op_id, 1, 0, Some(crate::state_db::WAITS_FOR_SPACE))
        .unwrap();
}

/// `op_id` is claimed for its attempt; the claim.
fn being_sent(bridge: &EngineBridge, op_id: &str) -> String {
    match bridge.db.claim_operation(op_id, now_secs()).unwrap() {
        ClaimOutcome::Claimed(claimed) => claimed.claim_id,
        other => panic!("not sent: {other:?}"),
    }
}

/// `op_id` is sent, and the server took it.
fn lands(bridge: &EngineBridge, op_id: &str) {
    let claim = being_sent(bridge, op_id);
    assert!(bridge.db.finish_claimed(op_id, &claim, None).unwrap());
}

/// A save of a file that waits for space, the file moved, and then deleted: neither the move nor the delete waits for
/// it, as the delete is what makes room. The delete waits only while the move is being sent.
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
    assert!(waits(&bridge, &queued[1].op_id), "the save is on its way: the changes go in their order");
    assert!(waits(&bridge, &queued[2].op_id));
    no_room_for(&bridge, &queued[0].op_id);
    let claim = being_sent(&bridge, &queued[1].op_id);
    assert!(waits(&bridge, &queued[2].op_id), "the move is being sent");
    assert!(waits(&bridge, &queued[0].op_id), "and so waits the save");
    assert!(bridge.db.record_attempt_claimed(&queued[1].op_id, &claim, 1, 0, Some("later")).unwrap());
    assert!(!waits(&bridge, &queued[2].op_id));
    drop(server.finish());
}

/// Taken out of a folder that was then deleted, and the new folder refuses it: the file goes to the top level, not into
/// the Trash, and the deleted folder waits until the server has it there. Refused there too: back in its old folder.
#[cfg(not(target_os = "windows"))]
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

/// While the bytes of a save are copied, another file is renamed: the rename does not wait for the save, and both are
/// queued.
#[test]
fn a_rename_goes_on_while_a_big_save_is_copied() {
    const RENAMED: &str = "0a930000-0000-4000-8000-000000000002";
    let (dir, _sync_root, server, bridge) = rule3_setup([178u8; 32]);
    let bridge = Arc::new(bridge); // Shared with the competing thread.
    seed_row_in_folder(&bridge, &server, FILE);
    seed_uploaded_row(&bridge, &server, RENAMED);
    let other = Arc::clone(&bridge);
    let (done, renamed) = std::sync::mpsc::channel();
    bridge.seams.arm("modify:copied", move || {
        run_competing(move || {
            move_file(&other, RENAMED, "renamed.txt", None);
            done.send(ops(&other, FILE).is_empty()).unwrap();
        });
    });
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", DOCS, b"edited", "1");
    assert!(renamed.try_recv().unwrap(), "the rename was done before the save was queued");
    assert_eq!(place(&bridge, RENAMED), at("renamed.txt", None));
    let rename = ops(&bridge, RENAMED);
    assert_eq!(rename.len(), 1);
    assert_ne!(rename[0].kind, OperationKind::UploadVersion);
    let save = ops(&bridge, FILE);
    assert_eq!(save.len(), 1);
    assert_eq!(save[0].kind, OperationKind::UploadVersion);
    assert_eq!(place(&bridge, FILE), at("Docs/notes.txt", Some(DOCS)));
    drop(server.finish());
}

/// The folder a save names goes to the Trash while the bytes are copied: the save is queued in the folder the file is in.
#[test]
fn a_file_moved_while_it_is_copied_is_saved_where_it_is_now() {
    let (dir, _sync_root, server, bridge) = rule3_setup([179u8; 32]);
    let bridge = Arc::new(bridge); // Shared with the competing thread.
    seed_row_in_folder(&bridge, &server, FILE);
    let other = Arc::clone(&bridge);
    bridge.seams.arm("modify:copied", move || {
        run_competing(move || {
            other.queue_finder_delete(OTHER, None).unwrap();
        });
    });
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", OTHER, b"edited", "1");
    assert_eq!(status(&bridge, OTHER), FileStatus::Trashing);
    assert_eq!(place(&bridge, FILE), at("Docs/notes.txt", Some(DOCS)));
    let save = ops(&bridge, FILE);
    assert_eq!(save.len(), 1);
    assert_eq!(save[0].kind, OperationKind::UploadVersion);
    assert_eq!(save[0].parent_id.as_deref(), Some(DOCS));
    assert_eq!(metadata(&save[0])["parent_changed"], false);
    drop(server.finish());
}

/// The file itself is renamed and moved while the bytes of its save are copied: the save follows it, and the last folder
/// the server hears is the new one.
#[tokio::test]
async fn a_save_follows_its_file_that_was_moved_while_it_was_copied() {
    let (dir, sync_root, server, bridge) = rule3_setup([180u8; 32]);
    let bridge = Arc::new(bridge); // Shared with the competing thread.
    seed_row_in_folder(&bridge, &server, FILE);
    let other = Arc::clone(&bridge);
    bridge.seams.arm("modify:copied", move || {
        run_competing(move || {
            move_file(&other, FILE, "renamed.txt", Some(OTHER));
        });
    });
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", DOCS, b"edited", "1");
    assert_eq!(place(&bridge, FILE), at("Other/renamed.txt", Some(OTHER)));
    let save = ops(&bridge, FILE).pop().unwrap();
    assert_eq!(save.kind, OperationKind::UploadVersion);
    assert_eq!(save.parent_id.as_deref(), Some(OTHER));
    drain_upload_queue(&bridge, &sync_root).await;
    assert!(ops(&bridge, FILE).is_empty(), "both were sent");
    let patched = patched_parents(&server.finish(), FILE);
    assert_eq!(patched.into_iter().flatten().next_back(), Some(serde_json::json!(OTHER)));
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

/// There is no room for an edit, its file is moved and renamed, and the old folder deleted to make room: the move is sent
/// first, the folder follows, and the edit goes to the file's new place under its new name.
#[cfg(unix)]
#[tokio::test]
async fn a_move_goes_ahead_of_an_edit_there_is_no_room_for() {
    let (dir, sync_root, server, bridge) = rule3_setup([158u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", DOCS, b"edited", "1");
    move_file(&bridge, FILE, "renamed.txt", Some(OTHER));
    bridge.queue_finder_delete(DOCS, None).unwrap();
    let trash = ops(&bridge, DOCS).remove(0).op_id;
    let queued = ops(&bridge, FILE);
    no_room_for(&bridge, &queued[0].op_id);
    assert!(waits(&bridge, &trash), "the folder never takes the file along");
    lands(&bridge, &queued[1].op_id);
    assert!(!waits(&bridge, &trash), "the folder does not wait for space");
    bridge.db.remove_operation(&trash).unwrap();
    let edit = ops(&bridge, FILE).remove(0);
    assert_eq!(edit.parent_id.as_deref(), Some(OTHER));
    assert_eq!(edit.target_path.as_deref(), Some("renamed.txt"));
    assert_eq!(metadata(&edit)["parent_changed"], false);
    assert_eq!(metadata(&edit)["name_changed"], false);
    drain_upload_queue(&bridge, &sync_root).await;
    assert!(ops(&bridge, FILE).is_empty(), "the edit was sent");
    assert_eq!(place(&bridge, FILE), at("Other/renamed.txt", Some(OTHER)));
    assert!(patched_parents(&server.finish(), FILE).iter().all(Option::is_none));
}

/// The edit there is no room for moved its file itself: the move is sent by itself, first, and the folder it left waits
/// for that only. The edit after it that repeats the move does not bring it back.
#[cfg(unix)]
#[test]
fn the_move_of_an_edit_there_is_no_room_for_is_sent_by_itself() {
    let (dir, _sync_root, server, bridge) = rule3_setup([159u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", OTHER, b"edited", "1");
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", OTHER, b"edited again", "1");
    bridge.queue_finder_delete(DOCS, None).unwrap();
    let trash = ops(&bridge, DOCS).remove(0).op_id;
    assert!(waits(&bridge, &trash));
    assert!(ops(&bridge, FILE).iter().all(|op| op.kind == OperationKind::UploadVersion), "on their way");
    no_room_for(&bridge, &ops(&bridge, FILE)[0].op_id);
    assert!(waits(&bridge, &trash));
    let queued = ops(&bridge, FILE);
    assert_eq!(queued.len(), 3);
    assert_eq!((&queued[0].kind, queued[0].parent_id.as_deref()), (&OperationKind::MoveFile, Some(OTHER)));
    assert_eq!(metadata(&queued[0])["vacated_path"], "Docs/notes.txt");
    assert_eq!(metadata(&queued[0])["vacated_parent_id"], DOCS);
    for edit in &queued[1..] {
        assert_eq!(edit.parent_id.as_deref(), Some(OTHER));
        assert_eq!(metadata(edit)["parent_changed"], false);
    }
    assert!(waits(&bridge, &trash));
    lands(&bridge, &queued[0].op_id);
    assert!(!waits(&bridge, &trash));
    drop(server.finish());
}

/// The same move, refused: the file and its edit go to the top level, as the old folder is on its way to the Trash.
#[cfg(unix)]
#[test]
fn a_refused_move_taken_out_of_an_edit_brings_the_edit_along() {
    let (dir, _sync_root, server, bridge) = rule3_setup([160u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", OTHER, b"edited", "1");
    bridge.queue_finder_delete(DOCS, None).unwrap();
    no_room_for(&bridge, &ops(&bridge, FILE)[0].op_id);
    assert!(waits(&bridge, &ops(&bridge, DOCS)[0].op_id));
    let moved = ops(&bridge, FILE).remove(0);
    assert_eq!(moved.kind, OperationKind::MoveFile);
    assert!(bridge.db.revert_app_rename(&moved).unwrap());
    assert_eq!(place(&bridge, FILE), at("notes.txt", None));
    let queued = ops(&bridge, FILE);
    assert_eq!((queued[0].parent_id.as_deref(), queued[0].attempts), (None, 0));
    assert_eq!(queued[1].parent_id, None);
    assert!(waits(&bridge, &ops(&bridge, DOCS)[0].op_id), "it waits for the move to the top level");
    drop(server.finish());
}

/// A new file there is no room for, moved and renamed: the server has nothing to move, so the file is made in the new
/// folder later, and the old folder goes at once.
#[cfg(unix)]
#[tokio::test]
async fn a_new_file_there_is_no_room_for_is_made_in_the_folder_it_was_moved_to() {
    let (dir, sync_root, server, bridge) = rule3_setup([161u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    let id = fp_create_in(&bridge, dir.path(), DOCS, "new.txt", b"new").outcome_file_id();
    move_file(&bridge, &id, "other.txt", Some(OTHER));
    bridge.queue_finder_delete(DOCS, None).unwrap();
    let trash = ops(&bridge, DOCS).remove(0).op_id;
    let queued = ops(&bridge, &id);
    no_room_for(&bridge, &queued[0].op_id);
    assert!(waits(&bridge, &trash));
    assert!(waits(&bridge, &queued[1].op_id));
    let queued = ops(&bridge, &id);
    assert_eq!(queued[0].parent_id.as_deref(), Some(OTHER));
    assert_eq!(queued[1].kind, OperationKind::RenameFile, "only the name is left to send");
    assert_eq!(metadata(&queued[1])["vacated_path"], "Other/new.txt");
    assert!(!waits(&bridge, &trash));
    bridge.db.remove_operation(&trash).unwrap();
    drain_upload_queue(&bridge, &sync_root).await;
    assert!(ops(&bridge, &id).is_empty(), "both were sent");
    assert_eq!(place(&bridge, &id), at("Other/other.txt", Some(OTHER)));
    // The first upload names its folder once more after its bytes.
    let named = patched_parents(&server.finish(), &id);
    assert!(named.iter().flatten().all(|parent| parent == OTHER), "it was never anywhere else: {named:?}");
}

/// An edit found in the sync folder (no write id): the move goes ahead of it too, and it follows its file.
#[test]
fn a_move_goes_ahead_of_a_sync_folder_edit_there_is_no_room_for() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([162u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    let edit = PendingOperation {
        op_id: "sync-folder-edit".into(),
        kind: OperationKind::UploadVersion,
        file_id: Some(FILE.into()),
        parent_id: Some(DOCS.into()),
        target_path: Some("Docs/notes.txt".into()),
        metadata_json: Some(serde_json::json!({ "name_encrypted": "sealed" }).to_string()),
        payload_path: Some("/staged/edit".into()),
        base_version: Some(1),
        base_object_version_id: None,
        attempts: 0,
        max_attempts: 25,
        next_retry_at: 0,
        last_error: None,
        backup_source_key: None,
        created_at: 1,
        updated_at: 1,
    };
    bridge.db.enqueue_operation(&edit).unwrap();
    move_file(&bridge, FILE, "notes.txt", Some(OTHER));
    let move_op = ops(&bridge, FILE).remove(1).op_id;
    assert!(waits(&bridge, &move_op));
    no_room_for(&bridge, &edit.op_id);
    lands(&bridge, &move_op);
    assert_eq!(ops(&bridge, FILE)[0].parent_id.as_deref(), Some(OTHER));
    drop(server.finish());
}

/// A file moved into a new folder the server never gets, and the old folder deleted: the file goes to the top level, and
/// the delete waits for that only.
#[cfg(not(target_os = "windows"))]
#[test]
fn a_move_into_a_folder_that_is_never_made_does_not_hold_the_trash() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([163u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    let made = PendingOperation {
        op_id: "make-other".into(),
        kind: OperationKind::CreateFolder,
        file_id: Some(OTHER.into()),
        parent_id: None,
        target_path: Some("Other".into()),
        metadata_json: Some(serde_json::json!({ "name_encrypted": "sealed" }).to_string()),
        payload_path: None,
        base_version: None,
        base_object_version_id: None,
        attempts: 25,
        max_attempts: 25,
        next_retry_at: 0,
        last_error: None,
        backup_source_key: None,
        created_at: 1,
        updated_at: 1,
    };
    bridge.db.enqueue_operation(&made).unwrap();
    move_file(&bridge, FILE, "notes.txt", Some(OTHER));
    bridge.queue_finder_delete(DOCS, None).unwrap();
    let trash = ops(&bridge, DOCS).remove(0).op_id;
    assert!(waits(&bridge, &trash));
    assert_eq!(place(&bridge, FILE), at("notes.txt", None));
    let to_top = ops(&bridge, FILE).remove(0);
    assert_eq!((to_top.parent_id.as_deref(), to_top.attempts), (None, 0));
    lands(&bridge, &to_top.op_id);
    assert!(!waits(&bridge, &trash));
    drop(server.finish());
}

/// The new folder was deleted for good on another device before the server heard of the move: the file is back in its old
/// folder, live, and nothing is left to send. What was moved into a folder that goes back stays in there.
#[cfg(not(target_os = "windows"))]
#[test]
fn an_item_whose_new_folder_is_gone_for_good_goes_back() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([164u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    move_file(&bridge, FILE, "notes.txt", Some(THIRD));
    send(&bridge, THIRD, "Third", Some(OTHER), FinderWriteItemKind::Folder);
    bridge.db.mark_subtree_trashing(OTHER).unwrap();
    bridge.db.delete_file_subtree(OTHER).unwrap();
    assert!(bridge.db.get_file(OTHER).unwrap().is_none());
    assert_eq!(place(&bridge, THIRD), at("Third", None));
    assert_eq!(status(&bridge, THIRD), FileStatus::CloudOnly);
    assert!(ops(&bridge, THIRD).is_empty());
    assert_eq!(place(&bridge, FILE), at("Third/notes.txt", Some(THIRD)));
    assert_eq!(status(&bridge, FILE), FileStatus::CloudOnly);
    assert_eq!(ops(&bridge, FILE).len(), 1, "its own move is still to be sent");
    assert!(bridge.db.peek_resnapshot_request().unwrap().is_some());
    drop(server.finish());
}

/// The same when the server's list no longer has the new folder.
#[cfg(not(target_os = "windows"))]
#[test]
fn an_item_whose_new_folder_is_not_in_the_list_goes_back() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([165u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    move_file(&bridge, FILE, "notes.txt", Some(OTHER));
    let listed = [DOCS, THIRD, FILE].map(str::to_string).into_iter().collect();
    bridge.db.prune_absent(&listed, i64::MAX).unwrap();
    assert!(bridge.db.get_file(OTHER).unwrap().is_none());
    assert_eq!(place(&bridge, FILE), at("Docs/notes.txt", Some(DOCS)));
    assert!(ops(&bridge, FILE).is_empty());
    drop(server.finish());
}

/// A folder comes back from the Trash because its move was refused: what was in the Trash in it before stays there.
#[cfg(not(target_os = "windows"))]
#[test]
fn what_was_in_the_trash_on_its_own_stays_there() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([166u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    send(&bridge, THIRD, "Third", Some(DOCS), FinderWriteItemKind::Folder);
    bridge.db.mark_subtree_trashing(FILE).unwrap();
    send(&bridge, DOCS, "Docs", Some(OTHER), FinderWriteItemKind::Folder);
    bridge.db.mark_subtree_trashing(OTHER).unwrap();
    let op = ops(&bridge, DOCS).remove(0);
    assert!(bridge.db.revert_app_rename(&op).unwrap());
    assert_eq!(status(&bridge, DOCS), FileStatus::CloudOnly);
    assert_eq!(status(&bridge, THIRD), FileStatus::CloudOnly);
    assert_eq!(status(&bridge, FILE), FileStatus::Trashing);
    drop(server.finish());
}

/// Two moves given up, and the engine stopped before either was put back: at the start the file goes to where the server
/// has it, not to where the second one began.
#[cfg(not(target_os = "windows"))]
#[test]
fn moves_that_were_given_up_are_put_back_at_the_start() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([167u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    move_file(&bridge, FILE, "notes.txt", Some(OTHER));
    move_file(&bridge, FILE, "notes.txt", Some(THIRD));
    assert_eq!(bridge.db.put_back_given_up_renames().unwrap(), 0, "both are still to be sent");
    for op in ops(&bridge, FILE) {
        bridge.db.record_operation_attempt(&op.op_id, op.max_attempts, 0, Some("refused")).unwrap();
    }
    assert_eq!(bridge.db.put_back_given_up_renames().unwrap(), 2);
    assert_eq!(place(&bridge, FILE), at("Docs/notes.txt", Some(DOCS)));
    assert_eq!(bridge.db.put_back_given_up_renames().unwrap(), 0, "once");
    drop(server.finish());
}

/// Another device moved the file while a move made here waits: the server's list is asked for once this one is sent. The
/// place the file had, or goes to, is no such change.
#[test]
fn a_change_made_elsewhere_during_the_wait_is_asked_for_afterwards() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([168u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    move_file(&bridge, FILE, "notes.txt", Some(OTHER));
    let moved_elsewhere = || metadata(&ops(&bridge, FILE)[0])["server_moved"] == true;
    for known in [DOCS, OTHER] {
        bridge.db.note_change_elsewhere(FILE, Some("notes.txt"), Some(known)).unwrap();
    }
    assert!(!moved_elsewhere());
    bridge.db.note_change_elsewhere(FILE, Some("notes.txt"), Some(THIRD)).unwrap();
    assert!(moved_elsewhere());
    assert!(bridge.db.peek_resnapshot_request().unwrap().is_none());
    lands(&bridge, &ops(&bridge, FILE)[0].op_id);
    assert!(bridge.db.peek_resnapshot_request().unwrap().is_some());
    drop(server.finish());
}

/// `op` was saved while its file was still being written.
fn still_being_written(bridge: &EngineBridge, op: &PendingOperation) {
    let mut said = metadata(op);
    crate::state_db::settling::mark(&mut said, 1);
    let marked = PendingOperation {
        metadata_json: Some(said.to_string()),
        ..op.clone()
    };
    bridge.db.enqueue_operation(&marked).unwrap();
}

/// There is no room for the last bytes of a download, and it gets its final name: the name waits for those bytes, so no
/// other device sees half a file under it. A move goes ahead with the folder alone, past the renames too, and the old
/// folder can be deleted.
#[cfg(unix)]
#[test]
fn a_half_written_file_keeps_its_name_until_its_bytes_are_sent() {
    let (dir, _sync_root, server, bridge) = rule3_setup([170u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", DOCS, b"half", "1");
    still_being_written(&bridge, &ops(&bridge, FILE)[0]);
    move_file(&bridge, FILE, "film.txt", Some(DOCS));
    move_file(&bridge, FILE, "last.txt", Some(OTHER));
    bridge.queue_finder_delete(DOCS, None).unwrap();
    let trash = ops(&bridge, DOCS).remove(0).op_id;
    let queued = ops(&bridge, FILE);
    no_room_for(&bridge, &queued[0].op_id);
    assert!(waits(&bridge, &queued[1].op_id), "the name waits for the bytes");
    assert!(waits(&bridge, &queued[2].op_id), "the move is taken apart");
    let queued = ops(&bridge, FILE);
    let kinds: Vec<_> = queued.iter().map(|op| op.kind.clone()).collect();
    assert_eq!(
        kinds,
        [
            OperationKind::MoveFile,
            OperationKind::UploadVersion,
            OperationKind::RenameFile,
            OperationKind::RenameFile
        ]
    );
    assert_eq!(queued[0].parent_id.as_deref(), Some(OTHER));
    assert_eq!(metadata(&queued[0])["name_changed"], false, "no name is sent");
    assert_eq!(metadata(&queued[0])["vacated_path"], "Docs/notes.txt");
    assert_eq!(queued[1].parent_id.as_deref(), Some(OTHER));
    assert_eq!(metadata(&queued[2])["vacated_path"], "Other/notes.txt");
    assert_eq!(metadata(&queued[3])["vacated_path"], "Other/film.txt");
    assert!(waits(&bridge, &trash));
    lands(&bridge, &queued[0].op_id);
    assert!(!waits(&bridge, &trash), "the delete that makes room goes");
    assert!(waits(&bridge, &queued[2].op_id), "the names still wait");
    assert_eq!(place(&bridge, FILE), at("Other/last.txt", Some(OTHER)));
    drop(server.finish());
}

/// The first upload of a new file stopped, and the file was changed and moved in one go: the save that takes its place
/// makes the file in the folder it is in now.
#[cfg(unix)]
#[test]
fn a_save_that_takes_over_a_stopped_first_upload_keeps_its_own_folder() {
    let (dir, _sync_root, server, bridge) = rule3_setup([171u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    let created = fp_create_in(&bridge, dir.path(), DOCS, "new.txt", b"new");
    let id = created.outcome_file_id();
    let first = ops(&bridge, &id).remove(0);
    bridge.db.record_operation_attempt(&first.op_id, first.max_attempts, 0, Some("stopped")).unwrap();
    fp_save_moved(&bridge, dir.path(), &id, "new.txt", OTHER, b"newer", &created.token.unwrap());
    being_sent(&bridge, &ops(&bridge, &id)[1].op_id);
    let left = ops(&bridge, &id);
    assert_eq!(left.len(), 1, "the save took the first upload's place");
    assert_eq!(metadata(&left[0])["operation"], "create_file");
    assert_eq!(left[0].parent_id.as_deref(), Some(OTHER));
    assert_eq!(metadata(&left[0])["parent_changed"], false);
    drop(server.finish());
}

/// `op_id` is stopped with these words, its contents kept.
fn stops(bridge: &EngineBridge, op_id: &str) {
    let claim = being_sent(bridge, op_id);
    let reason = crate::state_db::ParkReason::StaleBase;
    assert!(bridge.db.park_claimed(op_id, &claim, reason, now_secs()).unwrap());
}

/// An edit that also moved its file stops, and the folder the file left is deleted: the move is sent by itself, before the
/// folder, and the edit stays as it stopped.
#[cfg(unix)]
#[test]
fn the_move_of_a_stopped_edit_is_sent_before_the_folder_it_left_is_deleted() {
    let (dir, _sync_root, server, bridge) = rule3_setup([172u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", OTHER, b"edited", "1");
    let edit = ops(&bridge, FILE).remove(0);
    bridge.queue_finder_delete(DOCS, None).unwrap();
    stops(&bridge, &edit.op_id);
    let stopped = ops(&bridge, FILE).remove(0);
    let trash = ops(&bridge, DOCS).remove(0).op_id;
    assert!(waits(&bridge, &trash));
    let queued = ops(&bridge, FILE);
    assert_eq!(queued.len(), 2);
    assert_eq!((&queued[0].kind, queued[0].parent_id.as_deref()), (&OperationKind::MoveFile, Some(OTHER)));
    assert_eq!(metadata(&queued[0])["vacated_parent_id"], DOCS);
    assert_eq!(queued[1].op_id, stopped.op_id);
    assert_eq!(queued[1].attempts, queued[1].max_attempts);
    assert_eq!(queued[1].last_error, stopped.last_error, "what is said about it");
    assert_eq!(queued[1].payload_path, stopped.payload_path, "and its contents");
    assert_eq!(metadata(&queued[1])["parent_changed"], false);
    assert!(waits(&bridge, &trash), "the move is still to be sent");
    assert_eq!(ops(&bridge, FILE).len(), 2, "taken out once");
    lands(&bridge, &queued[0].op_id);
    assert!(!waits(&bridge, &trash));
    assert_eq!(place(&bridge, FILE), at("Other/notes.txt", Some(OTHER)));
    drop(server.finish());
}

/// The same, and the server refuses that move, also to the top level: the delete does not wait for ever.
#[cfg(unix)]
#[test]
fn a_refused_move_of_a_stopped_edit_does_not_hold_the_trash() {
    let (dir, _sync_root, server, bridge) = rule3_setup([173u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", OTHER, b"edited", "1");
    bridge.queue_finder_delete(DOCS, None).unwrap();
    stops(&bridge, &ops(&bridge, FILE)[0].op_id);
    let trash = ops(&bridge, DOCS).remove(0).op_id;
    assert!(waits(&bridge, &trash));
    assert!(bridge.db.revert_app_rename(&ops(&bridge, FILE)[0]).unwrap());
    assert_eq!(place(&bridge, FILE), at("notes.txt", None));
    assert_eq!(ops(&bridge, FILE)[1].parent_id, None, "the edit goes along");
    assert!(waits(&bridge, &trash), "first to the top level");
    bridge.db.revert_app_rename(&ops(&bridge, FILE)[0]).unwrap();
    assert!(!waits(&bridge, &trash));
    drop(server.finish());
}

/// Two edits in a row each moved the file, and both stop: the server has the file in the first folder, and the delete of
/// that one waits for the move out of it.
#[cfg(unix)]
#[test]
fn a_second_edit_that_moved_the_file_on_leaves_from_where_the_server_has_it() {
    let (dir, _sync_root, server, bridge) = rule3_setup([175u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    let first = fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", OTHER, b"edited", "1");
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", THIRD, b"edited again", &first.token.unwrap());
    bridge.queue_finder_delete(DOCS, None).unwrap();
    let edits = ops(&bridge, FILE);
    assert_eq!(metadata(&edits[1])["vacated_parent_id"], OTHER);
    stops(&bridge, &edits[0].op_id);
    stops(&bridge, &edits[1].op_id);
    let left = ops(&bridge, FILE);
    assert_eq!(left.len(), 1, "the second took the first one's place");
    assert_eq!(metadata(&left[0])["parent_changed"], true);
    assert_eq!(metadata(&left[0])["vacated_parent_id"], DOCS);
    let trash = ops(&bridge, DOCS).remove(0).op_id;
    assert!(waits(&bridge, &trash));
    let moved = ops(&bridge, FILE).remove(0);
    assert_eq!((&moved.kind, moved.parent_id.as_deref()), (&OperationKind::MoveFile, Some(THIRD)));
    assert_eq!(metadata(&moved)["vacated_parent_id"], DOCS);
    lands(&bridge, &moved.op_id);
    assert!(!waits(&bridge, &trash));
    drop(server.finish());
}

/// The same when the server has the first edit's move, and its upload is gone (a restart, a give-up): the file is in the
/// second folder there, and the delete of that one waits for the move out of it.
#[cfg(unix)]
#[test]
fn a_second_edit_leaves_from_the_folder_the_first_one_already_reached() {
    let (dir, _sync_root, server, bridge) = rule3_setup([177u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    let first = fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", OTHER, b"edited", "1");
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", THIRD, b"edited again", &first.token.unwrap());
    bridge.queue_finder_delete(OTHER, None).unwrap();
    let edits = ops(&bridge, FILE);
    bridge.db.set_upload_resume_metadata_applied(&edits[0].op_id).unwrap();
    bridge.db.clear_upload_resume(&edits[0].op_id).unwrap();
    stops(&bridge, &edits[0].op_id);
    stops(&bridge, &edits[1].op_id);
    let left = ops(&bridge, FILE);
    assert_eq!(left.len(), 1, "the second took the first one's place");
    assert_eq!(metadata(&left[0])["vacated_parent_id"], OTHER);
    let trash = ops(&bridge, OTHER).remove(0).op_id;
    assert!(waits(&bridge, &trash));
    let moved = ops(&bridge, FILE).remove(0);
    assert_eq!((&moved.kind, moved.parent_id.as_deref()), (&OperationKind::MoveFile, Some(THIRD)));
    lands(&bridge, &moved.op_id);
    assert!(!waits(&bridge, &trash));
    drop(server.finish());
}

/// An edit moved the file, and the folder it went to is deleted for good on another device: the file goes to the top
/// level, and the edit still says which folder the server has it in.
#[cfg(unix)]
#[test]
fn an_edit_whose_new_folder_is_gone_still_leaves_from_the_first_one() {
    let (dir, _sync_root, server, bridge) = rule3_setup([176u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", OTHER, b"edited", "1");
    bridge.db.delete_file_subtree(OTHER).unwrap();
    assert_eq!(place(&bridge, FILE), at("notes.txt", None));
    let edit = ops(&bridge, FILE).remove(0);
    assert_eq!(edit.parent_id, None);
    assert_eq!(metadata(&edit)["vacated_parent_id"], DOCS);
    drop(server.finish());
}

/// The same folder deleted in the Files window, which does not go through the queue: refused until the move was sent.
#[cfg(unix)]
#[test]
fn a_delete_outside_the_queue_waits_for_the_move_of_a_stopped_edit() {
    let (dir, _sync_root, server, bridge) = rule3_setup([177u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", OTHER, b"edited", "1");
    assert!(!bridge.db.has_stopped_move_out_of(DOCS).unwrap(), "it is still to be sent");
    stops(&bridge, &ops(&bridge, FILE)[0].op_id);
    assert!(!bridge.db.has_stopped_move_out_of(OTHER).unwrap());
    assert!(bridge.db.has_stopped_move_out_of(DOCS).unwrap());
    assert!(bridge.db.send_stopped_moves_out_of(DOCS).unwrap());
    let queued = ops(&bridge, FILE);
    assert_eq!((&queued[0].kind, queued[0].parent_id.as_deref()), (&OperationKind::MoveFile, Some(OTHER)));
    assert!(bridge.db.has_unsent_move_out_of(DOCS).unwrap(), "refused while the move is on its way");
    lands(&bridge, &queued[0].op_id);
    assert!(!bridge.db.has_unsent_move_out_of(DOCS).unwrap());
    assert!(!bridge.db.has_stopped_move_out_of(DOCS).unwrap());
    drop(server.finish());
}

/// The file was moved on after the edit that stopped: the delete waits for that move, which says where the file goes.
#[cfg(unix)]
#[test]
fn a_later_move_of_a_file_with_a_stopped_edit_goes_first() {
    let (dir, _sync_root, server, bridge) = rule3_setup([174u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", OTHER, b"edited", "1");
    stops(&bridge, &ops(&bridge, FILE)[0].op_id);
    move_file(&bridge, FILE, "notes.txt", Some(THIRD));
    bridge.queue_finder_delete(DOCS, None).unwrap();
    let trash = ops(&bridge, DOCS).remove(0).op_id;
    assert!(waits(&bridge, &trash));
    let queued = ops(&bridge, FILE);
    assert_eq!(queued.len(), 2);
    lands(&bridge, &queued[1].op_id);
    assert!(!waits(&bridge, &trash));
    assert_eq!(ops(&bridge, FILE)[0].parent_id.as_deref(), Some(THIRD));
    drop(server.finish());
}

/// A move in Finder that is refused: the answer for an item in the Trash.
fn refused_in_the_trash(bridge: &EngineBridge, name: &str, parent: Option<&str>) -> bool {
    let error = bridge
        .queue_file_provider_modify(FinderWriteTarget {
            file_id: Some(FILE.into()),
            parent_id: parent.map(str::to_string),
            filename: name.into(),
            rel_path: None,
            kind: FinderWriteItemKind::File,
            contents_path: None,
            content_type: None,
            base_version_identifier: Some("1".into()),
        })
        .unwrap_err();
    engine_cause::<ItemInTrash>(&error).is_some()
}

/// A folder deleted in Finder before the server heard of it: what is in it, also in a folder below, is in the Trash with
/// it at once, Finder is told once, and nothing is moved out of there.
#[test]
fn what_is_in_a_deleted_folder_is_not_moved_out_of_the_trash() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([169u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    send(&bridge, DOCS, "Docs", Some(OTHER), FinderWriteItemKind::Folder);
    let port = Arc::new(crate::file_provider_port::FinderCopiesPort::default());
    crate::file_provider_port::with_port(port.clone(), || bridge.queue_finder_delete(OTHER, None).unwrap());
    assert_eq!(port.signals(), 1);
    for id in [OTHER, DOCS, FILE] {
        assert_eq!(status(&bridge, id), FileStatus::Trashing, "{id}");
    }
    // It comes back with its folder, never by itself: Finder is told where it is.
    for parent in [Some(THIRD), None] {
        let answer = bridge
            .queue_file_provider_modify(FinderWriteTarget {
                file_id: Some(FILE.into()),
                parent_id: parent.map(str::to_string),
                filename: "notes.txt".into(),
                rel_path: None,
                kind: FinderWriteItemKind::File,
                contents_path: None,
                content_type: None,
                base_version_identifier: Some("1".into()),
            })
            .unwrap();
        assert!(matches!(&answer.outcome, FinderWriteOutcome::Queued { op_id, .. } if op_id == "unchanged"), "{answer:?}");
    }
    assert!(ops(&bridge, FILE).is_empty());
    assert_eq!(place(&bridge, FILE), at("Other/Docs/notes.txt", Some(DOCS)));
    drop(server.finish());
}

/// The same for an item whose own row is still live in there: an earlier version marked only the folder.
#[test]
fn a_live_row_below_a_deleted_folder_is_not_moved_either() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([170u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    send(&bridge, DOCS, "Docs", Some(OTHER), FinderWriteItemKind::Folder);
    bridge.db.set_status(OTHER, FileStatus::Trashing).unwrap();
    assert!(refused_in_the_trash(&bridge, "notes.txt", Some(THIRD)));
    assert!(refused_in_the_trash(&bridge, "renamed.txt", Some(DOCS)));
    assert!(ops(&bridge, FILE).is_empty());
    assert_eq!(place(&bridge, FILE), at("Other/Docs/notes.txt", Some(DOCS)));
    drop(server.finish());
}

/// The delete of a folder is taken back: what went with it is live again and can be moved, what was in the Trash on its
/// own stays there.
#[test]
fn a_folder_taken_back_leaves_what_was_in_the_trash_on_its_own() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([171u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    send(&bridge, THIRD, "Third", Some(DOCS), FinderWriteItemKind::Folder);
    bridge.db.mark_subtree_trashing(FILE).unwrap();
    bridge.queue_finder_delete(DOCS, None).unwrap();
    assert_eq!(status(&bridge, THIRD), FileStatus::Trashing);
    assert!(bridge.db.undo_unsent_trash(DOCS, &std::collections::HashSet::new()).unwrap());
    assert_ne!(status(&bridge, DOCS), FileStatus::Trashing);
    assert_ne!(status(&bridge, THIRD), FileStatus::Trashing);
    assert_eq!(status(&bridge, FILE), FileStatus::Trashing);
    send(&bridge, THIRD, "Third", Some(OTHER), FinderWriteItemKind::Folder);
    assert_eq!(place(&bridge, THIRD), at("Other/Third", Some(OTHER)));
    drop(server.finish());
}
