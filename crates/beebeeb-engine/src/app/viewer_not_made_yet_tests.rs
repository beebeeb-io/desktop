//! A save of a file that is not made yet: its create waits in the queue, and the save waits behind it. On the engine of
//! `viewer_api_tests.rs`; what is sent goes through the real bridge to a fake server. Every name and byte is invented.

use std::path::Path;

use zeroize::Zeroizing;

use super::staged_copy::{behind_a_proxy, note_at, package, stored_plain, upload_pass};
use super::*;
use crate::state_db::{ClaimOutcome, PendingOperation};

static NEVER: AtomicBool = AtomicBool::new(false);

/// A new document made without a connection, and the opening that shows it.
fn made(engine: &TestEngine, bytes: &Zeroizing<Vec<u8>>) -> (String, u64) {
    let session = engine.acct.session_generation();
    let id = engine
        .create_office_for(session, None, "Invented new.docx", bytes)
        .expect("the document is made here");
    let opening = engine.viewer_opening(session, &id);
    let facts = engine.edit_facts_for(session, &id, opening).expect("its facts");
    assert_eq!((facts.version, facts.not_made_yet, facts.can_write), (0, true, true));
    (id, opening)
}

fn staged_bytes(op: &PendingOperation) -> Vec<u8> {
    std::fs::read(op.payload_path.as_ref().expect("a staged copy")).expect("the staged copy is on the disk")
}

fn operation(op: &PendingOperation) -> String {
    let metadata: serde_json::Value = serde_json::from_str(op.metadata_json.as_deref().unwrap()).unwrap();
    metadata["operation"].as_str().unwrap().to_string()
}

/// Made, saved and saved again while the server is down: the create as it was and one save with the last words. The server
/// is back: one file, those words, version 2, which the window's opening knows as its own.
#[test]
fn two_saves_of_a_new_document_become_one_version_after_it() {
    let fake = fake("not-made-yet");
    let (proxy, down) = behind_a_proxy(&fake);
    let engine = engine_at(&proxy.base);
    let (dir, root, db) = note_at(&engine, &fake, 1);
    let state = dir.path().join("state.db");
    let session = engine.acct.session_generation();
    let now = chrono::Utc::now().timestamp();
    down.store(true, Ordering::SeqCst);
    let (first, a, b) = (
        package("word/INVENTED-NEW.xml"),
        package("word/INVENTED-SAVE-ONE.xml"),
        package("word/INVENTED-SAVE-NUMBER-TWO.xml"),
    );
    let (id, opening) = made(&engine, &first);

    // The window calls a new document version 1; the engine knows it has none.
    assert_eq!(engine.save_office_for(session, &id, &a, 1, opening), Ok(SaveEnd::Queued { base: 0 }));
    let one = db.list_operations_for_file(&id).unwrap();
    assert_eq!(one.len(), 2, "the save waits behind the create");
    let replaced = one[1].payload_path.clone().unwrap();
    assert_eq!(engine.save_office_for(session, &id, &b, 0, opening), Ok(SaveEnd::Queued { base: 0 }));

    let ops = db.list_operations_for_file(&id).unwrap();
    assert_eq!(ops.len(), 2, "the second save took the first one's place");
    assert_eq!((operation(&ops[0]), operation(&ops[1])), ("create_file".into(), "upload_version".into()));
    assert_eq!(staged_bytes(&ops[0]), first.as_slice(), "the bytes of the create are as they were");
    assert_eq!(staged_bytes(&ops[1]), b.as_slice());
    assert!(!Path::new(&replaced).exists(), "the replaced copy is gone");
    // A sign-out asks about what is not sent.
    assert!(db.unsent_changes(0, 10, now).unwrap().total > 0);

    // Left and opened again before anything was sent: the versions of the create and of the save are this opening's own.
    let opening = engine.viewer_opening(session, &id);
    assert!(engine.edit_facts_for(session, &id, opening).unwrap().not_made_yet);
    let copy = opened(engine.open_local_copy_for_opening(&id, NO_LIMIT, &NEVER, opening));
    assert_eq!(copy.bytes.as_slice(), b.as_slice());

    let tried = upload_pass(&fake, &proxy.base, &state, root.path(), now);
    assert!(tried.completed_op_ids.is_empty(), "{tried:?}");
    down.store(false, Ordering::SeqCst);
    for round in 0..4 {
        upload_pass(&fake, &proxy.base, &state, root.path(), now + 2 * 86_400 + round);
    }
    assert!(db.list_operations_for_file(&id).unwrap().is_empty(), "everything was sent");
    assert_eq!(fake.first.item_state(&id).unwrap().0, 2);
    assert_eq!(stored_plain(&fake.first, &id), b.as_slice(), "the last words");
    let facts = engine.edit_facts_for(session, &id, opening).unwrap();
    assert_eq!((facts.version, facts.own, facts.not_made_yet), (2, true, false));
    assert_eq!(engine.viewer_save_landed(session, &id, opening), Ok(Some(2)));
    // The next save goes on from there, without a question.
    assert_eq!(engine.save_office_for(session, &id, &a, 0, opening), Ok(SaveEnd::Queued { base: 2 }));
}

