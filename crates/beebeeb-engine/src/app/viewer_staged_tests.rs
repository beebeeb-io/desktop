//! A save that waits for its upload is what the next open of the file reads, whether Beebeeb can be reached or not
//! (desktop fix-all 2, the real-app run's "save while the server is down, then open the document again"): the staged
//! copy, never the copy in Finder or in the account's folder, which hold the version before the save (on a Mac the
//! account's own folder holds none). On the engine of `viewer_api_tests.rs`: the local state alone for the opens, and a
//! fake server that answers 502 for the upload that goes through the real bridge. Every name and byte is invented.

use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use super::*;
use crate::app::viewer_edit_api::EditRefused;
use crate::engine_bridge::{EngineBridge, TransferLoopOutcome};
use crate::test_api::fake_account::account_handler;

/// A cancel flag nobody sets.
static NEVER: AtomicBool = AtomicBool::new(false);

/// A stored zip that `check_package` accepts (a content-types part and a main part), with one more part named `marker`
/// so two packages differ in their bytes and in their length.
pub(super) fn package(marker: &str) -> Zeroizing<Vec<u8>> {
    let names = ["[Content_Types].xml", "word/document.xml", marker];
    let mut out = Vec::new();
    let mut dir = Vec::new();
    for name in names {
        let at = out.len() as u32;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(b"xyz");
        dir.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        dir.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        dir.extend_from_slice(&0u32.to_le_bytes());
        dir.extend_from_slice(&3u32.to_le_bytes());
        dir.extend_from_slice(&3u32.to_le_bytes());
        dir.extend_from_slice(&(name.len() as u16).to_le_bytes());
        dir.extend_from_slice(&[0; 8]);
        dir.extend_from_slice(&0u32.to_le_bytes());
        dir.extend_from_slice(&at.to_le_bytes());
        dir.extend_from_slice(name.as_bytes());
    }
    let dir_at = out.len() as u32;
    out.extend_from_slice(&dir);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(names.len() as u16).to_le_bytes());
    out.extend_from_slice(&(names.len() as u16).to_le_bytes());
    out.extend_from_slice(&(dir.len() as u32).to_le_bytes());
    out.extend_from_slice(&dir_at.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    Zeroizing::new(out)
}

/// The note, as a Mac holds a kept file: in sync at `version` with its agreed content recorded, writable by the
/// account, and NO copy in the account's own folder (Finder holds the file's one copy there).
pub(super) fn note_at(engine: &TestEngine, fake: &Fake, version: i64) -> (tempfile::TempDir, tempfile::TempDir, StateDb) {
    signed_in(engine, &fake.first);
    let (dir, root, db) = with_folder(engine, &fake.first, FileStatus::Local, None);
    set_current_version(&db, NOTE, version);
    let mut contract = db.get_file_contract_state(NOTE).unwrap().unwrap();
    contract.permission_bits |= crate::state_db::PERMISSION_READ | crate::state_db::PERMISSION_WRITE;
    db.set_file_contract_state(&contract).unwrap();
    db.record_local_baseline(NOTE, version, "invented-agreed-hash").unwrap();
    (dir, root, db)
}

/// The Office editor's save of `bytes` from `base`, in `opening`: stored here, not sent (sync does not run).
fn save(engine: &TestEngine, bytes: &Zeroizing<Vec<u8>>, base: i64, opening: u64) -> Result<SaveEnd, EditRefused> {
    engine.save_office_for(engine.acct.session_generation(), NOTE, bytes, base, opening)
}

/// The viewer's open of the file in `opening`: the copy on this computer, for that opening.
fn open_for(engine: &TestEngine, opening: u64) -> Result<LocalCopy, OpenFileError> {
    engine.open_local_copy_for_opening(NOTE, NO_LIMIT, &NEVER, opening)
}

/// The staged copy of the op that holds `bytes`.
fn staged_of(db: &StateDb, bytes: &[u8]) -> (PendingOperation, PathBuf) {
    db.list_operations_for_file(NOTE)
        .unwrap()
        .into_iter()
        .map(|op| {
            let path = PathBuf::from(op.payload_path.clone().expect("a staged copy"));
            (op, path)
        })
        .find(|(_, path)| std::fs::read(path).is_ok_and(|held| held == bytes))
        .expect("the save's staged copy")
}

