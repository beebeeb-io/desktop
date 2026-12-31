//! A change this account makes to an item somebody else shared with it: the item stays readable for its owner. Two
//! accounts with their own keys and real key wraps (`test_api::fake_shared`): a file in a shared folder and a file
//! shared by itself, both with write permission, their current version uploaded with version metadata and without. The
//! member changes them the ways the app has: in the sync folder (an edit, a rename, a move, a delete) and in the app's own
//! editor. After each, the name and the content on the server are opened with the owner's key. And what an older version
//! left in the queue: its refused changes go out once, its refused deletes never.

use super::*;
use crate::app::viewer_edit_api::EditRefused;
use crate::api_client::ApiClient;
use crate::engine_bridge::EngineBridge;
use crate::state_db::{
    FileStatus, OperationKind, OperationPauseReason, PERMISSION_READ, RefusedShared, RetryOutcome,
};
use crate::test_api::fake_shared::{CONTENT, Keys, MINE, NOTES, OLD, PLAN, SharedDrive, Uploaded};

#[path = "drafts_home_tests.rs"]
mod drafts_home;

#[path = "viewer_went_home_tests.rs"]
mod went_home;

const EACH: [Uploaded; 2] = [Uploaded::WithoutMetadata, Uploaded::Protected];

/// The member's PC: synced, every file on disk.
struct Pc {
    drive: SharedDrive,
    engine: Arc<TestEngine>,
    bridge: EngineBridge,
    db: Arc<StateDb>,
    root: tempfile::TempDir,
    _state: tempfile::TempDir,
    runtime: tokio::runtime::Runtime,
    /// The queue's clock: every step is later than any wait the last one asked for.
    now: std::cell::Cell<i64>,
}

impl Pc {
    fn new(uploaded: Uploaded) -> Self {
        let drive = SharedDrive::start(uploaded);
        let engine = engine_at(&drive.api.base);
        signed_in(&engine, &drive.member);
        let (state, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        crate::unknown_check::identity_for_tests::ordinary_in(root.path());
        let path = state.path().join("state.db");
        let db = Arc::new(StateDb::open(&path).unwrap());
        db.set_owner(&Identity::new(Some(&drive.member.user_id), Some(&drive.member.email)))
            .unwrap();
        engine.use_local_state_for_test(path);
        engine.use_sync_root_for_test(root.path().to_path_buf());
        let (token, key) = (drive.member.session_token.clone(), drive.member.master_key);
        let api = Arc::new(ApiClient::new(drive.api.base.clone(), token, key));
        let pc = Self {
            bridge: EngineBridge::new(&TEST, db.clone(), api).with_session(engine.acct.sign_in()),
            runtime: tokio::runtime::Runtime::new().unwrap(),
            now: std::cell::Cell::new(chrono::Utc::now().timestamp()),
            _state: state,
            drive,
            engine,
            db,
            root,
        };
        pc.runtime
            .block_on(crate::engine_bridge::sync_tick(&pc.bridge, pc.root.path()))
            .unwrap();
        pc.runtime.block_on(pc.bridge.refresh_shared_roots()).unwrap();
        for id in [PLAN, NOTES, MINE] {
            let (place, roots) = (pc.place(id), [pc.root.path()]);
            std::fs::create_dir_all(place.parent().unwrap()).unwrap();
            pc.runtime.block_on(pc.bridge.hydrate_file(id, &place, &roots)).unwrap();
        }
        std::fs::create_dir_all(pc.place(OLD)).unwrap();
        assert!(pc.drive.changes_sent().is_empty(), "nothing is sent by syncing");
        pc
    }

    fn place(&self, id: &str) -> std::path::PathBuf {
        self.root.path().join(self.db.get_file(id).unwrap().expect("synced here").path)
    }

    fn edit(&self, id: &str, text: &str) {
        let place = self.place(id);
        std::fs::write(&place, text).unwrap();
        assert!(
            crate::watcher::dispatch_local_create(&self.bridge, self.root.path(), &place, "scan"),
            "the edit is queued"
        );
    }

    fn put(&self, id: &str, folder: &std::path::Path, name: &str) {
        let (from, to) = (self.place(id), folder.join(name));
        // On Windows the file just sent is held for a moment while its placeholder is brought up to date.
        let mut moved = std::fs::rename(&from, &to);
        let since = std::time::Instant::now();
        while cfg!(windows) && moved.is_err() && since.elapsed().as_secs() < 2 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            moved = std::fs::rename(&from, &to);
        }
        moved.unwrap();
        let handled = crate::watcher::handle_rename(&self.bridge, self.root.path(), &from, &to);
        self.runtime.block_on(handled);
        assert_eq!(self.db.list_operations_for_file(id).unwrap().len(), 1, "the change is queued");
    }

