//! An open file at the engine (`Engine::open_file_facts`, `Engine::open_file_in_memory`), against the engine's own
//! doubles: two invented accounts on the fake API on loopback, each file's content encrypted by core's chunk
//! encryptor under that account's key (`FakeAccount::add_file_with_content`), a state database of each test's own
//! (`Engine::use_local_state_for_test`) recorded as one account's. Sessions are put in memory as a sign-in and an
//! unlock leave them. Every name, key and byte is invented.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

use super::super::{Engine, EngineConfig};
use super::*;
use crate::account::SessionTransition;
use crate::account_binding::Identity;
use crate::app::viewer_edit_api::SaveEnd;
use crate::host::ChannelHost;
use crate::identity::TEST;
use crate::session::Session;
use crate::signin::memory_store::MemoryCredentials;
use crate::state_db::{
    AcceptOutcome, ClaimOutcome, FileEntry, FileStatus, FinderAccept, FinderAcceptKind, ItemKind, LandingInput,
    PendingOperation, StateDb, StateDbError,
};
use crate::test_api::fake_account::{FakeAccount, TEST_PHRASE, account_handler};
use crate::test_api::{FakeApi, Handler, Reply, Request};

type TestEngine = Engine<MemoryCredentials>;

const NOTE: &str = "a0000000-0000-4000-8000-000000000401";
const EMPTY: &str = "a0000000-0000-4000-8000-000000000402";
const FOLDER: &str = "a0000000-0000-4000-8000-000000000403";
const NOT_ON_SERVER: &str = "a0000000-0000-4000-8000-000000000404";
const THEIRS: &str = "a0000000-0000-4000-8000-000000000501";

const ANSWER: u8 = 0;
const SERVER_ERROR: u8 = 1;
const SESSION_ENDED: u8 = 2;

const NO_LIMIT: u64 = 1 << 20;

/// Three chunks of the fake's size and a part of a fourth.
fn note_text() -> Vec<u8> {
    (0..3_500u32).map(|i| b'a' + (i % 23) as u8).collect()
}

/// Holds every chunk request until released, and says when one arrived.
#[derive(Default)]
struct Hold {
    on: AtomicBool,
    released: Mutex<bool>,
    wake: Condvar,
    arrived: Mutex<Option<mpsc::Sender<()>>>,
}

impl Hold {
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.wake.notify_all();
    }

    fn wait(&self) {
        if !self.on.load(Ordering::SeqCst) {
            return;
        }
        if let Some(arrived) = self.arrived.lock().unwrap().as_ref() {
            let _ = arrived.send(());
        }
        let mut released = self.released.lock().unwrap();
        while !*released {
            released = self.wake.wait(released).unwrap();
        }
    }
}

struct Fake {
    api: FakeApi,
    first: Arc<FakeAccount>,
    second: Arc<FakeAccount>,
    /// How a chunk request answers.
    chunk_mode: Arc<AtomicU8>,
    hold: Arc<Hold>,
    /// A file's row names no size (a legacy row).
    no_size: Arc<AtomicBool>,
}

fn is_chunk(req: &Request) -> bool {
    req.method == "GET" && req.path.contains("/chunks/")
}

fn fake(tag: &str) -> Fake {
    let (first, _) = FakeAccount::register(&format!("{tag}-one@example.eu"), "an invented password", TEST_PHRASE);
    // Another phrase: another vault key, so the second account cannot open the first's files.
    let (second, _) = FakeAccount::register(
        &format!("{tag}-two@example.eu"),
        "an invented password",
        "legal winner thank year wave sausage worth useful legal winner thank yellow",
    );
    let (first, second) = (Arc::new(first), Arc::new(second));
    assert_ne!(first.master_key, second.master_key);
    first.add_file_with_content(NOTE, None, "Invented note.txt", &note_text());
    first.add_file_with_content(EMPTY, None, "Invented empty.txt", b"");
    second.add_file_with_content(THEIRS, None, "Second account plan.txt", b"the second account's words");
    let (one, two): (Handler, Handler) = (account_handler(first.clone()), account_handler(second.clone()));
    let second_token = second.session_token.clone();
    let (chunk_mode, hold) = (Arc::new(AtomicU8::new(ANSWER)), Arc::new(Hold::default()));
    let no_size = Arc::new(AtomicBool::new(false));
    let (mode_in, hold_in, no_size_in) = (chunk_mode.clone(), hold.clone(), no_size.clone());
    let api = FakeApi::start(Arc::new(move |req: &Request| {
        let rest = if req.bearer() == Some(second_token.as_str()) {
            &two
        } else {
            &one
        };
        if is_chunk(req) {
            hold_in.wait();
            match mode_in.load(Ordering::SeqCst) {
                SERVER_ERROR => return Reply::json(500, serde_json::json!({ "error": "a server body" })),
                SESSION_ENDED => return Reply::json(401, serde_json::json!({ "error": "a server body" })),
                _ => {}
            }
        }
        let reply = rest(req);
        if no_size_in.load(Ordering::SeqCst) && req.route() == format!("GET /api/v1/files/{NOTE}") {
            let mut row: serde_json::Value = serde_json::from_slice(&reply.body).expect("the fake's row");
            row.as_object_mut().expect("a row").remove("size_bytes");
            return Reply::ok(row);
        }
        reply
    }));
    Fake {
        api,
        first,
        second,
        chunk_mode,
        hold,
        no_size,
    }
}

fn engine_at(base: &str) -> Arc<TestEngine> {
    let state_dir = crate::state_paths::init_for_test();
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: "an-invented-viewer-slot".into(),
        state_dir,
        api_base: base.to_string(),
    };
    Arc::new(Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the handle opens"))
}

/// A session in memory, as a sign-in and an unlock of `account` leave it.
fn signed_in(engine: &TestEngine, account: &FakeAccount) {
    let _writes = engine.writes.write().unwrap();
    engine
        .acct
        .advance_session_generation_holding_session_write_lock(SessionTransition::Write);
    *engine.acct.session.lock().unwrap() = Some(Session {
        token: account.session_token.clone(),
        master_key: account.master_key,
        email: Some(account.email.clone()),
    });
    engine.remember_session_user_id(Some(account.user_id.clone()));
    engine.set_auth_present(true);
}

fn row(db: &StateDb, id: &str, path: &str, size: i64, folder: bool) {
    let entry = FileEntry {
        file_id: id.into(),
        path: path.into(),
        status: FileStatus::CloudOnly,
        size_bytes: size,
        modified_at: 1_794_000_000,
        content_hash: None,
        remote_updated_at: 1_794_000_000,
        parent_id: None,
        item_kind: if folder { ItemKind::Folder } else { ItemKind::File },
    };
    db.upsert_file_with_contract(&entry, |contract| contract.item_kind = entry.item_kind.clone())
        .unwrap();
}

/// A state database recorded as `owner`'s, with the first account's rows, and the engine reading it.
fn local_state(engine: &TestEngine, owner: &FakeAccount) -> (tempfile::TempDir, StateDb) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let db = StateDb::open(&path).unwrap();
    row(&db, FOLDER, "Invented folder", 0, true);
    row(&db, NOTE, "Invented folder/Deeper/Invented note.txt", 3_500, false);
    row(&db, EMPTY, "Invented empty.txt", 0, false);
    row(&db, NOT_ON_SERVER, "Invented gone.txt", 12, false);
    row(&db, THEIRS, "Second account plan.txt", 26, false);
    db.set_owner(&Identity::new(Some(&owner.user_id), Some(&owner.email)))
        .unwrap();
    engine.use_local_state_for_test(path);
    (dir, db)
}

fn open(engine: &TestEngine, id: &str, max: u64) -> Result<OpenedFile, OpenFileError> {
    engine.open_file_in_memory(id, max, &|_, _| {}, &AtomicBool::new(false))
}

fn chunk_requests(fake: &Fake) -> usize {
    fake.api.requests().iter().filter(|req| is_chunk(req)).count()
}