/// The red line of the real-app run: the document was saved while the server was down, the person left it and opened
/// it again, and read "Couldn't read the copy on this Mac". The open reads the staged copy: the bytes they saved, said
/// to be a copy with a change that is not in Beebeeb yet, and nothing was asked of Beebeeb.
#[test]
fn a_save_waiting_for_its_upload_is_what_the_next_open_reads_and_it_says_so() {
    let fake = fake("staged-open");
    let engine = engine_at(&fake.api.base);
    let (_dir, _root, db) = note_at(&engine, &fake, 4);
    let first = engine.viewer_opening(engine.acct.session_generation(), NOTE);
    let saved = package("word/INVENTED-FIRST.xml");
    assert_eq!(save(&engine, &saved, 4, first), Ok(SaveEnd::Queued { base: 4 }));
    assert_eq!(
        engine.open_file_facts(NOTE).unwrap().on_this_pc,
        Some(OnThisPc::NotSentYet),
        "the row says a change is on its way"
    );

    // Left, and opened again: a new opening, read for it.
    let again = engine.viewer_opening(engine.acct.session_generation(), NOTE);
    let copy = opened(open_for(&engine, again));
    assert_eq!(copy.bytes.as_slice(), saved.as_slice(), "the bytes the person saved");
    assert_eq!(copy.copy, OnThisPc::NotSentYet);
    let staged = copy.staged.expect("read from the staged copy");
    assert_eq!(staged.base, 4, "made from the version the local state holds");
    assert!(staged.continued, "the opening carries the save on");
    assert!(staged.own, "made in this app's editor");
    assert!(
        !staged.uploading,
        "sync does not run here: the upload waits for the connection"
    );
    assert!(staged.saved_at > 0);
    // A `{:?}` prints how many bytes, never one of them.
    assert!(format!("{copy:?}").contains(&saved.len().to_string()));
    assert_eq!(fake.api.requests().len(), 0, "nothing was asked of Beebeeb");
    // The staged copy is still the only copy: the save's op is queued, its copy is on disk.
    let (_, path) = staged_of(&db, &saved);
    assert!(path.is_file());

    // An open for no opening (a host that carries nothing on) reads the same bytes and carries nothing on.
    let plain = opened(local(&engine, NOTE, NO_LIMIT));
    assert_eq!(plain.bytes.as_slice(), saved.as_slice());
    assert!(plain.staged.is_some_and(|staged| !staged.continued));
}

/// The save of the reopened document goes after the first, never refused behind "an earlier change to this file has
/// not been sent yet", and no version is lost or reordered: both stay queued in the order they were made, the file's
/// write is the newest, and the next open reads the newest bytes.
#[test]
fn a_second_save_after_the_reopen_goes_after_the_first_and_the_next_open_reads_the_newest() {
    let fake = fake("staged-chain");
    let engine = engine_at(&fake.api.base);
    let (_dir, _root, db) = note_at(&engine, &fake, 4);
    let session = engine.acct.session_generation();
    let first = engine.viewer_opening(session, NOTE);
    let (a, b) = (package("word/INVENTED-A.xml"), package("word/INVENTED-LATER-B.xml"));
    assert_eq!(save(&engine, &a, 4, first), Ok(SaveEnd::Queued { base: 4 }));
    let (first_op, _) = staged_of(&db, &a);
    let first_write = db.held_write(NOTE).unwrap().expect("the first save's write");

    let again = engine.viewer_opening(session, NOTE);
    assert_eq!(opened(open_for(&engine, again)).bytes.as_slice(), a.as_slice());
    assert_eq!(
        save(&engine, &b, 4, again),
        Ok(SaveEnd::Queued { base: 4 }),
        "the text on screen is the first save's: following it is right"
    );
    // Two ops, the second after the first's write; the file's write is the newest.
    assert_eq!(db.list_operations_for_file(NOTE).unwrap().len(), 2);
    let (second_op, _) = staged_of(&db, &b);
    assert_ne!(second_op.op_id, first_op.op_id);
    assert_eq!(
        db.finder_write(&second_op.op_id)
            .unwrap()
            .expect("a write")
            .after_write_id,
        Some(first_write.write_id.clone()),
        "queued after the first save"
    );
    assert_ne!(db.held_write(NOTE).unwrap().unwrap().write_id, first_write.write_id);
    // Nothing is lost: the first save's copy is still staged for its upload.
    assert_eq!(std::fs::read(staged_of(&db, &a).1).unwrap(), a.as_slice());

    // Opened a third time: the newest save is what is read.
    let third = engine.viewer_opening(session, NOTE);
    let newest = opened(open_for(&engine, third));
    assert_eq!(newest.bytes.as_slice(), b.as_slice(), "the newest bytes");
    assert!(newest.staged.is_some_and(|staged| staged.continued));
}

