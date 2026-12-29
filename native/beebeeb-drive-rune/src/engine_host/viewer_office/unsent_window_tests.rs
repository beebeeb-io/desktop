//! A document saved while Beebeeb cannot be reached, left, and opened again (the real-app run's "15-offline-save"), in
//! the window on the real engine: `edit_window_tests.rs`'s harness, with the engine not syncing (so every save is kept
//! here and the upload is the test's own pass against the fake server). Before the staged copy was read, opening the
//! document again said "Couldn't read the copy on this Mac" until the upload had gone through. Every name and byte is
//! invented.

use super::*;

/// The document as a second save makes it: one part more than the first save's.
fn second_edit() -> Vec<u8> {
    package(&["word/an-invented-edit.xml", "word/a-second-invented-edit.xml"])
}

/// Type, press Ctrl+S and wait for the engine's answer: the save is kept on this Mac (sync is off), said as such.
#[track_caller]
fn save_with(w: &mut Window, bytes: &[u8], revision: u64, saves_so_far: usize) {
    w.helper
        .answer(HostEdit::Edited(Box::new(edited(revision, Dirty::All))));
    w.until("the edit is unsaved", |w| w.edit().is_some_and(|edit| edit.0));
    w.ctrl('s');
    w.until("the helper is asked for the document's bytes", |w| {
        w.helper.asked_count("save") == saves_so_far + 1
    });
    w.helper.saved(bytes, revision);
    w.until("the save answered", |w| w.edit() == Some((false, false, None)));
}

/// Leave the document (nothing is unsaved: it asks nothing) and open it again in the editor.
#[track_caller]
fn leave_and_open_again(w: &mut Window) {
    w.rt.update(|s, _| viewers::close(s));
    w.settle();
    assert!(
        w.rt.state.viewer.ui.is_none(),
        "leaving a saved document asks nothing: {}",
        w.drawn()
    );
    w.open_in_the_editor();
}

const KEPT_WORDS: &str = concat!("Saved on ", beebeeb_engine::device_word!(), ", uploads when online");

/// The row of the real-app run: saved offline, left, opened again. The editor opens on the bytes that were saved (not
/// on the older version in Beebeeb, and not on the refusal page), editable, and its line says the save is kept here and
/// has not been sent. Nothing is asked of Beebeeb to open it. When the upload goes through, the same line says which
/// version it became, in place, with no reload.
#[test]
fn a_document_saved_offline_opens_again_on_the_saved_bytes_and_the_landing_flips_the_line() {
    let mut w = window("reopen");
    w.sign_in();
    w.open_in_the_editor();
    save_with(&mut w, &edited_version(), 1, 0);
    assert!(
        w.drawn().contains(KEPT_WORDS),
        "the save says where it is: {}",
        w.drawn()
    );
    let about_the_document = |w: &Window| w.api.requests().iter().filter(|r| r.path.contains(DOC)).count();
    let asked_before = about_the_document(&w);

    leave_and_open_again(&mut w);
    assert_eq!(
        w.edits.lock().unwrap().as_slice(),
        [
            (EditKind::Docx, first_version().len()),
            (EditKind::Docx, edited_version().len())
        ],
        "the second editing session is on the bytes that were saved"
    );
    assert!(
        !w.drawn().contains("Couldn't read the copy"),
        "the refusal page is not drawn: {}",
        w.drawn()
    );
    assert!(
        w.drawn().contains(KEPT_WORDS),
        "the line says the saved document is kept here and not sent: {}",
        w.drawn()
    );
    assert_eq!(w.edit(), Some((false, false, None)), "editable, nothing unsaved");
    assert_eq!(
        about_the_document(&w),
        asked_before,
        "the open asked Beebeeb nothing about the document: the copy was read here"
    );
    assert_eq!(w.account.item_state(DOC).map(|state| state.0), Some(1), "not sent yet");

    // The server is reachable again: the upload goes through, and the line flips in place.
    assert_eq!(w.upload(), 1);
    w.until("the status says the version", |w| {
        w.drawn().contains("saved as version 2")
    });
    assert!(!w.drawn().contains(KEPT_WORDS), "kept-here is cleared: {}", w.drawn());
    assert_eq!(w.toast().as_deref(), Some("Saved as version 2"));
    assert_eq!(
        w.edits.lock().unwrap().len(),
        2,
        "the editing session was not opened again"
    );
    assert_eq!(w.local_version(), 2);
}

