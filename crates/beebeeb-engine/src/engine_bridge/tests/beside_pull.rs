//! drive-parallel-small-uploads: the changes other devices make are applied while this PC still sends. What must hold:
//! nothing with an unsent change is overwritten, moved or trashed by it, and no change is lost or applied out of order.

use super::fixture_lanes::*;
use super::*;

/// One pull beside a step, as the runner makes it. The items it changed.
async fn pull(rig: &Rig) -> Vec<String> {
    match rig.bridge.ask_ops_beside().await.unwrap() {
        Some(page) => rig.bridge.apply_ops_beside(&rig.root, &page).await.unwrap(),
        None => Vec::new(),
    }
}

fn path(rig: &Rig, item: &str) -> Option<String> {
    rig.db().get_file(item).unwrap().map(|row| row.path)
}

fn version(rig: &Rig, item: &str) -> i64 {
    rig.db().get_file_contract_state(item).unwrap().unwrap().current_version
}

/// Another device trashes, or deletes for good, a folder a file is going up into. The file, its row and its change stay
/// until the server has it; the folder's change is applied by the pull after that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_trashed_elsewhere_keeps_the_file_that_is_going_up_into_it() {
    for op_type in ["file_trash", "file_delete"] {
        let (folder, sub, file) = (id(10), id(11), id(1));
        let rig = Rig::start(|account| {
            account.add_item(&id(10), None, "F", true, 0);
            account.add_item(&id(11), Some(&id(10)), "Sub", true, 0);
            account.add_file_with_content(&id(1), Some(&id(11)), "a.txt", b"one");
            account.add_file_with_content(&id(2), None, "other.txt", b"one");
        })
        .await;
        rig.gate.hold("complete ");
        let save = rig.save(&file, b"the unsent change");
        // Also one that is only queued into the folder, with no row here yet.
        let created = rig.create(&id(3), Some(&sub), b"new");
        let step = rig.step();
        until("the files are going up", || rig.gate.count("complete ") == 2).await;
        rig.account.log_change(op_type, serde_json::json!({ "id": folder }));
        rig.account.push_newer_version(&id(2), b"two").unwrap();
        let changed = pull(&rig).await;
        assert_eq!(changed.iter().filter(|item| **item != id(2)).count(), 0, "{op_type}: {changed:?}");
        assert_eq!(version(&rig, &id(2)), 2, "{op_type}: the change after it is applied");
        assert!(rig.queued(&save).is_some() && rig.queued(&created).is_some(), "{op_type}: the change was dropped");
        assert_eq!(rig.status(&file), Some(FileStatus::Uploading), "{op_type}");
        assert_eq!(rig.status(&folder), Some(FileStatus::CloudOnly), "{op_type}");
        rig.gate.release("complete ");
        assert_eq!(step.await.unwrap().unwrap().completed_op_ids.len(), 2);
        sync_tick_outcome(&rig.bridge, &rig.root).await.unwrap();
        let gone = |item: &str| !matches!(rig.status(item), Some(status) if status != FileStatus::Trashing);
        assert!(gone(&folder) && gone(&file), "{op_type}: the folder's change was lost");
    }
}

/// Another device renames a file that is going up, then changes others. The others are here at once, in order and once
/// each; the rename is applied when the upload is done, by the tick or by the next pull beside.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_to_a_file_going_up_waits_and_the_ones_after_it_do_not() {
    let (busy, other) = (id(1), id(2));
    let rig = Rig::start(|account| {
        account.add_file_with_content(&id(1), None, "busy.txt", b"one");
        account.add_file_with_content(&id(2), None, "other.txt", b"one");
    })
    .await;
    let cursor = rig.db().get_sync_cursor().unwrap().unwrap();
    rig.gate.hold("complete ");
    rig.save(&busy, b"two");
    let step = rig.step();
    until("it is going up", || rig.gate.count("complete ") == 1).await;
    let rename = |item: &str, name: &str| {
        rig.account.log_change(
            "file_rename",
            serde_json::json!({ "id": item, "new_name_encrypted": rig.account.encrypted_name(item, name) }),
        )
    };
    let first = rename(&busy, "renamed elsewhere.txt");
    rename(&other, "first.txt");
    rename(&busy, "renamed twice.txt");
    let last = rename(&other, "second.txt");
    assert_eq!(pull(&rig).await, [other.clone(), other.clone()]);
    assert_eq!(path(&rig, &other).as_deref(), Some("second.txt"));
    assert_eq!(path(&rig, &busy).as_deref(), Some("busy.txt"), "it is still going up under its own name");
    assert!(rig.db().get_sync_cursor().unwrap().unwrap() < first, "the cursor passed a change that was not applied");
    assert!(rig.db().get_sync_cursor().unwrap().unwrap() >= cursor);
    // This PC renames the other file meanwhile: a pull that applied the page again would take that back.
    let mut row = rig.db().get_file(&other).unwrap().unwrap();
    row.path = "renamed here.txt".into();
    rig.db().upsert_file(&row).unwrap();
    assert!(pull(&rig).await.is_empty(), "applied a second time");
    assert_eq!(path(&rig, &other).as_deref(), Some("renamed here.txt"));
    rig.gate.release("complete ");
    step.await.unwrap().unwrap();
    sync_tick_outcome(&rig.bridge, &rig.root).await.unwrap();
    // The upload's own echo follows the renames in the log and carries the name the server has now.
    assert!(rig.db().get_sync_cursor().unwrap().unwrap() > last);
    assert_eq!(version(&rig, &busy), 2);
    assert_eq!(path(&rig, &other).as_deref(), Some("renamed here.txt"));
}

