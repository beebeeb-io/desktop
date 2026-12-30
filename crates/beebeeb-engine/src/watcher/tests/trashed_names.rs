//! `trashed_names` tests (0.9.3): the row of an item in the Trash stays in the state DB with its old path. A new item
//! of that name is a new item, and every change of it acts on it, never on the trashed one.

use super::*;
use crate::state_db::{FileEntry, ItemKind, Namespace, PendingOperation};
use crate::unknown_check::identity_for_tests::{names, ordinary, unreadable};
use std::path::{Path, PathBuf};

const OLD: &str = "00000000-0000-4000-8000-0000000d0001";
const OLD_CHILD: &str = "00000000-0000-4000-8000-0000000d0002";
const NEW: &str = "00000000-0000-4000-8000-0000000e0001";
const NEW_CHILD: &str = "00000000-0000-4000-8000-0000000e0002";

struct Fixture {
    db: Arc<StateDb>,
    bridge: EngineBridge,
    root: PathBuf,
    _temp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sync-root");
        fs::create_dir_all(&root).unwrap();
        let api = Arc::new(ApiClient::new("http://127.0.0.1:9".into(), "token".into(), [17u8; 32]));
        let db = Arc::new(StateDb::open(temp.path().join("state.db")).unwrap());
        let bridge = EngineBridge::new(&crate::identity::TEST, db.clone(), api);
        db.set_sync_cursor(1).unwrap();
        Self {
            db,
            bridge,
            root,
            _temp: temp,
        }
    }

    fn row(&self, id: &str, path: &str, parent: Option<&str>, kind: ItemKind, status: FileStatus, size: i64) {
        self.db
            .upsert_file_with_contract(
                &FileEntry {
                    file_id: id.into(),
                    path: path.into(),
                    status,
                    size_bytes: size,
                    modified_at: 1,
                    content_hash: None,
                    remote_updated_at: 1,
                    parent_id: None,
                    item_kind: kind.clone(),
                },
                |contract| {
                    contract.namespace = Namespace::MyFiles;
                    contract.parent_id = parent.map(str::to_string);
                    contract.item_kind = kind.clone();
                    contract.current_version = 1;
                },
            )
            .unwrap();
    }

    fn file(&self, id: &str, path: &str, parent: Option<&str>, status: FileStatus, size: i64) {
        self.row(id, path, parent, ItemKind::File, status, size);
    }

    fn folder(&self, id: &str, path: &str, parent: Option<&str>, status: FileStatus) {
        self.row(id, path, parent, ItemKind::Folder, status, 0);
    }

    fn agreed(&self, id: &str, hash: &str) {
        let mut contract = self.db.get_file_contract_state(id).unwrap().unwrap();
        contract.local_hash = Some(hash.into());
        self.db.set_file_contract_state(&contract).unwrap();
        self.db.record_local_baseline(id, 1, hash).unwrap();
    }

    /// The trash of `id` is still in the queue.
    fn trash_queued(&self, id: &str) {
        self.db
            .enqueue_operation(&PendingOperation {
                op_id: "trash-op".into(),
                kind: OperationKind::TrashFile,
                file_id: Some(id.into()),
                parent_id: None,
                target_path: None,
                metadata_json: None,
                payload_path: None,
                base_version: None,
                base_object_version_id: None,
                attempts: 0,
                max_attempts: 8,
                next_retry_at: 0,
                last_error: None,
                backup_source_key: None,
                created_at: 1,
                updated_at: 1,
            })
            .unwrap();
    }

    fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }

    fn scan(&self) {
        run_one_scan(&self.bridge, &self.root);
    }

    /// Every queued op, in the order it was queued: also one that is not due while its new folder is still to be made.
    fn ops(&self) -> Vec<PendingOperation> {
        let conn = rusqlite::Connection::open(self._temp.path().join("state.db")).unwrap();
        let mut stmt = conn.prepare("SELECT op_id FROM operation_queue ORDER BY rowid").unwrap();
        let ids: Vec<String> = stmt.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        ids.iter().map(|id| self.db.get_operation(id).unwrap().unwrap()).collect()
    }

    /// (kind, file id, parent id) of every queued op at `rel` (its target path).
    fn at(&self, rel: &str) -> Vec<PendingOperation> {
        self.ops()
            .into_iter()
            .filter(|op| op.target_path.as_deref() == Some(rel))
            .collect()
    }

    fn status(&self, id: &str) -> FileStatus {
        self.db.get_file(id).unwrap().unwrap().status
    }

    fn path_of(&self, id: &str) -> String {
        self.db.get_file(id).unwrap().unwrap().path
    }

    async fn deleted(&self, path: &Path, identity: Option<&str>) {
        handle_delete_with(&self.bridge, &self.root, path, identity, ProtectionCheck::Check);
    }

    async fn renamed(&self, from: &Path, to: &Path, identity: Option<&str>) {
        handle_rename_with(&self.bridge, &self.root, from, to, identity, ProtectionCheck::Check).await;
    }
}