    fn rename(&self, id: &str, name: &str) {
        self.put(id, self.place(id).parent().unwrap(), name);
    }

    fn delete(&self, id: &str) {
        let place = self.place(id);
        std::fs::remove_file(&place).unwrap();
        let handled = crate::watcher::handle_delete(&self.bridge, self.root.path(), &place);
        self.runtime.block_on(handled);
        let queued = self.db.list_operations_for_file(id).unwrap();
        assert_eq!(queued.last().map(|op| &op.kind), Some(&OperationKind::TrashFile), "the delete is queued");
    }

    /// The change of `id` in the queue rests, as an older version left one the server refused. Its operation.
    fn stopped(&self, id: &str) -> String {
        let op = self.db.list_operations_for_file(id).unwrap().pop().expect("queued");
        let error = Some("HTTP status client error (403 Forbidden)");
        self.db
            .record_operation_pause(&op.op_id, OperationPauseReason::Permission, error, self.now.get())
            .unwrap();
        op.op_id
    }

    /// What the engine does with those at its start.
    fn start_again(&self) -> Option<RefusedShared> {
        self.bridge.release_refused_shared_changes(self.root.path(), self.now.get()).unwrap()
    }

    /// A save in the app's editor of `text`, made from `version`.
    fn save_in_the_editor(&self, id: &str, text: &str, version: i64) {
        // The editor needs the version the local state has. That of a file shared on its own is asked for once in ten
        // minutes, over every test here, so it is set as an earlier answer leaves it.
        set_current_version(&self.db, id, version);
        let session = self.engine.acct.session_generation();
        let opening = self.engine.viewer_opening(session, id);
        let saved = self.engine.save_text_for(session, id, text, version, opening);
        assert_eq!(saved, Ok(SaveEnd::Queued { base: version }));
    }

    /// One step of the queue.
    fn send(&self) {
        self.now.set(self.now.get() + 100_000);
        let step = self.bridge.process_due_operations(self.root.path(), self.now.get());
        self.runtime.block_on(step).unwrap();
    }

    /// How `id` on the server differs from the change that was sent: not at all, when it left the queue, `holder`
    /// opens it as `name` with `content`, `other` opens nothing of it, and this PC reads it too.
    fn differs(&self, id: &str, holder: &FakeAccount, other: &FakeAccount, name: &str, content: &[u8]) -> Option<String> {
        let queued = self.db.list_operations_for_file(id).unwrap();
        if let Some(op) = queued.first() {
            return Some(format!("not sent: {:?}", op.last_error));
        }
        match self.drive.opened_by(holder, id) {
            Err(error) => return Some(error),
            Ok(opened) if opened != (name.to_string(), content.to_vec()) => return Some(format!("it is {opened:?}")),
            Ok(_) => {}
        }
        if self.drive.opened_by(other, id).is_ok() {
            return Some("it opens with the other account's key".into());
        }
        let read = self.runtime.block_on(self.bridge.do_hydrate(id, None)).map(|bytes| bytes.to_vec());
        (!matches!(&read, Ok(bytes) if bytes == content)).then(|| format!("this PC reads {read:?}"))
    }

    fn shared_differs(&self, id: &str, name: &str, content: &[u8]) -> Option<String> {
        self.differs(id, &self.drive.owner, &self.drive.member, name, content)
    }
}

/// `check` on every one of `items`, uploaded both ways: every failure is told, not only the first.
fn for_each_shared_item(items: &[(&str, &str)], check: impl Fn(&Pc, &str, &str) -> Option<String>) {
    let mut differs = Vec::new();
    for uploaded in EACH {
        let pc = Pc::new(uploaded);
        for (id, name) in items {
            differs.extend(check(&pc, id, name).map(|what| format!("{name}, {uploaded:?}: {what}")));
        }
    }
    assert!(differs.is_empty(), "{differs:#?}");
}

const BOTH: &[(&str, &str)] = &[(PLAN, "plan.txt"), (NOTES, "notes.txt")];