/// The app is closed while a change is left out: the next start applies the page again from the cursor on disk and
/// comes to the same end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_applied_again_after_a_restart_comes_to_the_same_end() {
    let rig = Rig::start(|account| {
        account.add_item(&id(10), None, "F", true, 0);
        for n in 1..5 {
            account.add_file_with_content(&id(n), None, &format!("{n}.txt"), b"one");
        }
    })
    .await;
    rig.save(&id(1), b"unsent");
    let name = |item: &str, name: &str| rig.account.encrypted_name(item, name);
    let log = |op_type, payload| rig.account.log_change(op_type, payload);
    log("file_rename", serde_json::json!({ "id": id(1), "new_name_encrypted": name(&id(1), "later.txt") }));
    log("file_rename", serde_json::json!({ "id": id(2), "new_name_encrypted": name(&id(2), "a.txt") }));
    rig.account.push_newer_version(&id(3), b"two").unwrap();
    log("file_move", serde_json::json!({ "id": id(2), "new_parent_id": id(10) }));
    rig.account.push_newer_version(&id(3), b"three").unwrap();
    log("file_rename", serde_json::json!({ "id": id(2), "new_name_encrypted": name(&id(2), "b.txt") }));
    log("file_trash", serde_json::json!({ "id": id(4) }));
    let listed = |rig: &Rig| -> Vec<(Option<String>, i64, Option<FileStatus>)> {
        (2..5).map(|n| (path(rig, &id(n)), version(rig, &id(n)), rig.status(&id(n)))).collect()
    };
    pull(&rig).await;
    let before = listed(&rig);
    assert_eq!(before[0].0.as_deref(), Some("F/b.txt"));
    assert_eq!(before[1].1, 3);
    assert_eq!(before[2].2, Some(FileStatus::Trashing));
    // The restart: what was applied past the cursor is forgotten.
    rig.bridge.applied_ahead.forget_all();
    pull(&rig).await;
    assert_eq!(listed(&rig), before);
}

/// The log's echo of this PC's own second version, read before its third landed and applied after it, does not take the
/// row back to the second: the next save would go up on a base the server refuses. The same in the tick's own pull.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_version_in_the_log_never_lowers_the_version_here() {
    let file = id(1);
    let rig = Rig::start(|account| account.add_file_with_content(&id(1), None, "a.txt", b"one")).await;
    rig.save(&file, b"two");
    rig.step().await.unwrap().unwrap();
    let page = rig.bridge.ask_ops_beside().await.unwrap().expect("the echo of the second version");
    rig.save(&file, b"the third");
    rig.step().await.unwrap().unwrap();
    assert_eq!(version(&rig, &file), 3);
    rig.bridge.apply_ops_beside(&rig.root, &page).await.unwrap();
    let row = rig.db().get_file(&file).unwrap().unwrap();
    assert_eq!((version(&rig, &file), row.size_bytes, row.status), (3, 9, FileStatus::Local));
    // The tick, with the cursor before the echo again.
    rig.db().set_sync_cursor(1).unwrap();
    rig.bridge.applied_ahead.forget_all();
    sync_tick_outcome(&rig.bridge, &rig.root).await.unwrap();
    assert_eq!(version(&rig, &file), 3);
}

/// A whole listing asked for meanwhile (a file restored elsewhere) is the tick's: it does not stop the pulls beside.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_asked_for_listing_does_not_stop_the_pulls_beside_a_step() {
    let rig = Rig::start(|account| account.add_file_with_content(&id(1), None, "a.txt", b"one")).await;
    rig.account.log_change("file_restore", serde_json::json!({ "id": id(9) }));
    pull(&rig).await;
    rig.account.push_newer_version(&id(1), b"two").unwrap();
    let listings = rig.gate.count("GET /api/v1/sync/snapshot");
    pull(&rig).await;
    assert_eq!(version(&rig, &id(1)), 2);
    assert_eq!(rig.gate.count("GET /api/v1/sync/snapshot"), listings, "a pull beside never lists the whole tree");
}

/// This PC's own uploads come back in the log: they are taken in, and are not a change made elsewhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_echo_of_an_upload_from_here_is_no_change() {
    let rig = Rig::start(|account| account.add_file_with_content(&id(1), None, "a.txt", b"one")).await;
    rig.save(&id(1), b"two");
    rig.step().await.unwrap().unwrap();
    let before = rig.db().get_sync_cursor().unwrap();
    assert_eq!(pull(&rig).await, Vec::<String>::new());
    assert!(rig.db().get_sync_cursor().unwrap() > before, "taken in");
}