fn sha(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

// 1. New folders.

#[test]
fn a_new_folder_with_a_trashed_folders_name_is_a_new_folder_and_takes_its_files() {
    let f = Fixture::new();
    f.folder(OLD, "Reports", None, FileStatus::Trashing);
    f.folder(OLD_CHILD, "Reports/Q1", Some(OLD), FileStatus::Trashing);
    f.write("Reports/a.txt", b"new file");
    f.write("Reports/Q1/b.txt", b"deeper");
    f.scan();

    let live = f.db.get_file_by_path("Reports").unwrap().unwrap();
    assert_ne!(live.file_id, OLD, "a new folder, not the trashed one");
    let inner = f.db.get_file_by_path("Reports/Q1").unwrap().unwrap();
    assert_ne!(inner.file_id, OLD_CHILD);
    let creates: Vec<_> = f.ops().into_iter().filter(|op| op.kind == OperationKind::CreateFolder).collect();
    assert_eq!(creates.len(), 2);
    assert_eq!(f.at("Reports")[0].file_id.as_deref(), Some(live.file_id.as_str()));
    assert_eq!(f.at("Reports/Q1")[0].parent_id.as_deref(), Some(live.file_id.as_str()));
    assert_eq!(f.at("Reports/a.txt")[0].parent_id.as_deref(), Some(live.file_id.as_str()));
    assert_eq!(f.at("Reports/Q1/b.txt")[0].parent_id.as_deref(), Some(inner.file_id.as_str()));
    // A second pass makes nothing twice.
    let before = f.ops().len();
    f.scan();
    assert_eq!(f.ops().len(), before);
}

/// The change feed or a close names only the file: its folder is made first, never skipped to the top level.
#[test]
fn a_file_named_alone_in_a_remade_folder_makes_the_folder_first() {
    let f = Fixture::new();
    f.folder(OLD, "Reports", None, FileStatus::Trashing);
    let path = f.write("Reports/a.txt", b"new file");
    assert!(dispatch_local_create(&f.bridge, &f.root, &path, "notify"));
    let live = f.db.get_file_by_path("Reports").unwrap().unwrap();
    assert_ne!(live.file_id, OLD);
    assert_eq!(f.at("Reports/a.txt")[0].parent_id.as_deref(), Some(live.file_id.as_str()));
}

/// What the trashed folder left behind (its own placeholder, with its own files) is no new folder.
#[test]
fn a_leftover_of_a_trashed_folder_is_not_made_again() {
    let f = Fixture::new();
    f.folder(OLD, "Reports", None, FileStatus::Trashing);
    f.file(OLD_CHILD, "Reports/a.txt", Some(OLD), FileStatus::Trashing, 5);
    let path = f.write("Reports/a.txt", b"hello");
    names(&f.root.join("Reports"), OLD);
    names(&path, OLD_CHILD);
    f.scan();
    assert!(!dispatch_local_create(&f.bridge, &f.root, &path, "notify"));
    assert!(f.ops().is_empty(), "{:?}", f.ops());
}

/// A folder made on this PC is a plain folder: with only the trashed files' placeholders in it, it is a leftover too.
#[test]
fn a_plain_leftover_with_only_the_trashed_files_is_not_made_again() {
    let f = Fixture::new();
    f.folder(OLD, "Reports", None, FileStatus::Trashing);
    f.file(OLD_CHILD, "Reports/Q1/a.txt", Some(OLD), FileStatus::Trashing, 5);
    f.folder(NEW, "Reports/Q1", Some(OLD), FileStatus::Trashing);
    let path = f.write("Reports/Q1/a.txt", b"hello");
    names(&path, OLD_CHILD);
    f.scan();
    assert!(f.ops().is_empty(), "{:?}", f.ops());
}

/// A new file put in a leftover of a trashed folder is a person's: it goes up, in a new folder, never at the top level.
#[test]
fn a_new_file_in_a_leftover_of_a_trashed_folder_makes_a_new_folder() {
    let f = Fixture::new();
    f.folder(OLD, "Reports", None, FileStatus::Trashing);
    f.file(OLD_CHILD, "Reports/a.txt", Some(OLD), FileStatus::Trashing, 5);
    let left = f.write("Reports/a.txt", b"hello");
    names(&f.root.join("Reports"), OLD);
    names(&left, OLD_CHILD);
    f.write("Reports/new.txt", b"new bytes");
    f.scan();
    let live = f.db.get_file_by_path("Reports").unwrap().unwrap();
    assert_ne!(live.file_id, OLD);
    assert_eq!(f.at("Reports/new.txt")[0].parent_id.as_deref(), Some(live.file_id.as_str()));
    assert!(f.at("Reports/a.txt").is_empty(), "the leftover is not sent");
}

#[test]
fn an_empty_new_folder_with_a_trashed_folders_name_is_made() {
    let f = Fixture::new();
    f.folder(OLD, "Reports", None, FileStatus::Trashing);
    fs::create_dir(f.root.join("Reports")).unwrap();
    f.scan();
    assert_eq!(f.at("Reports").len(), 1);
    assert_ne!(f.at("Reports")[0].file_id.as_deref(), Some(OLD));
}

/// Deleted and put back while the trash waits: made and sent once the trash landed, with no change to name the folder.
#[test]
fn a_folder_put_back_while_its_trash_waits_goes_up_once_it_landed() {
    let f = Fixture::new();
    f.folder(OLD, "Reports", None, FileStatus::Trashing);
    f.file(OLD_CHILD, "Reports/a.txt", Some(OLD), FileStatus::Trashing, 5);
    f.trash_queued(OLD);
    f.write("Reports/a.txt", b"hello");
    let mut memo = ScanMemo::default();
    scan_tick(&f.bridge, &f.root, &mut memo, &mut crate::watcher::NoFeed);
    assert_eq!(f.ops().len(), 1, "only the trash: {:?}", f.ops());
    f.db.remove_operation("trash-op").unwrap();
    struct Quiet;
    impl crate::watcher::ChangeFeed for Quiet {
        fn take(&mut self) -> crate::watcher::Changes {
            crate::watcher::Changes::Nothing
        }
    }
    scan_tick(&f.bridge, &f.root, &mut memo, &mut Quiet);
    let live = f.db.get_file_by_path("Reports").unwrap().unwrap();
    assert_eq!(f.at("Reports/a.txt")[0].parent_id.as_deref(), Some(live.file_id.as_str()));
}

/// 0.9.5: a folder of 40, 9 downloaded, deleted and put back after its delete reached the account: all 40 are live again.
#[tokio::test]
async fn a_folder_of_forty_put_back_after_its_delete_landed_is_all_live() {
    let f = Fixture::new();
    f.folder(OLD, "Reports", None, FileStatus::Local);
    let id = |n: usize| format!("00000000-0000-4000-8000-0000000{0:03}{n:04}", 1);
    let mut downloaded = Vec::new();
    for n in 0..40 {
        let (rel, status, size) = (format!("Reports/f{n:02}.txt"), if n < 9 { FileStatus::Local } else { FileStatus::CloudOnly }, if n < 9 { 4 } else { 0 });
        f.file(&id(n), &rel, Some(OLD), status, size);
        if n < 9 {
            let bytes = format!("f{n:02}");
            let place = f.write(&rel, bytes.as_bytes());
            f.agreed(&id(n), &sha(bytes.as_bytes()));
            downloaded.push((id(n), rel, place, bytes));
        }
    }
    f.deleted(&f.root.join("Reports"), None).await;
    assert_eq!(f.status(OLD), FileStatus::Trashing);
    assert_eq!(f.ops().len(), 1, "one trash, the folder's: {:?}", f.ops());
    // The delete reached the account: the op is gone, the folder is still in the Trash.
    f.db.remove_operation(&f.ops()[0].op_id).unwrap();
    // It is put back: the folder and the 9 downloaded files are on disk again.
    for (_, rel, _, bytes) in &downloaded {
        f.write(rel, bytes.as_bytes());
    }
    names(&f.root.join("Reports"), OLD);
    assert!(f.bridge.undo_delete_at(&f.root, &f.root.join("Reports")));
    assert_eq!(f.status(OLD), FileStatus::CloudOnly, "live again");
    for n in 0..40 {
        let status = f.status(&id(n));
        if n < 9 {
            assert_eq!(status, FileStatus::Local, "downloaded file {n} is live again");
        } else {
            assert_eq!(status, FileStatus::CloudOnly, "online-only file {n} is live again");
        }
    }
    let restore: Vec<_> = f.ops().into_iter().filter(|op| op.kind == OperationKind::RestoreFile).collect();
    assert_eq!(restore.len(), 1, "{:?}", f.ops());
    assert_eq!(restore[0].file_id.as_deref(), Some(OLD));
}

/// 0.9.6: a folder of 40, 9 downloaded, whose files were deleted one by one, is back before its own delete was handled:
/// all 40 are live again and nothing is sent.
#[tokio::test]
async fn a_folder_of_forty_back_before_its_own_delete_is_all_live() {
    let f = Fixture::new();
    crate::unknown_check::identity_for_tests::ordinary_in(&f.root);
    f.folder(OLD, "Reports", None, FileStatus::Local);
    let id = |n: usize| format!("00000000-0000-4000-8000-0000003{n:05}");
    let rel = |n: usize| format!("Reports/f{n:02}.txt");
    let bytes = |n: usize| format!("f{n:02}");
    for n in 0..40 {
        if n < 9 {
            f.file(&id(n), &rel(n), Some(OLD), FileStatus::Local, 3);
            f.agreed(&id(n), &sha(bytes(n).as_bytes()));
        } else {
            f.file(&id(n), &rel(n), Some(OLD), FileStatus::CloudOnly, 3);
        }
    }
    // Everything has left the disk.
    f.bridge.trash_hold.delete_arrived();
    for n in 0..40 {
        f.deleted(&f.root.join(rel(n)), Some(&id(n))).await;
    }
    assert_ne!(f.status(OLD), FileStatus::Trashing, "the folder's own delete is not handled yet");
    assert_eq!(f.ops().iter().filter(|op| op.kind == OperationKind::TrashFile).count(), 40);
    // It is put back, with what was downloaded.
    for n in 0..9 {
        f.write(&rel(n), bytes(n).as_bytes());
    }
    f.bridge.folder_is_back(&f.root, &f.root.join("Reports"), OLD);
    for n in 0..40 {
        let expected = if n < 9 { FileStatus::Local } else { FileStatus::CloudOnly };
        assert_eq!(f.status(&id(n)), expected, "file {n} is live again");
    }
    assert!(f.ops().iter().all(|op| op.kind != OperationKind::TrashFile), "{:?}", f.ops());
}

/// 0.9.6: a folder is back while the deletes in it still come in: those handled after the first look at it are taken back
/// at the second one, and a delete after that counts.
#[tokio::test]
async fn deletes_handled_after_the_folder_was_seen_back_are_taken_back_too() {
    let f = Fixture::new();
    crate::unknown_check::identity_for_tests::ordinary_in(&f.root);
    f.folder(OLD, "Reports", None, FileStatus::Local);
    let id = |n: usize| format!("00000000-0000-4000-8000-0000005{n:05}");
    let rel = |n: usize| format!("Reports/f{n}.txt");
    for n in 0..6 {
        f.file(&id(n), &rel(n), Some(OLD), FileStatus::CloudOnly, 3);
    }
    let folder = f.root.join("Reports");
    fs::create_dir_all(&folder).unwrap();
    f.bridge.trash_hold.delete_arrived();
    for n in 0..3 {
        f.deleted(&f.root.join(rel(n)), Some(&id(n))).await;
    }
    f.bridge.folder_is_back(&f.root, &folder, OLD);
    for n in 3..5 {
        f.deleted(&f.root.join(rel(n)), Some(&id(n))).await;
    }
    f.bridge.folder_is_back(&f.root, &folder, OLD);
    for n in 0..5 {
        assert_ne!(f.status(&id(n)), FileStatus::Trashing, "file {n} is live again");
    }
    assert!(f.ops().iter().all(|op| op.kind != OperationKind::TrashFile), "{:?}", f.ops());

    f.deleted(&f.root.join(rel(5)), Some(&id(5))).await;
    assert_eq!(f.status(&id(5)), FileStatus::Trashing);
    assert_eq!(f.ops().iter().filter(|op| op.kind == OperationKind::TrashFile).count(), 1);
}

/// 0.9.6: three files deleted in a folder that stays, one of them put back: only that one is live again.
#[tokio::test]
async fn one_file_put_back_brings_only_itself() {
    let f = Fixture::new();
    f.folder(OLD, "Reports", None, FileStatus::Local);
    let id = |n: usize| format!("00000000-0000-4000-8000-0000004{n:05}");
    let rel = |n: usize| format!("Reports/f{n}.txt");
    for n in 0..3 {
        f.file(&id(n), &rel(n), Some(OLD), FileStatus::Local, 5);
        f.agreed(&id(n), &sha(b"hello"));
    }
    f.bridge.trash_hold.delete_arrived();
    for n in 0..3 {
        f.deleted(&f.root.join(rel(n)), Some(&id(n))).await;
    }
    let back = f.write(&rel(0), b"hello");
    names(&back, &id(0));
    assert!(f.bridge.undo_delete_at(&f.root, &back));
    assert_eq!(f.status(&id(0)), FileStatus::Local);
    let left: std::collections::BTreeSet<_> = f
        .ops()
        .into_iter()
        .filter(|op| op.kind == OperationKind::TrashFile)
        .filter_map(|op| op.file_id)
        .collect();
    assert_eq!(left, std::collections::BTreeSet::from([id(1), id(2)]));
    assert_eq!((f.status(&id(1)), f.status(&id(2))), (FileStatus::Trashing, FileStatus::Trashing));
}

/// 0.9.6: a deleted folder is put back after the app was started again: it is known by its number on the disk.
#[cfg(target_os = "windows")]
#[tokio::test]
async fn a_folder_is_known_by_its_number_after_a_restart() {
    let f = Fixture::new();
    crate::unknown_check::identity_for_tests::ordinary_in(&f.root);
    f.folder(OLD, "Reports", None, FileStatus::Local);
    f.file(OLD_CHILD, "Reports/a.txt", Some(OLD), FileStatus::Local, 5);
    f.agreed(OLD_CHILD, &sha(b"hello"));
    f.write("Reports/a.txt", b"hello");
    let reports = f.root.join("Reports");
    let (number, _) = crate::windows_cf::placeholders::folder_at(&reports).unwrap();
    f.deleted(&reports, None).await;
    assert_eq!(f.status(OLD), FileStatus::Trashing);
    f.db.note_trash_folder_disk_id(OLD, number).unwrap();

    let api = Arc::new(ApiClient::new("http://127.0.0.1:9".into(), "token".into(), [17u8; 32]));
    let started_again = EngineBridge::new(&crate::identity::TEST, f.db.clone(), api);
    assert!(started_again.undo_delete_at(&f.root, &reports));
    assert_ne!(f.status(OLD), FileStatus::Trashing, "live again");
    assert_eq!(f.status(OLD_CHILD), FileStatus::Local);
    assert!(f.ops().is_empty(), "{:?}", f.ops());
}

/// The leftover placeholder of a trashed file is not an edit of the new file that has its name.
#[test]
fn a_leftover_placeholder_is_not_an_edit_of_the_live_file() {
    let f = Fixture::new();
    f.file(OLD, "a.txt", None, FileStatus::Trashing, 5);
    f.file(NEW, "a.txt", None, FileStatus::Local, 6);
    f.agreed(NEW, &sha(b"second"));
    let path = f.write("a.txt", b"hello");
    names(&path, OLD);
    f.scan();
    assert!(f.ops().is_empty(), "{:?}", f.ops());
}

#[test]
fn a_live_folder_beside_a_trashed_one_of_its_name_gets_the_files() {
    let f = Fixture::new();
    f.folder(OLD, "Reports", None, FileStatus::Trashing);
    f.folder(NEW, "Reports", None, FileStatus::Local);
    f.write("Reports/a.txt", b"bytes");
    f.scan();
    assert_eq!(f.at("Reports/a.txt")[0].parent_id.as_deref(), Some(NEW));
}

// 2. New files.

#[test]
fn the_same_bytes_put_back_after_the_trash_landed_are_a_new_file() {
    let f = Fixture::new();
    f.file(OLD, "a.txt", None, FileStatus::Trashing, 5);
    f.agreed(OLD, &sha(b"hello"));
    f.write("a.txt", b"hello");
    f.scan();
    let ops = f.at("a.txt");
    assert_eq!(ops.len(), 1, "sent as a new file");
    assert_ne!(ops[0].file_id.as_deref(), Some(OLD));
}

#[test]
fn the_same_bytes_at_the_path_of_a_trash_still_queued_wait_for_it() {
    let f = Fixture::new();
    f.file(OLD, "a.txt", None, FileStatus::Trashing, 5);
    f.trash_queued(OLD);
    f.write("a.txt", b"hello");
    let mut memo = ScanMemo::default();
    run_one_scan_with(&f.bridge, &f.root, &mut memo);
    assert!(f.at("a.txt").is_empty(), "it may be the item on its way to the trash");
    // The trash lands: the row stays, the op goes. The next pass sends the file.
    f.db.remove_operation("trash-op").unwrap();
    run_one_scan_with(&f.bridge, &f.root, &mut memo);
    assert_eq!(f.at("a.txt").len(), 1);
}

/// 0.9.10: put back while its delete was tried without a connection: the queue step leaves the delete to the scan.
#[tokio::test]
async fn a_file_put_back_right_before_its_delete_goes_is_the_item_again() {
    let f = Fixture::new();
    f.file(OLD, "a.txt", None, FileStatus::Trashing, 5);
    f.agreed(OLD, &sha(b"hello"));
    f.trash_queued(OLD);
    f.db.record_operation_attempt("trash-op", 1, 0, Some("offline")).unwrap();
    f.write("a.txt", b"hello");
    f.bridge.trash_hold.scans_run(true);
    f.bridge.process_due_operations(&f.root, 200).await.unwrap();
    assert_eq!(f.db.get_operation("trash-op").unwrap().unwrap().attempts, 1, "no try was made");
    f.scan();
    assert_ne!(f.status(OLD), FileStatus::Trashing);
    assert!(f.ops().iter().all(|op| op.kind != OperationKind::TrashFile), "{:?}", f.ops());
    assert!(f.at("a.txt").is_empty(), "no new file: {:?}", f.ops());
}

/// A deleted file is back at `a.txt`, and its delete was tried without a connection.
fn put_back(f: &Fixture, bytes: &[u8]) -> PathBuf {
    f.file(OLD, "a.txt", None, FileStatus::Trashing, 5);
    f.agreed(OLD, &sha(b"hello"));
    f.trash_queued(OLD);
    f.db.record_operation_attempt("trash-op", 1, 0, Some("offline")).unwrap();
    f.bridge.trash_hold.scans_run(true);
    f.write("a.txt", bytes)
}

/// One whole scan that ends well, as the scan loop does it.
fn look(f: &Fixture, memo: &mut ScanMemo) {
    let began = Instant::now();
    run_one_scan_with(&f.bridge, &f.root, memo);
    f.bridge.trash_hold.look_ended(began, memo.unjudged.clone());
}

#[tokio::test]
async fn a_delete_waits_while_the_file_at_its_place_cannot_be_read() {
    let f = Fixture::new();
    let path = put_back(&f, b"hello");
    unreadable(&path);
    let mut memo = ScanMemo::default();
    for _ in 0..2 {
        f.bridge.process_due_operations(&f.root, 200).await.unwrap();
        look(&f, &mut memo);
        assert_eq!(memo.unjudged.len(), 1);
    }
    f.bridge.process_due_operations(&f.root, 200).await.unwrap();
    assert_eq!(f.db.get_operation("trash-op").unwrap().unwrap().attempts, 1, "no try was made");
    assert_eq!(f.status(OLD), FileStatus::Trashing);
    // The program lets go.
    ordinary(&path);
    look(&f, &mut memo);
    assert!(memo.unjudged.is_empty());
    assert_ne!(f.status(OLD), FileStatus::Trashing, "the same item");
    assert!(f.ops().iter().all(|op| op.kind != OperationKind::TrashFile), "{:?}", f.ops());
    assert!(f.at("a.txt").is_empty(), "no new file: {:?}", f.ops());
}

/// A program that shares nothing: the entry can be told apart, its bytes cannot be read.
#[cfg(target_os = "windows")]
#[test]
fn a_file_whose_bytes_cannot_be_read_is_not_judged() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let f = Fixture::new();
    let path = ordinary(&put_back(&f, b"hello"));
    let mut memo = ScanMemo::default();
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
    look(&f, &mut memo);
    assert_eq!(memo.unjudged.len(), 1);
    assert_eq!(f.status(OLD), FileStatus::Trashing);
    drop(held);
    look(&f, &mut memo);
    assert!(memo.unjudged.is_empty());
    assert_ne!(f.status(OLD), FileStatus::Trashing);
}