/// The first save lands as version 5 while the document is open again: that version is the reopened opening's own (not
/// "a newer version arrived"), and its next save goes out from it, not as a conflict.
#[test]
fn the_landing_of_the_carried_on_save_is_the_reopened_openings_own_version() {
    let fake = fake("staged-landed");
    let engine = engine_at(&fake.api.base);
    let (_dir, _root, db) = note_at(&engine, &fake, 4);
    let session = engine.acct.session_generation();
    let first = engine.viewer_opening(session, NOTE);
    let a = package("word/INVENTED-A.xml");
    assert_eq!(save(&engine, &a, 4, first), Ok(SaveEnd::Queued { base: 4 }));
    let (op, _) = staged_of(&db, &a);

    let again = engine.viewer_opening(session, NOTE);
    assert!(opened(open_for(&engine, again))
        .staged
        .is_some_and(|staged| staged.continued));
    let facts = engine.edit_facts_for(session, NOTE, again).unwrap();
    assert_eq!((facts.version, facts.own), (4, false), "nothing landed yet");

    land_viewer_save(&db, &op.op_id, 4, 5);
    let facts = engine.edit_facts_for(session, NOTE, again).unwrap();
    assert_eq!(
        (facts.version, facts.own),
        (5, true),
        "its own version: not another device's"
    );
    let b = package("word/INVENTED-LATER-B.xml");
    assert_eq!(
        save(&engine, &b, 4, again),
        Ok(SaveEnd::Queued { base: 5 }),
        "continued from the version the first save became"
    );
}

/// The first of two saves lands (as version 5) while the second still waits behind it: the landing re-keys the second to
/// 5. The document opened then is the second save's bytes, never the version the first became in its place, and the
/// version the second lands as is the new opening's own.
#[test]
fn when_the_first_of_two_saves_landed_the_open_reads_the_second_not_the_version_the_first_became() {
    let fake = fake("staged-first-landed");
    let engine = engine_at(&fake.api.base);
    let (_dir, _root, db) = note_at(&engine, &fake, 4);
    let session = engine.acct.session_generation();
    let first = engine.viewer_opening(session, NOTE);
    let (a, b) = (package("word/INVENTED-A.xml"), package("word/INVENTED-LATER-B.xml"));
    assert_eq!(save(&engine, &a, 4, first), Ok(SaveEnd::Queued { base: 4 }));
    let (first_op, _) = staged_of(&db, &a);
    let again = engine.viewer_opening(session, NOTE);
    assert!(opened(open_for(&engine, again))
        .staged
        .is_some_and(|staged| staged.continued));
    assert_eq!(save(&engine, &b, 4, again), Ok(SaveEnd::Queued { base: 4 }));
    let (second_op, _) = staged_of(&db, &b);

    land_viewer_save(&db, &first_op.op_id, 4, 5);
    assert_eq!(db.get_file_contract_state(NOTE).unwrap().unwrap().current_version, 5);
    let third = engine.viewer_opening(session, NOTE);
    let copy = opened(open_for(&engine, third));
    assert_eq!(copy.bytes.as_slice(), b.as_slice(), "the second save, still waiting");
    let staged = copy.staged.expect("read from the staged copy");
    assert_eq!(
        (staged.base, staged.continued),
        (5, true),
        "made over the version the first became"
    );

    land_viewer_save(&db, &second_op.op_id, 5, 6);
    let facts = engine.edit_facts_for(session, NOTE, third).unwrap();
    assert_eq!((facts.version, facts.own), (6, true), "the opening's own version");
}

