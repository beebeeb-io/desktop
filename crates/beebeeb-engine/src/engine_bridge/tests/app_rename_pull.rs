//! Fix-all 2, item 17: a rename or move the Files window made on a Mac holds against what the server still says.
//!
//! The window shows the new name at once (the row is moved in the transaction that queues the op). A pull that began
//! before the server had the op, or a list or an op the server wrote before it, carries the OLD name or parent: it
//! must not write it back into the local index (the window re-reads that index, and Finder is told from it), for a
//! file or a FOLDER, and a folder's descendants stay under it. The rule compares with the op still queued or on its
//! way (kept until it completes), never with a clock. A refusal for good puts the old place back.
//!
//! Owns: the hold on a folder row and on a Mac, and the revert of a refused rename.
//! Must not: change what a Windows rename holds (the same hold, files only there: a Windows folder rename queues no
//! `local_rename` op).
//! Tests: this whole file.

use super::*;

const KEY: [u8; 32] = [97u8; 32];
const FOLDER: &str = "a1700000-0000-4000-8000-000000000001";
const CHILD: &str = "a1700000-0000-4000-8000-000000000002";
const OTHER: &str = "a1700000-0000-4000-8000-000000000003";
const TOP: &str = "a1700000-0000-4000-8000-000000000004";

/// The server's list: the folder under `folder_name` with a file in it, a second folder and a file at the top.
fn list(folder_name: &str, updated_at: i64) -> crate::api_client::SyncSnapshot {
    serde_json::from_value(serde_json::json!({
        "seq_id": 7,
        "nodes": [
            snap_node(&KEY, FOLDER, folder_name, None, true, updated_at),
            snap_node(&KEY, CHILD, "notes.txt", Some(FOLDER), false, updated_at),
            snap_node(&KEY, OTHER, "Other", None, true, updated_at),
            snap_node(&KEY, TOP, "top.txt", None, false, updated_at),
        ],
    }))
    .unwrap()
}

fn pull(bridge: &EngineBridge, dir: &tempfile::TempDir, snapshot: &crate::api_client::SyncSnapshot) {
    apply_snapshot(bridge, dir.path(), snapshot, 1_000, 1_000, &mut Vec::new()).unwrap();
}

fn target(file_id: &str, parent: Option<&str>, name: &str, kind: FinderWriteItemKind) -> FinderWriteTarget {
    FinderWriteTarget {
        file_id: Some(file_id.into()),
        parent_id: parent.map(str::to_string),
        filename: name.into(),
        rel_path: None,
        kind,
        contents_path: None,
        content_type: None,
        base_version_identifier: None,
    }
}

fn path(bridge: &EngineBridge, id: &str) -> String {
    bridge.db().get_file(id).unwrap().unwrap().path
}

fn parent(bridge: &EngineBridge, id: &str) -> Option<String> {
    bridge.db().get_file(id).unwrap().unwrap().parent_id
}

fn seeded(dir: &tempfile::TempDir, base_url: &str) -> EngineBridge {
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), base_url.into(), KEY);
    pull(&bridge, dir, &list("Docs", 100));
    assert_eq!(path(&bridge, FOLDER), "Docs");
    assert_eq!(path(&bridge, CHILD), "Docs/notes.txt");
    bridge
}

/// The Files window renames the folder `Docs` to `Renamed`, as the engine queues it.
fn folder_renamed(dir: &tempfile::TempDir, base_url: &str) -> EngineBridge {
    let bridge = seeded(dir, base_url);
    bridge
        .queue_app_rename(
            target(FOLDER, None, "Renamed", FinderWriteItemKind::Folder),
            "Docs",
            "Renamed",
        )
        .unwrap();
    assert_eq!(
        path(&bridge, FOLDER),
        "Renamed",
        "the window shows the new name at once"
    );
    assert_eq!(path(&bridge, CHILD), "Renamed/notes.txt", "and what is under it");
    bridge
}