#[test]
fn an_edit_in_the_sync_folder_stays_readable_for_the_owner() {
    for_each_shared_item(BOTH, |pc, id, name| {
        ["the second version\n", "the third version, longer\n"].into_iter().find_map(|text| {
            pc.edit(id, text);
            pc.send();
            pc.shared_differs(id, name, text.as_bytes())
        })
    });
}

#[test]
fn a_rename_stays_readable_for_the_owner() {
    for_each_shared_item(BOTH, |pc, id, _| {
        let name = format!("renamed {id}.txt");
        pc.rename(id, &name);
        pc.send();
        pc.shared_differs(id, &name, CONTENT)
    });
}

#[test]
fn a_renamed_folder_in_the_shared_folder_stays_readable_for_the_owner() {
    for_each_shared_item(&[(OLD, "Old")], |pc, id, _| {
        pc.rename(id, "Older");
        pc.send();
        let opened = pc.drive.opened_by(&pc.drive.owner, id);
        (opened != Ok(("Older".into(), Vec::new()))).then(|| format!("{opened:?}"))
    });
}

#[test]
fn a_move_inside_the_shared_folder_stays_readable_for_the_owner() {
    for_each_shared_item(&[(PLAN, "plan.txt")], |pc, id, name| {
        pc.put(id, &pc.place(OLD), name);
        pc.send();
        let parent = pc.drive.owner.find_by_path("Team/Old/plan.txt");
        pc.shared_differs(id, name, CONTENT)
            .or_else(|| (parent.as_deref() != Some(id)).then(|| "it is not in the folder".into()))
    });
}

#[test]
fn a_save_in_the_editor_stays_readable_for_the_owner() {
    for_each_shared_item(BOTH, |pc, id, name| {
        let text = "written in the editor\n";
        pc.save_in_the_editor(id, text, 1);
        pc.send();
        pc.shared_differs(id, name, text.as_bytes())
    });
}

#[test]
fn a_delete_in_the_shared_folder_goes_to_the_owners_trash() {
    for uploaded in EACH {
        let pc = Pc::new(uploaded);
        pc.delete(PLAN);
        pc.send();
        assert_eq!(pc.drive.changes_sent(), [format!("DELETE /api/v1/files/{PLAN}")], "{uploaded:?}");
        assert_eq!(pc.drive.owner.live_file_ids(), [NOTES], "{uploaded:?}");
        assert!(pc.db.list_operations_for_file(PLAN).unwrap().is_empty(), "{uploaded:?}: it left the queue");
    }
}

/// A delete needs no key, so it does not wait for a rename of the same item that does.
#[test]
fn a_delete_does_not_wait_for_a_rename_without_the_items_key() {
    let pc = Pc::new(Uploaded::Protected);
    pc.drive.tell_keys(Keys::NotYet);
    pc.rename(PLAN, "renamed.txt");
    pc.send();
    pc.delete(PLAN);
    // One step for the rename to leave the queue, one for the delete.
    pc.send();
    pc.send();
    assert_eq!(pc.drive.changes_sent(), [format!("DELETE /api/v1/files/{PLAN}")]);
    assert!(pc.db.list_operations_for_file(PLAN).unwrap().is_empty());
}

/// The changes an older version had refused go out at the first start, sealed for the owner, and only then.
#[test]
fn a_change_an_older_version_stopped_is_sent_once() {
    for uploaded in EACH {
        let pc = Pc::new(uploaded);
        let edited = "written before the update\n";
        pc.edit(NOTES, edited);
        pc.rename(PLAN, "renamed.txt");
        pc.stopped(NOTES);
        pc.stopped(PLAN);
        pc.send();
        assert_eq!(pc.drive.changes_sent(), Vec::<String>::new(), "{uploaded:?}: they rest");

        assert_eq!(pc.start_again(), Some(RefusedShared { released: 2, taken_back: 0, listed: 0 }), "{uploaded:?}");
        pc.send();
        assert_eq!(pc.shared_differs(NOTES, "notes.txt", edited.as_bytes()), None, "{uploaded:?}");
        assert_eq!(pc.shared_differs(PLAN, "renamed.txt", CONTENT), None, "{uploaded:?}");

        // One that is refused after that rests as any other, also after the next start.
        let sent = pc.drive.changes_sent().len();
        pc.rename(PLAN, "renamed again.txt");
        pc.stopped(PLAN);
        assert_eq!(pc.start_again(), None, "{uploaded:?}");
        pc.send();
        assert_eq!(pc.drive.changes_sent().len(), sent, "{uploaded:?}: nothing more is sent");
    }
}