/// What stays refused. An opening that did not read the staged copy is not based on it: its save is still refused
/// behind the earlier change (the rule of desktop#432), and a copy that cannot be read is still the refusal, never the
/// older version Beebeeb has.
#[test]
fn an_opening_that_did_not_read_the_staged_copy_is_still_refused() {
    let fake = fake("staged-refused");
    let engine = engine_at(&fake.api.base);
    let (_dir, _root, db) = note_at(&engine, &fake, 4);
    let session = engine.acct.session_generation();
    let first = engine.viewer_opening(session, NOTE);
    let a = package("word/INVENTED-A.xml");
    assert_eq!(save(&engine, &a, 4, first), Ok(SaveEnd::Queued { base: 4 }));
    let again = engine.viewer_opening(session, NOTE);
    assert_eq!(
        save(&engine, &package("word/INVENTED-B.xml"), 4, again),
        Err(EditRefused::EarlierChangeNotSent)
    );
    assert_eq!(db.list_operations_for_file(NOTE).unwrap().len(), 1, "nothing queued");
}

#[test]
fn a_staged_copy_that_cannot_be_read_is_still_the_refusal() {
    let fake = fake("staged-unreadable");
    let engine = engine_at(&fake.api.base);
    let (_dir, _root, db) = note_at(&engine, &fake, 4);
    let session = engine.acct.session_generation();
    let first = engine.viewer_opening(session, NOTE);
    let a = package("word/INVENTED-A.xml");
    assert_eq!(save(&engine, &a, 4, first), Ok(SaveEnd::Queued { base: 4 }));
    let (_, path) = staged_of(&db, &a);
    let again = engine.viewer_opening(session, NOTE);
    let refused = |engine: &TestEngine| open_for(engine, again).map(|_| ()).unwrap_err();

    // Cut short (another length than the op recorded when it staged the copy): not the file.
    let whole = std::fs::read(&path).unwrap();
    std::fs::write(&path, &whole[..whole.len() - 1]).unwrap();
    assert_eq!(refused(&engine), OpenFileError::CopyNotReadable);
    std::fs::write(&path, &whole).unwrap();
    assert!(
        opened(open_for(&engine, again)).staged.is_some(),
        "the control: whole, it is read"
    );

    // Another program holds it (nothing may read it).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&path).is_err() {
            assert_eq!(refused(&engine), OpenFileError::CopyNotReadable);
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    // Gone.
    std::fs::remove_file(&path).unwrap();
    assert_eq!(refused(&engine), OpenFileError::CopyNotReadable);
    // And not even the version Beebeeb has is shown in its place when this computer knows nothing of what its other
    // copy is (no agreed content recorded: the "behind" rule would answer `Behind`, the older version).
    db.mark_content_unknown(NOTE).unwrap();
    assert_eq!(refused(&engine), OpenFileError::CopyNotReadable);
    // The sealed or the foreign is not the file either: a link where the copy should be is never followed.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(Path::new("/etc/hosts"), &path).unwrap();
        assert_eq!(refused(&engine), OpenFileError::CopyNotReadable);
        std::fs::remove_file(&path).unwrap();
    }
    assert_eq!(fake.api.requests().len(), 0, "nothing was asked of Beebeeb");
}

/// A version of another device was pulled while the save waited: the save is a conflict for Sync history, and the
/// staged copy is never read as the file under the newer version's label (the "behind" rule).
#[test]
fn a_save_made_from_an_older_version_than_the_local_state_holds_is_not_read_as_the_file() {
    let fake = fake("staged-behind");
    let engine = engine_at(&fake.api.base);
    let (_dir, _root, db) = note_at(&engine, &fake, 4);
    let session = engine.acct.session_generation();
    let first = engine.viewer_opening(session, NOTE);
    assert_eq!(
        save(&engine, &package("word/INVENTED-A.xml"), 4, first),
        Ok(SaveEnd::Queued { base: 4 })
    );
    set_current_version(&db, NOTE, 5);
    let again = engine.viewer_opening(session, NOTE);
    assert!(matches!(open_for(&engine, again), Ok(LocalCopy::Behind)));
}