/// The brief's order: the rename, a stale pull (the old name, with times that are not older), then the pull that
/// confirms it. The new name stays through every one, and the folder's file stays under it.
#[test]
fn a_pull_that_still_lists_the_old_name_does_not_flip_an_app_renamed_folder_back() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = folder_renamed(&dir, "http://127.0.0.1:9");
    for updated in [100, 300] {
        pull(&bridge, &dir, &list("Docs", updated));
        assert_eq!(
            path(&bridge, FOLDER),
            "Renamed",
            "a list from before the rename ({updated})"
        );
        assert_eq!(
            path(&bridge, CHILD),
            "Renamed/notes.txt",
            "its file stays under it ({updated})"
        );
        assert_eq!(parent(&bridge, CHILD).as_deref(), Some(FOLDER));
    }
    // The list that has the rename: nothing changes.
    pull(&bridge, &dir, &list("Renamed", 400));
    assert_eq!(path(&bridge, FOLDER), "Renamed", "the confirming list");
    assert_eq!(path(&bridge, CHILD), "Renamed/notes.txt");
    assert_eq!(path(&bridge, OTHER), "Other", "a row nobody renamed is read as ever");
}

/// An op of the server's log that names the old name, applied late (an older op in the page before ours), is
/// held out as a list is; so is the rebase of the folder's descendants it would start.
#[test]
fn a_late_rename_op_of_the_old_name_does_not_flip_an_app_renamed_folder_back() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = folder_renamed(&dir, "http://127.0.0.1:9");
    let old = crate::api_client::SyncOp {
        seq_id: 8,
        op_type: "folder_rename".into(),
        payload: serde_json::json!({ "id": FOLDER, "new_name_encrypted": enc_name(&KEY, FOLDER, "Docs") }),
    };
    apply_sync_op(&bridge, dir.path(), &old, 1_001, &mut Vec::new()).unwrap();
    assert_eq!(path(&bridge, FOLDER), "Renamed");
    assert_eq!(path(&bridge, CHILD), "Renamed/notes.txt");
    // And the op that is ours, echoed: the same name, nothing moves.
    let ours = crate::api_client::SyncOp {
        seq_id: 9,
        op_type: "folder_rename".into(),
        payload: serde_json::json!({ "id": FOLDER, "new_name_encrypted": enc_name(&KEY, FOLDER, "Renamed") }),
    };
    apply_sync_op(&bridge, dir.path(), &ours, 1_002, &mut Vec::new()).unwrap();
    assert_eq!(path(&bridge, FOLDER), "Renamed");
    assert_eq!(path(&bridge, CHILD), "Renamed/notes.txt");
}

/// A move: the parent stays the one the window chose, and the path with it, folder and descendants alike.
#[test]
fn a_pull_that_still_lists_the_old_parent_does_not_move_an_app_moved_folder_back() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = seeded(&dir, "http://127.0.0.1:9");
    bridge
        .queue_app_rename(
            target(FOLDER, Some(OTHER), "Docs", FinderWriteItemKind::Folder),
            "Docs",
            "Other/Docs",
        )
        .unwrap();
    assert_eq!(path(&bridge, FOLDER), "Other/Docs");
    assert_eq!(parent(&bridge, FOLDER).as_deref(), Some(OTHER));
    pull(&bridge, &dir, &list("Docs", 300));
    assert_eq!(path(&bridge, FOLDER), "Other/Docs", "still where the window put it");
    assert_eq!(
        parent(&bridge, FOLDER).as_deref(),
        Some(OTHER),
        "under the folder it was moved into"
    );
    assert_eq!(path(&bridge, CHILD), "Other/Docs/notes.txt", "with its file");
    // The move op of the old place, applied late.
    let old = crate::api_client::SyncOp {
        seq_id: 8,
        op_type: "folder_move".into(),
        payload: serde_json::json!({ "id": FOLDER, "new_parent_id": serde_json::Value::Null }),
    };
    apply_sync_op(&bridge, dir.path(), &old, 1_001, &mut Vec::new()).unwrap();
    assert_eq!(path(&bridge, FOLDER), "Other/Docs");
    assert_eq!(parent(&bridge, FOLDER).as_deref(), Some(OTHER));
    assert_eq!(path(&bridge, CHILD), "Other/Docs/notes.txt");
}

