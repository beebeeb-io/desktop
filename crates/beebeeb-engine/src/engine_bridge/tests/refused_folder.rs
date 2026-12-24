//! 0.9.5: a file moved in Finder into a new folder the account refuses waits there as long as the folder does. Only a Mac
//! sends such a move at all: elsewhere it is not due until its folder is made (`DUE_PARENT_GATE_SQL`).

use super::fixture_lanes::*;
use super::*;
use crate::state_db::WAITS_FOR_ACCOUNT;
use crate::test_api::Reply;

/// Longer than a move that uses up its tries lives.
const PASSES: i64 = 40;
const BETWEEN: i64 = 10_000;

/// The file `id(1)` moved into the folder `id(2)`, whose create the account refused until long after [`PASSES`]. The
/// server answers 400 for a move into it until it is made. Returns the rig and the time the folder is asked for again.
async fn moved_into_a_refused_folder() -> (Rig, i64) {
    let rig = Rig::start(|account| account.add_file_with_content(&id(1), None, "s.txt", b"one")).await;
    let mut made = false;
    rig.gate.refuse(move |what| {
        if what == format!("folder {}", id(2)) {
            made = true;
            return Some(Reply::json(200, serde_json::json!({ "id": id(2) })));
        }
        (what == format!("patch {}", id(1))).then(|| {
            if made {
                Reply::json(200, serde_json::json!({ "id": id(1) }))
            } else {
                Reply::error(400, "bad_request")
            }
        })
    });
    // A folder the server never listed.
    seed_folder_row(&rig.bridge, &id(2), "New");
    let mut folder = rig.db().get_file(&id(2)).unwrap().unwrap();
    folder.remote_updated_at = 0;
    rig.db().upsert_file(&folder).unwrap();
    let create = rig.create_folder(&id(2), None);
    let again = now_secs() + (PASSES + 1) * BETWEEN;
    rig.db().record_operation_attempt(&create, 1, again, Some(WAITS_FOR_ACCOUNT)).unwrap();
    rig.bridge
        .queue_file_provider_modify(FinderWriteTarget {
            file_id: Some(id(1)),
            parent_id: Some(id(2)),
            filename: "s.txt".into(),
            rel_path: None,
            kind: FinderWriteItemKind::File,
            contents_path: None,
            content_type: None,
            base_version_identifier: Some("1".into()),
        })
        .unwrap();
    (rig, again)
}

async fn hours_pass(rig: &Rig) {
    let now = now_secs();
    for pass in 0..PASSES {
        rig.bridge.process_due_operations(&rig.root, now + pass * BETWEEN).await.unwrap();
    }
}

/// The move is never given up and the file stays in the new folder, with the server's answer as the reason; once the
/// folder is made, both are sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_move_into_a_folder_the_account_refuses_waits_for_it() {
    let (rig, again) = moved_into_a_refused_folder().await;
    hours_pass(&rig).await;
    let asked = rig.gate.count(&format!("patch {}", id(1)));
    let waiting = rig.db().list_operations_for_file(&id(1)).unwrap().remove(0);
    assert!(asked as i64 > waiting.max_attempts, "asked {asked} times");
    assert!(waiting.attempts < waiting.max_attempts, "no try is used up");
    assert!(waiting.last_error.as_deref().is_some_and(|why| why.contains("400")), "{:?}", waiting.last_error);
    let place = |rig: &Rig| rig.db().get_file(&id(1)).unwrap().map(|row| (row.path, row.parent_id));
    assert_eq!(place(&rig), Some(("New/s.txt".into(), Some(id(2)))));
    for pass in 0..2 {
        rig.bridge.process_due_operations(&rig.root, again + pass * BETWEEN).await.unwrap();
    }
    assert!(rig.db().list_operations_for_file(&id(1)).unwrap().is_empty(), "the move was sent");
    assert!(rig.db().list_operations_for_file(&id(2)).unwrap().is_empty(), "after its folder");
    assert_eq!(place(&rig), Some(("New/s.txt".into(), Some(id(2)))));
}

/// Deleted while it waits: the delete does not wait for the folder too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delete_does_not_wait_for_a_folder_the_account_refuses() {
    let (rig, _) = moved_into_a_refused_folder().await;
    rig.bridge.queue_finder_delete(&id(1), None).unwrap();
    hours_pass(&rig).await;
    assert_eq!(rig.gate.count(&format!("trash {}", id(1))), 1, "the account has the delete");
}