/// A save whose write is held back (its tries are used up: nothing sends it until the person settles it) is read too,
/// so the person gets back into the document, but the opening does not carry it on: a save after it is refused as held.
#[test]
fn a_parked_save_is_read_but_not_carried_on() {
    let fake = fake("staged-parked");
    let engine = engine_at(&fake.api.base);
    let (_dir, _root, db) = note_at(&engine, &fake, 4);
    let session = engine.acct.session_generation();
    let first = engine.viewer_opening(session, NOTE);
    let a = package("word/INVENTED-A.xml");
    assert_eq!(save(&engine, &a, 4, first), Ok(SaveEnd::Queued { base: 4 }));
    db.park_for_test(&staged_of(&db, &a).0.op_id);
    let again = engine.viewer_opening(session, NOTE);
    let copy = opened(open_for(&engine, again));
    assert_eq!(copy.bytes.as_slice(), a.as_slice());
    assert!(copy.staged.is_some_and(|staged| !staged.continued));
    assert_eq!(
        save(&engine, &package("word/INVENTED-B.xml"), 4, again),
        Err(EditRefused::EarlierChangeHeld)
    );
}

/// Another program's save of the note, made from version 4, waits in the queue as the op `finder-op`. The answer keeps
/// its staged copy.
fn finder_save(db: &StateDb) -> tempfile::TempDir {
    let staging = tempfile::tempdir().unwrap();
    let staged_copy = staging.path().join("finder-write");
    std::fs::write(&staged_copy, b"saved in another app, not sent yet").unwrap();
    db.track_staged_payload(&staged_copy.to_string_lossy(), None, false)
        .unwrap();
    let accepted = db
        .accept_finder_write(
            &FinderAccept {
                retire_parked: None,
                op_id: "finder-op",
                file_id: NOTE,
                kind: FinderAcceptKind::Modify {
                    incoming_base: Some("4"),
                },
                parent_id: None,
                target_path: Some("Invented folder/Deeper/Invented note.txt"),
                metadata_json: "{}",
                payload_path: &staged_copy.to_string_lossy(),
                size_bytes: 34,
                modified_at: 20,
                backup_source_key: None,
                now: 20,
            },
            &|_, _| Vec::new(),
        )
        .unwrap();
    assert!(matches!(accepted, AcceptOutcome::Queued { .. }));
    staging
}

/// A change made in another app on a Mac reaches the engine as a File Provider write with its own staged copy: the same
/// rule reads it (a file the engine's own folder holds no copy of).
#[test]
fn a_file_provider_save_waiting_for_its_upload_is_read_too() {
    let fake = fake("staged-finder");
    let engine = engine_at(&fake.api.base);
    let (_dir, _root, db) = note_at(&engine, &fake, 4);
    let _staging = finder_save(&db);
    let copy = opened(local(&engine, NOTE, NO_LIMIT));
    assert_eq!(copy.bytes.as_slice(), b"saved in another app, not sent yet");
    assert_eq!(copy.copy, OnThisPc::NotSentYet);
    assert!(copy.staged.is_some_and(|staged| staged.base == 4 && !staged.continued));
}

/// A draft typed on version 4 is restored over another program's save: the opening does not send it behind that save.
/// The save waits until the other one is sent, and is a question then.
#[test]
fn a_draft_is_not_sent_behind_another_programs_save() {
    let fake = fake("staged-draft-elsewhere");
    let engine = engine_at(&fake.api.base);
    let (_dir, _root, db) = note_at(&engine, &fake, 4);
    let _staging = finder_save(&db);
    let session = engine.acct.session_generation();
    let opening = engine.viewer_opening(session, NOTE);
    let staged = opened(open_for(&engine, opening)).staged.expect("read from the staged copy");
    assert!(staged.continued && !staged.own);

    assert!(engine.viewer_opening_restores(session, NOTE, opening, None));
    let typed = package("word/INVENTED-TYPED.xml");
    assert_eq!(save(&engine, &typed, 4, opening), Err(EditRefused::EarlierChangeNotSent));

    // The other program's save lands as version 5.
    db.test_execute(
        "INSERT INTO landed_writes (write_id, file_id, version, landed_at)
         SELECT write_id, file_id, 5, 9999999999 FROM operation_queue WHERE op_id = 'finder-op'",
    )
    .unwrap();
    db.test_execute("DELETE FROM operation_queue WHERE op_id = 'finder-op'").unwrap();
    set_current_version(&db, NOTE, 5);
    assert_eq!(
        save(&engine, &typed, 4, opening),
        Ok(SaveEnd::Conflict { theirs: 5, refused: None })
    );
}

