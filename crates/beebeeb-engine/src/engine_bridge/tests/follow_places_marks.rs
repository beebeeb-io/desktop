//! W22 (a): moving an online-only item's entry ends with it in sync only when nothing of it waits to be sent.

use super::*;

const FILE: &str = "a2200000-0000-4000-8000-000000000001";
const FOLDER: &str = "a2200000-0000-4000-8000-000000000002";

fn upload_of(file_id: &str) -> PendingOperation {
    PendingOperation {
        op_id: "op-upload".into(),
        kind: OperationKind::UploadVersion,
        file_id: Some(file_id.into()),
        parent_id: None,
        target_path: Some("notes.txt".into()),
        metadata_json: Some("{}".into()),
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
    }
}

fn rename_of(file_id: &str) -> PendingOperation {
    PendingOperation {
        op_id: "op-rename".into(),
        kind: OperationKind::RenameFile,
        file_id: Some(file_id.into()),
        parent_id: None,
        target_path: Some("renamed.txt".into()),
        metadata_json: Some(serde_json::json!({ "local_rename": true }).to_string()),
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
    }
}

#[test]
fn an_online_only_file_is_marked_in_sync_after_a_move_only_when_nothing_of_it_waits() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([220u8; 32]);
    let db = bridge.db();
    seed_bridge_row(&bridge, FILE, "notes.txt", None, FileStatus::CloudOnly, 0);
    let none = std::collections::HashSet::new();
    let empty = crate::follow_places::RenamesWaiting::new(db, none);
    assert!(
        crate::follow_places::mark_in_sync_after_move(db, FILE, &empty),
        "an online-only file with nothing waiting is marked in sync"
    );

    // Online-only only: a local file, a folder, and an unknown id are not marked.
    db.set_status(FILE, FileStatus::Local).unwrap();
    assert!(!crate::follow_places::mark_in_sync_after_move(db, FILE, &empty));
    db.set_status(FILE, FileStatus::CloudOnly).unwrap();
    seed_folder_row(&bridge, FOLDER, "Docs");
    assert!(!crate::follow_places::mark_in_sync_after_move(db, FOLDER, &empty));
    assert!(!crate::follow_places::mark_in_sync_after_move(db, "no-such-id", &empty));

    // A sync-folder upload of it still waits to be sent.
    db.enqueue_operation(&upload_of(FILE)).unwrap();
    assert!(
        !crate::follow_places::mark_in_sync_after_move(db, FILE, &empty),
        "an upload that waits holds the mark"
    );
    db.remove_operation("op-upload").unwrap();

    // A local rename of it still waits to be sent.
    db.enqueue_operation(&rename_of(FILE)).unwrap();
    assert!(
        !crate::follow_places::mark_in_sync_after_move(db, FILE, &empty),
        "a rename that waits holds the mark"
    );
    db.remove_operation("op-rename").unwrap();

    // Its rename is being sent right now.
    let waiting = crate::follow_places::RenamesWaiting::new(db, std::collections::HashSet::from([FILE.to_string()]));
    assert!(!crate::follow_places::mark_in_sync_after_move(db, FILE, &waiting));
    assert!(crate::follow_places::mark_in_sync_after_move(db, FILE, &empty));
    drop(server.finish());
}