/// A further save in that state is kept here again and never lost or reordered: both uploads go through in the order they
/// were saved, the file holds exactly the newest bytes, and the line says the version the newest became.
#[test]
fn a_second_save_after_the_reopen_is_kept_and_both_uploads_land_in_order() {
    let mut w = window("reopen-twice");
    w.sign_in();
    w.open_in_the_editor();
    save_with(&mut w, &edited_version(), 1, 0);

    leave_and_open_again(&mut w);
    // Typing and saving again from the reopened document: not refused behind "an earlier change has not been sent".
    save_with(&mut w, &second_edit(), 1, 1);
    let said = w.toast().unwrap_or_default();
    assert!(
        said.contains("uploads when online"),
        "kept here again, not refused: {said:?}"
    );
    assert!(!said.contains("Not saved"), "{said:?}");
    assert!(w.drawn().contains(KEPT_WORDS), "{}", w.drawn());
    assert_eq!(
        w.account.item_state(DOC).map(|state| state.0),
        Some(1),
        "still nothing sent"
    );

    // Opened a third time: the newest save is what the editor is given.
    leave_and_open_again(&mut w);
    assert_eq!(
        w.edits.lock().unwrap().last(),
        Some(&(EditKind::Docx, second_edit().len())),
        "the newest bytes"
    );

    // The server is back: the uploads go through one after the other, versions 2 and 3, the newest bytes last.
    let mut sent = 0;
    for _ in 0..4 {
        sent += w.upload();
        if sent == 2 {
            break;
        }
    }
    assert_eq!(sent, 2, "both saves were uploaded");
    assert_eq!(
        w.account.item_state(DOC).map(|state| state.0),
        Some(3),
        "versions 2 and 3, in order"
    );
    assert_eq!(w.local_version(), 3);
    assert_eq!(
        w.account.item_state(DOC).map(|state| state.2),
        Some(second_edit().len() as u64),
        "the file holds the newest save"
    );
    w.until("the status says the version", |w| {
        w.drawn().contains("saved as version 3")
    });
}

/// The refusal stays for the case the copy really cannot be read: the staged copy is gone, and nothing else holds the
/// bytes of the save. The page says so; it never shows the older version in Beebeeb in its place.
#[test]
fn a_staged_copy_that_is_gone_still_shows_the_refusal_page() {
    let mut w = window("reopen-gone");
    w.sign_in();
    w.open_in_the_editor();
    save_with(&mut w, &edited_version(), 1, 0);
    w.rt.update(|s, _| viewers::close(s));
    w.settle();
    // Something removed the staged copy (the op is still queued).
    let db = StateDb::open(&w.state_path).unwrap();
    let ops = db.list_operations_for_file(DOC).unwrap();
    assert_eq!(ops.len(), 1);
    std::fs::remove_file(ops[0].payload_path.as_ref().expect("a staged copy")).unwrap();
    drop(db);

    let mut opened = false;
    w.rt.update(|s, _| opened = viewers::open(s, DOC));
    assert!(opened);
    w.until("the refusal page", |w| w.drawn().contains("Couldn't read the copy on"));
    assert!(w.drawn().contains("Try again"), "{}", w.drawn());
    assert_eq!(
        w.edits.lock().unwrap().len(),
        1,
        "no editing session was opened on another version"
    );
    assert_eq!(w.viewed.load(Ordering::SeqCst), 0);
}