fn kind(result: Result<OpenedFile, OpenFileError>) -> OpenFileError {
    result.expect_err("no content is handed over")
}

#[test]
fn a_file_opens_in_memory_by_the_download_path_and_nothing_about_it_is_recorded() {
    let fake = fake("opens");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let (_dir, db) = local_state(&engine, &fake.first);

    let facts = engine.open_file_facts(NOTE).expect("the facts");
    assert_eq!(facts.name, "Invented note.txt");
    assert_eq!(facts.folders, ["Invented folder", "Deeper"]);
    assert_eq!(facts.size, 3_500);
    assert_eq!(facts.session, engine.session_turn());

    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_in = seen.clone();
    let opened = engine
        .open_file_in_memory(
            NOTE,
            NO_LIMIT,
            &move |done, total| seen_in.lock().unwrap().push((done, total)),
            &AtomicBool::new(false),
        )
        .expect("the file opens");
    assert_eq!(&*opened.bytes, &note_text()[..], "the decrypted bytes are the file's");
    assert_eq!(opened.session, engine.session_turn());
    assert_eq!(chunk_requests(&fake), 4, "every chunk was asked for once");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.last(), Some(&(3_500, 3_500)), "progress ends at the whole file");
    assert!(
        seen.windows(2).all(|pair| pair[0].0 <= pair[1].0),
        "progress never goes back"
    );

    // Nothing about the file is recorded: it is as online-only as before, and nothing is cached.
    let after = db.get_file(NOTE).unwrap().unwrap();
    assert_eq!(after.status, FileStatus::CloudOnly);
    assert_eq!(db.kept_rows().unwrap().len(), 0);

    // A `{:?}` of either answer prints no name and no content.
    let printed = format!("{facts:?} {opened:?}");
    assert!(!printed.contains("Invented"), "{printed}");
    assert!(printed.contains("3500"), "{printed}");
}

#[test]
fn an_empty_file_opens_as_no_bytes() {
    let fake = fake("empty");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let _state = local_state(&engine, &fake.first);
    let opened = open(&engine, EMPTY, NO_LIMIT).expect("the empty file opens");
    assert!(opened.bytes.is_empty());
    assert_eq!(engine.open_file_facts(EMPTY).unwrap().size, 0);
}

#[test]
fn a_file_over_the_limit_is_refused_before_a_chunk_is_asked_for() {
    let fake = fake("large");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let _state = local_state(&engine, &fake.first);
    assert_eq!(
        kind(open(&engine, NOTE, 3_499)),
        OpenFileError::TooLarge { size: 3_500 }
    );
    assert_eq!(chunk_requests(&fake), 0);
    // At the limit it opens.
    assert_eq!(open(&engine, NOTE, 3_500).unwrap().bytes.len(), 3_500);
}

#[test]
fn a_row_that_names_no_size_is_held_to_the_limit_once_its_bytes_are_counted() {
    let fake = fake("legacy");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let _state = local_state(&engine, &fake.first);
    fake.no_size.store(true, Ordering::SeqCst);
    // Nothing says how large it is before it is downloaded: it is, and then it is not handed over. No size is
    // claimed for it.
    assert_eq!(kind(open(&engine, NOTE, 3_499)), OpenFileError::OverLimit);
    assert_eq!(chunk_requests(&fake), 4);
    assert_eq!(open(&engine, NOTE, 3_500).unwrap().bytes.len(), 3_500);
}

#[test]
fn a_refusal_of_the_server_has_its_kind_and_hands_over_nothing() {
    let fake = fake("refused");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let _state = local_state(&engine, &fake.first);

    fake.chunk_mode.store(SERVER_ERROR, Ordering::SeqCst);
    assert_eq!(kind(open(&engine, NOTE, NO_LIMIT)), OpenFileError::Failed);
    fake.chunk_mode.store(SESSION_ENDED, Ordering::SeqCst);
    assert_eq!(kind(open(&engine, NOTE, NO_LIMIT)), OpenFileError::SessionEnded);
    fake.chunk_mode.store(ANSWER, Ordering::SeqCst);
    // In the local state, gone from Beebeeb.
    assert_eq!(kind(open(&engine, NOT_ON_SERVER, NO_LIMIT)), OpenFileError::NotFound);
    // Not in the local state at all; and a folder is not a file to open.
    assert_eq!(
        engine.open_file_facts("a0000000-0000-4000-8000-00000000ffff"),
        Err(OpenFileError::NotFound)
    );
    assert_eq!(engine.open_file_facts(FOLDER), Err(OpenFileError::NotFound));
    // And after the refusals the file still opens.
    assert_eq!(open(&engine, NOTE, NO_LIMIT).unwrap().bytes.len(), 3_500);
}

#[test]
fn beebeeb_out_of_reach_is_offline() {
    let fake = fake("offline");
    // A closed loopback port.
    let engine = engine_at("http://127.0.0.1:9");
    signed_in(&engine, &fake.first);
    let _state = local_state(&engine, &fake.first);
    assert_eq!(kind(open(&engine, NOTE, NO_LIMIT)), OpenFileError::Offline);
}

#[test]
fn signed_out_or_locked_nothing_is_read_and_nothing_is_asked() {
    let fake = fake("out");
    let engine = engine_at(&fake.api.base);
    let _state = local_state(&engine, &fake.first);
    assert_eq!(engine.open_file_facts(NOTE), Err(OpenFileError::NotSignedIn));
    assert_eq!(kind(open(&engine, NOTE, NO_LIMIT)), OpenFileError::NotSignedIn);

    signed_in(&engine, &fake.first);
    assert!(engine.open_file_facts(NOTE).is_ok());
    engine.forget_session(SessionTransition::Lock);
    assert_eq!(engine.open_file_facts(NOTE), Err(OpenFileError::NotSignedIn));
    assert_eq!(kind(open(&engine, NOTE, NO_LIMIT)), OpenFileError::NotSignedIn);
    assert_eq!(fake.api.requests().len(), 0, "nothing was asked of Beebeeb");
}

#[test]
fn a_computer_where_nothing_has_synced_yet_says_that_and_never_that_the_file_is_not_there() {
    let fake = fake("nothingyet");
    let engine = engine_at(&fake.api.base);
    // Signed in, and no local state was ever made here.
    signed_in(&engine, &fake.first);
    assert_eq!(engine.open_file_facts(NOTE), Err(OpenFileError::NothingSynced));
    assert_eq!(
        local(&engine, NOTE, NO_LIMIT).map(|_| ()).unwrap_err(),
        OpenFileError::NothingSynced
    );
    assert_eq!(OpenFileError::NothingSynced.kind(), "nothing_synced");
    assert_eq!(fake.api.requests().len(), 0, "nothing was asked of Beebeeb");
    // Once it has synced, a file it does not list is "no such file".
    let _state = local_state(&engine, &fake.first);
    assert!(engine.open_file_facts(NOTE).is_ok());
    assert_eq!(engine.open_file_facts("no-such-file"), Err(OpenFileError::NotFound));
}

#[test]
fn another_accounts_local_state_answers_nothing_and_its_files_are_never_asked_for() {
    let fake = fake("other");
    let engine = engine_at(&fake.api.base);
    // The local state is the first account's; the second account is signed in.
    let _state = local_state(&engine, &fake.first);
    signed_in(&engine, &fake.second);
    assert_eq!(engine.open_file_facts(NOTE), Err(OpenFileError::NotYours));
    assert_eq!(engine.open_file_facts(THEIRS), Err(OpenFileError::NotYours));
    assert_eq!(kind(open(&engine, NOTE, NO_LIMIT)), OpenFileError::NotYours);
    assert_eq!(kind(open(&engine, THEIRS, NO_LIMIT)), OpenFileError::NotYours);
    assert_eq!(fake.api.requests().len(), 0, "nothing was asked of Beebeeb");
}

