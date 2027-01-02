//! 0.9.3: a queued change whose folder is in the Trash is not sent for ever, and goes up once its folder is right.

use super::*;
use crate::api_client::{ParentChange, ParentTrashed};
use crate::state_db::{ItemKind, Namespace};

const OLD: &str = "00000000-0000-4000-8000-0000000d0001";
const NEW: &str = "00000000-0000-4000-8000-0000000e0001";
const FILE: &str = "00000000-0000-4000-8000-0000000e0002";
const SUB: &str = "00000000-0000-4000-8000-0000000e0003";
const HOME: &str = "00000000-0000-4000-8000-0000000e0004";
/// Nothing answers there: a request fails and leaves another error than the stop does.
const NO_SERVER: &str = "http://127.0.0.1:9";

struct Fixture {
    bridge: EngineBridge,
    root: PathBuf,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn new(url: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("sync-root");
        std::fs::create_dir_all(&root).unwrap();
        let bridge = test_bridge_with_api(&dir.path().join("state.db"), url.into(), [9u8; 32]);
        bridge.db.set_sync_cursor(1).unwrap();
        Self {
            bridge,
            root,
            _dir: dir,
        }
    }

    fn row(&self, id: &str, path: &str, parent: Option<&str>, kind: ItemKind, status: FileStatus, version: i64) {
        self.bridge
            .db
            .upsert_file_with_contract(
                &FileEntry {
                    file_id: id.into(),
                    path: path.into(),
                    status,
                    size_bytes: 5,
                    modified_at: 1,
                    content_hash: None,
                    remote_updated_at: version,
                    parent_id: None,
                    item_kind: kind.clone(),
                },
                |contract| {
                    contract.namespace = Namespace::MyFiles;
                    contract.parent_id = parent.map(str::to_string);
                    contract.item_kind = kind.clone();
                    contract.current_version = version;
                },
            )
            .unwrap();
    }

    fn trashed_reports(&self) {
        self.row(OLD, "Reports", None, ItemKind::Folder, FileStatus::Trashing, 1);
    }

    fn queue(&self, op: &PendingOperation) {
        self.bridge.db.enqueue_operation(op).unwrap();
    }

    fn op(&self, op_id: &str) -> PendingOperation {
        self.bridge.db.get_operation(op_id).unwrap().unwrap()
    }

    fn entry(&self, id: &str) -> FileEntry {
        self.bridge.db.get_file(id).unwrap().unwrap()
    }

    fn write(&self, rel: &str) {
        let path = self.root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"hello").unwrap();
    }

    async fn repair(&self) -> StrandedOps {
        self.bridge.repair_ops_under_trashed(&self.root, 500).await.unwrap()
    }

    fn live_reports(&self) -> String {
        let row = self.bridge.db.get_file_by_path("Reports").unwrap().unwrap();
        assert_ne!(row.status, FileStatus::Trashing, "a live folder has the name");
        row.file_id
    }
}

fn op(op_id: &str, kind: OperationKind, file_id: &str, target: &str, metadata: serde_json::Value) -> PendingOperation {
    PendingOperation {
        op_id: op_id.into(),
        kind,
        file_id: Some(file_id.into()),
        parent_id: Some(OLD.into()),
        target_path: Some(target.into()),
        metadata_json: Some(metadata.to_string()),
        payload_path: None,
        base_version: None,
        base_object_version_id: None,
        attempts: 0,
        max_attempts: 25,
        next_retry_at: 0,
        last_error: None,
        backup_source_key: None,
        created_at: 100,
        updated_at: 100,
    }
}

fn given_up(mut op: PendingOperation) -> PendingOperation {
    op.attempts = op.max_attempts;
    op.last_error = Some("HTTP status client error (404 Not Found)".into());
    op
}

fn create_sub() -> PendingOperation {
    let metadata = serde_json::json!({ "operation": "create_folder", "name_encrypted": "sealed" });
    op("sub", OperationKind::CreateFolder, SUB, "Reports/Q1", metadata)
}

/// A new file's upload, its staged copy on disk (Try again's own checks look for it).
fn create_file(f: &Fixture) -> PendingOperation {
    let staged = f.root.parent().unwrap().join("staged-copy");
    std::fs::write(&staged, b"hello").unwrap();
    let metadata = serde_json::json!({ "operation": "create_file", "name_encrypted": "sealed" });
    PendingOperation {
        payload_path: Some(staged.to_string_lossy().into_owned()),
        ..op("file", OperationKind::UploadVersion, FILE, "Reports/a.txt", metadata)
    }
}

