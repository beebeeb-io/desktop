//! The Files window's changes on a Mac, on the real engine and the real source (`EngineFilesSource::new_folder`,
//! `new_file`, `rename`, `move_to`, `duplicate`, `upload`), with the sync folder EMPTY as it is on a Mac (the person's
//! files are in the system's File Provider storage) and a local state that holds the parent rows. Each change must be
//! a queued write for the right parent id and name, listed at once (the row is in the state), and NOTHING is written
//! under the empty sync folder. Every name is invented.

use std::path::PathBuf;
use std::sync::Arc;

use beebeeb_engine::account_binding::Identity;
use beebeeb_engine::app::{Engine, EngineConfig};
use beebeeb_engine::host::ChannelHost;
use beebeeb_engine::runner::EngineRunner;
use beebeeb_engine::signin::memory_store::MemoryCredentials;
use beebeeb_engine::state_db::{FileEntry, FileStatus, ItemKind, OperationKind, PendingOperation, StateDb};
use beebeeb_engine::sync_view::Start;
use beebeeb_engine::test_api::fake_account::{start_fake, FakeAccount, TEST_PHRASE};
use zeroize::Zeroizing;

use super::*;
use crate::engine_host::EngineFilesSource;
use crate::frames::files::source::FilesSource;

const PASSWORD: &str = "an invented password for window edits";
const DIR: &str = "a0000000-0000-4000-8000-000000000801";
const OTHER_DIR: &str = "a0000000-0000-4000-8000-000000000802";
const INSIDE: &str = "a0000000-0000-4000-8000-000000000803";
const TOP: &str = "a0000000-0000-4000-8000-000000000804";
const SUB_DIR: &str = "a0000000-0000-4000-8000-000000000805";

struct Set {
    source: EngineFilesSource<MemoryCredentials>,
    engine: Arc<Engine<MemoryCredentials>>,
    root: PathBuf,
    db_path: PathBuf,
    _dir: tempfile::TempDir,
    _sync: tempfile::TempDir,
    _fake: beebeeb_engine::test_api::FakeApi,
    _running: tokio::runtime::Runtime,
}

fn put(db: &StateDb, id: &str, path: &str, kind: ItemKind, parent: Option<&str>) {
    let entry = FileEntry {
        file_id: id.to_string(),
        path: path.to_string(),
        status: FileStatus::Local,
        size_bytes: 10,
        modified_at: 1_794_000_000,
        content_hash: None,
        remote_updated_at: 1_794_000_000,
        parent_id: None,
        item_kind: kind,
    };
    let parent = parent.map(str::to_string);
    db.upsert_file_with_contract(&entry, |contract| {
        contract.item_kind = entry.item_kind.clone();
        contract.parent_id = parent;
    })
    .unwrap();
}

/// A signed-in engine, sync "running", the sync folder EMPTY, the state holding `Dir/`, `Other Dir/`, `Dir/inside.txt`,
/// `top.txt` and `Dir/Sub/`.
fn set(tag: &str) -> Set {
    let (account, phrase) = FakeAccount::register(&format!("window-edits-{tag}@beebeeb.io"), PASSWORD, TEST_PHRASE);
    let account = Arc::new(account);
    let fake = start_fake(account.clone());
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: format!("window-edits-slot-{tag}"),
        state_dir: crate::engine_host::tests::process_state_dir(),
        api_base: fake.base.clone(),
    };
    let engine = Engine::open(crate::shell::identity::engine_identity(), config, host, MemoryCredentials::default()).expect("the engine opens");
    engine.restore();
    let engine = Arc::new(engine);
    engine
        .sign_in_password(&account.email, Zeroizing::new(PASSWORD.into()))
        .expect("the fake accepts the password");
    engine.unlock_with_phrase(Zeroizing::new(phrase)).expect("the phrase unlocks");
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("state.db");
    let db = StateDb::open(&db_path).unwrap();
    put(&db, DIR, "Invented Dir", ItemKind::Folder, None);
    put(&db, OTHER_DIR, "Invented Other", ItemKind::Folder, None);
    put(&db, INSIDE, "Invented Dir/inside.txt", ItemKind::File, Some(DIR));
    put(&db, TOP, "top.txt", ItemKind::File, None);
    put(&db, SUB_DIR, "Invented Dir/Sub", ItemKind::Folder, Some(DIR));
    db.set_owner(&Identity::new(Some(&account.user_id), Some(&account.email))).unwrap();
    drop(db);
    engine.use_local_state_for_test(db_path.clone());
    let sync = tempfile::tempdir().unwrap();
    engine.use_running_root_for_test(sync.path().to_path_buf());
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let task = runtime.spawn(std::future::pending::<()>());
    let active = engine.accounts().active_account().expect("the account");
    *active.engine.try_lock().expect("the engine slot is free") = Some(EngineRunner::for_test_with_task(task));
    engine.set_view_for_test(|view| view.start = Start::Running);
    let root = engine.sync_root().expect("a sync folder");
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0, "a Mac's sync folder is empty");
    Set {
        source: EngineFilesSource::new(engine.clone()),
        engine,
        root,
        db_path,
        _dir: dir,
        _sync: sync,
        _fake: fake,
        _running: runtime,
    }
}