#[test]
fn the_second_account_opens_its_own_file_with_its_own_key() {
    let fake = fake("second");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.second);
    let _state = local_state(&engine, &fake.second);
    assert_eq!(
        &*open(&engine, THEIRS, NO_LIMIT).unwrap().bytes,
        b"the second account's words"
    );
    // The first account's file is not the second's on the server: its row is not served to this token.
    assert_eq!(kind(open(&engine, NOTE, NO_LIMIT)), OpenFileError::NotFound);
}

/// Start an open on a thread of its own while the fake holds every chunk; the answer comes down the channel.
fn open_held(
    fake: &Fake,
    engine: &Arc<TestEngine>,
    cancel: &Arc<AtomicBool>,
) -> mpsc::Receiver<Result<usize, OpenFileError>> {
    let (arrived, chunk_arrived) = mpsc::channel();
    *fake.hold.arrived.lock().unwrap() = Some(arrived);
    fake.hold.on.store(true, Ordering::SeqCst);
    let (answer, answered) = mpsc::channel();
    let (engine, cancel) = (engine.clone(), cancel.clone());
    std::thread::spawn(move || {
        let result = engine.open_file_in_memory(NOTE, NO_LIMIT, &|_, _| {}, &cancel);
        let _ = answer.send(result.map(|opened| opened.bytes.len()));
    });
    chunk_arrived
        .recv_timeout(Duration::from_secs(10))
        .expect("the download asked for a chunk");
    answered
}

#[test]
fn a_cancelled_download_ends_while_beebeeb_still_holds_the_chunk() {
    let fake = fake("cancel");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let _state = local_state(&engine, &fake.first);
    let cancel = Arc::new(AtomicBool::new(false));
    let answered = open_held(&fake, &engine, &cancel);
    // Not answered while the chunk is held and nothing was cancelled.
    assert!(answered.recv_timeout(Duration::from_millis(200)).is_err());
    cancel.store(true, Ordering::SeqCst);
    let answer = answered.recv_timeout(Duration::from_secs(5));
    fake.hold.release();
    assert_eq!(answer, Ok(Err(OpenFileError::Cancelled)));
}

#[test]
fn a_lock_during_the_download_ends_it_and_hands_over_nothing() {
    let fake = fake("lock");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let _state = local_state(&engine, &fake.first);
    let answered = open_held(&fake, &engine, &Arc::new(AtomicBool::new(false)));
    engine.forget_session(SessionTransition::Lock);
    let answer = answered.recv_timeout(Duration::from_secs(5));
    fake.hold.release();
    assert_eq!(answer, Ok(Err(OpenFileError::NotSignedIn)));
}

#[test]
fn content_decrypted_across_a_session_change_is_never_handed_over() {
    let fake = fake("across");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let _state = local_state(&engine, &fake.first);
    // The session is locked and unlocked again as the LAST chunk is decrypted: the download itself finishes with
    // every byte, for a session that is no longer the one it began in.
    let (again, calls) = (engine.clone(), Arc::new(AtomicUsize::new(0)));
    let (first, calls_in) = (fake.first.clone(), calls.clone());
    let result = engine.open_file_in_memory(
        NOTE,
        NO_LIMIT,
        &move |done, total| {
            if done == total && calls_in.fetch_add(1, Ordering::SeqCst) == 0 {
                again.forget_session(SessionTransition::Lock);
                signed_in(&again, &first);
            }
        },
        &AtomicBool::new(false),
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1, "the session changed at the last chunk");
    assert_eq!(kind(result), OpenFileError::NotSignedIn);
    // The same account, signed in again, opens it.
    assert_eq!(open(&engine, NOTE, NO_LIMIT).unwrap().bytes.len(), 3_500);
}

// ── The copy on this computer ───────────────────────────────────────────────────────────────────────

/// The account's folder on this computer for a test, with the first account's rows in the local state; the row of
/// `NOTE` says `status`, and the file is on disk when `on_disk` names its content.
fn with_folder(
    engine: &TestEngine,
    owner: &FakeAccount,
    status: FileStatus,
    on_disk: Option<&[u8]>,
) -> (tempfile::TempDir, tempfile::TempDir, StateDb) {
    let (dir, db) = local_state(engine, owner);
    db.set_status(NOTE, status).unwrap();
    let root = tempfile::tempdir().unwrap();
    engine.use_sync_root_for_test(root.path().to_path_buf());
    if let Some(content) = on_disk {
        let folder = root.path().join("Invented folder").join("Deeper");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("Invented note.txt"), content).unwrap();
    }
    (dir, root, db)
}

fn local(engine: &TestEngine, id: &str, max: u64) -> Result<LocalCopy, OpenFileError> {
    engine.open_local_copy_in_memory(id, max, &AtomicBool::new(false))
}

fn opened(result: Result<LocalCopy, OpenFileError>) -> OpenedLocalCopy {
    match result.expect("the copy is read") {
        LocalCopy::Opened(copy) => copy,
        LocalCopy::NotHere | LocalCopy::Behind => panic!("the copy on this computer was not read"),
    }
}

/// Set the version the local state holds for `id`, keeping the agreed content and its base.
fn set_current_version(db: &StateDb, id: &str, version: i64) {
    let mut contract = db.get_file_contract_state(id).unwrap().unwrap();
    contract.current_version = version;
    db.set_file_contract_state(&contract).unwrap();
}

/// Another device's version was pulled (the row's version raised, the copy here not
/// replaced: nothing re-fetches a `Local` file's bytes on that raise). The copy is never read as that version: the
/// viewer labels what it shows with the version the local state holds, and an edit saved from older bytes under it
/// would replace the newer version.
#[test]
fn a_copy_of_a_version_older_than_the_one_beebeeb_has_now_is_not_read() {
    let fake = fake("behind");
    // A closed loopback port: nothing can be downloaded, so every answer is the copy's own.
    let engine = engine_at("http://127.0.0.1:9");
    signed_in(&engine, &fake.first);
    let (_dir, _root, db) = with_folder(&engine, &fake.first, FileStatus::Local, Some(&note_text()));
    // The copy is version 4's (a hydrate recorded it as agreed), and 4 is the version the local state holds.
    set_current_version(&db, NOTE, 4);
    db.record_local_baseline(NOTE, 4, "invented-agreed-hash").unwrap();
    assert_eq!(
        opened(local(&engine, NOTE, NO_LIMIT)).copy,
        OnThisPc::InSync,
        "the control: a copy of the version Beebeeb has is read"
    );
    // The pull raises the version to another device's 5; the base and the bytes stay version 4's.
    set_current_version(&db, NOTE, 5);
    assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::Behind)));
    // A change not sent yet, made on the older base: not read either, and not "unreadable" (Beebeeb's newer
    // version is shown, said as not this PC's).
    db.set_status(NOTE, FileStatus::Uploading).unwrap();
    assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::Behind)));
    db.set_status(NOTE, FileStatus::Local).unwrap();
    // Caught up (a hydrate wrote version 5's bytes): read again.
    db.record_local_baseline(NOTE, 5, "invented-agreed-hash-5").unwrap();
    assert_eq!(opened(local(&engine, NOTE, NO_LIMIT)).copy, OnThisPc::InSync);
    // Which version the copy is, is not known (no agreed content, nothing fetched): not provably Beebeeb's.
    db.mark_content_unknown(NOTE).unwrap();
    assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::Behind)));
}

