//! 0.9.5: an item put back from Finder's Trash is live at once, the account is asked to restore it before anything else
//! is sent of it, and what was deleted on its own stays in the Trash.

use super::*;
use crate::state_db::{ClaimOutcome, FpChangeKind};

const FILE: &str = "0a930000-0000-4000-8000-000000000001";
/// The folders `seed_row_in_folder` makes: the file is in `Docs`.
const DOCS: &str = "14d2a297-b916-52d6-959d-7cc821b7a978";
const OTHER: &str = "4d64314e-c797-53d6-b683-0acfb4adc54a";
const THIRD: &str = "5879c118-ab77-5965-882b-ea6a03545476";
const TRASH: &str = "NSFileProviderTrashContainerItemIdentifier";

fn put(bridge: &EngineBridge, id: &str, name: &str, parent: Option<&str>, kind: FinderWriteItemKind) {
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
        .unwrap();
}

/// The item was deleted in Finder and the account has it in its Trash.
fn deleted_and_sent(bridge: &EngineBridge, id: &str) {
    bridge.queue_finder_delete(id, None).unwrap();
    for op in ops(bridge, id) {
        bridge.db.remove_operation(&op.op_id).unwrap();
    }
}

fn ops(bridge: &EngineBridge, id: &str) -> Vec<PendingOperation> {
    bridge.db.list_operations_for_file(id).unwrap()
}

fn kinds(bridge: &EngineBridge, id: &str) -> Vec<OperationKind> {
    ops(bridge, id).into_iter().map(|op| op.kind).collect()
}

fn in_trash(bridge: &EngineBridge, id: &str) -> bool {
    bridge.db.get_file(id).unwrap().unwrap().status == FileStatus::Trashing
}

fn waits(bridge: &EngineBridge, op_id: &str) -> bool {
    matches!(
        bridge.db.claim_operation(op_id, now_secs()).unwrap(),
        ClaimOutcome::Wait
    )
}