/// An edit that rested while the owner saved a newer version does not go over that version, and stays on this PC.
#[test]
fn a_stopped_edit_never_goes_over_a_newer_version() {
    let pc = Pc::new(Uploaded::Protected);
    let (mine, theirs) = ("written before the update\n", "written by the owner since\n");
    pc.edit(PLAN, mine);
    pc.stopped(PLAN);
    pc.drive.owner.push_newer_version(PLAN, theirs.as_bytes()).unwrap();
    assert_eq!(pc.start_again(), Some(RefusedShared { released: 1, taken_back: 0, listed: 0 }));
    pc.send();
    let opened = pc.drive.opened_by(&pc.drive.owner, PLAN);
    assert_eq!(opened, Ok(("plan.txt".into(), theirs.as_bytes().to_vec())));
    assert_eq!(std::fs::read(pc.place(PLAN)).unwrap(), mine.as_bytes());
    let op = pc.db.list_operations_for_file(PLAN).unwrap().pop().expect("the edit is kept in the queue");
    let staged = std::fs::read(op.payload_path.expect("its staged copy")).unwrap();
    assert_eq!(staged, mine.as_bytes());
}

/// A delete an older version had refused is never sent: not by Try again, and at the first start it is taken back.
#[test]
fn a_delete_an_older_version_stopped_is_taken_back() {
    let pc = Pc::new(Uploaded::Protected);
    pc.delete(PLAN);
    let op = pc.stopped(PLAN);
    assert_eq!(pc.db.retry_unsent_change(&op, pc.now.get()).unwrap(), RetryOutcome::Held);
    assert_eq!(pc.start_again(), Some(RefusedShared { released: 0, taken_back: 1, listed: 1 }));
    pc.send();
    assert_eq!(pc.drive.changes_sent(), Vec::<String>::new());
    assert!(pc.db.list_operations_for_file(PLAN).unwrap().is_empty());
    assert_eq!(pc.db.get_file(PLAN).unwrap().map(|row| row.status), Some(FileStatus::CloudOnly));
    assert_eq!(pc.start_again(), None);
}

/// Without the item's key nothing is sent. The change stays queued with its bytes, is listed, and goes out once the
/// key is there.
#[test]
fn a_change_waits_for_the_items_key() {
    // A key that is not there yet is waited for however long it takes; a server that does not answer, as any upload is.
    for (keys, steps) in [(Keys::NotYet, 30), (Keys::NoAnswer, 5)] {
        let pc = Pc::new(Uploaded::WithoutMetadata);
        let edited = "written while the key is not here\n";
        pc.drive.tell_keys(keys);
        pc.edit(PLAN, edited);
        pc.rename(NOTES, "renamed.txt");
        for _ in 0..steps {
            pc.send();
        }
        assert_eq!(pc.drive.changes_sent(), Vec::<String>::new(), "{keys:?}: nothing is sent");
        let op = pc.db.list_operations_for_file(PLAN).unwrap().pop().expect("still queued");
        let staged = std::fs::read(op.payload_path.expect("its staged copy")).unwrap();
        assert_eq!(staged, edited.as_bytes(), "{keys:?}: the bytes are kept");
        let listed = pc.db.unsent_changes(0, 10, pc.now.get()).unwrap();
        let mut listed: Vec<_> = listed.items.into_iter().filter_map(|change| change.file_id).collect();
        listed.sort();
        assert_eq!(listed, [PLAN, NOTES], "{keys:?}: both are listed");

        pc.drive.tell_keys(Keys::Given);
        pc.send();
        assert_eq!(pc.shared_differs(PLAN, "plan.txt", edited.as_bytes()), None, "{keys:?}");
        assert_eq!(pc.shared_differs(NOTES, "renamed.txt", CONTENT), None, "{keys:?}");
    }
}

/// The account's own file goes out as always, with the account's own key and without a question about shares.
#[test]
fn an_own_file_is_sent_as_always() {
    for uploaded in EACH {
        let pc = Pc::new(uploaded);
        let asked = || pc.drive.api.routes().iter().filter(|route| route.contains("/shares/")).count();
        let before = asked();
        pc.edit(MINE, "my second version\n");
        pc.send();
        pc.rename(MINE, "mine too.txt");
        pc.send();
        pc.save_in_the_editor(MINE, "my third version\n", 2);
        pc.send();
        let (own, other) = (&pc.drive.member, &pc.drive.owner);
        assert_eq!(pc.differs(MINE, own, other, "mine too.txt", b"my third version\n"), None, "{uploaded:?}");
        assert_eq!(asked(), before, "{uploaded:?}: nothing about shares was asked");
    }
}

