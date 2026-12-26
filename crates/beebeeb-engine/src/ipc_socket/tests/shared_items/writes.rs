//! What the daemon answers to a change where others share: over its real socket, with the words the person reads.

use super::super::super::shared_items::{NO_LONGER, NOT_NOW, NOT_YET, WAS_SHARED, answer_modify, open_words};
use super::*;
use crate::engine_bridge::{EngineBridge, FinderWriteItemKind, FinderWriteTarget};
use crate::state_db::{OperationKind, PendingOperation};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// A daemon on [`state`] with the folder in Finder. Its server is a port nothing listens on: no answer here needs it.
struct Daemon {
    rt: tokio::runtime::Runtime,
    db: Arc<StateDb>,
    bridge: Arc<EngineBridge>,
    dir: tempfile::TempDir,
    _cancel: oneshot::Sender<()>,
}

impl Daemon {
    fn start() -> Self {
        let (dir, db) = state(true);
        let db = Arc::new(db);
        std::fs::create_dir(dir.path().join("handed-over")).unwrap();
        let api = crate::api_client::ApiClient::new("http://127.0.0.1:1".into(), "token".into(), [7u8; 32]);
        let bridge = Arc::new(EngineBridge::new(&crate::identity::TEST, db.clone(), Arc::new(api)));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (cancel, cancelled) = oneshot::channel();
        let (ready, is_ready) = oneshot::channel();
        rt.spawn(serve_ipc_at_with_ready(
            dir.path().join("ipc.sock"),
            db.clone(),
            bridge.clone(),
            cancelled,
            Some(ready),
            WriteContentsPolicy::StagingDir(dir.path().join("handed-over")),
        ));
        rt.block_on(is_ready).expect("the daemon started");
        Self {
            rt,
            db,
            bridge,
            dir,
            _cancel: cancel,
        }
    }

    fn ask(&self, request: Value) -> Value {
        self.rt.block_on(async {
            let mut client = UnixStream::connect(self.dir.path().join("ipc.sock")).await.unwrap();
            client.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let mut line = String::new();
            BufReader::new(client).read_line(&mut line).await.unwrap();
            serde_json::from_str(&line).unwrap()
        })
    }

    /// New contents as the extension hands them over.
    fn copy(&self) -> PathBuf {
        let copy = self.dir.path().join("handed-over").join(uuid::Uuid::new_v4().to_string());
        std::fs::write(&copy, b"new contents").unwrap();
        copy
    }

    fn create(&self, parent: &str, contents: &std::path::Path) -> Value {
        self.ask(json!({ "QueueFinderCreate": {
            "parent_id": parent, "filename": "new.txt", "kind": "file", "contents_path": contents, "content_type": null,
        }}))
    }

    /// `changed`: the name, the parent.
    fn modify(&self, id: &str, parent: &str, name: &str, contents: Option<&PathBuf>, changed: (bool, bool)) -> Value {
        self.ask(json!({ "QueueFinderModify": {
            "file_id": id, "parent_id": parent, "filename": name, "kind": "file", "contents_path": contents,
            "content_type": null, "base_version_identifier": null,
            "name_changed": changed.0, "parent_changed": changed.1,
        }}))
    }

    fn find(&self, container: &str, name: &str, kind: &str) -> Value {
        self.ask(json!({ "FindFileProviderChild": { "container_id": container, "filename": name, "kind": kind } }))
    }

    fn queued(&self) -> Vec<PendingOperation> {
        self.db.list_due_operations(i64::MAX).unwrap()
    }
}

fn assert_refused(reply: &Value, words: &str) {
    assert_eq!(reply["Error"]["message"], words, "{reply}");
}