#[test]
fn a_delete_waits_a_day_at_most_for_a_file_that_cannot_be_read() {
    let f = Fixture::new();
    let path = put_back(&f, b"hello");
    unreadable(&path);
    let hold = &f.bridge.trash_hold;
    let seen = Instant::now();
    assert!(hold.waits_for_a_look_at("trash-op", &path, seen));
    look(&f, &mut ScanMemo::default());
    let day = trash_hold::HELD_WITHIN;
    assert!(hold.waits_for_a_look_at("trash-op", &path, seen + day - Duration::from_secs(1)));
    assert!(!hold.waits_for_a_look_at("trash-op", &path, seen + day));
    assert!(!hold.waits_for_a_look_at("trash-op", &path, seen + day), "a failed try waits no second day");
}

#[test]
fn a_delete_whose_place_was_judged_goes_whatever_else_cannot_be_read() {
    let f = Fixture::new();
    let path = put_back(&f, b"other bytes");
    unreadable(&f.write("b.txt", b"of no deleted item"));
    let hold = &f.bridge.trash_hold;
    assert!(hold.waits_for_a_look("trash-op", &path));
    let mut memo = ScanMemo::default();
    look(&f, &mut memo);
    assert!(memo.unjudged.is_empty());
    assert!(!hold.waits_for_a_look("trash-op", &path));
}

