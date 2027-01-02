//! The draft of the text editor as the window has it: the band, Restore, Discard, and a quit while the app is locked.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::super::source::{FixtureViewerSource, KeptText, OpenError, OpenFile, SaveOutcome, ViewerSource, board};
use super::super::Dialog;
use super::super::unsaved_guard::{Then, ask, drop_for_good, holds};
use super::*;
use crate::shell::app::{Event, GateState};

#[derive(Default)]
struct Seen {
    calls: RefCell<Vec<String>>,
    safe: Cell<bool>,
    /// An Office document the engine counts as unsaved: an edit still on its way, and whether it counts at all.
    on_its_way: Cell<bool>,
    counts: Cell<bool>,
    /// An edit of a document is taken.
    takes_edits: Cell<bool>,
    /// The engine holds this file's editor across a lock of the screen.
    kept_over: Cell<bool>,
}

struct Drafts {
    inner: FixtureViewerSource,
    kept: Option<(&'static str, u32)>,
    seen: Rc<Seen>,
}

impl ViewerSource for Drafts {
    fn open(&mut self, id: &str) -> Result<OpenFile, OpenError> {
        self.inner.open(id)
    }
    fn poll(&mut self, id: &str) -> Option<Body> {
        self.inner.poll(id)
    }
    fn cancel(&mut self, _: &str) {}
    fn retry(&mut self, id: &str) -> Result<OpenFile, OpenError> {
        self.inner.retry(id)
    }
    fn save(&mut self, _: &str, text: &str, base: u32) -> SaveOutcome {
        self.seen.calls.borrow_mut().push(format!("save {text} from {base}"));
        SaveOutcome::Working
    }
    fn draft_begin(&mut self, _: &str, _: &str, _: &str, base: u32, restored: bool) {
        self.seen.calls.borrow_mut().push(format!("begin from {base}, restored: {restored}"));
    }
    fn draft_end(&mut self) {
        self.seen.calls.borrow_mut().push("end".into());
    }
    fn discard_unsaved(&mut self, _: &str, how: &str) {
        self.seen.calls.borrow_mut().push(format!("discard {how}"));
    }
    fn counts_unsaved(&mut self, _: &str, as_saved: bool) -> bool {
        if as_saved && !self.seen.on_its_way.get() {
            self.seen.counts.set(false);
        }
        self.seen.counts.get()
    }
    fn edit(&mut self, _: &str, op: beebeeb_office_protocol::office::EditOp) -> bool {
        self.seen.calls.borrow_mut().push(format!("edit {op:?}"));
        self.seen.on_its_way.set(self.seen.takes_edits.get());
        self.seen.counts.set(self.seen.takes_edits.get());
        self.seen.takes_edits.get()
    }
    fn draft_safe(&self, _: &str) -> bool {
        self.seen.safe.get()
    }
    fn kept_text(&self, _: &str, _: &str) -> Result<Option<KeptText>, ()> {
        Ok(self.kept.map(|(text, base)| KeptText {
            text: zeroize::Zeroizing::new(text.to_string()),
            base,
            at: "14:32".into(),
        }))
    }
    fn kept_across_lock(&self, _: &str) -> bool {
        self.seen.kept_over.get()
    }
}

fn source(kept: Option<(&'static str, u32)>) -> (Box<Drafts>, Rc<Seen>) {
    let seen = Rc::new(Seen::default());
    let inner = FixtureViewerSource::new();
    (Box::new(Drafts { inner, kept, seen: seen.clone() }), seen)
}

#[test]
fn a_kept_text_is_offered_and_restore_goes_on_from_its_own_version() {
    let (source, seen) = source(Some(("typed earlier", 2)));
    let mut ui = Ui::open(source, board::NOTES).expect("the note opens");
    assert!(!ui.draft_poll(false) && !ui.has_text_offer(), "a locked app asks nothing");
    assert!(ui.draft_poll(true) && ui.has_text_offer());
    ui.edit();
    assert!(ui.editor.is_none(), "the earlier text is answered first");
    assert_eq!(ui.toast.as_deref(), Some(ANSWER_FIRST));
    assert!(ui.restore_text());
    assert!(!ui.has_text_offer() && ui.dirty());
    ui.save();
    assert_eq!(*seen.calls.borrow(), ["begin from 2, restored: true", "save typed earlier from 2"]);
}

#[test]
fn a_dropped_edit_ends_its_draft() {
    let (source, seen) = source(None);
    let mut ui = Ui::open(source, board::NOTES).expect("the note opens");
    assert!(!ui.draft_poll(true));
    ui.edit();
    ui.editor.as_mut().expect("the editor").edit.text.push_str("typed");
    ui.discard();
    assert_eq!(seen.calls.borrow().last().map(String::as_str), Some("end"));
}

/// Locked: with the text sealed the quit goes on with no question; else it says to unlock, and drops nothing.
#[test]
fn a_quit_while_locked_goes_on_only_when_the_text_is_kept() {
    let mut state = crate::init();
    let (source, seen) = source(None);
    assert!(super::super::open_from(&mut state, source, board::NOTES));
    let ui = state.viewer.ui.as_mut().expect("the note is open");
    ui.edit();
    ui.editor.as_mut().expect("the editor").edit.text.push_str("typed");
    crate::shell::host::dispatch(&mut state, Event::Gate(GateState::Locked));
    assert!(ask(&mut state, Then::Quit), "not sealed: the question is up");
    assert!(state.viewer.leave.is_some() && holds(&state));
    seen.safe.set(true);
    assert!(!ask(&mut state, Then::Quit), "sealed: nothing is asked");
    assert!(state.viewer.leave.is_none());
    assert!(!seen.calls.borrow().iter().any(|call| call.starts_with("discard") || call == "end"));
}

/// No plan any more, the same account: the text stays in its editor with no question, a quit goes on once it is sealed,
/// and with a plan again the person is where they were.
#[test]
fn a_text_stays_in_its_editor_behind_the_no_plan_screen() {
    let mut state = crate::init();
    let (source, seen) = source(None);
    assert!(super::super::open_from(&mut state, source, board::NOTES));
    let ui = state.viewer.ui.as_mut().expect("the note is open");
    ui.edit();
    ui.editor.as_mut().expect("the editor").edit.text.push_str("typed");
    crate::shell::host::dispatch(&mut state, Event::Gate(GateState::NoPlan));
    super::super::sync(&mut state);
    let ui = state.viewer.ui.as_ref().expect("the editor stays");
    assert!(ui.dirty() && ui.dialog.is_none(), "nothing is asked behind that screen");
    assert!(ask(&mut state, Then::Quit), "not sealed: the question is up");
    state.viewer.leave = None;
    seen.safe.set(true);
    assert!(!ask(&mut state, Then::Quit), "sealed: nothing is asked");
    assert!(ask(&mut state, Then::GateSignOut), "a sign-out drops the draft: it asks");
    state.viewer.leave = None;
    crate::shell::host::dispatch(&mut state, Event::Gate(GateState::Ready));
    super::super::sync(&mut state);
    let ui = state.viewer.ui.as_ref().expect("the editor is back");
    assert!(ui.dirty() && ui.dialog.is_none());
    assert!(!seen.calls.borrow().iter().any(|call| call.starts_with("discard") || call == "end"));
}

/// An Office document the engine counts and the window does not: the no-plan screen's sign-out goes on when the document
/// is the saved one, waits while an edit is on its way, and asks when the editor stopped.
#[test]
fn the_no_plan_sign_out_goes_on_with_a_document_that_only_seemed_changed() {
    use super::super::unsaved_guard::poll;
    use crate::frames::office::edit::EditUi;
    use beebeeb_office_protocol::office::EditKind;
    let mut state = crate::init();
    let (source, seen) = source(None);
    assert!(super::super::open_from(&mut state, source, board::NOTES));
    state.viewer.ui.as_mut().expect("the file is open").office.edit = Some(EditUi::new(EditKind::Xlsx));
    seen.counts.set(true);
    assert!(!ask(&mut state, Then::GateSignOut), "the saved document: nothing is asked");
    assert!(!seen.counts.get(), "and the engine does not count it any more");

    seen.counts.set(true);
    seen.on_its_way.set(true);
    assert!(ask(&mut state, Then::GateSignOut), "an edit on its way may be typing");
    let mut tx = rune::Tx::default();
    assert!(!poll(&mut state, &mut tx) && state.viewer.leave.is_some(), "it waits for the answer");
    seen.on_its_way.set(false);
    assert!(poll(&mut state, &mut tx) && state.viewer.leave.is_none(), "nothing changed: it goes on by itself");

    seen.counts.set(true);
    let editor = state.viewer.ui.as_mut().and_then(|ui| ui.office.edit.as_mut());
    editor.expect("the editor").stopped = true;
    assert!(ask(&mut state, Then::GateSignOut), "what was typed last is not known");
    assert!(poll(&mut state, &mut tx), "the question says the editor stopped");
    crate::shell::host::dispatch(&mut state, Event::Gate(GateState::NoPlan));
    super::super::sync(&mut state);
    assert!(state.viewer.ui.is_some(), "it stays open under the question");
    assert!(!poll(&mut state, &mut tx));
    assert!(state.viewer.leave.as_ref().is_some_and(|leave| leave.stopped.is_some()), "it waits for the person");
}

/// Words in a cell nobody pressed Enter on: the no-plan screen makes them the cell's. Words the editor did not take are
/// asked about at the sign-out.
#[test]
fn words_typed_in_a_cell_are_kept_behind_the_no_plan_screen() {
    use crate::frames::office::edit::{EditUi, sheet};
    use beebeeb_office_protocol::office::EditKind;
    for taken in [true, false] {
        let mut state = crate::init();
        let (source, seen) = source(None);
        assert!(super::super::open_from(&mut state, source, board::SHEET));
        state.viewer.ui.as_mut().expect("the workbook is open").office.edit = Some(EditUi::new(EditKind::Xlsx));
        let mut tx = rune::Tx::default();
        assert!(sheet::begin(&mut state, &mut tx, sheet::Begin::Typed("Total 1200".into())));
        seen.takes_edits.set(taken);
        crate::shell::host::dispatch(&mut state, Event::Gate(GateState::NoPlan));
        super::super::keep_without_plan(&mut state);
        assert!(seen.calls.borrow().iter().any(|call| call.contains("SetCell")), "sent as Enter sends it");
        assert_eq!(sheet::editing(&state).is_none(), taken);
        assert!(ask(&mut state, Then::GateSignOut), "taken: {taken}");
    }
}

/// An open workbook with words typed in a cell, and an editor that takes edits.
fn typed_in_a_cell() -> (crate::State, Rc<Seen>, rune::Tx) {
    use crate::frames::office::edit::{EditUi, sheet};
    use beebeeb_office_protocol::office::EditKind;
    let mut state = crate::init();
    let (source, seen) = source(None);
    assert!(super::super::open_from(&mut state, source, board::SHEET));
    state.viewer.ui.as_mut().expect("the workbook is open").office.edit = Some(EditUi::new(EditKind::Xlsx));
    let mut tx = rune::Tx::default();
    assert!(sheet::begin(&mut state, &mut tx, sheet::Begin::Typed("Total 1200".into())));
    seen.takes_edits.set(true);
    (state, seen, tx)
}

/// A shutdown asks nothing: the quit hook makes the words in an open cell the cell's before it seals the draft.
#[test]
fn words_typed_in_a_cell_are_in_the_draft_at_a_quit() {
    let (mut state, seen, mut tx) = typed_in_a_cell();
    crate::shell::host::on_quit(&mut state, &mut tx);
    assert!(seen.calls.borrow().iter().any(|call| call.contains("SetCell")), "sent as Enter sends it");
    assert!(crate::frames::office::edit::sheet::editing(&state).is_none(), "no cell is open");
}

/// Discard at the quit's question drops the words in an open cell too: the quit hook sends nothing after it.
#[test]
fn words_dropped_at_the_quit_question_stay_dropped() {
    let (mut state, seen, mut tx) = typed_in_a_cell();
    drop_for_good(&mut state, "quit prompt");
    crate::shell::host::on_quit(&mut state, &mut tx);
    assert!(seen.calls.borrow().iter().any(|call| call == "discard quit prompt"));
    assert!(!seen.calls.borrow().iter().any(|call| call.contains("SetCell")), "nothing is sent after it");
}

/// A draft of this very window, typed before a lock on the version on screen: the editor comes back on it by itself, with
/// no band and no question, and a save goes from its version. The title says it is not saved, as before the lock.
#[test]
fn a_draft_of_this_window_is_put_back_by_itself() {
    let (source, seen) = source(Some(("typed before the lock", 3)));
    let mut ui = Ui::open(source, board::NOTES).expect("the note opens");
    ui.own_draft = Some(3);
    assert!(ui.draft_poll(true));
    assert!(!ui.has_text_offer() && !ui.set_aside, "no question, no band");
    assert!(ui.dirty(), "the title says it is not saved, as before the lock");
    let editor = ui.editor.as_ref().expect("the editor is back");
    assert!(editor.from.is_none(), "typed on the version on screen");
    assert!(ui.toast.is_none(), "nothing is said about it");
    assert_eq!(ui.focus, Some(EDITOR_KEY));
    assert_eq!(*seen.calls.borrow(), ["begin from 3, restored: true"]);
    ui.save();
    assert_eq!(
        seen.calls.borrow().last().map(String::as_str),
        Some("save typed before the lock from 3")
    );
}

/// A draft of this window typed on another version than the one on screen: the band asks, as for any draft.
#[test]
fn a_draft_of_this_window_on_another_version_asks() {
    let (source, _) = source(Some(("typed earlier", 2)));
    let mut ui = Ui::open(source, board::NOTES).expect("the note opens");
    ui.own_draft = Some(2);
    assert!(ui.draft_poll(true));
    assert!(ui.has_text_offer() && ui.editor.is_none() && !ui.dirty(), "the question first");
}

/// A draft of an earlier run of the app keeps its question, even on the version on screen.
#[test]
fn a_draft_of_an_earlier_run_keeps_its_question() {
    let (source, _) = source(Some(("typed earlier", 3)));
    let mut ui = Ui::open(source, board::NOTES).expect("the note opens");
    assert!(ui.draft_poll(true));
    assert!(ui.has_text_offer() && ui.editor.is_none() && !ui.dirty(), "the question first");
    ui.edit();
    assert_eq!(ui.toast.as_deref(), Some(ANSWER_FIRST));
}

/// A lock holds the editor in the window and keeps the version its draft was typed on; a sign-out drops both the draft's
/// mark and the place.
#[test]
fn a_lock_marks_this_windows_draft_and_a_sign_out_drops_it() {
    let mut state = crate::init();
    let (source, seen) = source(None);
    seen.kept_over.set(true);
    assert!(super::super::open_from(&mut state, source, board::NOTES));
    let ui = state.viewer.ui.as_mut().expect("the note is open");
    ui.edit();
    ui.editor.as_mut().expect("the editor").edit.text.push_str("typed");
    crate::shell::host::dispatch(&mut state, Event::Gate(GateState::Locked));
    super::super::lock_covers(&mut state);
    assert_eq!(
        state.viewer.own_text_draft,
        Some((board::NOTES.to_string(), 3)),
        "a draft of this window, on version 3"
    );
    super::super::end_session(&mut state, true);
    assert!(state.viewer.own_text_draft.is_none(), "it goes with the account");
    assert!(state.viewer.place.is_none(), "and so does the place");
}

/// A note open in its editor with a typed word, over a source that does not hold it across a lock.
fn typed_in_a_note() -> (crate::State, Rc<Seen>) {
    let mut state = crate::init();
    let (source, seen) = source(None);
    assert!(super::super::open_from(&mut state, source, board::NOTES));
    let ui = state.viewer.ui.as_mut().expect("the note is open");
    ui.edit();
    ui.editor.as_mut().expect("the editor").edit.text.push_str("typed");
    (state, seen)
}

/// The lock as the shell's polls see it, a few of them, and the unlock.
fn lock_and_unlock(state: &mut crate::State) {
    crate::shell::host::dispatch(state, Event::Gate(GateState::Locked));
    super::super::sync(state);
    super::super::lock_covers(state);
    for _ in 0..3 {
        super::super::sync(state);
    }
    crate::shell::host::dispatch(state, Event::Gate(GateState::Ready));
    super::super::sync(state);
}

/// A lock and an unlock ask nothing: the words and the line are there. Back asks, and the file stays under it.
#[test]
fn a_text_with_changes_comes_back_after_a_lock_without_a_question() {
    let (mut state, seen) = typed_in_a_note();
    super::super::place::set_editor_scroll_for_test(7);
    lock_and_unlock(&mut state);
    let ui = state.viewer.ui.as_ref().expect("the editor is back");
    assert!(ui.dialog.is_none(), "nothing is asked");
    assert!(ui.editor.as_ref().is_some_and(|editor| editor.edit.text.ends_with("typed")));
    assert_eq!(ui.text_top, Some(7), "the line that was at the top");
    assert!(ui.caret_to_show);
    assert!(!seen.calls.borrow().iter().any(|call| call.starts_with("discard") || call == "end"));

    crate::shell::host::dispatch(&mut state, Event::Escape);
    super::super::sync(&mut state);
    let ui = state.viewer.ui.as_ref().expect("the file stays under the question");
    assert!(matches!(ui.dialog, Some(Dialog::Unsaved)), "Back asks");
    assert_eq!(super::super::route_item(&state).as_deref(), Some(board::NOTES));
}

/// The text's content went with the lock before the shell saw its edge: the line at the top is the one kept with it.
#[test]
fn a_text_whose_content_went_at_the_lock_keeps_its_line() {
    use super::super::place::{Place, set_editor_scroll_for_test};
    let (mut state, _) = typed_in_a_note();
    let ui = state.viewer.ui.as_mut().expect("the note is open");
    ui.file.body = Body::Stopped(super::super::source::Stopped::SessionChanged);
    ui.place = Some(Place::Text { editing: true, caret_line: 9, caret_column: 0, first_line: 5 });
    set_editor_scroll_for_test(0);
    lock_and_unlock(&mut state);
    let ui = state.viewer.ui.as_ref().expect("the editor is back");
    assert!(ui.dirty() && ui.dialog.is_none());
    assert_eq!(ui.text_top, Some(5));
}

/// A question that was open at the lock is open after it.
#[test]
fn a_question_open_before_a_lock_is_open_after_it() {
    let (mut state, _) = typed_in_a_note();
    assert!(state.viewer.ui.as_mut().is_some_and(|ui| ui.hold_for_changes()));
    lock_and_unlock(&mut state);
    let ui = state.viewer.ui.as_ref().expect("the editor is back");
    assert!(ui.dirty() && matches!(ui.dialog, Some(Dialog::Unsaved)));
}

/// Another account after the lock sees nothing of the text.
#[test]
fn another_account_after_a_lock_sees_nothing_of_the_text() {
    let (mut state, _) = typed_in_a_note();
    crate::shell::host::dispatch(&mut state, Event::Gate(GateState::Locked));
    super::super::sync(&mut state);
    super::super::lock_covers(&mut state);
    super::super::end_session(&mut state, true);
    assert!(state.viewer.ui.is_none() && state.viewer.own_text_draft.is_none() && state.viewer.place.is_none());
}