/// A draft this PC kept while the person typed is older than the save they made. The document is opened again on that
/// save, so the banner does not offer the older state of what is on screen; a save kept here keeps its draft until it is
/// reopened or lands (the landing check's rule), and the reopen drops it.
#[test]
fn a_draft_kept_before_the_save_is_not_offered_again_on_the_reopened_document() {
    let mut w = window("reopen-draft");
    w.sign_in();
    w.open_in_the_editor();
    // The helper's snapshot while typing: a draft of the document, kept by the engine.
    w.helper.answer(HostEdit::Saved {
        id: 9_999,
        purpose: Purpose::Snapshot,
        revision: 1,
        content: 1,
        bytes: Zeroizing::new(edited_version()),
    });
    w.until("the draft is kept", |w| {
        viewers::office_over::recovery_pending(&w.rt.state).len() == 1
    });
    // A draft is older than a save when its second is earlier.
    std::thread::sleep(Duration::from_millis(1_100));
    save_with(&mut w, &edited_version(), 1, 0);
    assert_eq!(
        viewers::office_over::recovery_pending(&w.rt.state).len(),
        1,
        "a save kept here keeps the draft until it is known to be in Beebeeb"
    );

    leave_and_open_again(&mut w);
    assert!(
        w.rt.state
            .viewer
            .ui
            .as_ref()
            .is_some_and(|ui| ui.office.recovery.is_none()),
        "no banner offers an older state of the document on screen: {}",
        w.drawn()
    );
    assert!(
        viewers::office_over::recovery_pending(&w.rt.state).is_empty(),
        "the draft went with the reopen"
    );
}

/// A draft this PC kept, and a later save of the same document by another program that waits for its upload: that save
/// holds nothing of the draft. The document opens on the save, and the draft stays and is offered.
#[test]
fn a_draft_stays_when_another_program_saved_the_file_later() {
    use beebeeb_engine::state_db::{AcceptOutcome, FinderAccept, FinderAcceptKind};
    let mut w = window("reopen-elsewhere");
    w.sign_in();
    w.open_in_the_editor();
    w.helper.answer(HostEdit::Saved {
        id: 9_999,
        purpose: Purpose::Snapshot,
        revision: 1,
        content: 1,
        bytes: Zeroizing::new(second_edit()),
    });
    w.until("the draft is kept", |w| {
        viewers::office_over::recovery_pending(&w.rt.state).len() == 1
    });
    w.rt.update(|s, _| viewers::close(s));
    w.settle();
    assert!(w.rt.state.viewer.ui.is_none(), "closed: {}", w.drawn());

    let staging = tempfile::tempdir().unwrap();
    let copy = staging.path().join("another-programs-save");
    std::fs::write(&copy, edited_version()).unwrap();
    let copy = copy.to_string_lossy().into_owned();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let db = StateDb::open(&w.state_path).unwrap();
    db.track_staged_payload(&copy, None, false).unwrap();
    let accepted = db
        .accept_finder_write(
            &FinderAccept {
                retire_parked: None,
                op_id: "an-invented-write-of-another-program",
                file_id: DOC,
                kind: FinderAcceptKind::Modify {
                    incoming_base: Some("1"),
                },
                parent_id: None,
                target_path: Some(DOC_NAME),
                metadata_json: "{}",
                payload_path: &copy,
                size_bytes: edited_version().len() as i64,
                modified_at: now,
                backup_source_key: None,
                // Later than the draft, by its second.
                now: now + 5,
            },
            &|_, _| Vec::new(),
        )
        .unwrap();
    assert!(matches!(accepted, AcceptOutcome::Queued { .. }));
    drop(db);

    w.open_in_the_editor();
    assert_eq!(
        w.edits.lock().unwrap().last(),
        Some(&(EditKind::Docx, edited_version().len())),
        "opened on the other program's save"
    );
    w.until("the draft is offered", |w| {
        w.rt.state
            .viewer
            .ui
            .as_ref()
            .is_some_and(|ui| ui.office.recovery.is_some())
    });
    assert_eq!(viewers::office_over::recovery_pending(&w.rt.state).len(), 1, "still kept");
}
