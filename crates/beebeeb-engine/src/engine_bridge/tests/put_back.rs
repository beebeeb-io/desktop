//! A refused rename made in the app, put back while the item may be on disk under its new name (`put_back.rs`): what
//! may go from the disk with it, and on real Windows placeholders that it does, and that nothing of the person's does.

use super::*;
use crate::engine_bridge::put_back::disk_can_follow;
use crate::state_db::PrunedRow;

fn row(id: &str, path: &str, is_dir: bool) -> PrunedRow {
    PrunedRow {
        file_id: id.into(),
        path: path.into(),
        is_dir,
        local_hash: Some("agreed".into()),
        fetched_hash: None,
    }
}

/// A folder on disk with one file, and their rows.
fn folder_with_a_file(root: &Path) -> Vec<PrunedRow> {
    std::fs::create_dir(root.join("Best of")).unwrap();
    std::fs::write(root.join("Best of/notes.txt"), b"bytes").unwrap();
    vec![row("file", "Best of/notes.txt", false), row("folder", "Best of", true)]
}

#[test]
fn the_disk_follows_a_put_back_only_when_all_that_is_there_is_the_servers() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let rows = folder_with_a_file(&root);
    let follows = |state: LocalEntry| disk_can_follow(&db, &root, &rows, &move |_, _| state);
    assert!(follows(LocalEntry::InSync));
    assert!(follows(LocalEntry::NothingLocal));
    // An edit, a download half way, a file another program holds.
    assert!(!follows(LocalEntry::WhollyLocal));
    assert!(!follows(LocalEntry::PartlyLocal));
    assert!(!follows(LocalEntry::Unreadable));
    // A file of the person's no row knows yet.
    std::fs::write(root.join("Best of/new.txt"), b"mine").unwrap();
    assert!(!follows(LocalEntry::InSync));
}

#[test]
fn nothing_on_disk_never_stands_in_the_way_of_a_put_back() {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let rows = [row("file", "gone/notes.txt", false), row("folder", "gone", true)];
    assert!(disk_can_follow(&db, dir.path(), &rows, &|_, _| LocalEntry::Unreadable));
}

/// An edit queued for a file under the folder makes the put-back wait out; an earlier rename the window made does not.
#[test]
fn a_change_still_queued_for_what_is_under_the_folder_is_seen() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = test_bridge(&dir.path().join("state.db"));
    let (folder, file) = ("a1700000-0000-4000-8000-0000000000d1", "a1700000-0000-4000-8000-0000000000d2");
    seed_folder_row(&bridge, folder, "Docs");
    seed_bridge_row(&bridge, file, "Docs/a.txt", Some(folder), FileStatus::Local, 0);
    let target = |name: &str| FinderWriteTarget {
        file_id: Some(folder.into()),
        parent_id: None,
        filename: name.into(),
        rel_path: None,
        kind: FinderWriteItemKind::Folder,
        contents_path: None,
        content_type: None,
        base_version_identifier: None,
    };
    bridge.queue_app_rename(target("First"), "Docs", "First").unwrap();
    bridge.queue_app_rename(target("Second"), "First", "Second").unwrap();
    let op = |name: &str| {
        let ops = bridge.db().list_due_operations(i64::MAX / 2).unwrap();
        ops.into_iter().find(|op| op.target_path.as_deref() == Some(name)).unwrap()
    };
    assert_eq!(bridge.db().app_rename_rows(&op("First")).unwrap(), None, "the item is elsewhere now");
    let found = bridge.db().app_rename_rows(&op("Second")).unwrap().unwrap();
    assert!(!found.busy);
    let paths: Vec<&str> = found.rows.iter().map(|row| row.path.as_str()).collect();
    assert_eq!(paths, ["Second/a.txt", "Second"], "children first");

    let mut edit = op("Second");
    edit.op_id = "edit".into();
    edit.kind = OperationKind::UploadVersion;
    edit.file_id = Some(file.into());
    edit.metadata_json = None;
    bridge.db().enqueue_operation(&edit).unwrap();
    assert!(bridge.db().app_rename_rows(&op("Second")).unwrap().unwrap().busy);
}