/// A new file and a new folder in a folder somebody else shared, whose keys the server does not take (this one answers 404:
/// no such invite), are never finished there: they wait, listed, with their bytes, and hold
/// nothing else back. Moved to an own folder the file goes up there as an own one, with the id it has; deleted, the folder
/// leaves the queue and nothing is sent.
#[test]
fn a_new_file_or_folder_in_a_shared_folder_waits_and_is_not_sent() {
    for uploaded in EACH {
        let pc = Pc::new(uploaded);
        let team = pc.place(PLAN).parent().unwrap().to_path_buf();
        let add = |place: &std::path::Path, text: &str| {
            std::fs::write(place, text).unwrap();
            assert!(crate::watcher::dispatch_local_create(&pc.bridge, pc.root.path(), place, "scan"), "it is queued");
        };
        let id_at = |place: &std::path::Path| {
            let rel = place.strip_prefix(pc.root.path()).unwrap().to_str().unwrap().replace('\\', "/");
            pc.db.get_file_by_path(&rel).unwrap().expect("it has a row").file_id
        };
        let folder = team.join("New");
        std::fs::create_dir(&folder).unwrap();
        let folder_id = pc.bridge.ensure_local_folder(pc.root.path(), &folder).expect("it is queued");
        let (inside, new, own) = (folder.join("inside.txt"), team.join("new.txt"), pc.root.path().join("own.txt"));
        add(&inside, "in the new folder\n");
        add(&new, "a new file\n");
        add(&own, "my own new file\n");
        let (inside_id, new_id, own_id) = (id_at(&inside), id_at(&new), id_at(&own));

        for _ in 0..3 {
            pc.send();
            pc.runtime.block_on(pc.bridge.refresh_shared_roots()).unwrap();
        }
        assert_eq!(pc.drive.member.find_by_path("own.txt"), Some(own_id), "{uploaded:?}: the own file is sent");
        let completed = || pc.drive.changes_sent().iter().filter(|route| route.ends_with("/complete")).count();
        assert_eq!(completed(), 1, "{uploaded:?}: no other upload is finished without its key");
        let listed = pc.db.unsent_changes(0, 10, pc.now.get()).unwrap().items;
        // On Windows the own file, sent already, cannot get its mark: this folder is no sync folder.
        let listed = listed.into_iter().filter(|change| change.group != "not_marked_synced");
        let mut listed: Vec<_> = listed.map(|change| (change.file_id.unwrap(), change.group)).collect();
        listed.sort();
        let waits_for_its_folder = inside_id.clone();
        let mut waiting = vec![
            (folder_id.clone(), "waiting_for_key".to_string()),
            // A Mac tells no wait for a folder apart; the line in the app is the same.
            (inside_id, if cfg!(target_os = "macos") { "waiting_for_key" } else { "waiting_for_folder" }.to_string()),
            (new_id.clone(), "waiting_for_key".to_string()),
        ];
        waiting.sort();
        if cfg!(target_os = "macos") {
            // A Mac does not wait with a file for its folder, which this server knows nothing of: it refuses that file.
            for (id, group) in &mut listed {
                if *id == waits_for_its_folder && group == "permission" {
                    *group = "waiting_for_key".into();
                }
            }
        }
        assert_eq!(listed, waiting, "{uploaded:?}: all three are listed");
        assert_eq!(pc.db.transfer_backlog(pc.now.get()).unwrap().upload_files, 0, "{uploaded:?}: none is on its way");
        let op = pc.db.list_operations_for_file(&new_id).unwrap().pop().expect("still queued");
        assert_eq!(op.attempts, 0, "{uploaded:?}: no try is used up");
        assert_eq!(std::fs::read(op.payload_path.unwrap()).unwrap(), b"a new file\n", "{uploaded:?}: its bytes are kept");
        assert!(new.is_file() && inside.is_file(), "{uploaded:?}: both files stay where they are");

        std::fs::rename(&new, pc.root.path().join("new.txt")).unwrap();
        let to_the_top = crate::engine_bridge::FinderWriteTarget {
            file_id: Some(new_id.clone()),
            parent_id: None,
            filename: "new.txt".into(),
            rel_path: None,
            kind: crate::engine_bridge::FinderWriteItemKind::File,
            contents_path: None,
            content_type: None,
            base_version_identifier: None,
        };
        pc.bridge.queue_local_rename(to_the_top, "new.txt").unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        pc.bridge.queue_finder_delete_decided(&folder_id).unwrap();
        pc.send();
        pc.send();
        // As an own item: it gets an id of the account's own.
        let sent_as = pc.drive.member.find_by_path("new.txt");
        assert!(sent_as.is_some_and(|id| id != new_id), "{uploaded:?}: moved out, it is sent");
        assert_eq!(completed(), 2, "{uploaded:?}");
        // The folder was made on the server before its key was refused, so its delete stands behind it in the list, and so
        // does what is in it: nothing else waits.
        let mut waiting = pc.db.unsent_changes(0, 10, pc.now.get()).unwrap().items;
        waiting.retain(|change| change.group != "not_marked_synced" && !change.path.contains("Team/New"));
        assert!(waiting.is_empty(), "{uploaded:?}: nothing waits: {waiting:?}");
        let sent = pc.drive.changes_sent();
        assert!(!sent.iter().any(|route| route.starts_with("DELETE")), "{uploaded:?}: no delete is sent: {sent:?}");
    }
}