/// A file keeps its place as a folder does (the hold held files before; a Mac's early read of it did not).
#[test]
fn a_pull_that_still_lists_the_old_name_does_not_flip_an_app_renamed_file_back() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = seeded(&dir, "http://127.0.0.1:9");
    bridge
        .queue_app_rename(
            target(TOP, None, "renamed.txt", FinderWriteItemKind::File),
            "top.txt",
            "renamed.txt",
        )
        .unwrap();
    pull(&bridge, &dir, &list("Docs", 300));
    assert_eq!(path(&bridge, TOP), "renamed.txt");
    assert_eq!(parent(&bridge, TOP), None);
}

/// A rename that does not hold names no pending op: once the op is gone (sent, or dropped) the server's row is the word.
#[test]
fn without_a_queued_rename_the_server_still_decides_the_name() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = seeded(&dir, "http://127.0.0.1:9");
    pull(&bridge, &dir, &list("Renamed elsewhere", 300));
    assert_eq!(
        path(&bridge, FOLDER),
        "Renamed elsewhere",
        "another device's rename arrives"
    );
    assert_eq!(path(&bridge, CHILD), "Renamed elsewhere/notes.txt");
}

/// The server refuses the rename for good (403): the old name comes back, with the file under it, and the pull that
/// still lists the old name agrees. The op stays in the queue, paused, for the words the window already has for a
/// change that was not sent. A pull after that is the server's again: nothing holds the folder any more.
#[tokio::test]
async fn a_refused_app_rename_puts_the_old_name_back_and_lets_go_of_the_folder() {
    let dir = tempfile::tempdir().unwrap();
    let server = SyncMockServer::start(vec![(
        "403 Forbidden".into(),
        serde_json::json!({ "error": "forbidden" }),
    )]);
    let bridge = folder_renamed(&dir, &server.base_url);
    // Held against the stale list while the op waits.
    pull(&bridge, &dir, &list("Docs", 300));
    assert_eq!(path(&bridge, FOLDER), "Renamed");

    let outcome = bridge.process_due_operations(dir.path(), now_secs()).await.unwrap();
    assert_eq!(outcome.paused_op_ids.len(), 1, "the refusal paused the op: {outcome:?}");
    assert_eq!(path(&bridge, FOLDER), "Docs", "the old name is back");
    assert_eq!(path(&bridge, CHILD), "Docs/notes.txt", "with its file");
    assert!(
        outcome.invalidated_item_ids.iter().any(|id| id == FOLDER),
        "Finder is told the folder changed back"
    );
    assert!(
        bridge.db().list_due_operations(i64::MAX / 2).unwrap().is_empty(),
        "nothing is sent again by itself"
    );
    // Nothing holds the folder now: another device's rename is read as any.
    pull(&bridge, &dir, &list("Renamed elsewhere", 500));
    assert_eq!(path(&bridge, FOLDER), "Renamed elsewhere");
    assert_eq!(path(&bridge, CHILD), "Renamed elsewhere/notes.txt");
    drop(server.finish());
}

/// The same refusal of a MOVE puts the item back under the folder it came from.
#[tokio::test]
async fn a_refused_app_move_puts_the_item_back_in_its_folder() {
    let dir = tempfile::tempdir().unwrap();
    let server = SyncMockServer::start(vec![(
        "403 Forbidden".into(),
        serde_json::json!({ "error": "forbidden" }),
    )]);
    let bridge = seeded(&dir, &server.base_url);
    bridge
        .queue_app_rename(
            target(CHILD, Some(OTHER), "notes.txt", FinderWriteItemKind::File),
            "Docs/notes.txt",
            "Other/notes.txt",
        )
        .unwrap();
    assert_eq!(parent(&bridge, CHILD).as_deref(), Some(OTHER));
    bridge.process_due_operations(dir.path(), now_secs()).await.unwrap();
    assert_eq!(path(&bridge, CHILD), "Docs/notes.txt");
    assert_eq!(parent(&bridge, CHILD).as_deref(), Some(FOLDER));
    drop(server.finish());
}