/// What was typed on another program's save names that save, so restoring it leaves the opening as it is: its save goes
/// after the other one.
#[test]
fn what_was_typed_on_another_programs_save_goes_after_it() {
    let fake = fake("staged-draft-after-elsewhere");
    let engine = engine_at(&fake.api.base);
    let (_dir, _root, db) = note_at(&engine, &fake, 4);
    let _staging = finder_save(&db);
    let session = engine.acct.session_generation();
    let opening = engine.viewer_opening(session, NOTE);
    assert!(opened(open_for(&engine, opening)).staged.is_some_and(|staged| staged.continued));
    let after = engine.viewer_unlanded_save(session, NOTE, opening);
    assert!(after.is_some());
    assert!(!engine.viewer_opening_restores(session, NOTE, opening, after.as_deref()));
    assert_eq!(
        save(&engine, &package("word/INVENTED-TYPED.xml"), 4, opening),
        Ok(SaveEnd::Queued { base: 4 })
    );
}

/// The media stream asks for the copy by its place in the engine's own folder and the proof of a download asks for the
/// copy there too: neither is ever answered with a staged copy.
#[test]
fn the_engines_own_folder_lookup_never_answers_with_a_staged_copy() {
    let fake = fake("staged-own-folder");
    let engine = engine_at(&fake.api.base);
    let (_dir, _root, db) = note_at(&engine, &fake, 4);
    let first = engine.viewer_opening(engine.acct.session_generation(), NOTE);
    let a = package("word/INVENTED-A.xml");
    assert_eq!(save(&engine, &a, 4, first), Ok(SaveEnd::Queued { base: 4 }));
    assert!(!db.list_operations_for_file(NOTE).unwrap().is_empty());
    assert_eq!(
        engine
            .open_own_folder_copy_in_memory(NOTE, NO_LIMIT, &NEVER)
            .map(|_| ())
            .unwrap_err(),
        OpenFileError::CopyNotReadable,
        "the engine's own folder holds no copy"
    );
}

// ── The whole road, through the real upload ─────────────────────────────────────────────────────────────

/// The fake server of `fake`, behind a switch: while it is on, the proxy in front of the API answers 502.
pub(super) fn behind_a_proxy(fake: &Fake) -> (crate::test_api::FakeApi, Arc<AtomicBool>) {
    let inner = account_handler(fake.first.clone());
    let down = Arc::new(AtomicBool::new(false));
    let on = down.clone();
    let api = crate::test_api::FakeApi::start(Arc::new(move |request: &Request| {
        if on.load(Ordering::SeqCst) {
            return Reply::json(502, serde_json::json!({ "error": "bad gateway" }));
        }
        inner(request)
    }));
    (api, down)
}

pub(super) fn upload_pass(fake: &Fake, base: &str, state: &Path, root: &Path, now: i64) -> TransferLoopOutcome {
    let db = Arc::new(StateDb::open(state).unwrap());
    let api = Arc::new(ApiClient::new(
        base.to_string(),
        fake.first.session_token.clone(),
        fake.first.master_key,
    ));
    let bridge = EngineBridge::new(&TEST, db, api);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(bridge.process_due_operations(root, now))
        .expect("the pass runs")
}

/// What the server holds of `id`, opened against its stored name the way a reader does.
pub(super) fn stored_plain(account: &FakeAccount, id: &str) -> Vec<u8> {
    use beebeeb_core::chunk_stream::ChunkDecryptor;
    use beebeeb_core::encrypt::decrypt_file_metadata_with_key;
    use beebeeb_core::kdf::{derive_file_key, MasterKey};
    let master = MasterKey::from_bytes(account.master_key);
    let key = derive_file_key(&master, id.as_bytes());
    let meta = decrypt_file_metadata_with_key(&key, &account.stored_name(id).unwrap()).unwrap();
    let mut reader = ChunkDecryptor::for_current_version(&master, id, &meta);
    let mut out = Vec::new();
    for frame in account.stored_frames(id).unwrap() {
        out.extend_from_slice(&reader.push_frame(&frame).unwrap().data);
    }
    reader.finish().unwrap();
    out
}