/// Two saves in the app's editor of a new file in a folder somebody else shared: both stay on this PC, the second after the
/// first, and the file is read with the second. Moved to an own folder it goes up with that content.
#[test]
fn saves_of_a_new_file_in_a_shared_folder_stay_here_until_it_is_moved_out() {
    let pc = Pc::new(Uploaded::Protected);
    let target = |parent_id: Option<String>, path: &str| crate::engine_bridge::FinderWriteTarget {
        file_id: None,
        parent_id,
        filename: "new.txt".into(),
        rel_path: Some(path.into()),
        kind: crate::engine_bridge::FinderWriteItemKind::File,
        contents_path: Some("viewer-edit".into()),
        content_type: None,
        base_version_identifier: None,
    };
    let team = pc.db.get_file_contract_state(PLAN).unwrap().and_then(|plan| plan.parent_id).expect("in the shared folder");
    let path = format!("{}/new.txt", pc.db.get_file(&team).unwrap().unwrap().path.trim_matches('/'));
    let made = crate::app::viewer_edit_api::anonymous_file(b"as made\n").unwrap();
    let queued = pc.bridge.queue_file_provider_create_from(target(Some(team), &path), Some(&made)).unwrap();
    let crate::engine_bridge::FinderWriteOutcome::Queued { file_id: Some(id), .. } = queued.outcome else {
        panic!("the create is queued")
    };
    pc.send();

    let session = pc.engine.acct.session_generation();
    let opening = pc.engine.viewer_opening(session, &id);
    let facts = pc.engine.edit_facts_for(session, &id, opening).unwrap();
    assert!(facts.only_here && facts.version == 0);
    for text in ["first\n", "second\n"] {
        let saved = pc.engine.save_text_for(session, &id, text, 0, opening);
        assert_eq!(saved, Ok(SaveEnd::OnlyHere { base: 0 }), "{text}");
    }
    pc.send();
    let finished = |route: &String| route.ends_with("/complete");
    assert!(!pc.drive.changes_sent().iter().any(finished), "no upload is finished without its key");
    let newest = pc.db.staged_save_source(&id).unwrap().expect("staged");
    assert_eq!(std::fs::read(newest.payload_path).unwrap(), b"second\n");

    let to_the_top = crate::engine_bridge::FinderWriteTarget {
        file_id: Some(id.clone()),
        contents_path: None,
        ..target(None, "new.txt")
    };
    pc.bridge.queue_local_rename(to_the_top, "new.txt").unwrap();
    for _ in 0..4 {
        pc.send();
    }
    assert_eq!(pc.db.unsent_changes(0, 10, pc.now.get()).unwrap().total, 0, "nothing waits");
    let own = pc.db.get_file_by_path("new.txt").unwrap().expect("under an id of the account's own").file_id;
    let version = pc.db.get_file_contract_state(&own).unwrap().unwrap().current_version;
    assert_eq!(version, 2, "the file as made, and the last save");
}

/// The bytes the new file `id` waits to be sent with.
fn staged_bytes(pc: &Pc, id: &str) -> Vec<u8> {
    let op = pc.db.list_operations_for_file(id).unwrap().pop().expect("it is queued");
    std::fs::read(op.payload_path.expect("its staged copy")).unwrap()
}