fn move_into_reports(vacated_parent: Option<&str>) -> PendingOperation {
    let metadata = serde_json::json!({
        "operation": "metadata_update", "name_encrypted": "sealed", "local_rename": true,
        "vacated_path": "a.txt", "vacated_parent_id": vacated_parent,
    });
    op("move", OperationKind::MoveFile, FILE, "a.txt", metadata)
}

#[tokio::test]
async fn the_servers_parent_trashed_is_told_from_other_conflicts() {
    let refusal = |code: &str| ("409 Conflict".to_string(), serde_json::json!({ "error": code }));
    let server = SyncMockServer::start(vec![
        refusal("parent_trashed"),
        refusal("parent_trashed"),
        refusal("name_taken"),
    ]);
    let f = Fixture::new(&server.base_url);
    let api = f.bridge.api();
    let create = api.create_folder("sealed", Some(OLD), Some(SUB)).await.unwrap_err();
    let moved = api
        .update_metadata(FILE, Some("sealed"), ParentChange::to(Some(OLD)))
        .await
        .unwrap_err();
    for error in [&create, &moved] {
        assert!(engine_cause::<ParentTrashed>(error).is_some(), "{error}");
        assert_eq!(error_http_status(error), Some(409), "still read as a 409");
    }
    let other = api.create_folder("sealed", Some(OLD), Some(SUB)).await.unwrap_err();
    assert!(engine_cause::<ParentTrashed>(&other).is_none());
    server.finish();
}

#[tokio::test]
async fn a_change_into_a_trashed_folder_stops_without_a_request() {
    let f = Fixture::new(NO_SERVER);
    f.trashed_reports();
    f.row(SUB, "Reports/Q1", Some(OLD), ItemKind::Folder, FileStatus::Local, 0);
    f.queue(&create_sub());
    f.bridge.process_due_operations(&f.root, 200).await.unwrap();
    let op = f.op("sub");
    assert_eq!((op.attempts, op.last_error.as_deref()), (25, Some("parent_trashed")));
}

/// The refusal came before the pull said the folder is in the Trash: the usual retry, with its reason.
#[tokio::test]
async fn a_refusal_the_state_db_does_not_know_of_yet_is_retried() {
    let server = SyncMockServer::start(vec![(
        "409 Conflict".into(),
        serde_json::json!({ "error": "parent_trashed" }),
    )]);
    let f = Fixture::new(&server.base_url);
    f.row(OLD, "Reports", None, ItemKind::Folder, FileStatus::Local, 1);
    f.row(SUB, "Reports/Q1", Some(OLD), ItemKind::Folder, FileStatus::Local, 0);
    f.queue(&create_sub());
    f.bridge.process_due_operations(&f.root, 200).await.unwrap();
    let op = f.op("sub");
    assert_eq!(op.attempts, 1);
    assert!(op.last_error.unwrap().contains("the folder is in the Trash"));
    server.finish();
}

/// What 0.9.2 left: a folder made again over a trashed one, everything in it given up. One pass makes the folder and
/// the changes are due again, in it.
#[tokio::test]
async fn stranded_creates_get_a_new_folder_and_are_due_again() {
    let f = Fixture::new(NO_SERVER);
    f.trashed_reports();
    f.row(SUB, "Reports/Q1", Some(OLD), ItemKind::Folder, FileStatus::Local, 0);
    f.row(FILE, "Reports/a.txt", Some(OLD), ItemKind::File, FileStatus::Uploading, 0);
    f.write("Reports/a.txt");
    std::fs::create_dir_all(f.root.join("Reports/Q1")).unwrap();
    f.queue(&given_up(create_sub()));
    f.queue(&given_up(create_file(&f)));

    assert_eq!(f.repair().await.rehomed, 2);
    let live = f.live_reports();
    for (op_id, file_id) in [("sub", SUB), ("file", FILE)] {
        let op = f.op(op_id);
        assert_eq!(op.parent_id.as_deref(), Some(live.as_str()));
        assert_eq!((op.attempts, op.next_retry_at, op.last_error), (0, 500, None));
        assert_eq!(f.entry(file_id).parent_id.as_deref(), Some(live.as_str()));
    }
    assert_eq!(f.repair().await, StrandedOps::default(), "nothing twice");
}