#[test]
fn a_file_of_the_same_size_in_a_remade_folder_is_a_new_file() {
    let f = Fixture::new();
    f.folder(OLD, "Reports", None, FileStatus::Trashing);
    f.file(OLD_CHILD, "Reports/a.txt", Some(OLD), FileStatus::Trashing, 5);
    f.write("Reports/a.txt", b"other");
    f.scan();
    let live = f.db.get_file_by_path("Reports").unwrap().unwrap();
    let ops = f.at("Reports/a.txt");
    assert_eq!(ops.len(), 1);
    assert_ne!(ops[0].file_id.as_deref(), Some(OLD_CHILD));
    assert_eq!(ops[0].parent_id.as_deref(), Some(live.file_id.as_str()));
}

// 3. Changes of the new item.

#[test]
fn an_edit_of_the_new_file_is_sent_for_the_new_file() {
    let f = Fixture::new();
    f.file(OLD, "a.txt", None, FileStatus::Trashing, 5);
    f.agreed(OLD, &sha(b"first"));
    f.file(NEW, "a.txt", None, FileStatus::Local, 6);
    f.agreed(NEW, &sha(b"second"));
    f.write("a.txt", b"edited bytes");
    f.scan();
    let ops = f.ops();
    assert_eq!(ops.len(), 1, "{ops:?}");
    assert_eq!(ops[0].file_id.as_deref(), Some(NEW));
}