/// It lands as the version it became, but nothing writes its
/// bytes into the account's folder on this computer (the Windows finalization is a create's only). Since task 2523
/// (F2) the landing knows it did not write that copy, so the copy stays agreed at the version before the save,
/// behind the new one; it is never read as the new one (and the stale-copy pass brings it up to date).
#[test]
fn after_the_viewers_own_save_landed_the_older_copy_here_is_not_read_as_it() {
    let fake = fake("own-landed");
    let engine = engine_at("http://127.0.0.1:9");
    signed_in(&engine, &fake.first);
    let (_dir, _root, db) = with_folder(&engine, &fake.first, FileStatus::Local, Some(&note_text()));
    set_current_version(&db, NOTE, 4);
    db.record_local_baseline(NOTE, 4, "invented-agreed-hash").unwrap();
    assert_eq!(
        opened(local(&engine, NOTE, NO_LIMIT)).copy,
        OnThisPc::InSync,
        "the control"
    );
    // The viewer's save, as `save_text_for` queues it: a write-keyed modify from 4, claimed, landed as 5, with no
    // hash of what was sent (as the upload passes for a write-keyed op).
    db.track_staged_payload("/staged/viewer", None, false).unwrap();
    let accepted = db
        .accept_finder_write(
            &FinderAccept {
                retire_parked: None,
                op_id: "viewer-op",
                file_id: NOTE,
                kind: FinderAcceptKind::Modify {
                    incoming_base: Some("4"),
                },
                parent_id: None,
                target_path: Some("Invented folder/Deeper/Invented note.txt"),
                metadata_json: "{}",
                payload_path: "/staged/viewer",
                size_bytes: 3,
                modified_at: 20,
                backup_source_key: None,
                now: 20,
            },
            &|_, _| Vec::new(),
        )
        .unwrap();
    assert!(matches!(accepted, AcceptOutcome::Queued { .. }), "the save is queued");
    let ClaimOutcome::Claimed(claimed) = db.claim_operation("viewer-op", 21).unwrap() else {
        panic!("the save is claimed")
    };
    let write_id = claimed.write.as_ref().map(|write| write.write_id.clone());
    assert!(write_id.is_some(), "a write-keyed save");
    let input = LandingInput {
        op_id: "viewer-op",
        claim_id: Some(&claimed.claim_id),
        write_id: write_id.as_deref(),
        local_file_id: NOTE,
        server_file_id: NOTE,
        target_path: Some("Invented folder/Deeper/Invented note.txt"),
        parent_id: None,
        landed_base: Some(4),
        produced_version: 5,
        produced_object_version_id: "object-5",
        size_bytes: 3_500,
        content_type: None,
        mime_type: None,
        completed_payload: Some("/staged/viewer"),
        completed_payload_hash: None,
        // The viewer's save never writes the sync folder's copy (task 2523, F2).
        place_written: false,
        finalization: None,
        now: 22,
    };
    let rekey = |op: &PendingOperation, _: &str| -> std::result::Result<Option<String>, StateDbError> {
        Ok(op.metadata_json.clone())
    };
    assert!(db.apply_landing(&input, &rekey).unwrap().is_some(), "it lands");
    db.set_status(NOTE, FileStatus::Local).unwrap();
    let contract = db.get_file_contract_state(NOTE).unwrap().unwrap();
    assert_eq!(
        (
            contract.current_version,
            contract.local_base_version,
            contract.local_hash.as_deref()
        ),
        (5, 4, Some("invented-agreed-hash")),
        "the landing names 5; the folder's copy stays agreed at 4, behind 5 (task 2523, F2)"
    );
    assert!(
        matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::Behind)),
        "the bytes here are version 4's: not read as 5"
    );
}

/// The viewer's queued save `op_id`, from `base`, claimed and landed as `version` (as the upload lands a write-keyed
/// modify: no hash of what was sent).
fn land_viewer_save(db: &StateDb, op_id: &str, base: i64, version: i64) {
    let ClaimOutcome::Claimed(claimed) = db.claim_operation(op_id, 21).unwrap() else {
        panic!("the save is claimed")
    };
    let write_id = claimed.write.as_ref().map(|write| write.write_id.clone());
    let payload = claimed.op.payload_path.clone();
    let input = LandingInput {
        op_id,
        claim_id: Some(&claimed.claim_id),
        write_id: write_id.as_deref(),
        local_file_id: NOTE,
        server_file_id: NOTE,
        target_path: Some("Invented folder/Deeper/Invented note.txt"),
        parent_id: None,
        landed_base: Some(base),
        produced_version: version,
        produced_object_version_id: "object-landed",
        size_bytes: 3_500,
        content_type: None,
        mime_type: None,
        completed_payload: payload.as_deref(),
        completed_payload_hash: None,
        // The viewer's save never writes the sync folder's copy (task 2523, F2).
        place_written: false,
        finalization: None,
        now: 22,
    };
    let rekey = |op: &PendingOperation, _: &str| -> std::result::Result<Option<String>, StateDbError> {
        Ok(op.metadata_json.clone())
    };
    assert!(db.apply_landing(&input, &rekey).unwrap().is_some(), "it lands");
}

/// The viewer's own save is stored here (Queued from 4) and lands as 5. The next
/// save of the SAME opening, from the 4 on screen, continues from 5: it goes out from 5 and its Queued answer names
/// 5 (the label of the text on screen). A new opening of the file holds none of it: a save from 4 answers Conflict.
#[test]
fn a_save_after_the_own_landed_one_goes_out_from_it_and_a_new_opening_answers_conflict() {
    let fake = fake("adopted");
    let engine = engine_at("http://127.0.0.1:9");
    signed_in(&engine, &fake.first);
    let (_dir, _root, db) = with_folder(&engine, &fake.first, FileStatus::Local, Some(&note_text()));
    set_current_version(&db, NOTE, 4);
    // The account may write the note (the rows of this harness are read-only by default).
    let mut contract = db.get_file_contract_state(NOTE).unwrap().unwrap();
    contract.permission_bits |= crate::state_db::PERMISSION_READ | crate::state_db::PERMISSION_WRITE;
    db.set_file_contract_state(&contract).unwrap();
    let session = engine.acct.session_generation();
    let opening = engine.viewer_opening(session, NOTE);
    // Sync does not run here: the save is stored and answers at once.
    let first = engine.save_text_for(session, NOTE, "first invented edit\n", 4, opening);
    assert!(
        matches!(first, Ok(SaveEnd::Queued { base: 4 })),
        "{:?}",
        first.map(|_| ())
    );
    let op = db
        .list_operations_for_file(NOTE)
        .unwrap()
        .pop()
        .expect("the save is queued");
    assert_eq!(op.base_version, Some(4));
    land_viewer_save(&db, &op.op_id, 4, 5);
    let second = engine.save_text_for(session, NOTE, "second invented edit\n", 4, opening);
    assert!(
        matches!(second, Ok(SaveEnd::Queued { base: 5 })),
        "continued from the own landed 5, and labelled with it: {:?}",
        second.map(|_| ())
    );
    let ops = db.list_operations_for_file(NOTE).unwrap();
    assert_eq!(
        ops.iter().map(|op| op.base_version).collect::<Vec<_>>(),
        [Some(5)],
        "sent from 5"
    );
    // Opened again (Files, Try again, Show it): the earlier saves are not this opening's.
    let again = engine.viewer_opening(session, NOTE);
    let third = engine.save_text_for(session, NOTE, "an edit of 4\n", 4, again);
    assert!(
        matches!(third, Ok(SaveEnd::Conflict { theirs: 5, refused: None })),
        "the person decides: {:?}",
        third.map(|_| ())
    );
}

/// No agreed content, but the fetches served bytes. One version's bytes, equal to the
/// version the local state holds: read. Below it: declined. Bytes of more than one version (mixed): declined, they
/// are none of them.
#[test]
fn a_copy_known_from_its_fetches_is_read_only_when_they_served_this_version_alone() {
    let fake = fake("fetched");
    let engine = engine_at("http://127.0.0.1:9");
    signed_in(&engine, &fake.first);
    let (_dir, _root, db) = with_folder(&engine, &fake.first, FileStatus::Local, Some(&note_text()));
    set_current_version(&db, NOTE, 4);
    // Version 4's bytes, fetched (the agreed content folds into the candidate: no `local_hash` from here on).
    db.record_local_baseline(NOTE, 4, "invented-hash-4").unwrap();
    db.record_fetched_version(NOTE, 4, "invented-hash-4").unwrap();
    assert_eq!(
        db.fetched_content(NOTE).unwrap(),
        Some((4, Some("invented-hash-4".to_string())))
    );
    assert!(db.get_file_contract_state(NOTE).unwrap().unwrap().local_hash.is_none());
    assert_eq!(
        opened(local(&engine, NOTE, NO_LIMIT)).copy,
        OnThisPc::InSync,
        "fetched as version 4 alone: read"
    );
    // Another fetch served other bytes of 4: mixed.
    db.record_fetched_version(NOTE, 4, "invented-other-hash").unwrap();
    assert_eq!(db.fetched_content(NOTE).unwrap(), Some((4, None)));
    assert!(
        matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::Behind)),
        "mixed: declined"
    );
    // Version 3's bytes alone, with 4 the version now: below, declined.
    db.record_local_baseline(NOTE, 3, "invented-hash-3").unwrap();
    db.record_fetched_version(NOTE, 3, "invented-hash-3").unwrap();
    assert_eq!(
        db.fetched_content(NOTE).unwrap(),
        Some((3, Some("invented-hash-3".to_string())))
    );
    assert!(
        matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::Behind)),
        "below: declined"
    );
}