/// The app stops between the two: both are in the queue, the create goes first, and a new opening reads the saved words and
/// saves over them. The same for a text.
#[test]
fn after_a_new_start_the_create_goes_first_and_the_saved_words_open() {
    let fake = fake("not-made-yet-stop");
    let engine = engine_at("http://127.0.0.1:9");
    let (dir, _root, _db) = note_at(&engine, &fake, 1);
    let session = engine.acct.session_generation();
    let (id, opening) = made(&engine, &package("word/INVENTED-NEW.xml"));
    let text = "invented words of a text\n";
    assert_eq!(engine.save_text_for(session, &id, text, 0, opening), Ok(SaveEnd::Queued { base: 0 }));

    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let now = chrono::Utc::now().timestamp();
    let ops = db.list_operations_for_file(&id).unwrap();
    assert_eq!(ops.len(), 2);
    assert!(matches!(db.claim_operation(&ops[1].op_id, now), Ok(ClaimOutcome::Wait)), "the save waits");
    assert!(matches!(db.claim_operation(&ops[0].op_id, now), Ok(ClaimOutcome::Claimed(_))), "the create goes");

    let again = engine.viewer_opening(session, &id);
    assert!(engine.edit_facts_for(session, &id, again).unwrap().not_made_yet, "it opens for editing");
    let copy = opened(engine.open_local_copy_for_opening(&id, NO_LIMIT, &NEVER, again));
    assert_eq!(copy.bytes.as_slice(), text.as_bytes());
    assert_eq!(
        engine.save_text_for(session, &id, "the next invented words\n", 0, again),
        Ok(SaveEnd::Queued { base: 0 })
    );
    let after = db.list_operations_for_file(&id).unwrap();
    assert_eq!(after.len(), 2, "in the place of the first save, also while the create is being sent");
    assert_eq!(staged_bytes(&after[1]), b"the next invented words\n");
}

/// The create is refused for good: the save takes its role with the last words, and a save after that is taken too.
#[test]
fn a_refused_create_leaves_the_last_words_to_be_sent() {
    let fake = fake("not-made-yet-refused");
    let engine = engine_at("http://127.0.0.1:9");
    let (_dir, _root, db) = note_at(&engine, &fake, 1);
    let session = engine.acct.session_generation();
    let (id, opening) = made(&engine, &package("word/INVENTED-NEW.xml"));
    let words = package("word/INVENTED-LAST-WORDS.xml");
    assert_eq!(engine.save_office_for(session, &id, &words, 0, opening), Ok(SaveEnd::Queued { base: 0 }));
    let refuse = |op: &PendingOperation| {
        let now = chrono::Utc::now().timestamp();
        let Ok(ClaimOutcome::Claimed(claimed)) = db.claim_operation(&op.op_id, now) else {
            panic!("the operation is due");
        };
        assert!(db
            .record_attempt_claimed(&op.op_id, &claimed.claim_id, op.max_attempts, now, Some("refused"))
            .unwrap());
    };
    let ops = db.list_operations_for_file(&id).unwrap();
    refuse(&ops[0]);
    refuse(&ops[1]);

    let left = db.list_operations_for_file(&id).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(operation(&left[0]), "create_file", "it makes the file now");
    assert_eq!(staged_bytes(&left[0]), words.as_slice(), "with the last words");
    assert!(db.unsent_changes(0, 10, chrono::Utc::now().timestamp()).unwrap().total > 0, "it is listed");
    let more = package("word/INVENTED-EVEN-LATER.xml");
    assert_eq!(engine.save_office_for(session, &id, &more, 0, opening), Ok(SaveEnd::Queued { base: 0 }));
}