#[tokio::test]
async fn stranded_changes_go_to_the_live_folder_that_has_the_name() {
    let f = Fixture::new(NO_SERVER);
    f.trashed_reports();
    f.row(NEW, "Reports", None, ItemKind::Folder, FileStatus::Local, 1);
    f.row(FILE, "Reports/a.txt", Some(OLD), ItemKind::File, FileStatus::Uploading, 0);
    f.write("Reports/a.txt");
    f.queue(&create_file(&f));
    assert_eq!(f.repair().await.rehomed, 1);
    assert_eq!(f.op("file").parent_id.as_deref(), Some(NEW));
}

/// Deleted with its folder before it went up: a later folder of the name does not bring it back.
#[tokio::test]
async fn a_change_whose_file_is_gone_from_disk_is_not_sent_into_a_new_folder() {
    let f = Fixture::new(NO_SERVER);
    f.trashed_reports();
    f.row(NEW, "Reports", None, ItemKind::Folder, FileStatus::Local, 1);
    f.row(FILE, "Reports/a.txt", Some(OLD), ItemKind::File, FileStatus::Uploading, 0);
    std::fs::create_dir_all(f.root.join("Reports")).unwrap();
    f.queue(&create_file(&f));
    assert_eq!(f.repair().await, StrandedOps::default());
    assert_eq!(f.op("file").parent_id.as_deref(), Some(OLD));
}

/// The scan judges a trashed row's place itself: sent from here too, the file would go up twice.
#[tokio::test]
async fn a_change_of_an_item_that_is_in_the_trash_is_left() {
    let f = Fixture::new(NO_SERVER);
    f.trashed_reports();
    f.row(FILE, "Reports/a.txt", Some(OLD), ItemKind::File, FileStatus::Trashing, 0);
    f.write("Reports/a.txt");
    f.queue(&create_file(&f));
    assert_eq!(f.repair().await, StrandedOps::default());
}

#[tokio::test]
async fn a_refused_move_and_a_later_edit_of_the_file_follow_the_new_folder() {
    let f = Fixture::new(NO_SERVER);
    f.trashed_reports();
    f.row(FILE, "Reports/a.txt", Some(OLD), ItemKind::File, FileStatus::Local, 3);
    f.write("Reports/a.txt");
    f.queue(&given_up(move_into_reports(None)));
    let edit = PendingOperation {
        base_version: Some(3),
        metadata_json: Some(serde_json::json!({ "operation": "modify", "name_encrypted": "sealed" }).to_string()),
        ..create_file(&f)
    };
    f.queue(&edit);
    assert_eq!(f.repair().await.rehomed, 2);
    let live = f.live_reports();
    assert_eq!(f.op("move").parent_id.as_deref(), Some(live.as_str()));
    assert_eq!(f.op("file").parent_id.as_deref(), Some(live.as_str()));
    assert_eq!(f.entry(FILE).parent_id.as_deref(), Some(live.as_str()));
}

/// An edit of a file that is in the trashed folder on the server is not a change of a new folder.
#[tokio::test]
async fn an_edit_of_a_file_of_the_trashed_folder_is_left() {
    let f = Fixture::new(NO_SERVER);
    f.trashed_reports();
    f.row(FILE, "Reports/a.txt", Some(OLD), ItemKind::File, FileStatus::Local, 3);
    f.write("Reports/a.txt");
    let edit = PendingOperation {
        metadata_json: Some(serde_json::json!({ "operation": "modify", "name_encrypted": "sealed" }).to_string()),
        ..create_file(&f)
    };
    f.queue(&edit);
    assert_eq!(f.repair().await, StrandedOps::default());
}

