//! `Engine::files_facts` with the engine's own parts: a real handle, a session put in memory as a sign-in and an
//! unlock leave it, and a state database of the test's own recorded as one account's. Every name is invented.

use std::sync::Arc;

use super::super::{Engine, EngineConfig};
use super::*;
use crate::account::SessionTransition;
use crate::account_binding::Identity;
use crate::host::ChannelHost;
use crate::identity::TEST;
use crate::session::Session;
use crate::signin::memory_store::MemoryCredentials;
use crate::state_db::{FileEntry, FileStatus, ItemKind, StateDb};

type TestEngine = Engine<MemoryCredentials>;

fn engine() -> Arc<TestEngine> {
    let state_dir = crate::state_paths::init_for_test();
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: "an-invented-facts-slot".into(),
        state_dir,
        api_base: "http://127.0.0.1:9".into(),
    };
    Arc::new(Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the handle opens"))
}

fn signed_in(engine: &TestEngine, email: &str) {
    let _writes = engine.writes.write().unwrap();
    engine
        .acct
        .advance_session_generation_holding_session_write_lock(SessionTransition::Write);
    *engine.acct.session.lock().unwrap() = Some(Session {
        token: "an-invented-token".into(),
        master_key: [7; 32],
        email: Some(email.into()),
    });
    engine.set_auth_present(true);
}

fn row(db: &StateDb, id: &str, path: &str, size: i64, folder: bool) {
    let entry = FileEntry {
        file_id: id.into(),
        path: path.into(),
        status: FileStatus::Local,
        size_bytes: size,
        modified_at: 1,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: if folder { ItemKind::Folder } else { ItemKind::File },
    };
    db.upsert_file_with_contract(&entry, |contract| contract.item_kind = entry.item_kind.clone())
        .unwrap();
}

fn local_state(engine: &TestEngine, owner: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let db = StateDb::open(&path).unwrap();
    row(&db, "d-trip", "Trip", 0, true);
    row(&db, "f-note", "Trip/Invented note.txt", 1_000, false);
    row(&db, "f-plan", "Invented plan.pdf", 500, false);
    row(&db, "f-shot", "Trip/Invented shot.jpg", 30_000, false);
    row(&db, "f-clip", "Invented clip.mov", 200_000, false);
    row(&db, "d-backups", "Backups", 0, true);
    db.set_system_role("d-backups", Some(beebeeb_types::backup::SystemRole::BackupsRoot))
        .unwrap();
    row(
        &db,
        "f-backed",
        "Backups/Invented phone/Invented backed.jpg",
        9_000_000,
        false,
    );
    // The folder is kept: both files in it are, and the folder itself is no file.
    db.set_recursive_pin("d-trip", true, 1).unwrap();
    db.set_owner(&Identity::new(None, Some(owner))).unwrap();
    engine.use_local_state_for_test(path);
    dir
}

#[test]
fn the_facts_count_the_kept_files_and_split_the_bytes_outside_backups() {
    let engine = engine();
    signed_in(&engine, "facts-one@example.eu");
    let _dir = local_state(&engine, "facts-one@example.eu");
    let facts = engine.files_facts().expect("the facts");
    assert_eq!(facts.session, engine.session_turn());
    assert_eq!(facts.available_offline, 2, "the note and the shot, not their folder");
    assert_eq!(facts.files_bytes, 1_500, "the note and the plan");
    assert_eq!(
        facts.photos_bytes, 230_000,
        "the shot and the clip; what is in Backups is neither"
    );
    assert_eq!(facts.backups_bytes, 9_000_000, "what is under Backups is counted, not dropped");
    assert_eq!(
        facts.files_bytes + facts.photos_bytes + facts.backups_bytes,
        1_500 + 230_000 + 9_000_000,
        "the three add up to every file's bytes"
    );
}

fn read_since(engine: &TestEngine, held: Option<i64>) -> (FilesFacts, Option<i64>) {
    match engine.files_facts_since(held).expect("the facts") {
        FactsRead::Read { facts, mark } => (facts, mark),
        FactsRead::Same => panic!("the figures are read"),
    }
}

#[test]
fn the_facts_are_read_again_only_after_a_change() {
    let engine = engine();
    signed_in(&engine, "facts-since@example.eu");
    let dir = local_state(&engine, "facts-since@example.eu");
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let (first, mark) = read_since(&engine, None);
    let number = mark.expect("a number");
    assert_eq!(engine.files_facts_since(mark), Ok(FactsRead::Same));
    assert_eq!(engine.files_facts(), Ok(first), "asked without a number it always reads");

    // A row that is another behind the number's back is not seen: the number alone is read.
    row(&db, "f-plan", "Invented plan.pdf", 700, false);
    let moved = db.files_mark().unwrap();
    assert_ne!(moved, mark, "a row that changes size moves the number");
    db.test_execute(&format!("UPDATE files_mark SET n = {number}")).unwrap();
    assert_eq!(engine.files_facts_since(mark), Ok(FactsRead::Same), "no row is read");

    db.test_execute(&format!("UPDATE files_mark SET n = {}", moved.unwrap()))
        .unwrap();
    let (next, now) = read_since(&engine, mark);
    assert_eq!(next.files_bytes, 1_700, "the new size is in the next figures");
    assert_eq!(now, moved);

    // Without a number every ask reads.
    db.test_execute("DELETE FROM files_mark").unwrap();
    assert_eq!(read_since(&engine, None), (next, None));
    assert_eq!(read_since(&engine, now), (next, None));
}

#[test]
fn rows_the_server_never_confirmed_count_once_at_a_path_and_not_beside_a_confirmed_one() {
    let engine = engine();
    signed_in(&engine, "facts-twins@example.eu");
    let dir = local_state(&engine, "facts-twins@example.eu");
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    // Two at the path of the confirmed plan, one of them in another case.
    row(&db, "u-plan-1", "Invented plan.pdf", 10_000, false);
    row(&db, "u-plan-2", "/INVENTED plan.pdf", 20_000, false);
    // Two at a path of their own: the smaller id counts.
    row(&db, "u-new-2", "Invented new.txt", 7_000, false);
    row(&db, "u-new-1", "Invented new.txt", 3_000, false);
    // One at the path of a confirmed folder: another kind, so it counts.
    row(&db, "u-trip", "Trip", 40, false);
    db.test_execute("UPDATE files SET remote_updated_at = 0 WHERE file_id LIKE 'u-%'")
        .unwrap();
    // Kept and in the Trash: still one of the kept files, its bytes are in no part.
    db.test_execute("UPDATE files SET status = 'trashing' WHERE file_id = 'f-shot'")
        .unwrap();
    let facts = engine.files_facts().expect("the facts");
    assert_eq!(facts.files_bytes, 1_500 + 3_000 + 40);
    assert_eq!(facts.photos_bytes, 200_000);
    assert_eq!(facts.backups_bytes, 9_000_000);
    assert_eq!(facts.available_offline, 2);
}

#[test]
fn the_facts_answer_nothing_signed_out_or_for_another_accounts_state() {
    let engine = engine();
    assert_eq!(engine.files_facts(), Err(LocalStateRefused::SignedOut));
    signed_in(&engine, "facts-two@example.eu");
    let _dir = local_state(&engine, "facts-one@example.eu");
    assert_eq!(engine.files_facts(), Err(LocalStateRefused::OtherAccount));
}
