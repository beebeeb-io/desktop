//! A window on a new file of a folder somebody else shared, when the share ends: the file goes to the account's own files and
//! is sent under an id of its own there, and the window goes on in it with the id it opened. On the rig of
//! `viewer_shared_tests.rs`.

use super::*;
use crate::engine_bridge::{FinderWriteItemKind, FinderWriteOutcome, FinderWriteTarget};

const OPENED: &str = "as made\n";

/// A new file in the shared folder, and the opening of a window that shows it. Nothing of it is sent.
fn a_window_on_a_new_file(pc: &Pc) -> (String, u64) {
    let plan = pc.db.get_file_contract_state(PLAN).unwrap().expect("synced here");
    let team = plan.parent_id.expect("in the shared folder");
    let folder = pc.db.get_file(&team).unwrap().unwrap().path;
    let target = FinderWriteTarget {
        file_id: None,
        parent_id: Some(team),
        filename: "new.txt".into(),
        rel_path: Some(format!("{}/new.txt", folder.trim_matches('/'))),
        kind: FinderWriteItemKind::File,
        contents_path: Some("viewer-edit".into()),
        content_type: None,
        base_version_identifier: None,
    };
    let made = crate::app::viewer_edit_api::anonymous_file(OPENED.as_bytes()).unwrap();
    let queued = pc.bridge.queue_file_provider_create_from(target, Some(&made)).unwrap();
    let FinderWriteOutcome::Queued { file_id: Some(id), .. } = queued.outcome else {
        panic!("the create is queued")
    };
    let session = pc.engine.acct.session_generation();
    let opening = pc.engine.viewer_opening(session, &id);
    let facts = pc.engine.edit_facts_for(session, &id, opening).unwrap();
    assert!(facts.only_here && facts.version == 0);
    (id, opening)
}

/// The share ends: the file is an own one, under the id it has here.
fn the_share_ends(pc: &Pc, id: &str) {
    pc.bridge.take_home_and_purge(&[], &[], pc.now.get()).unwrap();
    let row = pc.db.get_file(id).unwrap().expect("it keeps its row until it is sent");
    assert_eq!((row.parent_id, row.path.trim_matches('/')), (None, "new.txt"));
}

/// What waits is sent. The own file, which has another id now, and its version.
fn sent(pc: &Pc, id: &str) -> (String, i64) {
    for _ in 0..4 {
        pc.send();
    }
    assert!(pc.db.get_file(id).unwrap().is_none(), "nothing has the id it was made under");
    let own = pc.db.get_file_by_path("new.txt").unwrap().expect("it is in the own files").file_id;
    assert_ne!(own, id);
    assert!(pc.db.list_operations_for_file(&own).unwrap().is_empty(), "nothing waits");
    let version = pc.db.get_file_contract_state(&own).unwrap().unwrap().current_version;
    (own, version)
}

/// How many files the words of the window are in.
fn files(pc: &Pc) -> usize {
    pc.db.list_files().unwrap().iter().filter(|row| row.path.trim_matches('/').starts_with("new")).count()
}

/// It went home while its create waited. Two saves before it is sent and two after: one file, and no question. A lock of the
/// screen in between changes nothing.
#[test]
fn saves_follow_a_new_file_that_went_home() {
    let pc = Pc::new(Uploaded::Protected);
    let session = pc.engine.acct.session_generation();
    let (id, opening) = a_window_on_a_new_file(&pc);
    the_share_ends(&pc, &id);
    assert!(pc.engine.edit_facts_for(session, &id, opening).unwrap().not_made_yet);
    for text in ["one\n", "one and two\n"] {
        let saved = pc.engine.save_text_for(session, &id, text, 0, opening);
        assert_eq!(saved, Ok(SaveEnd::Queued { base: 0 }), "{text}");
    }
    let (own, version) = sent(&pc, &id);
    let facts = pc.engine.edit_facts_for(session, &id, opening).unwrap();
    assert_eq!((facts.version, facts.own), (version, true));
    assert_eq!(pc.engine.viewer_save_landed(session, &id, opening), Ok(Some(version)));

    let saved = pc.engine.save_text_for(session, &id, "and three\n", 0, opening);
    assert_eq!(saved, Ok(SaveEnd::Queued { base: version }));
    assert_eq!(staged_bytes(&pc, &own), b"and three\n");

    let moved = crate::account::SessionTransition::Write;
    let session = pc.engine.acct.advance_session_generation_holding_session_write_lock(moved);
    let after = pc.engine.viewer_opening(session, &id);
    assert!(pc.engine.edit_facts_for(session, &id, after).is_ok(), "the window finds its file");
    pc.engine.viewer_opening_continues(&id, opening, after);
    let saved = pc.engine.save_text_for(session, &id, "and four\n", version, after);
    assert_eq!(saved, Ok(SaveEnd::Queued { base: version }));
    assert_eq!(staged_bytes(&pc, &own), b"and four\n");
    assert_eq!(files(&pc), 1);
}