#[test]
fn nothing_new_is_made_where_others_share() {
    let daemon = Daemon::start();
    let refuses = |parent: &str, words: &str| {
        let copy = daemon.copy();
        assert_refused(&daemon.create(parent, &copy), words);
        assert!(!copy.exists(), "{parent}: the handed-over copy is gone");
        for folder in [parent, FP_ROOT_APPLE] {
            let items = list_file_provider_items(&daemon.db, folder);
            assert!(items.iter().all(|item| item.filename != "new.txt"), "{parent}: no row");
        }
        assert!(daemon.queued().is_empty(), "{parent}: nothing is queued");
    };
    refuses(NAMESPACE_SHARED_WITH_ME, THIS_FOLDER);
    refuses("team", LOOK_ONLY);
    refuses("deep", LOOK_ONLY);
    daemon.db.settle_fp_shared(false).unwrap();
    daemon.db.delete_file("team").unwrap();
    refuses("team", WAS_SHARED);
}

#[test]
fn a_replayed_create_finds_the_item_or_is_refused() {
    let daemon = Daemon::start();
    let found = daemon.find("team", "plan.txt", "file");
    assert_eq!(found["FileProviderChild"]["item"]["identifier"], "plan", "{found}");
    assert_refused(&daemon.find("team", "other.txt", "file"), LOOK_ONLY);
    let own = daemon.find(FP_ROOT_APPLE, "other.txt", "file");
    assert!(own["FileProviderChild"]["item"].is_null() && own.get("Error").is_none(), "{own}");

    daemon.db.delete_file("id-3f2a").unwrap();
    daemon.db.settle_fp_shared(false).unwrap();
    daemon.db.delete_file("team").unwrap();
    assert_refused(&daemon.find(FP_ROOT_APPLE, "Shared with me", "folder"), WAS_SHARED);
    assert_refused(&daemon.find("team", "other.txt", "file"), WAS_SHARED);
}

/// The rename in the same change is done.
#[test]
fn an_own_item_is_not_moved_to_where_others_share() {
    for parent in [NAMESPACE_SHARED_WITH_ME, "team", "deep"] {
        let daemon = Daemon::start();
        let reply = daemon.modify("mine", parent, "renamed.txt", None, (true, true));
        let item = &reply["WriteQueued"]["item"];
        assert_eq!(item["identifier"], "mine", "{parent}: {reply}");
        assert_eq!(item["parent_identifier"], FP_ROOT_APPLE, "{parent}");
        assert_eq!(daemon.db.get_file("mine").unwrap().unwrap().parent_id, None, "{parent}");
        let queued = daemon.queued();
        assert_eq!(queued.len(), 1, "{parent}");
        assert_eq!((&queued[0].kind, &queued[0].parent_id), (&OperationKind::RenameFile, &None), "{parent}");
        assert_eq!(queued[0].target_path.as_deref().map(|path| path.trim_matches('/')), Some("renamed.txt"), "{parent}");
    }
}

#[test]
fn a_change_of_a_shared_item_is_refused() {
    let daemon = Daemon::start();
    let copy = daemon.copy();
    assert_refused(&daemon.modify("plan", "team", "plan.txt", Some(&copy), (false, false)), LOOK_ONLY);
    assert!(!copy.exists(), "the handed-over copy is gone");
    assert_refused(&daemon.modify("plan", "team", "other.txt", None, (true, false)), LOOK_ONLY);
    assert_refused(&daemon.modify("plan", FP_ROOT_APPLE, "plan.txt", None, (false, true)), LOOK_ONLY);
    for (id, words) in [
        ("plan", LOOK_ONLY),
        ("team", LOOK_ONLY),
        (NAMESPACE_SHARED_WITH_ME, THIS_FOLDER),
    ] {
        let reply = daemon.ask(json!({ "QueueFinderDelete": { "file_id": id, "base_version_identifier": null } }));
        assert_refused(&reply, words);
    }
    assert!(daemon.queued().is_empty());
}

