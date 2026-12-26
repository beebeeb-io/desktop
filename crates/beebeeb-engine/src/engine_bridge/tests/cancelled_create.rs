//! 0.9.5: a new file that is deleted before the account has it stays deleted, on a Mac as well: its delete never passes
//! its first upload, and one there is no room for leaves the queue.

use super::*;
use crate::state_db::{ClaimOutcome, WAITS_FOR_ITEM_KEY};

const SHARED: &str = "5a0d6f0e-2c1b-4c55-9d55-0c6a7f3b1e01";
const NEW: &str = "5a0d6f0e-2c1b-4c55-9d55-0c6a7f3b1e02";

fn queued(bridge: &EngineBridge, id: &str) -> Vec<PendingOperation> {
    bridge.db.list_operations_for_file(id).unwrap()
}

/// The delete of `id`, for good, just queued.
fn deleted(bridge: &EngineBridge, id: &str) -> PendingOperation {
    bridge.queue_finder_delete_for_good(id, None).unwrap();
    let trash = queued(bridge, id).pop().expect("the delete is queued");
    assert_eq!(trash.kind, OperationKind::TrashFile);
    trash
}

fn waits(bridge: &EngineBridge, op: &PendingOperation) -> bool {
    matches!(bridge.db.claim_operation(&op.op_id, now_secs()).unwrap(), ClaimOutcome::Wait)
}

/// Deleted before its first upload began: the delete waits for that, and nothing is thrown away.
#[test]
fn the_delete_of_a_new_file_waits_for_its_first_upload() {
    let (dir, _sync_root, server, bridge) = rule3_setup([201u8; 32]);
    let id = fp_create(&bridge, dir.path(), "new.txt", b"new").outcome_file_id();
    let trash = deleted(&bridge, &id);
    assert!(waits(&bridge, &trash));
    let left = queued(&bridge, &id);
    assert_eq!(left.len(), 2, "the upload and the delete both stay");
    assert_eq!(std::fs::read(left[0].payload_path.as_deref().unwrap()).unwrap(), b"new", "with its bytes");
    drop(server.finish());
}

/// The account is full: the new file was refused, and is deleted. Both changes leave the queue with the row and the kept
/// copy, Finder is told, and nothing is sent once there is room.
#[tokio::test]
async fn a_new_file_there_is_no_room_for_stays_deleted() {
    for at in [Refused::Init, Refused::Complete] {
        let (dir, sync_root, server, bridge) = rule3_setup([202u8; 32]);
        let id = fp_create(&bridge, dir.path(), "new.txt", b"new").outcome_file_id();
        refuse(&server, at, &id, ("413 Payload Too Large", json!({ "error": "quota_exceeded" })));
        bridge.process_due_operations(&sync_root, now_secs()).await.unwrap();
        let create = queued(&bridge, &id).remove(0);
        assert_eq!(create.last_error.as_deref(), Some(crate::state_db::WAITS_FOR_SPACE), "{at:?}");
        deleted(&bridge, &id);
        let outcome = bridge.process_due_operations(&sync_root, now_secs()).await.unwrap();
        assert!(outcome.invalidated_item_ids.contains(&id), "{at:?}: {outcome:?}");
        assert!(queued(&bridge, &id).is_empty(), "{at:?}: nothing waits");
        assert!(bridge.db.get_file(&id).unwrap().is_none(), "{at:?}: the row is gone");
        assert!(!Path::new(create.payload_path.as_deref().unwrap()).exists(), "{at:?}: and the kept copy");
        stop_refusing(&server, &id);
        let inits = server.state.lock().unwrap().inits.len();
        bridge.process_due_operations(&sync_root, now_secs() + 100_000).await.unwrap();
        assert_eq!(server.finish().inits.len(), inits, "{at:?}: it is not sent again");
    }
}

/// A Mac: moved to the Trash the refused file keeps its only copy, however often the system asks. It can be put back, and it
/// goes once the person deletes it for good from there.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_refused_new_file_in_the_trash_keeps_its_bytes_until_it_is_deleted_for_good() {
    let (dir, sync_root, server, bridge) = rule3_setup([205u8; 32]);
    let id = fp_create(&bridge, dir.path(), "new.txt", b"new").outcome_file_id();
    refuse(&server, Refused::Init, &id, ("413 Payload Too Large", json!({ "error": "quota_exceeded" })));
    bridge.process_due_operations(&sync_root, now_secs()).await.unwrap();
    let staged = queued(&bridge, &id).remove(0).payload_path.unwrap();
    for _ in 0..2 {
        bridge.queue_finder_delete(&id, None).unwrap();
        bridge.process_due_operations(&sync_root, now_secs()).await.unwrap();
        assert_eq!(queued(&bridge, &id).len(), 2, "the upload and one delete");
        assert_eq!(std::fs::read(&staged).unwrap(), b"new");
        assert_eq!(bridge.db.transfer_backlog(now_secs() + 100_000).unwrap().upload_files, 0);
        assert!(!bridge.db.upload_waiting(now_secs() + 100_000).unwrap());
        assert_eq!(bridge.db.refused_in_trash_counts().unwrap(), (1, 0));
    }
    assert!(bridge.db.undo_unsent_trash(&id, &HashSet::new()).unwrap(), "it can be put back");
    assert_ne!(bridge.db.get_file(&id).unwrap().unwrap().status, FileStatus::Trashing);
    bridge.queue_finder_delete(&id, None).unwrap();
    bridge.queue_finder_delete_for_good(&id, None).unwrap();
    let outcome = bridge.process_due_operations(&sync_root, now_secs()).await.unwrap();
    assert!(outcome.dropped, "{outcome:?}");
    assert!(queued(&bridge, &id).is_empty() && bridge.db.get_file(&id).unwrap().is_none());
    assert!(!Path::new(&staged).exists());
    drop(server.finish());
}