/// Bytes that happen to be the trashed file's old ones, saved over the new file, are an edit of the new one.
#[test]
fn the_trashed_files_bytes_saved_over_the_new_file_are_an_edit_of_it() {
    let f = Fixture::new();
    f.file(OLD, "a.txt", None, FileStatus::Trashing, 5);
    f.agreed(OLD, &sha(b"first"));
    f.file(NEW, "a.txt", None, FileStatus::Local, 6);
    f.agreed(NEW, &sha(b"second"));
    f.write("a.txt", b"first");
    f.scan();
    let ops = f.ops();
    assert_eq!(ops.len(), 1, "{ops:?}");
    assert_eq!(ops[0].file_id.as_deref(), Some(NEW));
}

#[tokio::test]
async fn deleting_the_new_file_trashes_the_new_file() {
    let f = Fixture::new();
    f.file(OLD, "a.txt", None, FileStatus::Trashing, 5);
    f.file(NEW, "a.txt", None, FileStatus::Local, 6);
    f.deleted(&f.root.join("a.txt"), None).await;
    let ops = f.ops();
    assert_eq!(ops.len(), 1);
    assert_eq!((ops[0].kind.clone(), ops[0].file_id.as_deref()), (OperationKind::TrashFile, Some(NEW)));
    assert_eq!(f.status(NEW), FileStatus::Trashing);
}

#[tokio::test]
async fn deleting_at_the_path_of_a_trashed_item_alone_queues_nothing() {
    let f = Fixture::new();
    f.file(OLD, "a.txt", None, FileStatus::Trashing, 5);
    f.deleted(&f.root.join("a.txt"), None).await;
    assert!(f.ops().is_empty(), "it is in the trash already");
}

#[tokio::test]
async fn deleting_a_leftover_of_the_trashed_file_leaves_the_new_one() {
    let f = Fixture::new();
    f.file(OLD, "a.txt", None, FileStatus::Trashing, 5);
    f.file(NEW, "a.txt", None, FileStatus::CloudOnly, 6);
    f.deleted(&f.root.join("a.txt"), Some(OLD)).await;
    assert!(f.ops().is_empty(), "{:?}", f.ops());
    assert_eq!(f.status(NEW), FileStatus::CloudOnly);
}

/// The placeholder names the item: with two live files at one path (a restore beside a new one) the deleted one goes.
#[tokio::test]
async fn a_delete_acts_on_the_item_its_placeholder_names() {
    let f = Fixture::new();
    f.file(OLD, "a.txt", None, FileStatus::CloudOnly, 5);
    f.file(NEW, "a.txt", None, FileStatus::Local, 6);
    f.deleted(&f.root.join("a.txt"), Some(NEW)).await;
    let ops = f.ops();
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].file_id.as_deref(), Some(NEW));
    assert_eq!(f.status(OLD), FileStatus::CloudOnly);
}

#[tokio::test]
async fn renaming_the_new_file_renames_the_new_file() {
    let f = Fixture::new();
    f.file(OLD, "a.txt", None, FileStatus::Trashing, 5);
    f.file(NEW, "a.txt", None, FileStatus::Local, 6);
    let to = f.write("b.txt", b"second");
    f.renamed(&f.root.join("a.txt"), &to, None).await;
    let ops = f.ops();
    assert_eq!(ops.len(), 1);
    assert_eq!((ops[0].kind.clone(), ops[0].file_id.as_deref()), (OperationKind::RenameFile, Some(NEW)));
    assert_eq!((f.path_of(NEW).as_str(), f.path_of(OLD).as_str()), ("b.txt", "a.txt"));
}

#[tokio::test]
async fn renaming_a_leftover_of_the_trashed_file_leaves_the_new_one() {
    let f = Fixture::new();
    f.file(OLD, "a.txt", None, FileStatus::Trashing, 5);
    f.file(NEW, "a.txt", None, FileStatus::CloudOnly, 6);
    f.renamed(&f.root.join("a.txt"), &f.root.join("b.txt"), Some(OLD)).await;
    assert!(f.ops().is_empty(), "{:?}", f.ops());
    assert_eq!(f.path_of(NEW), "a.txt");
}

#[tokio::test]
async fn a_file_renamed_to_a_trashed_files_name_moves_its_row() {
    let f = Fixture::new();
    f.file(OLD, "b.txt", None, FileStatus::Trashing, 5);
    f.file(NEW, "a.txt", None, FileStatus::Local, 6);
    let to = f.write("b.txt", b"second");
    f.renamed(&f.root.join("a.txt"), &to, None).await;
    assert_eq!(f.ops()[0].file_id.as_deref(), Some(NEW));
    assert_eq!(f.path_of(NEW), "b.txt", "a new file at a.txt is a new file at once");
    assert_eq!(f.db.get_file_by_path("b.txt").unwrap().unwrap().file_id, NEW);
}

#[tokio::test]
async fn a_file_moved_into_a_remade_folder_moves_into_the_new_folder() {
    let f = Fixture::new();
    f.folder(OLD, "Reports", None, FileStatus::Trashing);
    f.file(NEW, "a.txt", None, FileStatus::Local, 6);
    let to = f.write("Reports/a.txt", b"second");
    f.renamed(&f.root.join("a.txt"), &to, None).await;
    let live = f.db.get_file_by_path("Reports").unwrap().unwrap();
    assert_ne!(live.file_id, OLD);
    let moved: Vec<_> = f.ops().into_iter().filter(|op| op.file_id.as_deref() == Some(NEW)).collect();
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].kind, OperationKind::MoveFile);
    assert_eq!(moved[0].parent_id.as_deref(), Some(live.file_id.as_str()));
    assert_eq!(f.path_of(NEW), "Reports/a.txt");
}

/// The entry an item left at its old place (it moved elsewhere, and its new entry is there) is not the item.
#[tokio::test]
async fn deleting_what_a_moved_item_left_behind_does_not_trash_it() {
    let f = Fixture::new();
    f.file(OLD, "Moved/a.txt", None, FileStatus::CloudOnly, 5);
    f.file(NEW, "a.txt", None, FileStatus::Local, 6);
    let now_at = f.write("Moved/a.txt", b"hello");
    names(&now_at, OLD);
    f.deleted(&f.root.join("a.txt"), Some(OLD)).await;
    assert!(f.ops().is_empty(), "{:?}", f.ops());
}

/// The rows in a folder just renamed moved with it: what is deleted in it is the item its placeholder names.
#[tokio::test]
async fn deleting_an_item_whose_row_is_behind_trashes_that_item() {
    let f = Fixture::new();
    f.folder(NEW_CHILD, "Before", None, FileStatus::Local);
    f.file(NEW, "Before/a.txt", Some(NEW_CHILD), FileStatus::Local, 6);
    fs::create_dir_all(f.root.join("After")).unwrap();
    names(&f.root.join("After"), NEW_CHILD);
    f.renamed(&f.root.join("Before"), &f.root.join("After"), Some(NEW_CHILD)).await;
    assert_eq!(f.path_of(NEW), "After/a.txt");
    f.deleted(&f.root.join("After/a.txt"), Some(NEW)).await;
    let trashed: Vec<_> = f.ops().into_iter().filter(|op| op.kind == OperationKind::TrashFile).collect();
    assert_eq!(trashed.len(), 1);
    assert_eq!(trashed[0].file_id.as_deref(), Some(NEW));
}

