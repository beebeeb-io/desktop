//! Review of #452 (P1-2): an edit kept open across a lock of the screen (Lock now, Windows' lock, the idle lock) is
//! saved after the unlock, from the version it began from; a file that changed meanwhile is the two-versions
//! question; a sign-out takes the edit and its text. On the real engine, behind the window: the engine's own save,
//! stored here (no sync runs in this harness). Every name and word is invented.

use beebeeb_engine::app::account_actions_api::ActionError;
use beebeeb_engine::app::lock_api::LockState;
use beebeeb_engine::app::lock_password_api::Away;

use super::*;
use crate::frames::viewers::Dialog;

const TYPED: &str = "An invented line typed before the lock.";

impl Window {
    fn db(&self) -> StateDb {
        StateDb::open(self._state.path().join("state.db")).expect("the local state opens")
    }

    /// The note is the account's to change, at `version` (as another device's save leaves it).
    fn note_at(&self, version: i64) {
        let db = self.db();
        let mut contract = db.get_file_contract_state(NOTE).unwrap().expect("the note's record");
        contract.current_version = version;
        contract.permission_bits |=
            beebeeb_engine::state_db::PERMISSION_READ | beebeeb_engine::state_db::PERMISSION_WRITE;
        db.set_file_contract_state(&contract).unwrap();
    }

    /// The base version of every save of the note the engine stored.
    fn stored_saves(&self) -> Vec<Option<i64>> {
        self.db()
            .list_operations_for_file(NOTE)
            .unwrap()
            .iter()
            .map(|op| op.base_version)
            .collect()
    }

