//! 0.9.4: files that were never sent, in a folder that is deleted for good.

use super::sync::SyncMockServer;
use super::*;
use crate::engine_bridge::unsent_before_delete::Kept;
use crate::state_db::{ItemKind, Namespace, SubtreeDelete};

const DOCS: &str = "00000000-0000-4000-8000-0000000f0001";
const DEEP: &str = "00000000-0000-4000-8000-0000000f0002";
const FILE: &str = "00000000-0000-4000-8000-0000000f0003";

/// A folder in the Trash is deleted for good while a new file in a folder in it still waits, and a new list was asked for
/// at once, as the app does: while the file cannot be kept nothing goes; then it is kept once under its own name, and
/// only then do its change and its rows go.
#[tokio::test]
async fn a_new_file_never_sent_is_kept_before_its_folder_is_deleted_for_good() {
    let config = tempfile::tempdir().unwrap();
    crate::config::CONFIG_DIR_OVERRIDE
        .scope(config.path().to_path_buf(), kept_before_the_delete())
        .await;
}

async fn kept_before_the_delete() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sync-root");
    std::fs::create_dir_all(&root).unwrap();
    let server = SyncMockServer::start(vec![
        ("200 OK".into(), serde_json::json!({ "seq_id": 6, "nodes": [] })),
        (
            "200 OK".into(),
            serde_json::json!({ "since": 5, "head_seq": 6, "ops": [
                { "seq_id": 6, "op_type": "file_delete", "payload": { "id": DOCS } },
            ] }),
        ),
    ]);
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), server.base_url.clone(), [9u8; 32]);
    let db = &bridge.db;
    for (id, path, parent, kind, version) in [
        (DOCS, "Docs", None, ItemKind::Folder, 1),
        (DEEP, "Docs/2026", Some(DOCS), ItemKind::Folder, 1),
        (FILE, "Docs/2026/new.txt", Some(DEEP), ItemKind::File, 0),
    ] {
        db.upsert_file_with_contract(
            &FileEntry {
                file_id: id.into(),
                path: path.into(),
                status: FileStatus::Trashing,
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
    let staged = dir.path().join("staged-copy");
    std::fs::write(&staged, b"hello").unwrap();
    db.enqueue_operation(&PendingOperation {
        op_id: "file".into(),
        kind: OperationKind::UploadVersion,
        file_id: Some(FILE.into()),
        parent_id: Some(DEEP.into()),
        target_path: Some("Docs/2026/new.txt".into()),
        metadata_json: Some(serde_json::json!({ "operation": "create_file" }).to_string()),
        payload_path: Some(staged.to_string_lossy().into_owned()),
        base_version: None,
        base_object_version_id: None,
        attempts: 0,
        max_attempts: 25,
        next_retry_at: 0,
        last_error: None,
        backup_source_key: None,
        created_at: 100,
        updated_at: 100,
    })
    .unwrap();

    // An ordinary file has the name of the folder that the copies go in.
    let all = dir.path().join(crate::sign_out::kept_names::BESIDE_FOLDER_NAME);
    std::fs::write(&all, b"in the way").unwrap();
    db.set_sync_cursor(5).unwrap();
    db.request_resnapshot().unwrap();
    sync_tick(&bridge, &root).await.unwrap();
    let paths: Vec<String> = server.finish().into_iter().map(|request| request.path).collect();
    assert_eq!(paths, ["/api/v1/sync/snapshot", "/api/v1/sync/ops?since=5"]);
    assert_eq!(db.get_sync_cursor().unwrap(), Some(6));
    let now = chrono::Local::now().timestamp();
    assert!(db.get_operation("file").unwrap().is_some(), "its change still waits");
    assert!(db.get_file(FILE).unwrap().is_some() && staged.exists());
    assert!(bridge.retry_deletes_for_good(&root, now).unwrap().is_empty(), "not at once");

    std::fs::remove_file(&all).unwrap();
    // A try before this one copied the file and was stopped.
    let Ok(SubtreeDelete::Unsent(files)) = db.delete_file_subtree_once_kept(DOCS, &HashSet::new()) else {
        panic!("the file was never sent");
    };
    bridge.keep_unsent(&root, &files[0], &mut Kept::default()).unwrap();
    let gone = bridge.retry_deletes_for_good(&root, now + 1_800).unwrap();
    assert_eq!(gone.len(), 3);
    assert!(db.get_operation("file").unwrap().is_none() && db.get_file(DOCS).unwrap().is_none());
    let dated: Vec<PathBuf> = std::fs::read_dir(&all).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert_eq!(dated.len(), 1);
    let copies: Vec<_> = std::fs::read_dir(dated[0].join("Docs/2026")).unwrap().flatten().collect();
    assert_eq!(copies.len(), 1, "one copy");
    assert_eq!(std::fs::read(dated[0].join("Docs/2026/new.txt")).unwrap(), b"hello");
    assert!(db.unsent_keeping().unwrap().waiting.is_empty());
}
