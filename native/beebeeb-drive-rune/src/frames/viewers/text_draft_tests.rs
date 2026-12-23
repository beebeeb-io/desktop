//! The draft of the text editor as the window has it: the band, Restore, Discard, and a quit while the app is locked.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::super::source::{FixtureViewerSource, KeptText, OpenError, OpenFile, SaveOutcome, ViewerSource, board};
use super::super::unsaved_guard::{Then, ask, holds};
use super::*;
use crate::shell::app::{Event, GateState};

#[derive(Default)]
struct Seen {
    calls: RefCell<Vec<String>>,
    safe: Cell<bool>,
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