    /// Frames until `done` holds (at most 10 s): the engine's answer comes in a later poll.
    fn frames_until(&mut self, what: &str, done: impl Fn(&Window) -> bool) {
        let began = Instant::now();
        while !done(self) {
            assert!(began.elapsed() < Duration::from_secs(10), "{what}");
            self.settle();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The note open in the editor at version 3, with a line typed and not saved.
    fn editing(&mut self) {
        self.note_at(3);
        self.open_row(NOTE_NAME);
        self.until_drawn(NOTE_WORDS);
        self.rt.update(|s, _| {
            let ui = s.viewer.ui.as_mut().expect("the note is open");
            ui.edit();
            let editor = ui
                .editor
                .as_mut()
                .expect("the editor opens on a note the account may change");
            editor.edit.text.push_str(TYPED);
        });
        self.settle();
        assert!(
            self.rt.state.viewer.ui.as_ref().is_some_and(|ui| ui.dirty()),
            "typed, not saved"
        );
    }

    fn save(&mut self) {
        self.rt
            .update(|s, _| s.viewer.ui.as_mut().expect("the edit is still open").save());
    }

    fn unlock(&mut self) {
        self.engine
            .unlock_screen_platform_verified(self.engine.session_turn())
            .expect("the screen opens");
        self.settle();
        assert!(
            self.rt.state.viewer.ui.as_ref().is_some_and(|ui| ui.dirty()),
            "the same account back: the edit is still there"
        );
    }
}

fn signed_in_editing(tag: &str) -> Window {
    let mut w = window(tag);
    sign_in(&w.engine, &w.first, TEST_PHRASE);
    w.settle();
    w.editing();
    w
}

#[test]
fn an_edit_kept_across_a_screen_lock_is_saved_after_the_unlock_from_its_own_version() {
    let mut w = signed_in_editing("edit-lock");
    w.engine.lock_screen().expect("the screen locks");
    w.settle();
    assert!(!w.drawn().contains(TYPED), "the lock screen draws nothing of the edit");
    w.unlock();
    w.save();
    w.frames_until("the save was not stored", |w| !w.stored_saves().is_empty());
    assert_eq!(
        w.stored_saves(),
        [Some(3)],
        "stored from the version the edit began from"
    );
    w.frames_until("the editor did not close on the answer", |w| {
        w.rt.state.viewer.ui.as_ref().is_some_and(|ui| ui.editor.is_none())
    });
}

#[test]
fn an_edit_kept_across_the_idle_lock_is_saved_after_the_unlock() {
    let mut w = signed_in_editing("edit-idle");
    // Only a lock that is on locks when idle; it is off until the person turns it on (win-22).
    w.engine.set_app_lock_for(w.engine.session_turn(), true, None).unwrap();
    let locked = w
        .engine
        .away_for(w.engine.session_turn(), Away::Idle(Duration::from_secs(3_600)));
    assert_eq!(locked.state, LockState::ScreenLocked);
    w.settle();
    w.unlock();
    w.save();
    w.frames_until("the save was not stored", |w| !w.stored_saves().is_empty());
    assert_eq!(w.stored_saves(), [Some(3)]);
}

#[test]
fn a_file_changed_during_the_lock_is_the_two_versions_question_never_overwritten() {
    let mut w = signed_in_editing("edit-conflict");
    w.engine.lock_screen().expect("the screen locks");
    w.settle();
    // Another device saved version 4 while the screen was locked.
    w.note_at(4);
    w.unlock();
    w.save();
    w.frames_until("the two-versions question did not come", |w| {
        w.rt.state
            .viewer
            .ui
            .as_ref()
            .is_some_and(|ui| matches!(ui.dialog, Some(Dialog::Conflict(_))))
    });
    assert!(w.stored_saves().is_empty(), "nothing stored over the other version");
}

#[test]
fn a_sign_out_takes_the_edit_and_its_text() {
    let mut w = signed_in_editing("edit-signout");
    // Typed text no save has landed: the sign-out waits for the person's word. Here they chose Discard.
    assert_eq!(w.engine.sign_out_for(w.engine.session_turn()), Err(ActionError::UnsavedEdits));
    w.engine
        .sign_out_discarding_unsaved_for(w.engine.session_turn())
        .expect("the sign-out");
    w.settle();
    assert!(w.rt.state.viewer.ui.is_none(), "no editor after a sign-out");
    assert!(!w.drawn().contains(TYPED));
    // The same account signs in again: the edit does not come back, and nothing was stored.
    sign_in(&w.engine, &w.first, TEST_PHRASE);
    w.settle();
    w.settle();
    assert!(w.rt.state.viewer.ui.as_ref().is_none_or(|ui| ui.editor.is_none()));
    assert!(!w.drawn().contains(TYPED));
    assert!(w.stored_saves().is_empty());
}

/// A lock that closes the vault (the key leaves memory; the master key opens it again), the same account: the
/// edit kept open across it asks nothing, and is saved after the unlock too. Back asks, as always.
#[test]
fn an_edit_kept_across_a_closed_vault_is_saved_after_the_phrase_opens_it() {
    let mut w = signed_in_editing("edit-vault");
    w.engine.lock();
    w.settle();
    assert!(!w.drawn().contains(TYPED));
    let asks = |w: &Window| w.rt.state.viewer.ui.as_ref().is_some_and(|ui| ui.dialog.is_some());
    assert!(!asks(&w), "nothing is asked behind the lock");
    w.engine
        .unlock_with_phrase(Zeroizing::new(TEST_PHRASE.to_string()))
        .expect("the phrase unlocks");
    w.settle();
    assert!(
        w.rt.state.viewer.ui.as_ref().is_some_and(|ui| ui.dirty()),
        "the same account back: the edit is still there"
    );
    assert!(!asks(&w), "nothing is asked after the unlock");
    w.rt.update(|s, _| {
        host::dispatch(s, Event::Escape);
    });
    w.settle();
    assert!(asks(&w), "Back asks");
    assert_eq!(w.route_item().as_deref(), Some(NOTE), "the text stays under the question");
    w.rt.update(|s, _| s.viewer.ui.as_mut().expect("the edit").keep_editing());
    w.save();
    w.frames_until("the save was not stored", |w| !w.stored_saves().is_empty());
    assert_eq!(w.stored_saves(), [Some(3)]);
}

/// Review of #452 (P2-B): a press that reaches the edit while Beebeeb is locked (the lock landed, the screen not redrawn
/// yet: Ctrl+S in that gap) stores nothing and uses nothing up. After the Hello unlock, Save lands.
#[test]
fn a_press_while_locked_uses_nothing_up_and_save_lands_after_the_unlock() {
    let mut w = signed_in_editing("edit-locked-press");
    w.engine.lock_screen().expect("the screen locks");
    w.settle();
    w.save();
    w.settle();
    assert!(w.stored_saves().is_empty(), "nothing is stored while locked");
    w.unlock();
    w.save();
    w.frames_until("the save was not stored after the unlock", |w| {
        !w.stored_saves().is_empty()
    });
    assert_eq!(w.stored_saves(), [Some(3)], "from the version the edit began from");
}

// ---------------------------------------------------------------------------------------------------------------
// Fix-all 2, item 7b: a lock of the screen covers an open file; it does not close it
// ---------------------------------------------------------------------------------------------------------------

/// Run 1 and 2 of the real-app lane: the app locked itself after five minutes, closed the open document and read it from
/// the server again after the unlock. The lock screen is what the window shows (nothing of the file is drawn), the file
/// stays open under it, and the unlock shows the same file with no second read.
#[test]
fn a_lock_of_the_screen_covers_the_open_file_and_the_unlock_shows_the_same_file_without_reading_it_again() {
    use crate::engine_host::lock_log::take_lines;
    let mut w = window("screen-cover");
    sign_in(&w.engine, &w.first, TEST_PHRASE);
    w.settle();
    w.until_the_guide_is_on();
    w.open_row(NOTE_NAME);
    w.until_drawn(NOTE_WORDS);
    let reads = w.chunk_requests();
    assert!(reads >= 2, "the content came chunk by chunk from Beebeeb");
    let _ = take_lines();

    w.engine.lock_screen().expect("the screen locks");
    w.settle();
    let drawn = w.drawn();
    assert!(
        !drawn.contains(NOTE_WORDS) && !drawn.contains(NOTE_NAME),
        "the lock screen draws nothing of the file: {drawn}"
    );
    assert!(
        w.rt.state.viewer.ui.is_some(),
        "the file is still open under the lock screen"
    );
    assert_eq!(take_lines(), ["locked with an open document: kept"]);

    w.engine
        .unlock_screen_platform_verified(w.engine.session_turn())
        .expect("the screen opens");
    w.settle();
    w.until_the_guide_is_on();
    w.until_drawn(NOTE_WORDS);
    assert_eq!(w.route_item().as_deref(), Some(NOTE), "the route is on the file");
    assert_eq!(w.chunk_requests(), reads, "the file was not read from Beebeeb again");
    assert_eq!(take_lines(), ["unlocked: the open document is back as it was"]);
}

/// A text being typed: the lock asks no question about unsaved changes (it used to raise "You have unsaved changes"
/// over the file), the typed text is there after the unlock, the file is not read again, and Save stores from the
/// version the edit began from.
#[test]
fn a_lock_of_the_screen_asks_nothing_about_unsaved_changes_and_the_typed_text_is_there_after() {
    let mut w = signed_in_editing("edit-cover");
    let reads = w.chunk_requests();
    w.engine.lock_screen().expect("the screen locks");
    w.settle();
    let ui =
        w.rt.state
            .viewer
            .ui
            .as_ref()
            .expect("the edit is still open under the lock");
    assert!(ui.dialog.is_none(), "no question is asked while the screen is covered");
    assert!(ui.dirty());
    assert!(!w.drawn().contains(TYPED), "and nothing of the typed text is drawn");

    w.unlock();
    let ui = w.rt.state.viewer.ui.as_ref().expect("the edit is open");
    assert!(ui.dialog.is_none(), "nothing is asked after the unlock either");
    assert!(
        ui.editor
            .as_ref()
            .is_some_and(|editor| editor.edit.text.ends_with(TYPED)),
        "the typed text is there"
    );
    assert_eq!(w.chunk_requests(), reads, "the file was not read again");
    // The field is mounted again from the top: the keyboard goes back into it, where the person was typing.
    let focused = w.rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
    assert_eq!(
        focused.as_deref(),
        Some(crate::frames::viewers::EDITOR_KEY),
        "the keyboard is back in the typing field"
    );
    w.save();
    w.frames_until("the save was not stored", |w| !w.stored_saves().is_empty());
    assert_eq!(w.stored_saves(), [Some(3)], "from the version the edit began from");
}

/// What the lock does not hold: a closed vault (the key leaves memory) takes the file a screen lock was holding, as it
/// always took it, and nothing of it is drawn.
#[test]
fn a_closed_vault_after_a_lock_of_the_screen_takes_the_open_file_with_it() {
    let mut w = window("screen-then-vault");
    sign_in(&w.engine, &w.first, TEST_PHRASE);
    w.settle();
    w.until_the_guide_is_on();
    w.open_row(NOTE_NAME);
    w.until_drawn(NOTE_WORDS);
    w.engine.lock_screen().expect("the screen locks");
    w.settle();
    assert!(w.rt.state.viewer.ui.is_some(), "held under the screen lock");
    w.engine.lock();
    w.settle();
    w.assert_nothing_of_the_file("the vault closed under the screen lock");
}