/// The run of the real-app row "15-offline-save", end to end. The server is down (the proxy answers 502): the document
/// is saved, left, and opened again; the open reads the saved bytes and says the upload is pending. A second save in
/// that state is staged again. The server comes back: the uploads go through in the order they were made, the file
/// holds exactly the newest bytes, and the version numbers run one after the other (2, 3), none lost, none reordered.
#[test]
fn saved_while_the_server_is_down_opened_again_saved_again_and_uploaded_when_it_is_back() {
    let fake = fake("staged-e2e");
    let (proxy, down) = behind_a_proxy(&fake);
    let engine = engine_at(&proxy.base);
    let (dir, root, db) = note_at(&engine, &fake, 1);
    let state = dir.path().join("state.db");
    let session = engine.acct.session_generation();
    let now = chrono::Utc::now().timestamp();
    assert_eq!(fake.first.item_state(NOTE).unwrap().0, 1, "the server holds version 1");

    down.store(true, Ordering::SeqCst);
    let first = engine.viewer_opening(session, NOTE);
    let (a, b) = (
        package("word/INVENTED-FIRST-SAVE.xml"),
        package("word/INVENTED-SECOND.xml"),
    );
    assert_eq!(save(&engine, &a, 1, first), Ok(SaveEnd::Queued { base: 1 }));
    let (first_op, first_path) = staged_of(&db, &a);
    // The upload is tried and refused; the save stays queued, not lost.
    let tried = upload_pass(&fake, &proxy.base, &state, root.path(), now);
    assert!(tried.completed_op_ids.is_empty(), "{tried:?}");
    assert_eq!(db.list_operations_for_file(NOTE).unwrap().len(), 1);
    assert_eq!(fake.first.item_state(NOTE).unwrap().0, 1, "nothing landed");

    // The person left the document and opens it again: the bytes they saved, editable, the upload pending.
    let again = engine.viewer_opening(session, NOTE);
    let copy = opened(open_for(&engine, again));
    assert_eq!(copy.bytes.as_slice(), a.as_slice());
    assert_eq!(copy.copy, OnThisPc::NotSentYet);
    assert!(copy.staged.is_some_and(|staged| staged.continued));
    // A further save in that state is staged again.
    assert_eq!(save(&engine, &b, 1, again), Ok(SaveEnd::Queued { base: 1 }));
    let (second_op, second_path) = staged_of(&db, &b);
    assert_eq!(db.list_operations_for_file(NOTE).unwrap().len(), 2);
    // Still down: both stay queued.
    let still_down = upload_pass(&fake, &proxy.base, &state, root.path(), now + 86_400);
    assert!(still_down.completed_op_ids.is_empty(), "{still_down:?}");
    assert_eq!(fake.first.item_state(NOTE).unwrap().0, 1);

    // The server is back.
    down.store(false, Ordering::SeqCst);
    let mut completed = Vec::new();
    for round in 0..4 {
        let pass = upload_pass(&fake, &proxy.base, &state, root.path(), now + 2 * 86_400 + round);
        completed.extend(pass.completed_op_ids.clone());
        if completed.len() == 2 {
            break;
        }
    }
    assert_eq!(
        completed,
        [first_op.op_id, second_op.op_id],
        "in the order they were saved"
    );
    assert_eq!(
        fake.first.item_state(NOTE).unwrap().0,
        3,
        "versions 2 and 3, one after the other"
    );
    // The fake lists the versions that were uploaded to it: both saves became a version of their own.
    assert_eq!(
        fake.first.version_state(NOTE).map(|(_, count)| count),
        Some(2),
        "no version lost"
    );
    assert_eq!(
        stored_plain(&fake.first, NOTE),
        b.as_slice(),
        "exactly the newest bytes"
    );
    assert!(
        db.list_operations_for_file(NOTE).unwrap().is_empty(),
        "the queue is empty"
    );
    assert_eq!(db.get_file_contract_state(NOTE).unwrap().unwrap().current_version, 3);
    // The reopened document's own version is the newest it saved.
    let facts = engine.edit_facts_for(session, NOTE, again).unwrap();
    assert_eq!((facts.version, facts.own), (3, true));
    // And the staged copies are gone with their uploads.
    assert!(
        !first_path.exists() && !second_path.exists(),
        "the staged copies are removed once uploaded"
    );
}