/// It was sent before the window saved anything or asked again: the version it became is the one the window shows.
#[test]
fn the_first_save_after_it_was_sent_goes_into_the_same_file() {
    let pc = Pc::new(Uploaded::Protected);
    let session = pc.engine.acct.session_generation();
    let (id, opening) = a_window_on_a_new_file(&pc);
    the_share_ends(&pc, &id);
    let (own, version) = sent(&pc, &id);
    let saved = pc.engine.save_text_for(session, &id, "typed\n", 0, opening);
    assert_eq!((version, saved), (1, Ok(SaveEnd::Queued { base: 1 })));
    assert_eq!(staged_bytes(&pc, &own), b"typed\n");
    assert_eq!(files(&pc), 1);
}

/// The kept draft of that window goes into the file too, while nothing else was saved in it.
#[test]
fn a_draft_of_a_file_that_went_home_goes_into_that_file() {
    let pc = Pc::new(Uploaded::Protected);
    let session = pc.engine.acct.session_generation();
    let (id, _) = a_window_on_a_new_file(&pc);
    the_share_ends(&pc, &id);
    let (own, _) = sent(&pc, &id);
    let kept = pc
        .engine
        .save_text_at_the_top_for(session, &id, "new.txt", "a draft\n", "Invented", "09.41")
        .expect("saved");
    assert_eq!((kept.id.as_str(), kept.elsewhere), (own.as_str(), false));
    assert_eq!(staged_bytes(&pc, &own), b"a draft\n");
    assert_eq!(files(&pc), 1);
}

/// Another device changed it meanwhile: the save is a question and nothing is written. Both kept: a copy next to it. Words
/// that can ask nothing become a copy too.
#[test]
fn a_file_that_went_home_and_was_changed_there_is_a_question() {
    let pc = Pc::new(Uploaded::Protected);
    let session = pc.engine.acct.session_generation();
    let (id, opening) = a_window_on_a_new_file(&pc);
    the_share_ends(&pc, &id);
    let (own, version) = sent(&pc, &id);
    let theirs = version + 1;
    set_current_version(&pc.db, &own, theirs);

    let saved = pc.engine.save_text_for(session, &id, "mine\n", 0, opening);
    assert_eq!(saved, Ok(SaveEnd::Conflict { theirs, refused: None }));
    let copy = pc.engine.save_text_copy_for(session, &id, "mine\n", "Invented", "09.41", opening).expect("made");
    assert_eq!(copy.name, "new (Invented, 09.41).txt");
    assert_eq!(staged_bytes(&pc, &copy.id), b"mine\n");
    let kept = pc
        .engine
        .save_text_at_the_top_for(session, &id, "new.txt", "a draft\n", "Invented", "09.42")
        .expect("made");
    assert!(kept.id != own && kept.id != copy.id);
    assert!(pc.db.list_operations_for_file(&own).unwrap().is_empty(), "nothing is written over theirs");
}

/// Nothing says what the file became: its words are a new file, and the one that is there stays as it is.
#[test]
fn without_a_trace_of_the_new_place_a_save_is_a_new_file() {
    let pc = Pc::new(Uploaded::Protected);
    let session = pc.engine.acct.session_generation();
    let (id, opening) = a_window_on_a_new_file(&pc);
    the_share_ends(&pc, &id);
    let (own, _) = sent(&pc, &id);
    assert_eq!(pc.db.sweep_aliases(i64::MAX, 0).unwrap(), 1);

    assert_eq!(pc.engine.save_text_for(session, &id, "typed\n", 0, opening), Err(EditRefused::Gone));
    let made = pc
        .engine
        .save_text_at_the_top_for(session, &id, "new.txt", "typed\n", "Invented", "09.41")
        .expect("made");
    assert!(made.elsewhere && made.id != own);
    assert_eq!(staged_bytes(&pc, &made.id), b"typed\n");
    assert!(pc.db.list_operations_for_file(&own).unwrap().is_empty());
}