/// A file that never landed in Beebeeb (version 0, a new file on this PC) has no newer version to be behind.
#[test]
fn a_copy_of_a_file_not_in_beebeeb_yet_is_read() {
    let fake = fake("new-here");
    let engine = engine_at("http://127.0.0.1:9");
    signed_in(&engine, &fake.first);
    let _kept = with_folder(
        &engine,
        &fake.first,
        FileStatus::Uploading,
        Some(b"a new invented note"),
    );
    assert_eq!(opened(local(&engine, NOTE, NO_LIMIT)).copy, OnThisPc::NotSentYet);
}

#[test]
fn a_file_kept_on_this_computer_opens_from_its_copy_with_beebeeb_out_of_reach() {
    let fake = fake("local");
    // A closed loopback port: nothing can be downloaded.
    let engine = engine_at("http://127.0.0.1:9");
    signed_in(&engine, &fake.first);
    let _kept = with_folder(&engine, &fake.first, FileStatus::Local, Some(&note_text()));

    assert_eq!(engine.open_file_facts(NOTE).unwrap().on_this_pc, Some(OnThisPc::InSync));
    let copy = opened(local(&engine, NOTE, NO_LIMIT));
    assert_eq!(&*copy.bytes, &note_text()[..]);
    assert_eq!(copy.copy, OnThisPc::InSync);
    assert_eq!(copy.session, engine.session_turn());
    // A `{:?}` prints how many bytes, never one.
    let printed = format!("{copy:?}");
    assert!(printed.contains("3500") && !printed.contains("abc"), "{printed}");
}

#[test]
fn a_change_made_here_that_is_not_sent_yet_is_what_the_copy_answers_and_it_says_so() {
    let fake = fake("unsent");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    // The row says an upload is on its way; the file on disk is the edited one, not what Beebeeb has.
    let _kept = with_folder(
        &engine,
        &fake.first,
        FileStatus::Uploading,
        Some(b"edited here, not sent yet"),
    );
    assert_eq!(
        engine.open_file_facts(NOTE).unwrap().on_this_pc,
        Some(OnThisPc::NotSentYet)
    );
    let copy = opened(local(&engine, NOTE, NO_LIMIT));
    assert_eq!(&*copy.bytes, b"edited here, not sent yet");
    assert_eq!(copy.copy, OnThisPc::NotSentYet);
    assert_eq!(fake.api.requests().len(), 0, "nothing was asked of Beebeeb");
}

#[test]
fn a_copy_whose_length_is_not_the_synced_size_is_not_called_in_sync() {
    let fake = fake("drift");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    // The row still says in sync (the change was not noticed yet): the copy's own length says otherwise.
    let _kept = with_folder(
        &engine,
        &fake.first,
        FileStatus::Local,
        Some(b"shorter than 3,500 bytes"),
    );
    assert_eq!(opened(local(&engine, NOTE, NO_LIMIT)).copy, OnThisPc::NotSentYet);
}

#[test]
fn a_file_that_is_not_wholly_here_is_not_read_and_nothing_is_fetched() {
    let fake = fake("nothere");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    // Each state that is not a copy to show, with a file on disk all the same: it is not read.
    for status in [
        FileStatus::CloudOnly,
        FileStatus::Downloading,
        FileStatus::Conflict,
        FileStatus::Error,
        FileStatus::Trashing,
    ] {
        let _kept = with_folder(&engine, &fake.first, status.clone(), Some(&note_text()));
        let facts = engine.open_file_facts(NOTE).unwrap();
        assert_eq!(facts.on_this_pc, None, "{status:?}");
        // Two versions, or a sync that failed: the facts say this computer's copy is not settled with Beebeeb's.
        assert_eq!(
            facts.unsettled_here,
            matches!(status, FileStatus::Conflict | FileStatus::Error),
            "{status:?}"
        );
        assert!(
            matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::NotHere)),
            "{status:?}"
        );
    }
    // The row says here, and no file is on disk (or a folder is where the file should be): not read.
    let _kept = with_folder(&engine, &fake.first, FileStatus::Local, None);
    assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::NotHere)));
    let (_dir, root, _db) = with_folder(&engine, &fake.first, FileStatus::Local, None);
    std::fs::create_dir_all(root.path().join("Invented folder/Deeper/Invented note.txt")).unwrap();
    assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::NotHere)));
    assert_eq!(fake.api.requests().len(), 0, "nothing was asked of Beebeeb");
}

#[cfg(unix)]
#[test]
fn a_link_where_the_file_should_be_is_never_followed() {
    let fake = fake("link");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let (_dir, root, _db) = with_folder(&engine, &fake.first, FileStatus::Local, None);
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::write(elsewhere.path().join("other.txt"), b"another file's words").unwrap();
    let folder = root.path().join("Invented folder").join("Deeper");
    std::fs::create_dir_all(&folder).unwrap();
    std::os::unix::fs::symlink(elsewhere.path().join("other.txt"), folder.join("Invented note.txt")).unwrap();
    assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::NotHere)));
    // The check of the file itself, without the check of its name before it: a link and a folder are not a plain
    // file, the file the link leads to is.
    assert_eq!(wholly_here(&folder.join("Invented note.txt")), None);
    assert_eq!(wholly_here(&folder), None);
    assert_eq!(wholly_here(&elsewhere.path().join("other.txt")), Some(20));
}

/// What is at the path may change between the check of its attributes and the open: the read asks the file it
/// opened, and never waits on something that is not a plain file.
#[cfg(unix)]
#[test]
fn what_was_put_at_the_path_after_the_check_is_asked_again_through_the_open_file() {
    let dir = tempfile::tempdir().unwrap();
    let (never, always) = (AtomicBool::new(false), || true);
    // A pipe nobody writes to: an open or a read of it would wait for ever.
    let pipe = dir.path().join("pipe");
    let name = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
    // SAFETY: `name` is a NUL-terminated path that lives for the call.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert_eq!(wholly_here(&pipe), None);
    let (said, heard) = std::sync::mpsc::channel();
    let at = pipe.clone();
    std::thread::spawn(move || {
        let (never, always) = (AtomicBool::new(false), || true);
        let _ = said.send(matches!(
            read_bounded(&at, 20, 5_000, &never, &always),
            Err(ReadStopped::Unreadable)
        ));
    });
    assert_eq!(
        heard.recv_timeout(std::time::Duration::from_secs(20)),
        Ok(true),
        "a pipe is refused at once, never waited on"
    );
    // A link to a real file: the read does not follow it.
    std::fs::write(dir.path().join("other.txt"), b"another file's words").unwrap();
    let link = dir.path().join("link.txt");
    std::os::unix::fs::symlink(dir.path().join("other.txt"), &link).unwrap();
    assert!(matches!(
        read_bounded(&link, 20, 5_000, &never, &always),
        Err(ReadStopped::Unreadable)
    ));
    // A folder.
    assert!(matches!(
        read_bounded(dir.path(), 20, 5_000, &never, &always),
        Err(ReadStopped::Unreadable)
    ));
    // What core reads of an entry, each alone: a folder, a link or special file, bytes that are not on this
    // computer (which no file on this test's file system can say). Only none of the three is read.
    assert!(is_read_here(false, false, false));
    assert!(!is_read_here(true, false, false));
    assert!(!is_read_here(false, true, false));
    assert!(!is_read_here(false, false, true));
    // The plain file is read.
    assert_eq!(
        read_bounded(&dir.path().join("other.txt"), 20, 5_000, &never, &always)
            .ok()
            .map(|bytes| bytes.len()),
        Some(20)
    );
}