/// Descendants are put back in the form they are stored in ("/Docs/b.txt" and "Docs/a.txt"), and "Docs2" is not
/// under "Docs".
#[test]
fn reverting_a_refused_folder_rename_follows_each_stored_form() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), "http://127.0.0.1:9".into(), KEY);
    let (folder, a, b, c) = (
        "a1700000-0000-4000-8000-0000000000c1",
        "a1700000-0000-4000-8000-0000000000c2",
        "a1700000-0000-4000-8000-0000000000c3",
        "a1700000-0000-4000-8000-0000000000c4",
    );
    seed_folder_row(&bridge, folder, "/Docs");
    seed_bridge_row(&bridge, a, "Docs/a.txt", Some(folder), FileStatus::Local, 0);
    seed_bridge_row(&bridge, b, "/Docs/b.txt", Some(folder), FileStatus::Local, 0);
    seed_bridge_row(&bridge, c, "Docs2/c.txt", None, FileStatus::Local, 0);
    bridge
        .queue_app_rename(
            target(folder, None, "Renamed", FinderWriteItemKind::Folder),
            "/Docs",
            "/Renamed",
        )
        .unwrap();
    assert_eq!(path(&bridge, b), "/Renamed/b.txt");
    let op = bridge
        .db()
        .list_due_operations(i64::MAX / 2)
        .unwrap()
        .into_iter()
        .find(|op| op.file_id.as_deref() == Some(folder))
        .expect("the queued op");
    assert!(bridge.db().revert_app_rename(&op).unwrap(), "put back");
    assert_eq!(path(&bridge, folder), "/Docs");
    assert_eq!(path(&bridge, a), "Docs/a.txt");
    assert_eq!(path(&bridge, b), "/Docs/b.txt");
    assert_eq!(path(&bridge, c), "Docs2/c.txt");
    assert!(
        !bridge.db().has_queued_local_rename(folder).unwrap(),
        "the op no longer holds the row"
    );
}

/// A rename the person made AFTER the refused one is theirs: the revert of the earlier op leaves it.
#[test]
fn the_revert_of_an_earlier_rename_leaves_a_later_one_alone() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = seeded(&dir, "http://127.0.0.1:9");
    bridge
        .queue_app_rename(
            target(FOLDER, None, "Second", FinderWriteItemKind::Folder),
            "Docs",
            "Second",
        )
        .unwrap();
    let first = bridge
        .db()
        .list_due_operations(i64::MAX / 2)
        .unwrap()
        .into_iter()
        .find(|op| op.file_id.as_deref() == Some(FOLDER))
        .expect("the first op");
    bridge
        .queue_app_rename(
            target(FOLDER, None, "Third", FinderWriteItemKind::Folder),
            "Second",
            "Third",
        )
        .unwrap();
    assert!(
        !bridge.db().revert_app_rename(&first).unwrap(),
        "the row is no longer where the first op put it"
    );
    assert_eq!(path(&bridge, FOLDER), "Third");
    assert_eq!(path(&bridge, CHILD), "Third/notes.txt");
}

// ── Fix-all 2, item 12: a move made on another device reaches Finder through the same two folders ──────────────────