/// By the File Provider's own way in, which is the Mac's.
#[test]
fn a_tag_on_a_shared_item_is_answered_with_the_item() {
    let daemon = Daemon::start();
    for (id, parent, name, kind) in [
        ("plan", Some("team"), "plan.txt", FinderWriteItemKind::File),
        ("loose", None, "loose.pdf", FinderWriteItemKind::File),
        ("deep", Some("team"), "Deep", FinderWriteItemKind::Folder),
    ] {
        assert!(answer_modify(&daemon.db, id, false, Some(false), Some(false)).is_none(), "{id}");
        let mut target = FinderWriteTarget {
            file_id: Some(id.into()),
            parent_id: parent.map(str::to_string),
            filename: name.into(),
            rel_path: None,
            kind,
            contents_path: None,
            content_type: None,
            base_version_identifier: None,
        };
        keep_unchanged_place(&daemon.db, &mut target, Some(false), Some(false));
        let write = daemon.bridge.queue_file_provider_modify_from(target, None);
        match write_outcome_response("modify", &daemon.db, write) {
            IpcResponse::WriteQueued { item: Some(item), .. } => assert_eq!(item.identifier, id),
            other => panic!("{id}: {other:?}"),
        }
    }
    assert!(daemon.queued().is_empty());
}

#[test]
fn a_change_of_the_folder_itself_is_answered_with_the_folder() {
    let daemon = Daemon::start();
    for changed in [(false, false), (true, true)] {
        let reply = daemon.modify(NAMESPACE_SHARED_WITH_ME, "mine", "Other", None, changed);
        let item = &reply["WriteQueued"]["item"];
        assert_eq!(item["identifier"], NAMESPACE_SHARED_WITH_ME, "{reply}");
        assert_eq!(item["filename"], "Shared with me");
    }
    assert!(daemon.queued().is_empty());
}

/// Finder has it under another name, which is only shown.
#[test]
fn a_save_of_an_own_item_called_like_the_folder_keeps_its_name() {
    let daemon = Daemon::start();
    daemon.db.delete_file("id-3f2a").unwrap();
    item(&daemon.db, "id-77aa", "/Shared with me", None, OWN, ItemKind::File, EDIT);
    let shown = single(&daemon.db, "id-77aa").filename;
    assert_ne!(shown, "Shared with me");
    let reply = daemon.modify("id-77aa", FP_ROOT_APPLE, &shown, Some(&daemon.copy()), (false, false));
    assert_eq!(reply["WriteQueued"]["item"]["identifier"], "id-77aa", "{reply}");
    let queued = daemon.queued();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].kind, OperationKind::UploadVersion);
    assert_eq!(queued[0].target_path.as_deref().map(|path| path.trim_matches('/')), Some("Shared with me"));
}

#[test]
fn a_question_about_one_item_knows_only_what_is_in_finder() {
    let (_dir, db) = state(true);
    for id in [NAMESPACE_SHARED_WITH_ME, "team", "plan"] {
        assert!(matches!(file_status_response(&db, id), IpcResponse::FileStatus(item) if item.identifier == id), "{id}");
    }
    let (_dir, db) = state(false);
    for id in [NAMESPACE_SHARED_WITH_ME, "team", "plan"] {
        assert!(
            matches!(file_status_response(&db, id), IpcResponse::Error { message } if message == "not found"),
            "{id}"
        );
    }
    assert!(matches!(file_status_response(&db, "mine"), IpcResponse::FileStatus(_)));
}

#[test]
fn a_shared_file_that_does_not_open_says_why_in_fixed_words() {
    let (_dir, db) = state(true);
    for (category, words) in [
        ("not_found", NO_LONGER),
        ("forbidden", NO_LONGER),
        ("other", NOT_YET),
        ("network", NOT_NOW),
        ("server_error", NOT_NOW),
    ] {
        assert_eq!(open_words(&db, "plan", category), Some(words), "{category}");
        assert!(!words.contains("plan") && !words.contains("team"), "{category}");
        assert_eq!(open_words(&db, "mine", category), None, "{category}: an own file");
    }
}