#[test]
fn a_copy_with_a_change_that_is_not_sent_and_cannot_be_read_is_never_answered_as_not_here() {
    let fake = fake("unsentunread");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    // The row says a change made here is on its way, and no file is where it says: "not here" would send the
    // caller to the older version Beebeeb has.
    let _kept = with_folder(&engine, &fake.first, FileStatus::Uploading, None);
    assert_eq!(
        local(&engine, NOTE, NO_LIMIT).map(|_| ()).unwrap_err(),
        OpenFileError::CopyNotReadable
    );
    // A folder where the file should be: the same.
    let (_dir, root, _db) = with_folder(&engine, &fake.first, FileStatus::Uploading, None);
    std::fs::create_dir_all(root.path().join("Invented folder/Deeper/Invented note.txt")).unwrap();
    assert_eq!(
        local(&engine, NOTE, NO_LIMIT).map(|_| ()).unwrap_err(),
        OpenFileError::CopyNotReadable
    );
    // The same row for a copy in sync is "not here": Beebeeb has that version, the download is the way.
    let _kept = with_folder(&engine, &fake.first, FileStatus::Local, None);
    assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::NotHere)));
    assert_eq!(fake.api.requests().len(), 0, "nothing was asked of Beebeeb");
    // In sync, the facts do not call the copy unsettled.
    assert!(!engine.open_file_facts(NOTE).unwrap().unsettled_here);
}

#[test]
fn a_copy_over_the_limit_is_refused_from_its_length_and_at_the_limit_it_opens() {
    let fake = fake("localbig");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let _kept = with_folder(&engine, &fake.first, FileStatus::Local, Some(&note_text()));
    // The size is the copy's own length (asked before anything is read), not where a bounded read would stop.
    assert_eq!(
        local(&engine, NOTE, 1_000).map(|_| ()).unwrap_err(),
        OpenFileError::TooLarge { size: 3_500 }
    );
    assert_eq!(
        local(&engine, NOTE, 3_499).map(|_| ()).unwrap_err(),
        OpenFileError::TooLarge { size: 3_500 }
    );
    assert_eq!(opened(local(&engine, NOTE, 3_500)).bytes.len(), 3_500);
    // An empty copy is no bytes, not "not here".
    let _kept = with_folder(&engine, &fake.first, FileStatus::Local, Some(b""));
    assert!(opened(local(&engine, NOTE, 0)).bytes.is_empty());
}

#[test]
fn the_read_is_bounded_by_itself_when_the_file_grows_after_its_length_was_asked() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("grows.bin");
    std::fs::write(&path, vec![7u8; 5_000]).unwrap();
    let (never, always) = (AtomicBool::new(false), || true);
    // Its length was 100 when asked; it is 5,000 now. One byte more than was asked for is read, never the file.
    assert!(matches!(
        read_bounded(&path, 100, 5_000, &never, &always),
        Err(ReadStopped::Grew)
    ));
    // Its length was within the limit when asked, and it is past the limit now: refused, with one byte over held.
    let Err(ReadStopped::Refused(error)) = read_bounded(&path, 1_000, 1_000, &never, &always) else {
        panic!("a file that grew past the limit was read");
    };
    assert_eq!(error, OpenFileError::OverLimit);
    // As long as it said: read whole. Shorter by now: what is there.
    assert_eq!(
        read_bounded(&path, 5_000, 5_000, &never, &always).ok().map(|b| b.len()),
        Some(5_000)
    );
    assert_eq!(
        read_bounded(&path, 6_000, 6_000, &never, &always).ok().map(|b| b.len()),
        Some(5_000)
    );
    // Cancelled, or the session moved on: nothing.
    assert!(matches!(
        read_bounded(&path, 5_000, 5_000, &AtomicBool::new(true), &always),
        Err(ReadStopped::Refused(OpenFileError::Cancelled))
    ));
    assert!(matches!(
        read_bounded(&path, 5_000, 5_000, &never, &|| false),
        Err(ReadStopped::Refused(OpenFileError::NotSignedIn))
    ));
}

#[test]
fn the_copy_is_read_for_the_session_only() {
    let fake = fake("localsession");
    let engine = engine_at(&fake.api.base);
    let _kept = with_folder(&engine, &fake.first, FileStatus::Local, Some(&note_text()));
    // Signed out: nothing is read.
    assert_eq!(
        local(&engine, NOTE, NO_LIMIT).map(|_| ()).unwrap_err(),
        OpenFileError::NotSignedIn
    );
    // Another account signed in on the first account's local state: nothing of it is read.
    signed_in(&engine, &fake.second);
    assert_eq!(
        local(&engine, NOTE, NO_LIMIT).map(|_| ()).unwrap_err(),
        OpenFileError::NotYours
    );
    // Its own account: read. Not in the local state, or a folder: no such file.
    signed_in(&engine, &fake.first);
    assert_eq!(opened(local(&engine, NOTE, NO_LIMIT)).bytes.len(), 3_500);
    assert_eq!(
        local(&engine, "a0000000-0000-4000-8000-00000000ffff", NO_LIMIT)
            .map(|_| ())
            .unwrap_err(),
        OpenFileError::NotFound
    );
    assert_eq!(
        local(&engine, FOLDER, NO_LIMIT).map(|_| ()).unwrap_err(),
        OpenFileError::NotFound
    );
    // Cancelled before the read: nothing.
    assert_eq!(
        engine
            .open_local_copy_in_memory(NOTE, NO_LIMIT, &AtomicBool::new(true))
            .map(|_| ())
            .unwrap_err(),
        OpenFileError::Cancelled
    );
}

#[test]
fn while_a_session_change_is_under_way_nothing_is_copied_opened_or_asked() {
    let fake = fake("half-done");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let _state = local_state(&engine, &fake.first);
    // A lock, a sign-out or a sign-in holds the session-write lock for as long as it takes.
    let changing = engine.writes.write().unwrap();
    let (answered, answer) = mpsc::channel();
    let worker = {
        let engine = engine.clone();
        std::thread::spawn(move || {
            let _ = answered.send(open(&engine, NOTE, NO_LIMIT).map(|opened| opened.bytes.len()));
        })
    };
    // It does not wait for the change to end: it is refused at once.
    assert_eq!(
        answer
            .recv_timeout(Duration::from_secs(10))
            .expect("refused while the change is under way"),
        Err(OpenFileError::NotSignedIn)
    );
    assert_eq!(fake.api.requests().len(), 0, "nothing was asked of the server");
    drop(changing);
    worker.join().unwrap();
    // The change over, the same session opens the file.
    assert_eq!(open(&engine, NOTE, NO_LIMIT).unwrap().bytes.len(), 3_500);
}

const TRASHED: &str = "a0000000-0000-4000-8000-000000000405";
const TWIN: &str = "a0000000-0000-4000-8000-000000000406";