/// The server's `file_move` of `TOP` (held at the top) into `OTHER`, applied by the pull: Finder, which holds the top,
/// must be told the item left it even when `OTHER` is a folder it never listed, as it is for the window's own move.
#[test]
fn a_move_made_on_another_device_names_the_top_it_left() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = seeded(&dir, "http://127.0.0.1:9");
    let tip = bridge.db().fp_change_tip().unwrap();
    let moved = crate::api_client::SyncOp {
        seq_id: 8,
        op_type: "file_move".into(),
        payload: serde_json::json!({ "id": TOP, "new_parent_id": OTHER }),
    };
    apply_sync_op(&bridge, dir.path(), &moved, 1_001, &mut Vec::new()).unwrap();
    assert_eq!(parent(&bridge, TOP).as_deref(), Some(OTHER), "the pull moved it");
    assert_eq!(
        bridge.db().fp_signal_parents(&[TOP.to_string()], tip).unwrap(),
        vec![Some(OTHER.to_string()), Some(crate::state_db::FP_LOG_TOP.to_string())],
        "where it is and the top it left"
    );
}

/// A row a pull brings for the first time, into a folder, names only that folder: nothing came from the top.
#[test]
fn a_new_row_a_pull_brings_names_only_its_folder() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = seeded(&dir, "http://127.0.0.1:9");
    assert_eq!(
        bridge.db().fp_signal_parents(&[CHILD.to_string()], 0).unwrap(),
        vec![Some(FOLDER.to_string())]
    );
}

/// 2026-12-22: a name Windows allows no file to have (a quotation mark from a Mac or the web) has nothing on a Windows
/// disk to rename. The Files window queues the rename there too: the row takes the new name at once, for a file, and
/// for a folder with what is under it, and one rename each is on its way.
#[test]
fn a_file_and_a_folder_with_a_name_windows_refuses_are_renamed_through_the_queue() {
    use crate::drive_v2::case_place::windows_allows;
    use crate::file_ops::{queued, resolve};
    let dir = tempfile::tempdir().unwrap();
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), "http://127.0.0.1:9".into(), KEY);
    let snapshot = serde_json::from_value(serde_json::json!({
        "seq_id": 7,
        "nodes": [
            snap_node(&KEY, FOLDER, "The \"best\" of", None, true, 100),
            snap_node(&KEY, CHILD, "notes.txt", Some(FOLDER), false, 100),
            snap_node(&KEY, TOP, "say \"hi\".txt", None, false, 100),
        ],
    }))
    .unwrap();
    pull(&bridge, &dir, &snapshot);
    for id in [FOLDER, CHILD, TOP] {
        assert!(!windows_allows(&path(&bridge, id)), "{id}");
    }

    let row = |id: &str| resolve(bridge.db(), id).unwrap();
    queued::rename(&bridge, &row(TOP), "say hi.txt").unwrap();
    queued::rename(&bridge, &row(FOLDER), "The best of").unwrap();

    assert_eq!(path(&bridge, TOP), "say hi.txt");
    assert_eq!(path(&bridge, FOLDER), "The best of");
    assert_eq!(path(&bridge, CHILD), "The best of/notes.txt");
    for id in [TOP, FOLDER] {
        assert!(bridge.db().has_queued_local_rename(id).unwrap(), "{id}");
    }
    // The new name follows the same rules.
    assert!(queued::rename(&bridge, &row(TOP), "still \"wrong\".txt").is_err());
}

// ── A refused rename made in the app is put back on Windows too, and one made in Explorer never is ──────────────────

const REFUSED: &str = "say \"hi\".txt";

/// The list as the server has it: `TOP` under a name Windows allows no file to have.
fn refused_name_list(updated_at: i64) -> crate::api_client::SyncSnapshot {
    serde_json::from_value(serde_json::json!({
        "seq_id": 7,
        "nodes": [snap_node(&KEY, TOP, REFUSED, None, false, updated_at)],
    }))
    .unwrap()
}

/// The Files window renames that item, through the queue as it does on Windows.
fn renamed_in_the_app(dir: &tempfile::TempDir, base_url: &str) -> EngineBridge {
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), base_url.into(), KEY);
    pull(&bridge, dir, &refused_name_list(100));
    let row = crate::file_ops::resolve(bridge.db(), TOP).unwrap();
    crate::file_ops::queued::rename(&bridge, &row, "say hi.txt").unwrap();
    assert_eq!(path(&bridge, TOP), "say hi.txt");
    bridge
}