/// A file open in the app whose share ends: a save and a copy of it say that it is gone, and its words become a new file at
/// the account's own top level.
#[test]
fn a_save_of_a_file_whose_share_ended_goes_to_the_own_top_level() {
    let pc = Pc::new(Uploaded::Protected);
    set_current_version(&pc.db, PLAN, 1);
    let session = pc.engine.acct.session_generation();
    let opening = pc.engine.viewer_opening(session, PLAN);
    assert!(pc.engine.not_here_any_more(session, PLAN).is_none(), "it has a row");
    pc.db.purge_ended_shares(&[], &[], 1).unwrap();
    assert!(pc.db.get_file(PLAN).unwrap().is_none());

    let text = "typed while the share ended\n";
    assert_eq!(pc.engine.save_text_for(session, PLAN, text, 1, opening), Err(EditRefused::Gone));
    let copy = pc.engine.save_text_copy_for(session, PLAN, text, "Invented", "09.41", opening);
    assert_eq!(copy.err(), Some(EditRefused::Gone));
    assert!(pc.engine.not_here_any_more(session, PLAN).is_some_and(|gone| gone.copy.is_none()));

    let made = pc
        .engine
        .save_text_at_the_top_for(session, PLAN, "plan.txt", text, "Invented", "09.41")
        .expect("made");
    assert!(made.elsewhere && !made.only_here);
    assert_eq!(made.name, "plan.txt", "that name is free there");
    let row = pc.db.get_file(&made.id).unwrap().expect("it has a row");
    assert_eq!((row.parent_id, row.path.trim_matches('/')), (None, "plan.txt"));
    assert_eq!(staged_bytes(&pc, &made.id), text.as_bytes());

    // Another file's words find the name taken: the next one gets the name of a copy.
    let second = pc
        .engine
        .save_text_at_the_top_for(session, NOTES, "plan.txt", text, "Invented", "09.41")
        .expect("made");
    assert_eq!(second.name, "plan (Invented, 09.41).txt");
    assert_ne!(second.id, made.id);
}

/// A second save of a file from an ended share goes into the own file its first save made; in the Trash that file gives
/// a new one, and another session's map is not read.
#[test]
fn a_second_save_of_an_ended_share_goes_into_the_same_own_file() {
    let pc = Pc::new(Uploaded::Protected);
    set_current_version(&pc.db, PLAN, 1);
    let session = pc.engine.acct.session_generation();
    pc.db.purge_ended_shares(&[], &[], 1).unwrap();
    assert_eq!(pc.engine.save_text_for(session, PLAN, "one\n", 1, 0), Err(EditRefused::Gone));

    let one = "first words\n";
    let made = pc
        .engine
        .save_text_at_the_top_for(session, PLAN, "plan.txt", one, "Invented", "09.41")
        .expect("made");
    assert_eq!(made.name, "plan.txt");

    // The map of another sign-in is not read: its entry for the same `from` does not move this one's save.
    let other = SessionGeneration::for_test(9_999);
    crate::engine_bridge::remember_went(other, PLAN, "another-session-file", None);
    assert_eq!(crate::engine_bridge::went_home(other, PLAN).as_deref(), Some("another-session-file"));
    assert!(pc.engine.not_here_any_more(other, PLAN).is_none(), "another session is not signed in here");

    // The second save with the same `from` goes into that file: one row at the top, the second words staged.
    let two = "second words\n";
    let second = pc
        .engine
        .save_text_at_the_top_for(session, PLAN, "plan.txt", two, "Invented", "09.41")
        .expect("saved");
    assert_eq!((second.id.as_str(), second.name.as_str()), (made.id.as_str(), "plan.txt"));
    let row = pc.db.get_file_by_path("plan.txt").unwrap().expect("one own file named plan.txt");
    assert_eq!(row.file_id, made.id, "the second save went into the first file");
    assert_eq!(staged_bytes(&pc, &made.id), two.as_bytes());

    // The made file in the Trash gives a new one, and the map moves to it.
    let mut trashed = pc.db.get_file(&made.id).unwrap().expect("its row");
    trashed.status = FileStatus::Trashing;
    pc.db.upsert_file(&trashed).unwrap();
    let three = "third words\n";
    let third = pc
        .engine
        .save_text_at_the_top_for(session, PLAN, "plan.txt", three, "Invented", "09.41")
        .expect("made");
    assert_ne!(third.id, made.id);
    assert_eq!(staged_bytes(&pc, &third.id), three.as_bytes());
    assert_eq!(crate::engine_bridge::went_home(pc.engine.acct.sign_in(), PLAN).as_deref(), Some(third.id.as_str()));
}