/// A file in the trash that this computer never synced opens in memory by the same download path: the server serves
/// a trashed file until it is erased, and nothing in the engine reads the trashed flag or needs a row here for the
/// file's own key. Nothing about it is written to the local state. (The read-only Trash preview of the desktop app
/// reads through this call.)
#[test]
fn a_trashed_file_this_computer_never_synced_opens_in_memory_and_nothing_about_it_is_recorded() {
    let (owner, _) = FakeAccount::register("trashed-one@example.eu", "an invented password", TEST_PHRASE);
    let owner = Arc::new(owner);
    let words = b"an invented note that was put in the trash";
    owner.add_file_with_content(TRASHED, None, "Invented trashed note.txt", words);
    // The same words under another id: its chunks are sealed under that id's key.
    owner.add_file_with_content(TWIN, None, "Invented twin.txt", words);
    assert!(owner.trash_item(TRASHED));
    let rest = account_handler(owner.clone());
    let api = FakeApi::start(Arc::new(move |req: &Request| {
        let reply = rest(req);
        if req.route() == format!("GET /api/v1/files/{TRASHED}") {
            // The server's row of a trashed file, as it is served until the file is erased.
            let mut row: serde_json::Value = serde_json::from_slice(&reply.body).expect("the fake's row");
            assert_eq!(row["is_trashed"], true, "the row says the file is in the trash");
            row["trashed_at"] = serde_json::json!("2026-11-14T10:00:00Z");
            return Reply::ok(row);
        }
        reply
    }));
    let engine = engine_at(&api.base);
    signed_in(&engine, &owner);
    // A local state of this account's that has no row for the trashed file.
    let (dir, db) = local_state(&engine, &owner);
    assert!(db.get_file(TRASHED).unwrap().is_none());

    let opened = open(&engine, TRASHED, NO_LIMIT).expect("the trashed file opens in memory");
    assert_eq!(&*opened.bytes, &words[..], "the decrypted bytes are the trashed file's");
    assert!(
        api.requests()
            .iter()
            .any(|req| is_chunk(req) && req.path.contains(TRASHED)),
        "its chunks were downloaded"
    );

    // Nothing about it was recorded here: no row, no contract, nothing kept; and the id is in no table of the local
    // state at all (every file of its directory, the database and its write-ahead log, read as bytes).
    let files_naming = |id: &str| -> Vec<String> {
        std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                let bytes = std::fs::read(path).expect("a file of the local state reads");
                bytes.windows(id.len()).any(|w| w == id.as_bytes())
            })
            .map(|path| path.display().to_string())
            .collect()
    };
    // The scan finds what IS written: the note's id, a row of this local state.
    assert!(
        !files_naming(NOTE).is_empty(),
        "the scan sees the local state's own rows"
    );
    let mentioned = files_naming(TRASHED);
    assert!(
        mentioned.is_empty(),
        "the trashed file's id was written to {mentioned:?}"
    );
    assert!(db.get_file(TRASHED).unwrap().is_none(), "no row for the trashed file");
    assert!(
        db.get_file_contract_state(TRASHED).unwrap().is_none(),
        "no contract for it"
    );
    assert_eq!(db.kept_rows().unwrap().len(), 0);
}

#[path = "viewer_chain_tests.rs"]
mod chain;

#[path = "viewer_staged_tests.rs"]
mod staged_copy;

#[path = "viewer_not_made_yet_tests.rs"]
mod not_made_yet;

#[path = "viewer_shared_tests.rs"]
mod shared_items;

/// Dm-72: on a Mac a kept file's one copy is Finder's (the engine's own folder holds none since dm-71): the viewer
/// reads it from there, with Beebeeb out of reach. A copy whose length is not the synced size is not read as the
/// file, and the media stream's lookup (it reads by the place in the engine's own folder) never answers Finder's.
#[test]
fn dm72_on_a_mac_a_kept_file_opens_from_finders_copy() {
    use crate::file_provider_port::{FinderCopiesPort, with_finder_copies};
    let fake = fake("finders");
    // A closed loopback port: nothing can be downloaded.
    let engine = engine_at("http://127.0.0.1:9");
    signed_in(&engine, &fake.first);
    let (_dir, _own_folder, _db) = with_folder(&engine, &fake.first, FileStatus::Local, None);
    let finder = tempfile::tempdir().unwrap();
    let finders_copy = finder.path().join("Invented note.txt");
    std::fs::write(&finders_copy, note_text()).unwrap();
    let port = Arc::new(FinderCopiesPort::default());
    port.put(NOTE, &finders_copy);

    // Not a Mac: the engine's own folder holds no copy.
    assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::NotHere)));
    with_finder_copies(port.clone(), || {
        let copy = opened(local(&engine, NOTE, NO_LIMIT));
        assert_eq!(&*copy.bytes, &note_text()[..]);
        assert_eq!(copy.copy, OnThisPc::InSync);
        assert!(matches!(
            engine.open_own_folder_copy_in_memory(NOTE, NO_LIMIT, &AtomicBool::new(false)),
            Ok(LocalCopy::NotHere)
        ));
        // Finder's copy with another length is not the synced file: Beebeeb's version is what is shown.
        std::fs::write(&finders_copy, b"shorter").unwrap();
        assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::NotHere)));
        // An item Finder does not hold: as before.
        std::fs::remove_file(&finders_copy).unwrap();
        assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::NotHere)));
    });
}

/// dm-125: a person's open is not queued behind background transfers. Every worker of the engine's runtime is held
/// busy (what a bulk upload does to it: blocking SQLite, hashing and sealing inside tasks), and the open's first
/// bytes still arrive within 2 s, because the open's download runs on a runtime and a client of its own.
#[test]
fn an_open_fetches_its_first_bytes_within_two_seconds_while_uploads_hold_the_engines_runtime() {
    let fake = fake("open-first");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let (_dir, _db) = local_state(&engine, &fake.first);

    // N uploads in flight: more blocked tasks than the runtime has workers, each held for 8 s.
    let in_flight = 4 * std::thread::available_parallelism().map_or(8, |n| n.get());
    let started = std::time::Instant::now();
    for _ in 0..in_flight {
        engine.runtime.spawn(async {
            std::thread::sleep(Duration::from_secs(8));
        });
    }
    std::thread::sleep(Duration::from_millis(200));

    let first_bytes = Arc::new(Mutex::new(None));
    let first_in = first_bytes.clone();
    let opened = engine
        .open_file_in_memory(
            NOTE,
            NO_LIMIT,
            &move |done, _| {
                if done > 0 {
                    first_in.lock().unwrap().get_or_insert(started.elapsed());
                }
            },
            &AtomicBool::new(false),
        )
        .expect("the file opens");
    let first = first_bytes.lock().unwrap().expect("bytes arrived");
    eprintln!("time to first byte with {in_flight} uploads in flight: {first:?}");
    assert_eq!(&*opened.bytes, &note_text()[..]);
    assert!(
        first < Duration::from_secs(2) + Duration::from_millis(200),
        "first bytes after {first:?}"
    );
}

/// Dm-211: the local read of a 6 KB file, cold then warm (prints where the time goes; the bound is loose).
#[test]
fn a_small_local_copy_is_read_fast() {
    let fake = fake("small-local");
    let engine = engine_at("http://127.0.0.1:9");
    signed_in(&engine, &fake.first);
    let (_dir, _root, db) = with_folder(&engine, &fake.first, FileStatus::Local, Some(&vec![b'x'; 6 * 1024]));
    db.record_local_baseline(NOTE, 1, "invented-agreed-hash").unwrap();
    for round in 0..3 {
        let at = std::time::Instant::now();
        let copy = opened(local(&engine, NOTE, NO_LIMIT));
        eprintln!("DM211 round {round}: {:?} for {} bytes", at.elapsed(), copy.bytes.len());
        assert!(at.elapsed() < std::time::Duration::from_millis(250), "{:?}", at.elapsed());
    }
    // As on a Mac: Finder's copy (a test port: no File Provider call, so only the engine's part is timed).
    use crate::file_provider_port::{FinderCopiesPort, with_finder_copies};
    let finder = tempfile::tempdir().unwrap();
    let finders_copy = finder.path().join("Invented note.txt");
    std::fs::write(&finders_copy, vec![b'x'; 6 * 1024]).unwrap();
    let port = Arc::new(FinderCopiesPort::default());
    port.put(NOTE, &finders_copy);
    with_finder_copies(port, || {
        db.set_status(NOTE, FileStatus::Local).unwrap();
        db.record_local_baseline(NOTE, 1, &crate::engine_bridge::sha256_hex(&vec![b'x'; 6 * 1024])).unwrap();
        for round in 0..3 {
            let at = std::time::Instant::now();
            let copy = opened(local(&engine, NOTE, NO_LIMIT));
            eprintln!("DM211 finder round {round}: {:?} for {} bytes", at.elapsed(), copy.bytes.len());
        }
    });
}