/// The person renames the file at the row's place in Explorer: the op the watcher queues.
fn renamed_in_explorer(bridge: &EngineBridge, name: &str) {
    bridge
        .queue_local_rename(target(TOP, None, name, FinderWriteItemKind::File), name)
        .unwrap();
}

fn refusing(status: &str) -> SyncMockServer {
    SyncMockServer::start(vec![(status.into(), serde_json::json!({ "error": "no" }))])
}

/// 403 pauses the op and any other final 4xx is retried by the queue: both are an answer for good, and the name every
/// other device shows comes back at the first one.
#[tokio::test]
async fn a_rename_made_in_the_app_that_is_refused_for_good_is_put_back() {
    for status in ["403 Forbidden", "404 Not Found", "422 Unprocessable Entity"] {
        let dir = tempfile::tempdir().unwrap();
        let server = refusing(status);
        let bridge = renamed_in_the_app(&dir, &server.base_url);
        let outcome = bridge.process_due_operations(dir.path(), now_secs()).await.unwrap();
        assert_eq!(path(&bridge, TOP), REFUSED, "{status}");
        assert!(outcome.invalidated_item_ids.iter().any(|id| id == TOP), "{status}");
        assert!(!bridge.db().has_queued_local_rename(TOP).unwrap(), "{status}: nothing holds the row");
        drop(server.finish());
    }
}

/// A server error is not an answer: the new name stays while the op is tried again, and the old one comes back when
/// its attempts are used up.
#[tokio::test]
async fn a_rename_made_in_the_app_is_put_back_when_its_attempts_ran_out() {
    let dir = tempfile::tempdir().unwrap();
    let server = refusing("500 Internal Server Error");
    let bridge = renamed_in_the_app(&dir, &server.base_url);
    let op = bridge.db().list_due_operations(i64::MAX / 2).unwrap().remove(0);
    let mut now = now_secs();
    for attempt in 1..=op.max_attempts {
        assert_eq!(path(&bridge, TOP), "say hi.txt", "before attempt {attempt}");
        now += 7 * 24 * 3600;
        bridge.process_due_operations(dir.path(), now).await.unwrap();
    }
    assert_eq!(path(&bridge, TOP), REFUSED);
    drop(server.finish());
}

/// A file renamed in Explorer has its new name on disk: its row keeps it, whatever the server says.
#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn a_refused_rename_made_in_explorer_is_never_put_back() {
    for status in ["403 Forbidden", "422 Unprocessable Entity"] {
        let dir = tempfile::tempdir().unwrap();
        let server = refusing(status);
        let bridge = seeded(&dir, &server.base_url);
        renamed_in_explorer(&bridge, "mine.txt");
        // The op waits a moment for the rest of a safe save.
        bridge.process_due_operations(dir.path(), now_secs() + 3600).await.unwrap();
        assert_eq!(path(&bridge, TOP), "mine.txt", "{status}");
        assert!(bridge.db().has_queued_local_rename(TOP).unwrap(), "{status}: the row is still held");
        drop(server.finish());
    }
}

/// Renamed in the app, then in Explorer, away and back to the very name the app gave: the last word is Explorer's.
#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn a_refused_app_rename_never_undoes_a_later_one_made_in_explorer() {
    let dir = tempfile::tempdir().unwrap();
    let server = refusing("403 Forbidden");
    let bridge = renamed_in_the_app(&dir, &server.base_url);
    renamed_in_explorer(&bridge, "other.txt");
    renamed_in_explorer(&bridge, "say hi.txt");
    bridge.process_due_operations(dir.path(), now_secs() + 3600).await.unwrap();
    assert_eq!(path(&bridge, TOP), "say hi.txt");
    drop(server.finish());
}