/// An old child left live inside a folder deleted in Explorer was matched to a file of the folder made again.
#[tokio::test]
async fn a_folder_deleted_in_explorer_takes_everything_in_it_to_the_trash_view() {
    let f = Fixture::new();
    f.folder(NEW, "Reports", None, FileStatus::Local);
    f.file(NEW_CHILD, "Reports/a.txt", Some(NEW), FileStatus::Local, 6);
    f.deleted(&f.root.join("Reports"), None).await;
    assert_eq!(f.status(NEW), FileStatus::Trashing);
    assert_eq!(f.status(NEW_CHILD), FileStatus::Trashing);
    assert_eq!(f.ops().len(), 1, "one trash, the folder's");
}

/// What the person moved into the app's own folder for shared items goes back, so the folder it came from is not trashed
/// with it when that is removed right after.
#[tokio::test]
async fn a_folder_whose_item_is_to_be_put_back_is_not_trashed_with_it() {
    let f = Fixture::new();
    let folder = crate::shared_container::beside("Shared with me", NEW);
    let child = format!("{folder}/a.txt");
    f.folder(NEW, &folder, None, FileStatus::Local);
    f.file(NEW_CHILD, &child, Some(NEW), FileStatus::Local, 6);
    let from = f.root.join(&child);
    let to = f.write("Shared with me/a.txt", b"synced");
    names(&to, NEW_CHILD);
    f.renamed(&from, &to, Some(NEW_CHILD)).await;
    f.deleted(&f.root.join(&folder), Some(NEW)).await;
    assert!(f.ops().is_empty(), "nothing is sent");
    assert_eq!(f.status(NEW), FileStatus::CloudOnly, "it is made again");
    assert_eq!(f.status(NEW_CHILD), FileStatus::Local);
    assert_eq!(f.path_of(NEW_CHILD), child);
    assert_eq!(f.db.disk_path_of(NEW_CHILD, &child).unwrap(), "Shared with me/a.txt");
}

/// An own item moved into a folder somebody else shared goes back, so the folder it came from is not trashed with it.
#[tokio::test]
async fn a_folder_whose_item_was_moved_into_a_shared_folder_is_not_trashed_with_it() {
    let f = Fixture::new();
    f.folder(NEW, "Docs", None, FileStatus::Local);
    f.file(NEW_CHILD, "Docs/a.txt", Some(NEW), FileStatus::Local, 6);
    f.folder(OLD, "Shared with me/Team", None, FileStatus::Local);
    let mut share = f.db.get_file_contract_state(OLD).unwrap().unwrap();
    share.namespace = Namespace::SharedWithMe;
    share.shared_root_id = Some(OLD.into());
    share.permission_bits = i64::MAX;
    f.db.set_file_contract_state(&share).unwrap();
    let to = f.write("Shared with me/Team/a.txt", b"synced");
    names(&to, NEW_CHILD);
    f.renamed(&f.root.join("Docs/a.txt"), &to, Some(NEW_CHILD)).await;
    f.deleted(&f.root.join("Docs"), Some(NEW)).await;
    assert!(f.ops().is_empty(), "nothing is sent");
    assert_eq!(f.status(NEW), FileStatus::CloudOnly, "it is made again");
    assert_eq!(f.path_of(NEW_CHILD), "Docs/a.txt");
    assert_eq!(f.db.disk_path_of(NEW_CHILD, "Docs/a.txt").unwrap(), "Shared with me/Team/a.txt");
}

/// 7. Hundreds of rows of trashed items: one pass right after the update makes the new folder and sends every file.
#[test]
fn hundreds_of_trashed_rows_do_not_hold_up_a_remade_folder() {
    let f = Fixture::new();
    f.folder(OLD, "Reports", None, FileStatus::Trashing);
    for n in 0..800 {
        let id = format!("00000000-0000-4000-8000-0000001{n:05}");
        f.file(&id, &format!("Reports/{n}.txt"), Some(OLD), FileStatus::Trashing, 5);
    }
    for n in 0..20 {
        f.write(&format!("Reports/{n}.txt"), b"hello");
    }
    f.scan();
    let live = f.db.get_file_by_path("Reports").unwrap().unwrap();
    let sent: Vec<_> = f.ops().into_iter().filter(|op| op.kind == OperationKind::UploadVersion).collect();
    assert_eq!(sent.len(), 20);
    assert!(sent.iter().all(|op| op.parent_id.as_deref() == Some(live.file_id.as_str())));
}

/// A change journal that names only deleted files, by their file ids.
struct Journal(std::collections::BTreeSet<u64>);

impl crate::watcher::ChangeFeed for Journal {
    fn take(&mut self) -> crate::watcher::Changes {
        crate::watcher::Changes::Nothing
    }
    fn take_deleted(&mut self) -> std::collections::BTreeSet<u64> {
        std::mem::take(&mut self.0)
    }
}

/// The file ids of what the scan found settled.
fn file_ids(memo: &ScanMemo) -> std::collections::BTreeSet<u64> {
    memo.settled.values().filter_map(|(disk, _)| disk.entry_id()).collect()
}

/// 0.9.5: of 300 files deleted, one delete's event never came; the change journal names every delete, and the next
/// scan queues the one whose event was dropped, as if it had come, and nothing twice.
#[tokio::test]
async fn a_delete_whose_event_was_dropped_is_queued_by_the_next_scan() {
    let f = Fixture::new();
    crate::unknown_check::identity_for_tests::ordinary_in(&f.root);
    let id = |n: usize| format!("00000000-0000-4000-8000-0000002{n:05}");
    let rel = |n: usize| format!("Bulk/f{n:03}.txt");
    for n in 0..300 {
        let bytes = format!("file-{n}");
        f.file(&id(n), &rel(n), None, FileStatus::Local, bytes.len() as i64);
        f.write(&rel(n), bytes.as_bytes());
        f.agreed(&id(n), &sha(bytes.as_bytes()));
    }
    let mut memo = ScanMemo::default();
    scan_tick(&f.bridge, &f.root, &mut memo, &mut crate::watcher::NoFeed);
    let all = file_ids(&memo);
    assert_eq!(all.len(), 300);
    for n in 0..300 {
        fs::remove_file(f.root.join(rel(n))).unwrap();
    }
    for n in 0..299 {
        f.deleted(&f.root.join(rel(n)), None).await;
    }
    let queued: Vec<_> = f.ops().into_iter().filter(|op| op.kind == OperationKind::TrashFile).collect();
    assert_eq!(queued.len(), 299, "299 events came");
    assert_eq!(f.status(&id(299)), FileStatus::Local, "its event was dropped");
    let mut feed = Journal(all);
    scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);
    for n in 0..300 {
        assert_eq!(f.status(&id(n)), FileStatus::Trashing, "file {n} is in the Trash");
    }
    let queued: Vec<_> = f.ops().into_iter().filter(|op| op.kind == OperationKind::TrashFile).collect();
    assert_eq!(queued.len(), 300, "300 trashes, none twice");
    let ids: std::collections::BTreeSet<_> = queued.iter().filter_map(|op| op.file_id.clone()).collect();
    assert_eq!(ids.len(), 300);
}

/// `path` as a pass that found it settled remembers it.
fn settled_at(f: &Fixture, memo: &mut ScanMemo, path: &Path) -> u64 {
    let rel = crate::engine_bridge::relative_db_path(&f.root, path).unwrap();
    let row = row_stamp_at(&f.db, &rel).unwrap();
    let disk = DiskStamp::of_path(path, &fs::symlink_metadata(path).unwrap());
    memo.settled.insert(path_key(path), (disk, row));
    memo.entries.saw(path, &disk, row);
    disk.entry_id().unwrap()
}