/// Dm-231: a copy with no record of the version it was materialised from (it predates the record) is proved once,
/// by the download an open makes anyway: equal bytes at the version the row holds are recorded as agreed, so the
/// next open reads it here. Other bytes, or a version the row has moved past, prove nothing.
#[test]
fn a_copy_with_no_record_is_proved_once_by_the_download_and_then_read_here() {
    let fake = fake("proved-once");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let (_dir, _root, db) = with_folder(&engine, &fake.first, FileStatus::Local, Some(&note_text()));
    set_current_version(&db, NOTE, 4);
    db.mark_content_unknown(NOTE).unwrap();
    assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::Behind)), "no proof yet");
    // A proof for a version the row is not at records nothing.
    engine.prove_local_copy(NOTE, 3, NO_LIMIT, &AtomicBool::new(false), &note_text());
    assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::Behind)), "other version");
    // Other bytes than the copy's: nothing.
    let mut other = note_text();
    other[0] ^= 1;
    engine.prove_local_copy(NOTE, 4, NO_LIMIT, &AtomicBool::new(false), &other);
    assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::Behind)), "other bytes");
    // The download an open makes proves it.
    engine
        .open_file_in_memory(NOTE, NO_LIMIT, &|_, _| {}, &AtomicBool::new(false))
        .expect("the download");
    assert_eq!(opened(local(&engine, NOTE, NO_LIMIT)).copy, OnThisPc::InSync, "proved");
    let contract = db.get_file_contract_state(NOTE).unwrap().unwrap();
    assert_eq!((contract.local_base_version, contract.local_hash.is_some()), (4, true));
}

/// Dm-231: a copy whose bytes differ from the server's is never recorded as the version, whatever the download says.
#[test]
fn a_copy_that_differs_from_the_download_stays_behind_after_it() {
    let fake = fake("proved-differs");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let mut edited = note_text();
    edited[0] ^= 1;
    let (_dir, _root, db) = with_folder(&engine, &fake.first, FileStatus::Local, Some(&edited));
    set_current_version(&db, NOTE, 4);
    db.mark_content_unknown(NOTE).unwrap();
    engine
        .open_file_in_memory(NOTE, NO_LIMIT, &|_, _| {}, &AtomicBool::new(false))
        .expect("the download");
    assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::Behind)));
}

/// Dm-234: the Mac's path, as the rune's office open walks it (`LiveViewerEngine`: `open_local_copy_in_memory`, then
/// on "behind" `open_file_in_memory`, then the next open's `open_local_copy_in_memory`): the copy is Finder's
/// materialised item (no copy in the engine's own folder), with no record of the version it came from. Open 1 reads
/// the server and stores the proof; open 2 reads here.
#[test]
fn a_materialised_finder_copy_is_proved_by_the_first_open_and_read_here_by_the_second() {
    use crate::file_provider_port::{FinderCopiesPort, with_finder_copies};
    let fake = fake("proved-finder");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    // No copy in the engine's own folder: Finder holds the only one.
    let (_dir, _root, db) = with_folder(&engine, &fake.first, FileStatus::Local, None);
    set_current_version(&db, NOTE, 4);
    db.mark_content_unknown(NOTE).unwrap();
    let finder = tempfile::tempdir().unwrap();
    let finders_copy = finder.path().join("Invented note.txt");
    std::fs::write(&finders_copy, note_text()).unwrap();
    let port = Arc::new(FinderCopiesPort::default());
    port.put(NOTE, &finders_copy);
    with_finder_copies(port, || {
        // Open 1: nothing proves the copy, so the read goes to the server, whose download proves it.
        assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::Behind)), "open 1 is behind");
        let served = engine
            .open_file_in_memory(NOTE, NO_LIMIT, &|_, _| {}, &AtomicBool::new(false))
            .expect("open 1's download");
        assert_eq!(&*served.bytes, &note_text()[..]);
        // Open 2: here, in sync, the same bytes, no network needed.
        let second = opened(local(&engine, NOTE, NO_LIMIT));
        assert_eq!(second.copy, OnThisPc::InSync);
        assert_eq!(&*second.bytes, &note_text()[..]);
    });
    let contract = db.get_file_contract_state(NOTE).unwrap().unwrap();
    assert_eq!((contract.local_base_version, contract.local_hash.is_some()), (4, true));
}

/// Mac-269: a server download asks Finder to keep the file downloaded; once it is (Finder's copy holds the bytes at the
/// version the row holds) the next open, with the memory cache dropped, reads Finder's copy; a newer server version
/// is not served from the stale copy.
#[test]
fn a_second_open_reads_the_finder_copy_after_the_memory_cache_is_dropped_and_a_newer_version_is_fetched() {
    use crate::file_provider_port::{FinderCopiesPort, with_finder_copies};
    let fake = fake("second-open");
    let engine = engine_at(&fake.api.base);
    signed_in(&engine, &fake.first);
    let (_dir, _root, db) = with_folder(&engine, &fake.first, FileStatus::Local, None);
    set_current_version(&db, NOTE, 4);
    db.mark_content_unknown(NOTE).unwrap();
    let finder = tempfile::tempdir().unwrap();
    let finders_copy = finder.path().join("Invented note.txt");
    let port = Arc::new(FinderCopiesPort::default());
    port.put(NOTE, &finders_copy);
    with_finder_copies(port.clone(), || {
        // Online only: Finder has no bytes yet, so open 1 goes to the server.
        super::wipe_opened_copies(&engine.acct);
        engine
            .open_file_in_memory(NOTE, NO_LIMIT, &|_, _| {}, &AtomicBool::new(false))
            .expect("open 1's download");
        assert_eq!(port.requested(), vec![NOTE.to_string()], "Finder was asked to keep the file");
        // Finder downloads it (the system's fetch); a relaunch has no memory cache.
        std::fs::write(&finders_copy, note_text()).unwrap();
        db.record_local_baseline(NOTE, 4, &crate::engine_bridge::sha256_hex(&note_text())).unwrap();
        super::wipe_opened_copies(&engine.acct);
        let second = opened(local(&engine, NOTE, NO_LIMIT));
        assert_eq!(second.copy, OnThisPc::InSync);
        assert_eq!(&*second.bytes, &note_text()[..], "served from Finder's copy");
        // The server moved on: the stale copy is behind, never served.
        set_current_version(&db, NOTE, 5);
        assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::Behind)));
    });
}

/// A copy in Finder with the length of the synced file and other bytes than the ones on record is not read as the file.
#[test]
fn a_finder_copy_of_the_same_length_with_other_bytes_is_not_read() {
    use crate::file_provider_port::{FinderCopiesPort, with_finder_copies};
    let fake = fake("same-length");
    let engine = engine_at("http://127.0.0.1:9");
    signed_in(&engine, &fake.first);
    let (_dir, _root, db) = with_folder(&engine, &fake.first, FileStatus::Local, None);
    set_current_version(&db, NOTE, 4);
    db.record_local_baseline(NOTE, 4, &crate::engine_bridge::sha256_hex(&note_text())).unwrap();
    let finder = tempfile::tempdir().unwrap();
    let finders_copy = finder.path().join("Invented note.txt");
    let mut older = note_text();
    older[0] ^= 1;
    std::fs::write(&finders_copy, &older).unwrap();
    let port = Arc::new(FinderCopiesPort::default());
    port.put(NOTE, &finders_copy);
    with_finder_copies(port, || {
        assert!(matches!(local(&engine, NOTE, NO_LIMIT), Ok(LocalCopy::NotHere)));
        std::fs::write(&finders_copy, note_text()).unwrap();
        assert_eq!(&*opened(local(&engine, NOTE, NO_LIMIT)).bytes, &note_text()[..]);
    });
}