/// Only the window's own renames that are refused for good or given up wait for a put-back, until it is done.
#[test]
fn the_renames_that_wait_for_a_put_back() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = test_bridge(&dir.path().join("state.db"));
    let db = bridge.db();
    let id = "a1700000-0000-4000-8000-0000000000d3";
    seed_bridge_row(&bridge, id, "a.txt", None, FileStatus::CloudOnly, 0);
    let target = |name: &str| FinderWriteTarget {
        file_id: Some(id.into()),
        parent_id: None,
        filename: name.into(),
        rel_path: None,
        kind: FinderWriteItemKind::File,
        contents_path: None,
        content_type: None,
        base_version_identifier: None,
    };
    let waiting = || -> Vec<String> {
        let ops = db.refused_app_renames().unwrap();
        ops.into_iter().filter_map(|op| op.target_path).collect()
    };
    bridge.queue_app_rename(target("app.txt"), "a.txt", "app.txt").unwrap();
    bridge.queue_local_rename(target("explorer.txt"), "explorer.txt").unwrap();
    assert!(waiting().is_empty(), "still to be sent");
    for op in db.list_due_operations(i64::MAX / 2).unwrap() {
        let ClaimOutcome::Claimed(claimed) = db.claim_operation(&op.op_id, i64::MAX / 2).unwrap() else {
            panic!("claimed")
        };
        assert!(db.record_attempt_claimed(&op.op_id, &claimed.claim_id, op.max_attempts, 0, Some("no")).unwrap());
    }
    assert_eq!(waiting(), ["app.txt"]);
    let op = db.refused_app_renames().unwrap().remove(0);
    db.revert_app_rename(&op).unwrap();
    assert!(waiting().is_empty(), "nothing holds the row any more");
}

/// While the window's rename waits for its answer (or for its put-back) another device moves the item: the row keeps the
/// window's name, so the place it is put back to is no longer the server's, and the list is asked again. An answer that
/// names the old place, or this one, asks nothing (an account can hold 341,000 files).
#[test]
fn a_put_back_after_another_device_moved_the_item_asks_for_the_list_again() {
    for (server_says, asks) in [("moved elsewhere.txt", true), ("say \"hi\".txt", false), ("say hi.txt", false)] {
        let dir = tempfile::tempdir().unwrap();
        let bridge = test_bridge(&dir.path().join("state.db"));
        let db = bridge.db();
        let id = "a1700000-0000-4000-8000-0000000000d4";
        seed_bridge_row(&bridge, id, "say \"hi\".txt", None, FileStatus::CloudOnly, 0);
        let target = FinderWriteTarget {
            file_id: Some(id.into()),
            parent_id: None,
            filename: "say hi.txt".into(),
            rel_path: None,
            kind: FinderWriteItemKind::File,
            contents_path: None,
            content_type: None,
            base_version_identifier: None,
        };
        bridge.queue_app_rename(target, "say \"hi\".txt", "say hi.txt").unwrap();
        let mut from_server = db.get_file(id).unwrap().unwrap();
        from_server.path = server_says.into();
        assert_eq!(db.upsert_server_file_row(&from_server, |_| {}).unwrap(), "say hi.txt", "held");
        let op = db.list_due_operations(i64::MAX / 2).unwrap().remove(0);
        assert_eq!(db.peek_resnapshot_request().unwrap(), None);
        assert!(db.revert_app_rename(&op).unwrap());
        assert_eq!(db.peek_resnapshot_request().unwrap().is_some(), asks, "{server_says}");
    }
}

#[cfg(windows)]
mod windows_cf {
    use super::*;
    use crate::windows_cf::placeholders::{convert_to_in_sync_placeholder, convert_to_unsynced_placeholder};

    const KEY: [u8; 32] = [98u8; 32];
    const FOLDER: &str = "a1700000-0000-4000-8000-0000000000e1";
    const CHILD: &str = "a1700000-0000-4000-8000-0000000000e2";
    const TOP: &str = "a1700000-0000-4000-8000-0000000000e3";

    struct Rig {
        bridge: EngineBridge,
        root: PathBuf,
        server: Option<SyncMockServer>,
        _temp: tempfile::TempDir,
    }

    impl Rig {
        /// A registered scratch root; a file and a folder (with a file) renamed in the app from names Windows refuses,
        /// their placeholders made under the new names, and a server that refuses every rename.
        fn new() -> Self {
            Self::refusing("403 Forbidden", serde_json::json!({ "error": "forbidden" }))
        }