/// A Mac: once there is room, the refused file that is in the Trash is not sent: it waits there with its copy, and is no
/// problem in the list. Put back, it is sent.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_refused_new_file_in_the_trash_is_not_sent_once_there_is_room() {
    let (dir, sync_root, server, bridge) = rule3_setup([206u8; 32]);
    let now = now_secs();
    let id = fp_create(&bridge, dir.path(), "new.txt", b"new").outcome_file_id();
    refuse(&server, Refused::Init, &id, ("413 Payload Too Large", json!({ "error": "quota_exceeded" })));
    bridge.process_due_operations(&sync_root, now).await.unwrap();
    let create = queued(&bridge, &id).remove(0);
    let staged = create.payload_path.clone().unwrap();
    bridge.queue_finder_delete(&id, None).unwrap();
    stop_refusing(&server, &id);
    let inits = server.state.lock().unwrap().inits.len();
    bridge.process_due_operations(&sync_root, now + 100_000).await.unwrap();
    assert_eq!(server.state.lock().unwrap().inits.len(), inits, "it is not sent from the Trash");
    assert_eq!(queued(&bridge, &id).len(), 2, "the upload and the delete both stay");
    assert_eq!(std::fs::read(&staged).unwrap(), b"new", "with the only copy");
    let listed = |bridge: &EngineBridge| {
        let page = bridge.db.unsent_changes(0, 10, now).unwrap();
        page.items.into_iter().find(|item| item.id == create.op_id).expect("the upload is listed")
    };
    let item = listed(&bridge);
    assert!(item.in_trash && !item.retryable, "{item:?}");
    assert_eq!(bridge.db.retry_unsent_change(&create.op_id, now).unwrap(), crate::state_db::RetryOutcome::Held);
    assert!(bridge.db.undo_unsent_trash(&id, &HashSet::new()).unwrap(), "it is put back");
    assert_eq!(bridge.db.refused_in_trash_counts().unwrap(), (0, 0));
    assert!(!listed(&bridge).in_trash);
    bridge.process_due_operations(&sync_root, now + 200_000).await.unwrap();
    assert!(queued(&bridge, &id).is_empty(), "sent");
    assert_eq!(server.finish().inits.len(), inits + 1, "once");
}

/// The account has the file already, only its landing here is still to come: the delete waits and is sent after it.
#[tokio::test]
async fn a_new_file_the_account_has_is_never_dropped() {
    let (dir, sync_root, server, bridge) = rule3_setup([203u8; 32]);
    let id = fp_create(&bridge, dir.path(), "new.txt", b"new").outcome_file_id();
    refuse(&server, Refused::Complete, &id, ("413 Payload Too Large", json!({ "error": "quota_exceeded" })));
    bridge.process_due_operations(&sync_root, now_secs()).await.unwrap();
    bridge.db.set_completed_for_test(&queued(&bridge, &id)[0].op_id, 1);
    let trash = deleted(&bridge, &id);
    assert!(waits(&bridge, &trash));
    assert_eq!(queued(&bridge, &id).len(), 2, "both stay");
    assert!(bridge.db.get_file(&id).unwrap().is_some());
    drop(server.finish());
}

/// The delete of a file somebody else shared, while the new file at its place waits for its key: it was never sent, so it
/// uses up no try and can still be taken back.
#[tokio::test]
async fn a_shared_delete_that_waits_for_its_replacement_uses_up_no_try() {
    let (_dir, sync_root, server, bridge) = rule3_setup([204u8; 32]);
    let place = "Shared with me/Team/notes.txt";
    seed_bridge_row(&bridge, SHARED, place, None, FileStatus::Local, 1);
    let mut contract = bridge.db.get_file_contract_state(SHARED).unwrap().unwrap();
    contract.namespace = Namespace::SharedWithMe;
    contract.shared_root_id = Some(SHARED.into());
    contract.share_id = Some("invite-1".into());
    contract.permission_bits = PERMISSION_READ | PERMISSION_WRITE;
    bridge.db.set_file_contract_state(&contract).unwrap();
    let trash = deleted(&bridge, SHARED);
    seed_bridge_row(&bridge, NEW, place, None, FileStatus::Uploading, 1);
    let now = now_secs();
    let create = PendingOperation {
        op_id: "create-of-new".into(),
        kind: OperationKind::UploadVersion,
        file_id: Some(NEW.into()),
        target_path: Some(place.into()),
        metadata_json: Some(json!({ "operation": "create_file" }).to_string()),
        ..trash.clone()
    };
    bridge.db.enqueue_operation(&create).unwrap();
    bridge
        .db
        .record_operation_attempt(&create.op_id, 0, now + 100_000, Some(WAITS_FOR_ITEM_KEY))
        .unwrap();
    bridge.process_due_operations(&sync_root, now).await.unwrap();
    let trash = bridge.db.get_operation(&trash.op_id).unwrap().expect("still queued");
    assert_eq!((trash.attempts, trash.last_error.as_deref()), (0, Some(WAITS_FOR_ITEM_KEY)));
    assert!(trash.next_retry_at > now);
    drop(server.finish());
}