#[test]
fn a_file_put_back_in_another_folder_is_restored_first_and_then_moved() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([181u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    deleted_and_sent(&bridge, FILE);
    put(&bridge, FILE, "notes.txt", Some(OTHER), FinderWriteItemKind::File);
    let row = bridge.db.get_file(FILE).unwrap().unwrap();
    assert_ne!(row.status, FileStatus::Trashing);
    assert_eq!((row.path.as_str(), row.parent_id.as_deref()), ("Other/notes.txt", Some(OTHER)));
    assert_eq!(kinds(&bridge, FILE), [OperationKind::RestoreFile, OperationKind::MoveFile]);
    let queued = ops(&bridge, FILE);
    assert!(waits(&bridge, &queued[1].op_id), "the account still has it in its Trash");
    assert!(!waits(&bridge, &queued[0].op_id));
    bridge.db.remove_operation(&queued[0].op_id).unwrap();
    assert!(!waits(&bridge, &queued[1].op_id));
    let (changes, _) = bridge.db.list_file_changes(None).unwrap().unwrap();
    assert!(
        changes.iter().any(|change| change.file_id == FILE
            && change.kind == FpChangeKind::Reparented
            && change.old_parent_id.as_deref() == Some(TRASH)),
        "Finder hears that it left the Trash"
    );
    drop(server.finish());
}

#[test]
fn a_file_put_back_where_it_was_is_only_restored() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([182u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    deleted_and_sent(&bridge, FILE);
    put(&bridge, FILE, "notes.txt", Some(DOCS), FinderWriteItemKind::File);
    assert!(!in_trash(&bridge, FILE));
    assert_eq!(kinds(&bridge, FILE), [OperationKind::RestoreFile]);
    drop(server.finish());
}

#[test]
fn a_delete_that_was_not_sent_is_taken_back_and_nothing_is_asked() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([183u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    bridge.queue_finder_delete(FILE, None).unwrap();
    put(&bridge, FILE, "notes.txt", Some(DOCS), FinderWriteItemKind::File);
    assert!(!in_trash(&bridge, FILE));
    assert!(kinds(&bridge, FILE).is_empty());
    drop(server.finish());
}

#[test]
fn a_folder_that_takes_no_items_leaves_the_file_in_the_trash() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([184u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    deleted_and_sent(&bridge, FILE);
    deleted_and_sent(&bridge, THIRD);
    put(&bridge, FILE, "notes.txt", Some(THIRD), FinderWriteItemKind::File);
    assert!(in_trash(&bridge, FILE));
    assert!(kinds(&bridge, FILE).is_empty());
    drop(server.finish());
}

/// The folder's delete was made here, so what was in the Trash before it is known.
#[test]
fn what_was_deleted_on_its_own_stays_in_the_trash_when_its_folder_is_put_back() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([185u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    put(&bridge, THIRD, "Third", Some(DOCS), FinderWriteItemKind::Folder);
    deleted_and_sent(&bridge, FILE);
    deleted_and_sent(&bridge, DOCS);
    put(&bridge, DOCS, "Docs", None, FinderWriteItemKind::Folder);
    assert!(!in_trash(&bridge, DOCS) && !in_trash(&bridge, THIRD));
    assert!(in_trash(&bridge, FILE));
    drop(server.finish());
}

/// The folder was deleted on another device: the account's Trash says what stays.
#[test]
fn what_the_account_still_has_in_its_trash_goes_back_there() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([186u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    bridge.db.mark_subtree_trashing(DOCS).unwrap();
    put(&bridge, DOCS, "Docs", None, FinderWriteItemKind::Folder);
    assert!(!in_trash(&bridge, DOCS) && !in_trash(&bridge, FILE));
    let metadata = operation_metadata(&ops(&bridge, DOCS)[0]).unwrap();
    assert_eq!(metadata[crate::state_db::ASK_WHAT_STAYS_KEY], true);
    let still = HashSet::from([FILE.to_string(), OTHER.to_string()]);
    assert_eq!(bridge.db.mark_still_trashed(DOCS, &still).unwrap(), [FILE]);
    assert!(in_trash(&bridge, FILE));
    assert!(!in_trash(&bridge, OTHER), "not in the folder");
    drop(server.finish());
}

/// A file moved out of a folder that was put back: the account has it in its Trash until the folder is restored.
#[test]
fn a_move_out_of_a_folder_that_was_put_back_waits_for_that_folder() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([187u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    deleted_and_sent(&bridge, DOCS);
    put(&bridge, DOCS, "Docs", None, FinderWriteItemKind::Folder);
    put(&bridge, FILE, "notes.txt", Some(OTHER), FinderWriteItemKind::File);
    let moved = ops(&bridge, FILE).remove(0);
    assert!(waits(&bridge, &moved.op_id));
    bridge.db.remove_operation(&ops(&bridge, DOCS)[0].op_id).unwrap();
    assert!(!waits(&bridge, &moved.op_id));
    drop(server.finish());
}

/// A stop while the delete was being sent: the account may have it, so putting the file back asks for its restore.
#[test]
fn a_delete_that_was_being_sent_at_a_stop_is_restored_in_the_account() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([188u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    bridge.queue_finder_delete(FILE, None).unwrap();
    assert!(!waits(&bridge, &ops(&bridge, FILE)[0].op_id));
    bridge.db.engine_start_repair().unwrap();
    put(&bridge, FILE, "notes.txt", Some(DOCS), FinderWriteItemKind::File);
    assert_eq!(kinds(&bridge, FILE), [OperationKind::RestoreFile]);
    drop(server.finish());
}

/// The folder a put-back item left is moved into that item before the restore is sent: the restore waits for nothing.
#[test]
fn a_restore_never_waits_for_itself() {
    let (_dir, _sync_root, server, bridge) = rule3_setup([189u8; 32]);
    seed_row_in_folder(&bridge, &server, FILE);
    put(&bridge, THIRD, "Third", Some(DOCS), FinderWriteItemKind::Folder);
    deleted_and_sent(&bridge, THIRD);
    put(&bridge, THIRD, "Third", Some(OTHER), FinderWriteItemKind::Folder);
    put(&bridge, DOCS, "Docs", Some(THIRD), FinderWriteItemKind::Folder);
    let restore = ops(&bridge, THIRD).remove(0);
    assert_eq!(restore.kind, OperationKind::RestoreFile);
    assert!(!waits(&bridge, &restore.op_id));
    drop(server.finish());
}