        fn refusing(status: &str, body: serde_json::Value) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("root");
            std::fs::create_dir(&root).unwrap();
            crate::windows_cf::register_test_sync_root(&root).unwrap();
            let server = SyncMockServer::start(vec![(status.into(), body)]);
            let bridge = test_bridge_with_api(&temp.path().join("state.db"), server.base_url.clone(), KEY);
            let list = serde_json::from_value(serde_json::json!({
                "seq_id": 7,
                "nodes": [
                    snap_node(&KEY, FOLDER, "The \"best\" of", None, true, 100),
                    snap_node(&KEY, CHILD, "notes.txt", Some(FOLDER), false, 100),
                    snap_node(&KEY, TOP, "say \"hi\".txt", None, false, 100),
                ],
            }))
            .unwrap();
            apply_snapshot(&bridge, &root, &list, 1_000, 1_000, &mut Vec::new()).unwrap();
            let rig = Self { bridge, root, server: Some(server), _temp: temp };
            for (id, name) in [(TOP, "say hi.txt"), (FOLDER, "Best of")] {
                let row = crate::file_ops::resolve(rig.bridge.db(), id).unwrap();
                crate::file_ops::queued::rename(&rig.bridge, &row, name).unwrap();
            }
            crate::windows_cf::restore_placeholders(rig.bridge.db(), &rig.root);
            assert!(rig.root.join("say hi.txt").exists() && rig.root.join("Best of").join("notes.txt").exists());
            rig
        }

        async fn send(&self) {
            // Twice: a test beside this one may hold the placeholder pass's lock for a moment.
            for _ in 0..2 {
                self.bridge.process_due_operations(&self.root, now_secs() + 3600).await.unwrap();
            }
        }