/// The folder was trashed elsewhere before the move into it went up: the server has the file at its old place, but its
/// row went to the Trash with the folder here.
#[tokio::test]
async fn a_moved_file_that_went_with_the_trashed_folder_here_comes_back_to_its_old_place() {
    let f = Fixture::new(NO_SERVER);
    f.trashed_reports();
    f.row(HOME, "Home", None, ItemKind::Folder, FileStatus::Local, 1);
    f.row(FILE, "Reports/a.txt", Some(OLD), ItemKind::File, FileStatus::Trashing, 3);
    let mut moved = move_into_reports(Some(HOME));
    moved.metadata_json = moved.metadata_json.map(|m| m.replace(r#""vacated_path":"a.txt""#, r#""vacated_path":"Home/a.txt""#));
    f.queue(&moved);
    assert_eq!(f.repair().await.moved_back, 1);
    let row = f.entry(FILE);
    assert_eq!((row.path.as_str(), row.parent_id.as_deref()), ("Home/a.txt", Some(HOME)));
    assert_eq!(row.status, FileStatus::CloudOnly);
    assert!(f.bridge.db.get_operation("move").unwrap().is_none());
}

/// Deleted after it was moved: its own trash is on its way, and it stays deleted.
#[tokio::test]
async fn a_moved_file_with_its_own_trash_queued_stays_in_the_trash() {
    let f = Fixture::new(NO_SERVER);
    f.trashed_reports();
    f.row(FILE, "Reports/a.txt", Some(OLD), ItemKind::File, FileStatus::Trashing, 3);
    f.queue(&move_into_reports(None));
    let mut trash = op("trash", OperationKind::TrashFile, FILE, "a.txt", serde_json::json!({}));
    trash.parent_id = None;
    f.queue(&trash);
    assert_eq!(f.repair().await, StrandedOps::default());
    assert_eq!(f.entry(FILE).status, FileStatus::Trashing);
}

#[tokio::test]
async fn a_held_change_gets_its_folder_and_stays_held() {
    let f = Fixture::new(NO_SERVER);
    f.trashed_reports();
    f.row(FILE, "Reports/a.txt", Some(OLD), ItemKind::File, FileStatus::Uploading, 0);
    f.write("Reports/a.txt");
    f.queue(&given_up(create_file(&f)));
    f.bridge
        .db
        .record_operation_pause("file", crate::state_db::OperationPauseReason::Quota, None, 150)
        .unwrap();
    assert_eq!(f.repair().await.rehomed, 1);
    assert_eq!(f.op("file").attempts, 25);
}

/// Restored (here, on the web, or seen in a new list): what stopped for it is due again, once.
#[tokio::test]
async fn a_restored_folder_makes_the_stopped_changes_due_again() {
    let f = Fixture::new(NO_SERVER);
    f.trashed_reports();
    f.row(FILE, "Reports/a.txt", Some(OLD), ItemKind::File, FileStatus::Uploading, 0);
    f.queue(&create_file(&f));
    f.bridge.process_due_operations(&f.root, 200).await.unwrap();
    assert_eq!(f.op("file").attempts, 25);
    // The folder's trash and restore took the row along: it is an upload again, not a file of the server.
    f.bridge.db.mark_subtree_trashing(OLD).unwrap();
    f.bridge.db.untrash_subtree(OLD).unwrap();
    assert_eq!(f.repair().await.rearmed, 1);
    let op = f.op("file");
    assert_eq!((op.attempts, op.last_error, op.parent_id.as_deref()), (0, None, Some(OLD)));
    assert_eq!(f.entry(FILE).status, FileStatus::Uploading);
    assert_eq!(f.repair().await, StrandedOps::default());
}

/// From the trashed folder to the server: the new folder goes first, then what is in it.
#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn after_the_repair_the_new_folder_is_sent_and_then_its_subfolder() {
    let server = SyncMockServer::start(vec![("200 OK".into(), serde_json::json!({ "id": "made" }))]);
    let f = Fixture::new(&server.base_url);
    f.trashed_reports();
    f.row(SUB, "Reports/Q1", Some(OLD), ItemKind::Folder, FileStatus::Local, 0);
    std::fs::create_dir_all(f.root.join("Reports/Q1")).unwrap();
    f.queue(&given_up(create_sub()));
    f.repair().await;
    let live = f.live_reports();
    let later = now_secs() + 10;
    for _ in 0..2 {
        f.bridge.process_due_operations(&f.root, later).await.unwrap();
    }
    let sent: Vec<serde_json::Value> = server
        .finish()
        .iter()
        .map(|request| serde_json::from_slice(&request.body).unwrap())
        .collect();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[0]["folder_id"], serde_json::json!(live));
    assert_eq!((&sent[1]["folder_id"], &sent[1]["parent_id"]), (&serde_json::json!(SUB), &serde_json::json!(live)));
}