/// 0.9.9: the id an entry names is kept letter for letter, whatever its form.
#[test]
fn the_id_of_an_entry_is_given_back_as_it_was() {
    let f = Fixture::new();
    let upper = "00000000-0000-4000-8000-0000000E0001";
    let braced = format!("{{{NEW}}}");
    let plain = NEW.replace('-', "");
    for (n, id) in [NEW, upper, &braced, &plain, "local:7", ""].into_iter().enumerate() {
        let path = f.write(&format!("{n}.txt"), b"x");
        names(&path, id);
        let disk = DiskStamp::of_path(&path, &fs::symlink_metadata(&path).unwrap());
        let mut memo = ScanMemo::default();
        memo.entries.saw(&path, &disk, 1);
        assert!(memo.entries.knows(&disk, 1), "{id}");
        assert!(!memo.entries.knows(&disk, 2), "{id}: another row is there");
        assert_eq!(memo.entries.id_of(disk.entry_id().unwrap()).as_deref(), Some(id));
    }
}

/// 0.9.9: which of two places an ordinary file was deleted at is not known: it is not trashed.
#[tokio::test]
async fn an_ordinary_file_with_a_second_hard_link_is_not_trashed() {
    let f = Fixture::new();
    crate::unknown_check::identity_for_tests::ordinary_in(&f.root);
    f.file(OLD, "a.txt", None, FileStatus::Local, 6);
    f.file(NEW, "b.txt", None, FileStatus::Local, 6);
    let (a, b) = (f.write("a.txt", b"second"), f.root.join("b.txt"));
    fs::hard_link(&a, &b).unwrap();
    let mut memo = ScanMemo::default();
    let file = settled_at(&f, &mut memo, &a);
    assert_eq!(settled_at(&f, &mut memo, &b), file, "one file");
    fs::remove_file(&a).unwrap();
    // Seen again at the place that is left: it had two all the same.
    settled_at(&f, &mut memo, &b);
    fs::remove_file(&b).unwrap();
    let gone = std::collections::BTreeSet::from([file]);
    assert!(last_places(&f.bridge, &f.root, &memo, &gone).is_empty());
    scan_tick(&f.bridge, &f.root, &mut memo, &mut Journal(gone));
    assert!(f.ops().iter().all(|op| op.kind != OperationKind::TrashFile), "{:?}", f.ops());
}

/// 0.9.9: a file renamed and then deleted is found at its last place, an ordinary one and a placeholder.
#[tokio::test]
async fn a_file_renamed_and_then_deleted_is_found_at_its_last_place() {
    for placeholder in [false, true] {
        let f = Fixture::new();
        crate::unknown_check::identity_for_tests::ordinary_in(&f.root);
        f.file(NEW, "a.txt", None, FileStatus::Local, 6);
        f.agreed(NEW, &sha(b"second"));
        let (a, b) = (f.write("a.txt", b"second"), f.root.join("b.txt"));
        if placeholder {
            names(&a, NEW);
            names(&b, NEW);
        }
        let mut memo = ScanMemo::default();
        let file = settled_at(&f, &mut memo, &a);
        fs::rename(&a, &b).unwrap();
        f.renamed(&a, &b, placeholder.then_some(NEW)).await;
        assert_eq!(f.path_of(NEW), "b.txt");
        assert_eq!(settled_at(&f, &mut memo, &b), file, "the same file");
        fs::remove_file(&b).unwrap();
        let gone = std::collections::BTreeSet::from([file]);
        let places = last_places(&f.bridge, &f.root, &memo, &gone);
        assert_eq!(places.get(&file), Some(&b), "placeholder: {placeholder}");
        scan_tick(&f.bridge, &f.root, &mut memo, &mut Journal(gone));
        assert_eq!(f.status(NEW), FileStatus::Trashing, "placeholder: {placeholder}");
    }
}

/// What Windows tells of a Delete in Explorer: a move into the Recycle Bin of the drive.
fn to_the_bin(path: &Path, id: &str) -> crate::watcher::driver::NotifyEvent {
    crate::watcher::driver::NotifyEvent::Rename {
        source: path.to_path_buf(),
        target: PathBuf::from("$Recycle.Bin").join("S-1").join("$RABC.txt"),
        file_id: Some(id.into()),
        by_this_process: false,
    }
}

/// 0.9.5: a file renamed elsewhere, deleted here at its old name and put back at once. The item gets its entry at the new
/// name at the next tick, and the ordinary file Windows gave back is a new file at the old one. Both ways Windows tells
/// of the delete, and the one that comes before the file is back.
#[tokio::test]
async fn a_file_put_back_while_it_was_renamed_elsewhere_is_a_new_file_beside_its_item() {
    for told in ["delete", "move", "early"] {
        let f = Fixture::new();
        f.file(NEW, "a.txt", None, FileStatus::Local, 6);
        f.file(NEW, "b.txt", None, FileStatus::Local, 6);
        f.agreed(NEW, &sha(b"second"));
        assert_eq!(f.db.disk_path_of(NEW, "b.txt").unwrap(), "a.txt", "{told}: its entry is not moved yet");
        let path = f.root.join("a.txt");
        if told == "early" {
            f.deleted(&path, Some(NEW)).await;
            f.write("a.txt", b"second");
            f.scan();
        } else {
            f.write("a.txt", b"second");
            if told == "delete" {
                f.deleted(&path, Some(NEW)).await;
            } else {
                assert!(crate::watcher::local_folders::as_delete(&f.bridge, &f.root, to_the_bin(&path, NEW)).is_none());
            }
        }

        assert_eq!(f.status(NEW), FileStatus::CloudOnly, "{told}: the next placeholder pass makes it");
        assert_eq!(f.path_of(NEW), "b.txt", "{told}");
        assert!(f.db.moved_place(NEW).unwrap().is_none(), "{told}: nothing holds that up");
        let sent = f.at("a.txt");
        assert_eq!(sent.len(), 1, "{told}: the file is sent once: {:?}", f.ops());
        assert_ne!(sent[0].file_id.as_deref(), Some(NEW), "{told}: as a new one");
        assert_eq!(f.ops().len(), 1, "{told}: nothing is trashed");
    }
}

/// Other bytes at the old place are a program's save: they stay the item's, and nothing is made beside it.
#[tokio::test]
async fn a_save_at_the_old_place_of_a_file_renamed_elsewhere_is_no_file_put_back() {
    let f = Fixture::new();
    f.file(NEW, "a.txt", None, FileStatus::Local, 6);
    f.file(NEW, "b.txt", None, FileStatus::Local, 6);
    f.agreed(NEW, &sha(b"second"));
    let path = f.write("a.txt", b"second, and more");
    f.deleted(&path, Some(NEW)).await;
    assert_eq!(f.status(NEW), FileStatus::Local);
    assert!(f.db.moved_place(NEW).unwrap().is_some());
    assert!(f.ops().is_empty(), "{:?}", f.ops());
}