        /// Queue steps until the file has its old name again, five seconds at most.
        async fn send_until_put_back(&self) {
            for _ in 0..50 {
                self.send().await;
                if self.path(TOP) != "say hi.txt" {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }

        fn path(&self, id: &str) -> String {
            self.bridge.db().get_file(id).unwrap().unwrap().path
        }

        /// The file `rel` holds `bytes` on disk, `in_sync` or changed since, and its row says it is on this PC.
        fn downloaded(&self, id: &str, rel: &str, bytes: &[u8], in_sync: bool) {
            let path = self.root.join(rel);
            std::fs::remove_file(&path).unwrap();
            std::fs::write(&path, bytes).unwrap();
            convert_to_unsynced_placeholder(&path, id).unwrap();
            if in_sync {
                convert_to_in_sync_placeholder(&path, id).unwrap();
            }
            let db = self.bridge.db();
            db.set_status(id, FileStatus::Local).unwrap();
            let mut contract = db.get_file_contract_state(id).unwrap().unwrap();
            contract.local_hash = Some("a".repeat(64));
            db.set_file_contract_state(&contract).unwrap();
        }

        fn nothing_is_trashed(&self) {
            let ops = self.bridge.db().list_due_operations(i64::MAX / 2).unwrap();
            assert!(ops.iter().all(|op| op.kind != OperationKind::TrashFile), "{ops:?}");
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            if let Some(server) = self.server.take() {
                drop(server.finish());
            }
            crate::windows_cf::unregister_any_sync_root(&self.root).unwrap();
        }
    }

    #[tokio::test]
    async fn a_put_back_takes_its_placeholders_from_the_disk() {
        let rig = Rig::new();
        rig.downloaded(TOP, "say hi.txt", b"the server's bytes", true);
        rig.send().await;
        assert_eq!(rig.path(TOP), "say \"hi\".txt");
        assert_eq!(rig.path(FOLDER), "The \"best\" of");
        assert_eq!(rig.path(CHILD), "The \"best\" of/notes.txt");
        let left: Vec<_> = std::fs::read_dir(&rig.root).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(left.is_empty(), "{left:?}");
        let status = rig.bridge.db().get_file(TOP).unwrap().unwrap().status;
        assert_eq!(status, FileStatus::CloudOnly, "no file here can have that name");
        assert!(rig.bridge.db().list_kept_copies().unwrap().is_empty());
        rig.nothing_is_trashed();
        // The next pass makes nothing for them.
        assert_eq!(crate::windows_cf::restore_placeholders(rig.bridge.db(), &rig.root), 0);
    }

    #[tokio::test]
    async fn an_edited_file_and_a_folder_with_a_new_file_keep_their_new_names() {
        let rig = Rig::new();
        rig.downloaded(TOP, "say hi.txt", b"edited here, not sent", false);
        std::fs::write(rig.root.join("Best of").join("mine.txt"), b"new, not sent").unwrap();
        rig.send().await;
        assert_eq!(rig.path(TOP), "say hi.txt");
        assert_eq!(rig.path(FOLDER), "Best of");
        assert_eq!(std::fs::read(rig.root.join("say hi.txt")).unwrap(), b"edited here, not sent");
        assert_eq!(std::fs::read(rig.root.join("Best of").join("mine.txt")).unwrap(), b"new, not sent");
        assert!(rig.root.join("Best of").join("notes.txt").exists());
        rig.nothing_is_trashed();
    }

    #[tokio::test]
    async fn a_file_renamed_in_explorer_since_keeps_that_name() {
        let rig = Rig::new();
        std::fs::rename(rig.root.join("say hi.txt"), rig.root.join("mine.txt")).unwrap();
        let (from, to) = (rig.root.join("say hi.txt"), rig.root.join("mine.txt"));
        crate::watcher::handle_rename(&rig.bridge, &rig.root, &from, &to).await;
        assert_eq!(rig.path(TOP), "mine.txt");
        rig.send().await;
        assert_eq!(rig.path(TOP), "mine.txt");
        assert!(rig.root.join("mine.txt").exists());
        rig.nothing_is_trashed();
    }

    /// The file is open in a program when the answer comes: its new name stays, and goes once it is closed.
    #[tokio::test]
    async fn a_file_open_in_a_program_is_put_back_once_it_is_closed() {
        use std::os::windows::fs::OpenOptionsExt;
        let rig = Rig::new();
        rig.downloaded(TOP, "say hi.txt", b"the server's bytes", true);
        // FILE_SHARE_READ: no deletes while it is open.
        let open = std::fs::OpenOptions::new().read(true).share_mode(1).open(rig.root.join("say hi.txt")).unwrap();
        rig.send().await;
        assert_eq!(rig.path(TOP), "say hi.txt");
        assert!(rig.bridge.db().list_kept_copies().unwrap().is_empty(), "nothing says it was deleted elsewhere");
        drop(open);
        rig.send_until_put_back().await;
        assert_eq!(rig.path(TOP), "say \"hi\".txt");
        assert!(!rig.root.join("say hi.txt").exists());
        rig.nothing_is_trashed();
    }

    /// A placeholder pass that read the rows before the answer makes the placeholder after it: the put-back waits for
    /// the pass, so nothing is left at the new name.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // The queue step only tries the lock, and nothing else runs on this runtime.
    async fn a_put_back_waits_for_a_running_placeholder_pass() {
        let rig = Rig::new();
        let place = rig.root.join("say hi.txt");
        std::fs::remove_file(&place).unwrap();
        let pass = loop {
            // Another test of this process may hold it for a moment.
            if let Some(pass) = crate::windows_cf::between_placeholder_passes() {
                break pass;
            }
            std::thread::yield_now();
        };
        rig.send().await;
        assert_eq!(rig.path(TOP), "say hi.txt", "a pass is running");
        crate::windows_cf::placeholders::create_placeholder(&rig.root, TOP, "say hi.txt", 5, 1_700_000_000, false)
            .unwrap();
        drop(pass);
        rig.send_until_put_back().await;
        assert_eq!(rig.path(TOP), "say \"hi\".txt");
        assert!(!place.exists(), "no placeholder is left at the new name");
        rig.nothing_is_trashed();
    }
    /// Refused as a change of a protected folder, which drops the op: one whose put-back must wait stays until it is
    /// done.
    #[tokio::test]
    async fn a_put_back_that_waits_outlives_a_protected_refusal() {
        use std::os::windows::fs::OpenOptionsExt;
        let rig = Rig::refusing(
            "409 Conflict",
            serde_json::json!({ "error": "protected_folder", "message": "x" }),
        );
        rig.downloaded(TOP, "say hi.txt", b"the server's bytes", true);
        let open = std::fs::OpenOptions::new().read(true).share_mode(1).open(rig.root.join("say hi.txt")).unwrap();
        rig.send().await;
        assert_eq!(rig.path(TOP), "say hi.txt");
        drop(open);
        rig.send_until_put_back().await;
        assert_eq!(rig.path(TOP), "say \"hi\".txt");
        assert!(!rig.root.join("say hi.txt").exists());
    }

    /// The pass that puts back what a protected folder lost is a placeholder pass too: it waits its turn.
    #[test]
    fn the_restore_pass_takes_the_placeholder_lock() {
        let rig = Rig::new();
        let place = rig.root.join("say hi.txt");
        let pass = loop {
            if let Some(pass) = crate::windows_cf::between_placeholder_passes() {
                break pass;
            }
            std::thread::yield_now();
        };
        std::fs::remove_file(&place).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| crate::windows_cf::restore_placeholders(rig.bridge.db(), &rig.root));
            std::thread::sleep(std::time::Duration::from_millis(500));
            let made_early = place.exists();
            drop(pass);
            assert!(!made_early, "made while the lock was held");
        });
        assert!(place.exists());
    }
}