/// A save whose own file was already moved to Files by the engine goes into the moved file.
#[test]
fn a_save_after_the_engines_own_move_goes_into_the_moved_file() {
    let pc = Pc::new(Uploaded::Protected);
    set_current_version(&pc.db, PLAN, 1);
    let session = pc.engine.acct.session_generation();
    pc.db.purge_ended_shares(&[], &[], 1).unwrap();

    // What the engine's own move does for an ended share: remember the file the words went to.
    let made = pc
        .engine
        .save_text_at_the_top_for(session, NOTES, "notes.txt", "moved words\n", "Invented", "09.41")
        .expect("made");
    let write = pc.db.held_write(&made.id).unwrap().map(|held| held.write_id);
    crate::engine_bridge::remember_went(pc.engine.acct.sign_in(), PLAN, &made.id, write);

    let gone = pc.engine.not_here_any_more(session, PLAN).expect("it is gone");
    assert_eq!(gone.copy, Some((made.id.clone(), "notes.txt".to_string())));
    let saved = pc
        .engine
        .save_text_at_the_top_for(session, PLAN, "plan.txt", "typed on\n", "Invented", "09.41")
        .expect("saved");
    assert_eq!((saved.id.as_str(), saved.name.as_str()), (made.id.as_str(), "notes.txt"));
    assert_eq!(staged_bytes(&pc, &made.id), b"typed on\n");
}

/// A lock of the screen between two saves changes nothing: the second one goes into the same own file. Other words that were
/// saved in that file since are not written over: the next save becomes a new file beside it, and the ones after it go there.
#[test]
fn a_save_after_a_lock_goes_on_in_the_own_file_and_never_over_other_words() {
    let pc = Pc::new(Uploaded::Protected);
    let session = pc.engine.acct.session_generation();
    pc.db.purge_ended_shares(&[], &[], 1).unwrap();
    let save = |session, text: &str| {
        pc.engine
            .save_text_at_the_top_for(session, PLAN, "plan.txt", text, "Invented", "09.41")
            .expect("saved")
    };
    let made = save(session, "first words\n");

    let moved = crate::account::SessionTransition::Write;
    let session = pc.engine.acct.advance_session_generation_holding_session_write_lock(moved);
    assert_eq!(save(session, "typed after the lock\n").id, made.id);
    assert_eq!(staged_bytes(&pc, &made.id), b"typed after the lock\n");

    // The file's own window saves other words in it.
    let opening = pc.engine.viewer_opening(session, &made.id);
    let waits = pc.db.staged_save_source(&made.id).unwrap().expect("it waits");
    assert!(pc.engine.continue_unsent_save(session, &made.id, opening, &waits));
    pc.engine.save_text_for(session, &made.id, "other words\n", waits.base, opening).expect("saved");

    let beside = save(session, "typed on in the first window\n");
    assert_ne!(beside.id, made.id);
    assert_eq!(staged_bytes(&pc, &made.id), b"other words\n");
    assert_eq!(staged_bytes(&pc, &beside.id), b"typed on in the first window\n");
    assert_eq!(save(session, "and on\n").id, beside.id);
    assert_eq!(staged_bytes(&pc, &beside.id), b"and on\n");
}

/// A copy of a file the account may only look at is never put in the folder it is in.
#[test]
fn a_copy_of_a_file_that_may_only_be_looked_at_goes_to_the_own_top_level() {
    let pc = Pc::new(Uploaded::Protected);
    let mut contract = pc.db.get_file_contract_state(PLAN).unwrap().unwrap();
    contract.current_version = 1;
    contract.permission_bits = PERMISSION_READ;
    pc.db.set_file_contract_state(&contract).unwrap();
    let session = pc.engine.acct.session_generation();
    let opening = pc.engine.viewer_opening(session, PLAN);
    let text = "typed before the right to change it went\n";
    assert_eq!(pc.engine.save_text_for(session, PLAN, text, 1, opening), Err(EditRefused::ReadOnly));
    let copy = pc.engine.save_text_copy_for(session, PLAN, text, "Invented", "09.41", opening).expect("made");
    assert!(copy.elsewhere && !copy.only_here);
    assert_eq!(pc.db.get_file(&copy.id).unwrap().expect("it has a row").parent_id, None);
    assert_eq!(staged_bytes(&pc, &copy.id), text.as_bytes());
}
