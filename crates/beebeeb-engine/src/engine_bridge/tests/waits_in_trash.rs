//! 0.9.5: what is made in Finder in a folder that is in the Trash stops with that reason, and goes on once the folder is
//! live again.

use super::*;

const OLD: &str = "00000000-0000-4000-8000-0000000d0001";
const SUB: &str = "00000000-0000-4000-8000-0000000e0003";
const FILE: &str = "00000000-0000-4000-8000-0000000e0002";

/// A new file from Finder, in a folder that went to the Trash on another device and in a new folder below that
/// one. Neither is sent, and both say why; once the folder is restored both go up.
#[tokio::test]
async fn a_new_file_from_finder_waits_for_its_folder_to_leave_the_trash() {
    let (dir, sync_root, server, bridge) = rule3_setup([206u8; 32]);
    seed_folder_row(&bridge, OLD, "Reports");
    let direct = fp_create_in(&bridge, dir.path(), OLD, "a.txt", b"one").outcome_file_id();
    bridge.db.mark_subtree_trashing(OLD).unwrap();
    // Made after the delete: its own row is live.
    seed_folder_row(&bridge, SUB, "Reports/Q1");
    let mut below = bridge.db.get_file_contract_state(SUB).unwrap().unwrap();
    below.parent_id = Some(OLD.into());
    bridge.db.set_file_contract_state(&below).unwrap();
    let nested = fp_create_in(&bridge, dir.path(), SUB, "b.txt", b"two").outcome_file_id();
    let queued = |id: &str| bridge.db.list_operations_for_file(id).unwrap();

    for _ in 0..2 {
        bridge.process_due_operations(&sync_root, now_secs()).await.unwrap();
        for id in [&direct, &nested] {
            let op = queued(id).remove(0);
            assert_eq!((op.attempts, op.last_error.as_deref()), (op.max_attempts, Some("parent_trashed")));
            assert!(Path::new(op.payload_path.as_deref().unwrap()).exists(), "its bytes are kept");
        }
    }
    assert!(server.state.lock().unwrap().inits.is_empty(), "nothing was sent");
    assert_eq!(bridge.db.get_file(&nested).unwrap().unwrap().status, FileStatus::Error);

    bridge.db.untrash_subtree(OLD).unwrap();
    drain_upload_queue(&bridge, &sync_root).await;
    for id in [&direct, &nested] {
        assert!(queued(id).is_empty(), "it was sent");
        assert_eq!(bridge.db.get_file(id).unwrap().unwrap().status, FileStatus::Local);
    }
    assert_eq!(server.finish().inits.len(), 2);
}

/// A save that takes its file into a folder that went to the Trash is still sent: the server's refusal of the move is
/// what puts the file back. The same save without a move stops.
#[tokio::test]
async fn a_save_stops_in_a_trashed_folder_but_not_when_it_brings_its_file_there() {
    for moves in [true, false] {
        let (dir, _sync_root, server, bridge) = rule3_setup([207u8; 32]);
        seed_uploaded_row(&bridge, &server, FILE);
        seed_folder_row(&bridge, OLD, "Reports");
        let from = if moves { None } else { Some(OLD.to_string()) };
        let mut row = bridge.db.get_file_contract_state(FILE).unwrap().unwrap();
        row.parent_id = from;
        bridge.db.set_file_contract_state(&row).unwrap();
        fp_save_moved(&bridge, dir.path(), FILE, "notes.txt", OLD, b"edited", "1");
        bridge.db.mark_subtree_trashing(OLD).unwrap();
        let save = bridge.db.list_operations_for_file(FILE).unwrap().remove(0);
        let ClaimOutcome::Claimed(claimed) = bridge.db.claim_operation(&save.op_id, now_secs()).unwrap() else {
            panic!("the save is due");
        };
        assert_eq!(bridge.stops_under_trashed(&claimed).unwrap(), !moves, "it moves its file: {moves}");
        drop(server.finish());
    }
}

/// The folder is deleted for good: what stopped for it goes up at the top level, live here as in the account.
#[tokio::test]
async fn a_new_file_goes_up_once_its_trashed_folder_is_deleted_for_good() {
    let (dir, sync_root, server, bridge) = rule3_setup([208u8; 32]);
    seed_folder_row(&bridge, OLD, "Reports");
    let id = fp_create_in(&bridge, dir.path(), OLD, "a.txt", b"one").outcome_file_id();
    bridge.db.mark_subtree_trashing(OLD).unwrap();
    bridge.process_due_operations(&sync_root, now_secs()).await.unwrap();
    bridge.db.delete_file_subtree(OLD).unwrap();
    let row = bridge.db.get_file(&id).unwrap().unwrap();
    assert_eq!((row.path.as_str(), row.parent_id, row.status), ("a.txt", None, FileStatus::Uploading));
    drain_upload_queue(&bridge, &sync_root).await;
    assert!(bridge.db.list_operations_for_file(&id).unwrap().is_empty(), "it was sent");
    assert_eq!(server.finish().inits.len(), 1);
}

/// A new folder that stopped for its trashed folder is no dead row for a list that comes right after the restore.
#[test]
fn a_new_folder_that_waited_for_its_folder_survives_the_next_list() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([209u8; 32]);
    seed_folder_row(&bridge, OLD, "Reports");
    seed_folder_row(&bridge, SUB, "Reports/Q1");
    let mut below = bridge.db.get_file(SUB).unwrap().unwrap();
    below.parent_id = Some(OLD.into());
    below.remote_updated_at = 0;
    bridge.db.upsert_file(&below).unwrap();
    let create = PendingOperation {
        op_id: "create-of-sub".into(),
        kind: OperationKind::CreateFolder,
        file_id: Some(SUB.into()),
        parent_id: Some(OLD.into()),
        target_path: None,
        metadata_json: None,
        payload_path: None,
        base_version: None,
        base_object_version_id: None,
        attempts: 0,
        max_attempts: 25,
        next_retry_at: 0,
        last_error: None,
        backup_source_key: None,
        created_at: 0,
        updated_at: 0,
    };
    bridge.db.enqueue_operation(&create).unwrap();
    bridge
        .db
        .record_operation_attempt(&create.op_id, 25, 0, Some(crate::state_db::STOPPED_PARENT_TRASHED))
        .unwrap();
    let listed = HashSet::from([OLD.to_string()]);
    crate::drive_v2::model::drop_absent_rows(&bridge.db, &listed, now_secs() + 1).unwrap();
    assert!(bridge.db.get_file(SUB).unwrap().is_some());
    assert_eq!(bridge.db.list_operations_for_file(SUB).unwrap().len(), 1);
    drop(server.finish());
}
