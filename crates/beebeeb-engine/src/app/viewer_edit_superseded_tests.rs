//! What an answer to a refused Office save retires, and what it never does (`state_db/superseded.rs`), against the
//! local state alone. Every name, key and byte is invented.

use std::sync::Arc;

use zeroize::Zeroizing;

use super::*;
use crate::account::{SessionGeneration, SessionTransition};
use crate::account_binding::Identity;
use crate::app::{Engine, EngineConfig};
use crate::host::ChannelHost;
use crate::identity::TEST;
use crate::session::Session;
use crate::signin::memory_store::MemoryCredentials;
use crate::state_db::{
    AcceptOutcome, FileEntry, FileStatus, FinderAccept, FinderAcceptKind, ItemKind, PERMISSION_READ, PERMISSION_WRITE,
    PendingOperation, StateDb, Superseded,
};

type TestEngine = Engine<MemoryCredentials>;

const DOC: &str = "b0000000-0000-4000-8000-000000000b01";
const USER: &str = "an-invented-superseded-user";
const EMAIL: &str = "superseded@example.eu";

/// A stored zip a Word document's save accepts, one part named `fill` telling one version's bytes from another's.
fn package(fill: &str) -> Zeroizing<Vec<u8>> {
    let names = ["[Content_Types].xml".to_string(), "word/document.xml".to_string(), format!("word/{fill}.xml")];
    let mut out = Vec::new();
    let mut dir = Vec::new();
    for name in &names {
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

struct Rig {
    engine: Arc<TestEngine>,
    db: StateDb,
    session: SessionGeneration,
    opening: u64,
    _dir: tempfile::TempDir,
    _root: tempfile::TempDir,
}

/// A signed-in engine with a writable document at version 4 and an Office window's opening of it. Nothing is sent.
fn rig() -> Rig {
    let state_dir = crate::state_paths::init_for_test();
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: "an-invented-superseded-slot".into(),
        state_dir,
        api_base: "http://127.0.0.1:9".into(),
    };
    let engine = Arc::new(Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the handle opens"));
    {
        let _writes = engine.writes.write().unwrap();
        engine
            .acct
            .advance_session_generation_holding_session_write_lock(SessionTransition::Write);
        *engine.acct.session.lock().unwrap() = Some(Session {
            token: "an-invented-token".into(),
            master_key: [7; 32],
            email: Some(EMAIL.into()),
        });
        engine.remember_session_user_id(Some(USER.into()));
        engine.set_auth_present(true);
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let db = StateDb::open(&path).unwrap();
    let entry = FileEntry {
        file_id: DOC.into(),
        path: "Invented doc.docx".into(),
        status: FileStatus::Local,
        size_bytes: 3,
        modified_at: 1_794_000_000,
        content_hash: None,
        remote_updated_at: 1_794_000_000,
        parent_id: None,
        item_kind: ItemKind::File,
    };
    db.upsert_file_with_contract(&entry, |contract| {
        contract.item_kind = ItemKind::File;
        contract.permission_bits |= PERMISSION_READ | PERMISSION_WRITE;
    })
    .unwrap();
    set_version(&db, 4);
    db.set_owner(&Identity::new(Some(USER), Some(EMAIL))).unwrap();
    engine.use_local_state_for_test(path);
    let root = tempfile::tempdir().unwrap();
    engine.use_sync_root_for_test(root.path().to_path_buf());
    let session = engine.acct.session_generation();
    let opening = engine.viewer_opening(session, DOC);
    Rig {
        engine,
        db,
        session,
        opening,
        _dir: dir,
        _root: root,
    }
}

fn set_version(db: &StateDb, version: i64) {
    let mut contract = db.get_file_contract_state(DOC).unwrap().unwrap();
    contract.current_version = version;
    db.set_file_contract_state(&contract).unwrap();
}

fn ops(rig: &Rig) -> Vec<PendingOperation> {
    rig.db.list_operations_for_file(DOC).unwrap()
}

fn op_ids(rig: &Rig) -> Vec<String> {
    ops(rig).into_iter().map(|op| op.op_id).collect()
}

fn save(rig: &Rig, fill: &str, base: i64) -> String {
    let before = op_ids(rig);
    let end = rig
        .engine
        .save_office_for(rig.session, DOC, &package(fill), base, rig.opening);
    assert_eq!(end, Ok(SaveEnd::Queued { base }));
    let new: Vec<String> = op_ids(rig).into_iter().filter(|op| !before.contains(op)).collect();
    assert_eq!(new.len(), 1, "one new upload queued");
    new[0].clone()
}

/// Every queued save of the file is refused as stale, and this PC learns version 5.
fn refused(rig: &Rig) {
    rig.db
        .test_execute(
            "UPDATE operation_queue SET attempts = max_attempts, last_error = 'stale_base',
                    last_error_class = 'stale_base' WHERE last_error_class IS NULL",
        )
        .unwrap();
    set_version(&rig.db, 5);
}

/// The upload of the save `op_id` landed as `version`, and this PC knows it.
fn landed(rig: &Rig, op_id: &str, version: i64) {
    rig.db
        .test_execute(&format!(
            "INSERT INTO landed_writes (write_id, file_id, version, landed_at)
             SELECT write_id, file_id, {version}, 9999999999 FROM operation_queue WHERE op_id = '{op_id}'"
        ))
        .unwrap();
    // As a landing does: what was queued after it for the file goes on from its version.
    rig.db
        .test_execute(&format!(
            "UPDATE operation_queue SET base_version = {version}
             WHERE file_id = (SELECT file_id FROM operation_queue WHERE op_id = '{op_id}')
               AND rowid > (SELECT rowid FROM operation_queue WHERE op_id = '{op_id}')"
        ))
        .unwrap();
    rig.db
        .test_execute(&format!("DELETE FROM operation_queue WHERE op_id = '{op_id}'"))
        .unwrap();
    set_version(&rig.db, version);
}

/// The session's turn moves on, as at a lock: every record of the openings is dropped.
fn session_moves_on(engine: &TestEngine) {
    let _writes = engine.writes.write().unwrap();
    engine
        .acct
        .advance_session_generation_holding_session_write_lock(SessionTransition::Write);
}

/// The session's turn moves on, and the same window goes on after it under a new opening.
fn lock_and_unlock(rig: &mut Rig) {
    session_moves_on(&rig.engine);
    window_goes_on(rig);
}

/// The same window goes on for the session of now, under a new opening.
fn window_goes_on(rig: &mut Rig) {
    let earlier = rig.opening;
    rig.session = rig.engine.session_turn();
    rig.opening = rig.engine.viewer_opening(rig.session, DOC);
    rig.engine.viewer_opening_continues(DOC, earlier, rig.opening);
}

fn staged(rig: &Rig, op_id: &str) -> String {
    rig.db.get_operation(op_id).unwrap().unwrap().payload_path.unwrap()
}

#[test]
fn keep_mine_replaces_the_refused_save() {
    let rig = rig();
    let first = save(&rig, "mine", 4);
    let copy = staged(&rig, &first);
    refused(&rig);
    let new = save(&rig, "typed", 5);
    assert_eq!(op_ids(&rig), vec![new]);
    assert!(!std::path::Path::new(&copy).exists(), "the replaced copy is released");
}

#[test]
fn keep_both_leaves_the_new_files_upload_only() {
    let rig = rig();
    let first = save(&rig, "mine", 4);
    refused(&rig);
    let copy = rig
        .engine
        .save_office_copy_for(rig.session, DOC, &package("mine"), "Invented PC", "10.15", rig.opening)
        .unwrap();
    assert!(rig.db.get_operation(&first).unwrap().is_none(), "the refused save is replaced by the copy");
    assert!(ops(&rig).is_empty());
    assert_eq!(rig.db.list_operations_for_file(&copy.id).unwrap().len(), 1);
}

#[test]
fn keep_theirs_leaves_nothing_of_the_dropped_edit() {
    let rig = rig();
    let first = save(&rig, "mine", 4);
    let copy = staged(&rig, &first);
    refused(&rig);
    rig.engine
        .viewer_discard_saves(rig.session, DOC, rig.opening, std::slice::from_ref(&first))
        .unwrap();
    assert!(ops(&rig).is_empty());
    assert!(!std::path::Path::new(&copy).exists());
    assert!(rig.db.held_write(DOC).unwrap().is_none());
}

/// Another device's version arrives while an earlier save still waits: only the save the question was about goes.
#[test]
fn a_dropped_edit_leaves_an_earlier_save_that_waits() {
    let rig = rig();
    let first = save(&rig, "one", 4);
    let second = save(&rig, "two", 4);
    refused(&rig);
    assert_eq!(rig.engine.viewer_waiting_save(rig.session, DOC, rig.opening), Some(second.clone()));
    rig.engine
        .viewer_discard_saves(rig.session, DOC, rig.opening, &[second])
        .unwrap();
    assert_eq!(op_ids(&rig), vec![first.clone()], "the earlier save stays");
    assert!(std::path::Path::new(&staged(&rig, &first)).exists());
}

/// The question was asked before anything was stored: dropping the edit removes nothing.
#[test]
fn a_conflict_that_stored_nothing_names_no_save_and_removes_none() {
    let rig = rig();
    let first = save(&rig, "one", 4);
    set_version(&rig.db, 5);
    let end = rig
        .engine
        .save_office_for(rig.session, DOC, &package("two"), 4, rig.opening);
    assert_eq!(end, Ok(SaveEnd::Conflict { theirs: 5, refused: None }));
    rig.engine
        .viewer_discard_saves(rig.session, DOC, rig.opening, &[])
        .unwrap();
    assert_eq!(op_ids(&rig), vec![first]);
}

/// Keep theirs in the same window: a save that still waits is not in the text on screen any more, so the next save,
/// made on the version now shown, does not replace it.
#[test]
fn a_window_that_starts_over_does_not_replace_the_save_that_waits() {
    let rig = rig();
    let first = save(&rig, "one", 4);
    refused(&rig);
    rig.engine.viewer_opening_starts_over(rig.session, DOC, rig.opening);
    let end = rig
        .engine
        .save_office_for(rig.session, DOC, &package("typed"), 5, rig.opening);
    assert_eq!(end, Ok(SaveEnd::Queued { base: 5 }));
    let queued = ops(&rig);
    assert_eq!(queued.len(), 2, "beside the one that waits, never in its place");
    assert_eq!(queued[0].op_id, first);
    assert_eq!(queued[0].last_error.as_deref(), Some("stale_base"), "as it was");
    assert_eq!(queued[1].base_version, Some(5));
    assert!(std::path::Path::new(&staged(&rig, &first)).exists());
}

#[test]
fn two_refused_saves_are_replaced_by_one_answer() {
    let rig = rig();
    save(&rig, "one", 4);
    save(&rig, "two", 4);
    refused(&rig);
    let new = save(&rig, "typed", 5);
    assert_eq!(op_ids(&rig), vec![new]);
}

/// A lock of the screen keeps the window's document: the opening that goes on names the saves of the one before.
/// A fresh open names none of them.
#[test]
fn only_an_opening_that_goes_on_replaces_the_earlier_ones_save() {
    let mut rig = rig();
    let first = save(&rig, "mine", 4);
    refused(&rig);
    let fresh = rig.engine.viewer_opening(rig.session, DOC);
    let (earlier, opening) = (rig.opening, fresh);
    rig.opening = fresh;
    let second = save(&rig, "other", 5);
    assert_eq!(op_ids(&rig), vec![first.clone(), second.clone()], "another window's save stays");
    rig.engine.viewer_discard_saves(rig.session, DOC, opening, std::slice::from_ref(&first)).unwrap();
    assert_eq!(op_ids(&rig), vec![first.clone(), second.clone()]);

    // The window that made the first save, after a lock and an unlock.
    rig.db
        .test_execute(&format!("DELETE FROM operation_queue WHERE op_id = '{second}'"))
        .unwrap();
    rig.opening = earlier;
    lock_and_unlock(&mut rig);
    let new = save(&rig, "typed", 5);
    assert_eq!(op_ids(&rig), vec![new]);
}

/// A save whose upload lands while the screen is locked: after the unlock its version is the window's own, the landing is
/// told, and the next save goes on from it.
#[test]
fn a_save_that_landed_under_a_lock_is_the_openings_own() {
    let mut rig = rig();
    let first = save(&rig, "mine", 4);
    landed(&rig, &first, 5);
    lock_and_unlock(&mut rig);
    let facts = rig.engine.edit_facts_for(rig.session, DOC, rig.opening).unwrap();
    assert_eq!((facts.version, facts.own), (5, true));
    assert_eq!(rig.engine.viewer_save_landed(rig.session, DOC, rig.opening), Ok(Some(5)));
    let end = rig
        .engine
        .save_office_for(rig.session, DOC, &package("typed"), 4, rig.opening);
    assert_eq!(end, Ok(SaveEnd::Queued { base: 5 }));
}

/// The session moves on right after a save was stored: the save is answered as stored, and the opening that goes on knows
/// it as its own, so the next save goes after it.
#[test]
fn a_save_stored_as_the_lock_comes_is_answered_as_stored() {
    let mut rig = rig();
    let engine = rig.engine.clone();
    AFTER_ACCEPT.with(|act| *act.borrow_mut() = Some(Box::new(move || session_moves_on(&engine))));
    let end = rig
        .engine
        .save_office_for(rig.session, DOC, &package("mine"), 4, rig.opening);
    assert_eq!(end, Ok(SaveEnd::Queued { base: 4 }));
    assert_ne!(rig.engine.session_turn(), rig.session, "the session moved on during the save");
    let first = op_ids(&rig);
    assert_eq!(first.len(), 1, "stored once");
    window_goes_on(&mut rig);
    let second = save(&rig, "typed", 4);
    assert_eq!(op_ids(&rig), vec![first[0].clone(), second]);
}

/// A save of the opening `epoch`, noted after the session of that opening ended.
fn late_save(session: SessionGeneration, epoch: u64) -> QueuedSave {
    QueuedSave {
        session,
        epoch,
        base: 4,
        op_id: "an-invented-late-op".into(),
        token: None,
        elsewhere: false,
    }
}

/// The ops the opening on screen knows, and those its record still has to ask about.
fn known(rig: &Rig) -> (Vec<String>, Vec<String>) {
    let store = &rig.engine.acct.viewer_saves;
    let all = store.0.lock().unwrap();
    let record = all.get(DOC).filter(|saves| saves.epoch == rig.opening).expect("the opening's record");
    let carried = record.carried.iter().map(|save| save.op_id.clone()).collect();
    drop(all);
    (store.ops_of(DOC, rig.opening), carried)
}

/// A save noted under the opening before a lock, once the window went on under a new one: it is the new one's too, once.
#[test]
fn a_save_noted_late_reaches_the_opening_that_goes_on() {
    let mut rig = rig();
    let late = late_save(rig.session, rig.opening);
    lock_and_unlock(&mut rig);
    for _ in 0..2 {
        assert!(!remember_queued(&rig.engine.acct.viewer_saves, DOC, late.clone()), "the earlier record is gone");
        let once = vec![late.op_id.clone()];
        assert_eq!(known(&rig), (once.clone(), once));
    }
}

/// An opening that shows the other version now gets no save of the opening before it, however late that is noted.
#[test]
fn an_opening_that_started_over_gets_no_late_save() {
    let mut rig = rig();
    let late = late_save(rig.session, rig.opening);
    lock_and_unlock(&mut rig);
    rig.engine.viewer_opening_starts_over(rig.session, DOC, rig.opening);
    remember_queued(&rig.engine.acct.viewer_saves, DOC, late);
    assert_eq!(known(&rig), (Vec::new(), Vec::new()));
}

/// Two saves on their way at a lock, the first of them landed: its version is the window's own, the second is still
/// waited for, and a third goes after it.
#[test]
fn of_two_saves_the_first_landed_and_the_second_still_waits_after_a_lock() {
    let mut rig = rig();
    let first = save(&rig, "one", 4);
    let second = save(&rig, "two", 4);
    landed(&rig, &first, 5);
    lock_and_unlock(&mut rig);
    let facts = rig.engine.edit_facts_for(rig.session, DOC, rig.opening).unwrap();
    assert_eq!((facts.version, facts.own), (5, true));
    assert_eq!(rig.engine.viewer_save_landed(rig.session, DOC, rig.opening), Ok(None));
    let end = rig
        .engine
        .save_office_for(rig.session, DOC, &package("three"), 4, rig.opening);
    assert_eq!(end, Ok(SaveEnd::Queued { base: 5 }));
    let queued = op_ids(&rig);
    assert_eq!(queued.len(), 2, "the second and the third");
    assert_eq!(queued[0], second);
}

/// A save the server refused became no version: another device's version stays another's after a lock.
#[test]
fn a_refused_save_is_not_taken_for_a_landing_after_a_lock() {
    let mut rig = rig();
    save(&rig, "mine", 4);
    refused(&rig);
    lock_and_unlock(&mut rig);
    let facts = rig.engine.edit_facts_for(rig.session, DOC, rig.opening).unwrap();
    assert_eq!((facts.version, facts.own), (5, false));
    assert_eq!(rig.engine.viewer_save_landed(rig.session, DOC, rig.opening), Ok(None));
    let end = rig
        .engine
        .save_office_for(rig.session, DOC, &package("typed"), 4, rig.opening);
    assert!(matches!(end, Ok(SaveEnd::Conflict { theirs: 5, .. })), "{end:?}");
}

#[test]
fn a_save_that_is_being_sent_is_left_alone_and_goes_once_the_later_one_landed() {
    let rig = rig();
    let first = save(&rig, "mine", 4);
    refused(&rig);
    rig.db
        .test_execute(&format!("UPDATE operation_queue SET claim_id = 'c1' WHERE op_id = '{first}'"))
        .unwrap();
    let new = save(&rig, "typed", 5);
    assert_eq!(op_ids(&rig), vec![first.clone(), new.clone()]);
    // The earlier one's send ended refused; the later one landed, and its op left the queue with that.
    rig.db
        .test_execute(&format!("UPDATE operation_queue SET claim_id = NULL WHERE op_id = '{first}'"))
        .unwrap();
    rig.db
        .test_execute(&format!("DELETE FROM operation_queue WHERE op_id = '{new}'"))
        .unwrap();
    let earlier = [first.clone()];
    let released = rig
        .db
        .retire_overtaken_saves(&Superseded {
            file_id: DOC,
            op_ids: &earlier,
        })
        .unwrap();
    assert_eq!(released.len(), 1);
    assert!(rig.db.get_operation(&first).unwrap().is_none());
}

#[test]
fn a_save_queued_by_another_program_in_between_keeps_everything() {
    let rig = rig();
    let first = save(&rig, "mine", 4);
    refused(&rig);
    rig.db
        .test_execute(&format!(
            "INSERT INTO operation_queue (op_id, kind, file_id) VALUES ('explorer', 'upload_version', '{DOC}')"
        ))
        .unwrap();
    let new = save(&rig, "typed", 5);
    let left = op_ids(&rig);
    for op in [&first, &"explorer".to_string(), &new] {
        assert!(left.contains(op), "{left:?}");
    }
}

#[test]
fn a_chain_of_saves_on_one_version_retires_nothing() {
    let rig = rig();
    let first = save(&rig, "one", 4);
    let second = save(&rig, "two", 4);
    let third = save(&rig, "three", 4);
    assert_eq!(op_ids(&rig), vec![first, second, third]);
}

#[test]
fn an_accept_that_writes_nothing_leaves_the_refused_save() {
    let rig = rig();
    let first = save(&rig, "mine", 4);
    refused(&rig);
    let named = [first.clone()];
    let (outcome, released) = rig
        .db
        .accept_finder_write_superseding(
            &FinderAccept {
                retire_parked: None,
                op_id: "an-accept-without-its-copy",
                file_id: DOC,
                kind: FinderAcceptKind::Modify {
                    incoming_base: Some("5"),
                },
                parent_id: None,
                target_path: Some("Invented doc.docx"),
                metadata_json: "{}",
                payload_path: "an-invented-copy-that-was-never-staged",
                size_bytes: 1,
                modified_at: 1,
                backup_source_key: None,
                now: 1,
            },
            &|_, _| Vec::new(),
            &crate::write_token::ChainAfter::Any,
            Some(&Superseded {
                file_id: DOC,
                op_ids: &named,
            }),
        )
        .unwrap();
    assert_eq!(outcome, AcceptOutcome::CopyGone);
    assert!(released.is_empty());
    assert_eq!(op_ids(&rig), vec![first]);
}

#[test]
fn the_save_that_is_typed_after_is_named_until_it_landed() {
    let mut rig = rig();
    let named = |rig: &Rig| rig.engine.viewer_unlanded_save(rig.session, DOC, rig.opening);
    assert_eq!(named(&rig), None, "nothing saved");
    let op = save(&rig, "mine", 4);
    let write = rig.db.held_write(DOC).unwrap().expect("the save's write").write_id;
    assert_eq!(named(&rig), Some(write.clone()));
    lock_and_unlock(&mut rig);
    assert_eq!(named(&rig), Some(write), "a lock changes nothing of it");
    landed(&rig, &op, 5);
    rig.engine.edit_facts_for(rig.session, DOC, rig.opening).unwrap();
    assert_eq!(named(&rig), None);
}

#[test]
fn a_draft_typed_after_a_save_names_the_version_it_became() {
    use crate::app::office_recovery::{RecoveryEntry, split_after, stamp_draft};
    let rig = rig();
    let op = save(&rig, "mine", 4);
    let write = rig.db.held_write(DOC).unwrap().expect("the save's write").write_id;
    let typed = package("typed");
    rig.engine
        .put_office_snapshot_for(rig.session, DOC, 4, &stamp_draft(Some(&write), None, &typed))
        .unwrap();
    let entry = || -> RecoveryEntry {
        let entries = rig.engine.office_snapshots_for(rig.session).unwrap();
        entries.into_iter().find(|entry| entry.file_id == DOC).expect("the draft")
    };
    let kept = entry();
    rig.engine.follow_landed_snapshot_for(rig.session, DOC).unwrap();
    assert_eq!(entry(), kept, "the save still waits");
    assert_eq!(kept.base, 4);

    landed(&rig, &op, 5);
    rig.engine.follow_landed_snapshot_for(rig.session, DOC).unwrap();
    let followed = entry();
    assert_eq!((followed.base, followed.saved_at), (5, kept.saved_at));
    let plain = rig.engine.take_office_snapshot_for(rig.session, DOC).unwrap();
    assert_eq!(split_after(&plain), (None, typed.as_slice()));
    rig.engine.discard_office_snapshot_for(rig.session, DOC).unwrap();
}
