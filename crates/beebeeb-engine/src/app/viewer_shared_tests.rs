//! A change this account makes to an item somebody else shared with it: the item stays readable for its owner. Two
//! accounts with their own keys and real key wraps (`test_api::fake_shared`): a file in a shared folder and a file
//! shared by itself, both with write permission, their current version uploaded with version metadata and without. The
//! member changes them the ways the app has: in the sync folder (an edit, a rename, a move, a delete) and in the app's own
//! editor. After each, the name and the content on the server are opened with the owner's key. And what an older version
//! left in the queue: its refused changes go out once, its refused deletes never.

use super::*;
use crate::api_client::ApiClient;
use crate::engine_bridge::EngineBridge;
use crate::state_db::{FileStatus, OperationKind, OperationPauseReason, RefusedShared, RetryOutcome};
use crate::test_api::fake_shared::{CONTENT, Keys, MINE, NOTES, OLD, PLAN, SharedDrive, Uploaded};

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
        let path = state.path().join("state.db");
        let db = Arc::new(StateDb::open(&path).unwrap());
        db.set_owner(&Identity::new(Some(&drive.member.user_id), Some(&drive.member.email)))
            .unwrap();
        engine.use_local_state_for_test(path);
        engine.use_sync_root_for_test(root.path().to_path_buf());
        let (token, key) = (drive.member.session_token.clone(), drive.member.master_key);
        let api = Arc::new(ApiClient::new(drive.api.base.clone(), token, key));
        let pc = Self {
            bridge: EngineBridge::new(&TEST, db.clone(), api),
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
        std::fs::rename(&from, &to).unwrap();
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
        // The editor needs the version the local state has. The list of a shared folder does not say it, so it is set
        // here as an earlier landing on this PC leaves it.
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

        assert_eq!(pc.start_again(), Some(RefusedShared { released: 2, taken_back: 0 }), "{uploaded:?}");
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
    assert_eq!(pc.start_again(), Some(RefusedShared { released: 1, taken_back: 0 }));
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
    assert_eq!(pc.start_again(), Some(RefusedShared { released: 0, taken_back: 1 }));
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