impl Set {
    fn db(&self) -> StateDb {
        StateDb::open(&self.db_path).unwrap()
    }
    fn ops(&self) -> Vec<PendingOperation> {
        self.db().list_due_operations(i64::MAX / 2).unwrap()
    }
    fn names_in(&self, parent: Option<&str>) -> Vec<String> {
        let mut names: Vec<String> = self
            .db()
            .children_of(parent)
            .unwrap()
            .into_iter()
            .map(|(e, _)| e.path.trim_matches('/').rsplit('/').next().unwrap().to_string())
            .collect();
        names.sort();
        names
    }
    fn nothing_under_the_root(&self) {
        assert_eq!(std::fs::read_dir(&self.root).unwrap().count(), 0, "nothing was written under the sync folder");
    }
    fn op_of(&self, kind: OperationKind, parent: Option<&str>) -> Option<PendingOperation> {
        self.ops().into_iter().find(|op| op.kind == kind && op.parent_id.as_deref() == parent)
    }
}

/// Upload and Duplicate run on a worker and answer through `changes`: take them until `done` holds.
fn wait_until(set: &mut Set, done: impl Fn(&Set) -> bool) -> Vec<Change> {
    let mut all = Vec::new();
    for _ in 0..400 {
        all.extend(set.source.changes());
        if done(set) {
            return all;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!("the worker did not finish");
}

fn child_id(set: &Set, parent: &str, name: &str) -> Option<String> {
    set.db().children_of(Some(parent)).unwrap().into_iter().find(|(e, _)| e.path.ends_with(name)).map(|(e, _)| e.file_id)
}

fn item(id: &str, name: &str, is_folder: bool) -> DriveItem {
    DriveItem {
        id: id.to_string(),
        parent_id: None,
        name: name.to_string(),
        is_folder,
        size: Some(10),
        child_count: None,
        modified_at: String::new(),
        mime: None,
        has_thumbnail: false,
        shared_type: None,
        shared_badges: Vec::new(),
        pc_status: None,
        is_protected: false,
    }
}

#[test]
fn new_folder_in_a_subfolder_is_a_queued_create_under_the_parents_id() {
    let mut set = set("nf");
    assert_eq!(set.source.new_folder(Some(DIR), "Invented made"), Ok(()));
    assert!(set.names_in(Some(DIR)).contains(&"Invented made".to_string()), "the list shows the row");
    assert!(set.op_of(OperationKind::CreateFolder, Some(DIR)).is_some(), "a queued create under Dir");
    set.nothing_under_the_root();
    // At the top, and a taken name (in any case) is refused.
    assert_eq!(set.source.new_folder(None, "Invented top made"), Ok(()));
    assert!(set.names_in(None).contains(&"Invented top made".to_string()));
    assert_eq!(set.source.new_folder(Some(DIR), "INVENTED MADE"), Err(ActionError::NameTaken));
    set.nothing_under_the_root();
}

#[test]
fn new_file_in_a_subfolder_is_a_queued_upload_listed_at_once() {
    let mut set = set("nfile");
    assert_eq!(set.source.new_file(Some(DIR), "Invented note.txt"), Ok(()));
    assert!(set.names_in(Some(DIR)).contains(&"Invented note.txt".to_string()));
    let op = set.op_of(OperationKind::UploadVersion, Some(DIR)).expect("a queued upload under Dir");
    assert!(op.payload_path.is_some_and(|p| std::path::Path::new(&p).exists()), "the bytes are staged");
    set.nothing_under_the_root();
    assert_eq!(set.source.new_file(Some(DIR), "invented NOTE.txt"), Err(ActionError::NameTaken));
}

#[test]
fn rename_is_a_queued_rename_and_the_row_shows_the_new_name_at_once() {
    let mut set = set("rn");
    assert_eq!(set.source.rename(&item(INSIDE, "inside.txt", false), "Invented renamed.txt"), Ok(()));
    assert!(set.names_in(Some(DIR)).contains(&"Invented renamed.txt".to_string()));
    assert!(!set.names_in(Some(DIR)).contains(&"inside.txt".to_string()));
    assert!(set.ops().iter().any(|op| op.kind == OperationKind::RenameFile && op.file_id.as_deref() == Some(INSIDE)));
    // A folder: its row and what is under it.
    assert_eq!(set.source.rename(&item(DIR, "Invented Dir", true), "Invented Dir 2"), Ok(()));
    let below = set.db().get_file(SUB_DIR).unwrap().unwrap();
    assert_eq!(below.path, "Invented Dir 2/Sub", "a folder's rows follow it");
    set.nothing_under_the_root();
}

#[test]
fn move_is_a_queued_move_under_the_new_parent() {
    let mut set = set("mv");
    assert_eq!(set.source.move_to(&[item(TOP, "top.txt", false)], Some(OTHER_DIR)), Ok(()));
    assert!(set.names_in(Some(OTHER_DIR)).contains(&"top.txt".to_string()));
    assert!(!set.names_in(None).contains(&"top.txt".to_string()));
    assert!(set.op_of(OperationKind::MoveFile, Some(OTHER_DIR)).is_some(), "a queued move under Other");
    // A folder never moves into itself.
    assert_eq!(set.source.move_to(&[item(DIR, "Invented Dir", true)], Some(SUB_DIR)), Err(ActionError::Failed));
    set.nothing_under_the_root();
}

#[test]
fn duplicate_is_a_queued_create_beside_the_item_with_its_bytes() {
    let set = set("dup");
    set.engine
        .queued_duplicate_using(&[INSIDE.to_string()], &|_| Ok(b"invented bytes".to_vec()))
        .expect("queued");
    assert!(set.names_in(Some(DIR)).contains(&"inside - Copy.txt".to_string()));
    let op = set.op_of(OperationKind::UploadVersion, Some(DIR)).expect("a queued upload under Dir");
    assert_eq!(std::fs::read(op.payload_path.unwrap()).unwrap(), b"invented bytes");
    set.nothing_under_the_root();
}

#[test]
fn files_and_folders_from_this_pc_are_queued_creates_in_the_folder() {
    let mut set = set("drop");
    let from = tempfile::tempdir().unwrap();
    let file = from.path().join("Invented drop.txt");
    std::fs::write(&file, b"dropped").unwrap();
    let folder = from.path().join("Invented dropped dir");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("deep.txt"), b"deep").unwrap();
    assert_eq!(set.source.upload(Some(DIR), &[file.clone(), folder]), Ok(()));
    wait_until(&mut set, |s| child_id(s, DIR, "Invented dropped dir").and_then(|d| child_id(s, &d, "deep.txt")).is_some() && child_id(s, DIR, "Invented drop.txt").is_some());
    assert!(set.names_in(Some(DIR)).contains(&"Invented drop.txt".to_string()));
    assert!(set.names_in(Some(DIR)).contains(&"Invented dropped dir".to_string()));
    let made = set.db().children_of(Some(DIR)).unwrap().into_iter().find(|(e, _)| e.path.ends_with("Invented dropped dir")).unwrap().0;
    assert!(set.names_in(Some(&made.file_id)).contains(&"deep.txt".to_string()), "the folder's file is in it");
    // The same file again gets a numbered name, never the first one's place.
    assert_eq!(set.source.upload(Some(DIR), &[file]), Ok(()));
    wait_until(&mut set, |s| s.names_in(Some(DIR)).contains(&"Invented drop (2).txt".to_string()));
    assert!(set.names_in(Some(DIR)).contains(&"Invented drop (2).txt".to_string()));
    set.nothing_under_the_root();
}

#[test]
fn a_picked_folder_with_names_the_bridge_ignores_still_goes_in_whole() {
    let mut set = set("ignored");
    let from = tempfile::tempdir().unwrap();
    let folder = from.path().join("Invented opened dir");
    std::fs::create_dir_all(folder.join("Inner")).unwrap();
    for ignored in [".DS_Store", "~$a.docx", "._a.txt"] {
        std::fs::write(folder.join(ignored), b"junk").unwrap();
    }
    // An ordinary file on a Mac, whatever its ending.
    std::fs::write(folder.join("Draft.tmp"), b"draft").unwrap();
    std::fs::write(folder.join("a.txt"), b"a").unwrap();
    std::fs::write(folder.join("Inner").join(".DS_Store"), b"junk").unwrap();
    std::fs::write(folder.join("Inner").join("b.txt"), b"b").unwrap();
    assert_eq!(set.source.upload(Some(DIR), &[folder]), Ok(()));
    // The worker makes the names in byte order, so `Inner` and its file come before `a.txt`: wait for the last one too.
    wait_until(&mut set, |s| {
        let Some(top) = child_id(s, DIR, "Invented opened dir") else { return false };
        let inner_file = child_id(s, &top, "Inner").and_then(|i| child_id(s, &i, "b.txt"));
        inner_file.is_some() && child_id(s, &top, "a.txt").is_some()
    });
    let made = set.db().children_of(Some(DIR)).unwrap().into_iter().find(|(e, _)| e.path.ends_with("Invented opened dir")).unwrap().0;
    assert_eq!(set.names_in(Some(&made.file_id)), vec!["Draft.tmp".to_string(), "Inner".to_string(), "a.txt".to_string()]);
    let inner = set.db().children_of(Some(&made.file_id)).unwrap().into_iter().find(|(e, _)| e.path.ends_with("Inner")).unwrap().0;
    assert_eq!(set.names_in(Some(&inner.file_id)), vec!["b.txt".to_string()]);
    // Nothing for an ignored name, and no second folder from a Try again.
    assert_eq!(set.names_in(Some(DIR)).iter().filter(|n| n.starts_with("Invented opened dir")).count(), 1);
    set.nothing_under_the_root();
}

fn put_sized(db: &StateDb, id: &str, path: &str, parent: Option<&str>, size: i64) {
    put(db, id, path, ItemKind::File, parent);
    let mut entry = db.get_file(id).unwrap().unwrap();
    entry.size_bytes = size;
    db.upsert_file_with_contract(&entry, |contract| {
        contract.item_kind = ItemKind::File;
        contract.parent_id = parent.map(str::to_string);
    })
    .unwrap();
}

#[test]
fn review_two_same_named_items_in_one_move_batch_are_refused_before_anything_is_queued() {
    let mut set = set("rv7");
    let (a, b) = ("a0000000-0000-4000-8000-000000000811", "a0000000-0000-4000-8000-000000000812");
    put_sized(&set.db(), a, "Invented Dir/same.txt", Some(DIR), 10);
    put_sized(&set.db(), b, "Invented Other/Same.txt", Some(OTHER_DIR), 10);
    let target = "a0000000-0000-4000-8000-000000000813";
    put(&set.db(), target, "Invented Target", ItemKind::Folder, None);
    let result = set.source.move_to(&[item(a, "same.txt", false), item(b, "Same.txt", false)], Some(target));
    assert_eq!(result, Err(ActionError::NameTaken));
    assert!(set.ops().iter().all(|op| op.kind != OperationKind::MoveFile), "nothing was queued");
    assert_eq!(set.db().get_file(a).unwrap().unwrap().path, "Invented Dir/same.txt");
}

#[test]
fn review_duplicate_of_an_item_whose_parent_row_is_missing_is_not_found_and_makes_nothing() {
    let set = set("rv6");
    let orphan = "a0000000-0000-4000-8000-000000000821";
    put_sized(&set.db(), orphan, "Invented Gone/orphan.txt", Some("a0000000-0000-4000-8000-0000000008ff"), 10);
    let result = set.engine.queued_duplicate_using(&[orphan.to_string()], &|_| Ok(b"x".to_vec()));
    assert!(matches!(result, Err(beebeeb_engine::drive_v2::DriveError::NotFound)), "{result:?}");
    assert!(!set.names_in(None).iter().any(|n| n.contains("orphan")), "no copy at the top");
}

#[test]
fn review_duplicate_of_a_folder_with_a_file_over_the_limit_is_refused_before_the_first_create() {
    let set = set("rv2");
    let big = "a0000000-0000-4000-8000-000000000831";
    put_sized(&set.db(), big, "Invented Dir/big.bin", Some(DIR), 65 * 1024 * 1024);
    let before = set.names_in(None);
    let result = set.engine.queued_duplicate_using(&[DIR.to_string()], &|_| Ok(b"x".to_vec()));
    assert!(matches!(result, Err(beebeeb_engine::drive_v2::DriveError::TooLarge)), "{result:?}");
    assert_eq!(set.names_in(None), before, "no partial copy");
}

#[test]
fn review_duplicate_runs_on_a_worker_and_the_copy_arrives_through_changes() {
    let mut set = set("rv2w");
    // Accepted at once; nothing has to be downloaded on the window's thread (the fake serves no bytes: the copy of a
    // file fails on the worker and is said through `changes`, never in the call).
    assert_eq!(set.source.duplicate(&[item(INSIDE, "inside.txt", false)], &[]), Ok(()));
    let mut seen = Vec::new();
    for _ in 0..400 {
        seen.extend(set.source.changes());
        if !seen.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        seen.iter().any(|c| matches!(c, Change::Copied { .. } | Change::Failed(files_source::Action::Duplicate, _))),
        "the worker answered through changes"
    );
}

// ── Fix-all 2, item 12: every change of the window tells Finder at once ────────────────────────────────────────────
//
// An in-app Move reached Finder 29 minutes later: the signal was left to the runner's next queue step, which skipped it
// for a move into a folder Finder never listed, and the extension's filter dropped the change besides. The window's own
// changes now tell the working set and the folders they touched, the old parent and the new one, from the call itself.
// The port is the engine's fake one (`FinderCopiesPort`): it counts the signals it was asked for.

use beebeeb_engine::file_provider_port::{Container, FinderCopiesPort, with_port};

/// What the fake port was asked, as a set of words (the order the folders are named in is not the point).
fn asked(port: &FinderCopiesPort) -> std::collections::BTreeSet<String> {
    port.containers()
        .into_iter()
        .map(|container| format!("{container:?}"))
        .collect()
}

fn folder(id: &str) -> String {
    format!("{:?}", Container::Folder(id.to_string()))
}

fn top() -> String {
    format!("{:?}", Container::Top)
}

#[test]
fn a_move_tells_finder_through_the_working_set_and_both_of_its_folders() {
    let mut set = set("tell-mv");
    let port = Arc::new(FinderCopiesPort::default());
    with_port(port.clone(), || {
        assert_eq!(
            set.source.move_to(&[item(TOP, "top.txt", false)], Some(OTHER_DIR)),
            Ok(())
        );
    });
    assert_eq!(port.signals(), 1, "the working set, once, from the call itself");
    assert_eq!(
        asked(&port),
        [folder(OTHER_DIR), top()].into_iter().collect(),
        "the folder it entered and the top it left"
    );
}

#[test]
fn a_move_between_folders_tells_both_of_them() {
    let mut set = set("tell-mv2");
    let port = Arc::new(FinderCopiesPort::default());
    with_port(port.clone(), || {
        assert_eq!(
            set.source
                .move_to(&[item(INSIDE, "inside.txt", false)], Some(OTHER_DIR)),
            Ok(())
        );
    });
    assert_eq!(port.signals(), 1);
    assert_eq!(asked(&port), [folder(DIR), folder(OTHER_DIR)].into_iter().collect());
}

#[test]
fn a_rename_tells_finder_the_folder_it_is_in() {
    let mut set = set("tell-rn");
    let port = Arc::new(FinderCopiesPort::default());
    with_port(port.clone(), || {
        assert_eq!(
            set.source
                .rename(&item(INSIDE, "inside.txt", false), "Invented renamed.txt"),
            Ok(())
        );
    });
    assert_eq!(port.signals(), 1);
    assert_eq!(asked(&port), [folder(DIR)].into_iter().collect());
    // A folder at the top: the top.
    let port = Arc::new(FinderCopiesPort::default());
    with_port(port.clone(), || {
        assert_eq!(
            set.source.rename(&item(DIR, "Invented Dir", true), "Invented Dir 2"),
            Ok(())
        );
    });
    assert_eq!(port.signals(), 1);
    assert_eq!(asked(&port), [top()].into_iter().collect());
}

#[test]
fn a_new_folder_and_a_new_file_tell_finder_the_folder_they_are_made_in() {
    let mut set = set("tell-new");
    let port = Arc::new(FinderCopiesPort::default());
    with_port(port.clone(), || {
        assert_eq!(set.source.new_folder(Some(DIR), "Invented made"), Ok(()));
    });
    assert_eq!((port.signals(), asked(&port)), (1, [folder(DIR)].into_iter().collect()));
    let port = Arc::new(FinderCopiesPort::default());
    with_port(port.clone(), || {
        assert_eq!(set.source.new_file(None, "Invented note.txt"), Ok(()));
    });
    assert_eq!((port.signals(), asked(&port)), (1, [top()].into_iter().collect()));
}

#[test]
fn a_duplicate_tells_finder_the_folder_the_copy_is_made_in() {
    let set = set("tell-dup");
    let port = Arc::new(FinderCopiesPort::default());
    with_port(port.clone(), || {
        set.engine
            .queued_duplicate_using(&[INSIDE.to_string()], &|_| Ok(b"invented bytes".to_vec()))
            .expect("queued");
    });
    assert_eq!(port.signals(), 1);
    assert_eq!(asked(&port), [folder(DIR)].into_iter().collect());
}

#[test]
fn an_upload_tells_finder_the_folder_it_goes_into_and_the_folders_it_makes() {
    let set = set("tell-up");
    let from = tempfile::tempdir().unwrap();
    let file = from.path().join("Invented drop.txt");
    std::fs::write(&file, b"dropped").unwrap();
    let tree = from.path().join("Invented dropped dir");
    std::fs::create_dir(&tree).unwrap();
    std::fs::write(tree.join("deep.txt"), b"deep").unwrap();
    let port = Arc::new(FinderCopiesPort::default());
    with_port(port.clone(), || {
        assert_eq!(set.engine.queued_copy_in(Some(DIR), &[file, tree]).unwrap(), 2);
    });
    assert_eq!(port.signals(), 1, "one signal for the whole upload");
    let told = port.containers();
    assert!(
        told.contains(&Container::Folder(DIR.to_string())),
        "the folder it goes into: {told:?}"
    );
    assert!(told.len() >= 2, "and the folder the upload made inside it: {told:?}");
}

/// A change that did not go through names nothing it did not do: a refused move tells nobody.
#[test]
fn a_refused_change_tells_finder_nothing() {
    let mut set = set("tell-no");
    let port = Arc::new(FinderCopiesPort::default());
    with_port(port.clone(), || {
        // A folder never moves into itself.
        assert_eq!(
            set.source.move_to(&[item(DIR, "Invented Dir", true)], Some(SUB_DIR)),
            Err(ActionError::Failed)
        );
    });
    assert_eq!(port.signals(), 0);
    assert!(port.containers().is_empty());
}