/// Until the first walk of a run ended only new items get an entry, and the ones whose own entry was deleted since.
#[test]
fn an_item_whose_entry_was_deleted_does_not_wait_for_the_first_walk() {
    let f = Fixture::new();
    f.file(OLD, "a.txt", None, FileStatus::CloudOnly, 5);
    f.file(NEW, "b.txt", None, FileStatus::CloudOnly, 6);
    let gone = || std::collections::BTreeSet::from([NEW.to_string()]);
    let only_it = std::collections::HashSet::from([NEW.to_string()]);
    assert_eq!(f.db.placeable_with(Some(i64::MAX), gone()).unwrap(), only_it);
    assert_eq!(f.db.placeable_with(None, gone()).unwrap(), only_it);
}

/// 0.9.5: a folder put back whose restore the account did not get yet: a list without it takes nothing of it away, and
/// when it was deleted for good meanwhile its files are left on this PC, as those of an item in the Trash are.
#[tokio::test]
async fn a_folder_put_back_and_deleted_for_good_meanwhile_keeps_its_files_here() {
    let f = Fixture::new();
    f.folder(OLD, "Reports", None, FileStatus::Local);
    f.file(OLD_CHILD, "Reports/a.txt", Some(OLD), FileStatus::Local, 5);
    f.agreed(OLD_CHILD, &sha(b"hello"));
    f.write("Reports/a.txt", b"hello");
    f.deleted(&f.root.join("Reports"), None).await;
    f.db.remove_operation(&f.ops()[0].op_id).unwrap();
    names(&f.root.join("Reports"), OLD);
    assert!(f.bridge.undo_delete_at(&f.root, &f.root.join("Reports")));
    assert_eq!(f.status(OLD_CHILD), FileStatus::Local, "live again");

    let listed = std::collections::HashSet::from([NEW.to_string()]);
    assert!(f.db.prune_absent(&listed, i64::MAX).unwrap().is_empty(), "the account was not asked yet");
    assert_eq!(f.status(OLD_CHILD), FileStatus::Local);

    let gone = f.db.delete_file_subtree(OLD).unwrap();
    assert_eq!(gone.len(), 2);
    assert!(gone.iter().all(|row| row.was_trashing), "what was put back is not removed: {gone:?}");
}

/// 0.9.5: the journal names every delete, also the ones that are no wish of the person or were handled already. Only the
/// file that is gone without a word goes to the Trash, and the item its entry named, not another one at its place.
#[tokio::test]
async fn a_delete_the_journal_names_trashes_nothing_that_is_not_certain() {
    let f = Fixture::new();
    crate::unknown_check::identity_for_tests::ordinary_in(&f.root);
    let id = |n: usize| format!("00000000-0000-4000-8000-0000003{n:05}");
    let gone = ["lost.txt", "told.txt", "engine.txt", "back.txt", "changed.txt", "named.txt"];
    for (n, rel) in gone.iter().enumerate() {
        f.file(&id(n), rel, None, FileStatus::Local, rel.len() as i64);
        f.write(rel, rel.as_bytes());
        f.agreed(&id(n), &sha(rel.as_bytes()));
    }
    let named = f.root.join("named.txt");
    names(&named, &id(5));
    let mut memo = ScanMemo::default();
    scan_tick(&f.bridge, &f.root, &mut memo, &mut crate::watcher::NoFeed);
    let mut feed = Journal(file_ids(&memo));
    assert_eq!(feed.0.len(), gone.len());
    for rel in gone {
        fs::remove_file(f.root.join(rel)).unwrap();
    }
    // Its event came, and was dropped or refused.
    note_delete_told(&f.root.join("told.txt"));
    // The engine took it away to make it again, and the event used its word up.
    suppress_engine_delete(&f.root.join("engine.txt"));
    assert!(take_engine_delete_suppressed(&f.root.join("engine.txt")));
    // Something is there again.
    f.write("back.txt", b"back.txt");
    // The row is not the one the scan saw.
    f.file(&id(4), "changed.txt", None, FileStatus::Local, 12);
    scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);
    let trashed: std::collections::BTreeSet<_> = f
        .ops()
        .into_iter()
        .filter(|op| op.kind == OperationKind::TrashFile)
        .filter_map(|op| op.file_id)
        .collect();
    assert_eq!(trashed, std::collections::BTreeSet::from([id(0), id(5)]), "{:?}", f.ops());
}

/// 0.9.5: a folder is put back after its delete reached the account, deleted again and put back again before anything
/// was sent: the account still has it in the Trash from the first delete, so it is asked for the folder all the same.
#[tokio::test]
async fn a_folder_put_back_twice_is_still_asked_for() {
    let f = Fixture::new();
    f.folder(OLD, "Reports", None, FileStatus::Local);
    f.file(OLD_CHILD, "Reports/a.txt", Some(OLD), FileStatus::Local, 5);
    f.agreed(OLD_CHILD, &sha(b"hello"));
    f.write("Reports/a.txt", b"hello");
    let reports = f.root.join("Reports");
    f.deleted(&reports, None).await;
    f.db.remove_operation(&f.ops()[0].op_id).unwrap();
    names(&reports, OLD);
    assert!(f.bridge.undo_delete_at(&f.root, &reports));
    assert_eq!(f.ops()[0].kind, OperationKind::RestoreFile);
    f.deleted(&reports, None).await;
    assert!(f.ops().iter().all(|op| op.kind == OperationKind::TrashFile), "{:?}", f.ops());
    assert!(f.bridge.undo_delete_at(&f.root, &reports));
    let ops = f.ops();
    assert_eq!(ops.len(), 1, "{ops:?}");
    assert_eq!((ops[0].kind.clone(), ops[0].file_id.as_deref()), (OperationKind::RestoreFile, Some(OLD)));
}

/// 0.9.5: a folder in another was put back after its delete was sent, and before the account was asked for it the folder
/// around it is deleted, that is sent, and it is put back too: the account is asked for both, the outer one first.
#[tokio::test]
async fn a_folder_put_back_inside_one_put_back_later_is_still_asked_for() {
    let f = Fixture::new();
    const INNER: &str = "0a950000-0000-4000-8000-00000000000a";
    f.folder(OLD, "Reports", None, FileStatus::Local);
    f.folder(INNER, "Reports/May", Some(OLD), FileStatus::Local);
    f.file(OLD_CHILD, "Reports/May/a.txt", Some(INNER), FileStatus::Local, 5);
    f.agreed(OLD_CHILD, &sha(b"hello"));
    f.write("Reports/May/a.txt", b"hello");
    let (reports, may) = (f.root.join("Reports"), f.root.join("Reports/May"));
    f.deleted(&may, None).await;
    f.db.remove_operation(&f.ops()[0].op_id).unwrap();
    names(&may, INNER);
    assert!(f.bridge.undo_delete_at(&f.root, &may));
    f.deleted(&reports, None).await;
    let ops = f.ops();
    assert_eq!(ops.len(), 1, "{ops:?}");
    assert_eq!((ops[0].kind.clone(), ops[0].file_id.as_deref()), (OperationKind::TrashFile, Some(OLD)));
    f.db.remove_operation(&ops[0].op_id).unwrap();
    names(&reports, OLD);
    assert!(f.bridge.undo_delete_at(&f.root, &reports));
    let ops = f.ops();
    let asked: Vec<_> = ops.iter().map(|op| (op.kind.clone(), op.file_id.as_deref())).collect();
    assert_eq!(asked, [(OperationKind::RestoreFile, Some(OLD)), (OperationKind::RestoreFile, Some(INNER))]);
}
