//! The one unsaved-changes question for every path that ends an open editor: the sign-outs (Security's, all
//! apps, the no-plan gate's), the update's press, and the quit (the b's menu, a close with no b, the sync-off dialog's
//! Quit, an installer's `quit-for-update`, a started update).
//! Save (then goes on), Discard and continue (the only way the edits are dropped), Cancel (Enter presses Save).
//! An update still has to download when it is answered: its Discard is kept as a [`Consent`], and the edits go only
//! when the app quits for the update ([`holds_restart`]).
//!
//! Locked, nothing can be saved and nobody may drop the edits: a quit goes on when the lock sealed them as a draft
//! (offered when the file opens again), and else says to unlock first. Behind the no-plan screen a quit goes on the same
//! way, and else asks. An editor that stopped under the question is
//! said, and the person still chooses.
//!
//! The sign-out of this app is asked by the engine (it refuses with `UnsavedEdits`) and drawn by Security's
//! confirm; both use [`question`] and [`save_open_editor`], so the words, the buttons and the Save are one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use rune::{Cx, El, Tx};
use zeroize::Zeroizing;

use super::Ui;
use crate::State;
use crate::engine_host::office_host;
use crate::frames::office::edit::sheet;
use crate::theme::tokens::{self, Theme};
use crate::ui::banner;
use crate::ui::account_set::{self as set, Look, Size};
use crate::ui::skin;

/// What goes on once the question is answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Then {
    /// The app quits.
    Quit,
    /// The no-plan screen's sign-out.
    GateSignOut,
    /// "Restart to update" was pressed: the update goes on.
    Update,
    /// A Mac: the update is checked and waits for the app to quit. It waits only so long (`Leave::until`).
    FinishUpdate,
}

impl Then {
    fn title(self) -> &'static str {
        match self {
            Then::Quit => "Quit",
            Then::GateSignOut => "Sign out",
            Then::Update | Then::FinishUpdate => "Update",
        }
    }
    fn discard(self) -> &'static str {
        match self {
            Then::Quit => "Discard and quit",
            Then::GateSignOut => "Discard and sign out",
            Then::Update | Then::FinishUpdate => "Discard and continue",
        }
    }
    fn nothing_done(self) -> &'static str {
        match self {
            Then::Quit => "Nothing was closed.",
            Then::GateSignOut => "Nothing was signed out.",
            Then::Update | Then::FinishUpdate => "Nothing was installed.",
        }
    }
}

/// The question that is up over the window.
#[derive(Clone, Debug)]
pub(crate) struct Leave {
    pub then: Then,
    pub name: String,
    /// Save was pressed: waiting for the editor's save.
    pub saving: bool,
    /// The save did not land.
    pub refused: bool,
    /// The question goes by itself then, and nothing is dropped: an answer after it would quit for an update that is
    /// no longer waiting.
    pub until: Option<Instant>,
    /// The editor stopped while the question was up: nothing can be saved any more. Until when this PC kept its
    /// changes ("14:32"), when it did.
    pub stopped: Option<Option<String>>,
    /// An update: until when it waits for the upload of the save it asked for.
    pub landing: Option<Instant>,
}

/// How long an update waits for that upload; after it the update goes on, and its row says what is still uploading.
const LANDS_WITHIN: Duration = Duration::from_secs(60);

/// "Discard and continue" on an update, or its Update after the editor stopped: exactly what was unsaved at the answer
/// may go when the app quits for the update. Kept with the open document (`Ui::consent`), so it ends when that closes; a
/// save asked after it ends it too.
pub(crate) enum Consent {
    Text(Zeroizing<String>),
    Office {
        /// The edits sent to any office editor so far.
        sent: u64,
        content: u64,
        restored: Option<String>,
        /// The words being typed in a cell.
        typed: Option<u64>,
        /// No other office document held unsaved edits.
        alone: bool,
    },
}

impl Consent {
    pub(super) fn of(ui: &Ui) -> Option<Self> {
        if ui.dirty() {
            return ui.editor.as_ref().map(|e| Consent::Text(Zeroizing::new(e.edit.text.clone())));
        }
        let typed = sheet::typed_mark(ui);
        ui.office.edit.as_ref().filter(|e| e.holds_changes() || typed.is_some()).map(|e| Consent::Office {
            sent: office_host::edits_sent(),
            content: e.content,
            restored: e.restored.clone(),
            typed,
            alone: office_host::unsaved_count() <= 1,
        })
    }

    /// The open document is still as it was at the answer.
    fn covers(&self, ui: &Ui) -> bool {
        match self {
            Consent::Text(text) => ui.editor.as_ref().is_some_and(|e| e.edit.text == **text),
            Consent::Office {
                sent,
                content,
                restored,
                typed,
                ..
            } => {
                *sent == office_host::edits_sent()
                    && sheet::typed_mark(ui) == *typed
                    && ui.office.edit.as_ref().is_some_and(|e| e.content == *content && e.restored == *restored)
            }
        }
    }
}

/// All that is unsaved may go for the update. A save on its way is the person's later word: then it may not.
fn consented(s: &State) -> bool {
    !saving(s)
        && s.viewer
            .ui
            .as_ref()
            .is_some_and(|ui| ui.consent.as_ref().is_some_and(|consent| consent.covers(ui)))
}

/// The answer no longer counts: its press ended, or another one begins.
pub(crate) fn end_consent(s: &mut State) {
    if s.viewer.ui.as_mut().is_some_and(|ui| ui.consent.take().is_some()) {
        publish(s);
    }
}

/// What the answer to a question does (the buttons' presses).
pub(crate) type Press = fn(&mut State, &mut Tx);

/// The open document holds changes no save has landed, or words are being typed in a cell of it.
pub(crate) fn holds(s: &State) -> bool {
    unsaved(s) || typing(s)
}

/// Words are being typed in a cell of the open document: the editor does not have them yet, and no draft does.
fn typing(s: &State) -> bool {
    let ui = s.viewer.ui.as_ref();
    ui.is_some_and(|ui| ui.office.edit.as_ref().is_some_and(|e| !e.stopped) && sheet::holds_typed(ui))
}

/// The open document's editor holds changes no save has landed, or words of a cell that are still on their way.
fn unsaved(s: &State) -> bool {
    s.viewer.ui.as_ref().is_some_and(|ui| {
        ui.dirty()
            || ui
                .office
                .edit
                .as_ref()
                // A lock or a sign-out closed the document: its unsaved work was sealed, and nothing of it is open.
                .is_some_and(|e| !e.stopped && e.holds_changes() && !matches!(ui.file.body, super::Body::Stopped(_)))
    })
}

/// What [`holds`] last said on the window's thread, for what asks outside it (a Mac's quit, an account switch).
static HELD: AtomicBool = AtomicBool::new(false);

/// The same for the update's gate on its worker, without what may go for the update.
static FOR_UPDATE: Mutex<ForUpdate> = Mutex::new(ForUpdate {
    unsaved: false,
    office: None,
});

#[derive(Clone, Copy)]
struct ForUpdate {
    unsaved: bool,
    /// The open office document may go, as it was after this many edits.
    office: Option<u64>,
}

pub(crate) fn publish(s: &State) {
    let holds = holds(s);
    HELD.store(holds, Ordering::Relaxed);
    let consented = consented(s);
    let office = match s.viewer.ui.as_ref().and_then(|ui| ui.consent.as_ref()) {
        Some(Consent::Office { sent, alone: true, .. }) if consented => Some(*sent),
        _ => None,
    };
    *FOR_UPDATE.lock().unwrap_or_else(PoisonError::into_inner) = ForUpdate {
        unsaved: holds && !consented,
        office,
    };
}

/// An update now would lose edits nobody agreed to drop. Asked on the updater's worker: a key the window has not told
/// of yet is seen when the app is about to quit ([`holds_restart`]).
#[cfg_attr(any(test, not(any(windows, target_os = "macos"))), allow(dead_code))] // the gate is the real app's
pub(crate) fn update_loses_edits() -> bool {
    let told = *FOR_UPDATE.lock().unwrap_or_else(PoisonError::into_inner);
    told.unsaved
        || match told.office {
            Some(sent) => office_host::edits_sent() != sent,
            None => office_host::unsaved_count() > 0,
        }
}

#[cfg_attr(any(test, not(any(windows, target_os = "macos"))), allow(dead_code))] // the gate is the real app's
pub(crate) fn window_holds() -> bool {
    HELD.load(Ordering::Relaxed)
}

/// The open document's name for the question.
pub(crate) fn name(s: &State) -> String {
    s.viewer
        .ui
        .as_ref()
        .map(|ui| ui.file.name.clone())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "an open document".to_string())
}

/// The editor's own save. `true`: a save is under way (an office editor answers later) or landed (the text editor
/// answers at once); `false`: nothing was asked.
pub(crate) fn save_open_editor(s: &mut State) -> bool {
    s.viewer.ui.as_mut().is_some_and(|ui| {
        if ui.dirty() {
            ui.save();
            true
        } else {
            // Only the newer-version question stops a save. Whatever else sits over the document (the command search,
            // About, Back's own question) goes, or nothing would be sent.
            if !matches!(ui.office.over, Some(super::office_over::Over::Conflict(_))) {
                ui.office.over = None;
            }
            ui.office_save();
            ui.office.edit.is_some()
        }
    })
}

/// A save of the open editor is on its way.
fn saving(s: &State) -> bool {
    s.viewer.ui.as_ref().is_some_and(|ui| {
        // The text's own save: another change of the file under way (Available offline) is not it.
        (ui.editor.as_ref().is_some_and(|e| e.sent.is_some()) && ui.source.saving())
            || ui.office.edit.as_ref().is_some_and(|e| e.saving || e.save_waits())
    })
}

/// While Save waits for the editor. `Some(true)`: it landed, go on; `Some(false)`: it did not; `None`: still going.
pub(crate) fn save_state(s: &State) -> Option<bool> {
    if saving(s) {
        return None;
    }
    Some(!holds(s))
}

/// The app is locked, or the away lock covers it.
fn locked(s: &State) -> bool {
    s.shell.app.gate() == crate::shell::app::GateState::Locked || crate::shell::registry::covered(s)
}

/// Every unsaved change is sealed on this PC as it is now: a quit loses nothing.
fn kept_as_draft(s: &State) -> bool {
    !unsaved(s) || s.viewer.ui.as_ref().is_some_and(super::Ui::draft_safe)
}

/// The Office editor stopped with changes no save has landed.
fn stopped(s: &State) -> bool {
    let edit = s.viewer.ui.as_ref().and_then(|ui| ui.office.edit.as_ref());
    edit.is_some_and(|edit| edit.stopped && edit.unsaved())
}

/// The engine would refuse the no-plan screen's sign-out for the open Office document, though [`holds`] says nothing: an
/// edit is not answered yet, or the editor stopped. Words still in a cell's editor are asked about too. A document that is
/// the saved one again counts no more after this.
fn refused_for_the_editor(s: &mut State) -> bool {
    if crate::frames::office::edit::sheet::editing(s).is_some() {
        return true;
    }
    s.viewer.ui.as_mut().is_some_and(|ui| {
        let Some(edit) = ui.office.edit.as_ref() else {
            return false;
        };
        let as_saved = !edit.stopped && !edit.saving && !edit.restore_asked && !edit.unsaved();
        ui.source.counts_unsaved(&ui.file.id, as_saved)
    })
}

/// What a question that has nothing to save says, and whether the ending may go on from it.
fn no_save_words(s: &State, leave: &Leave) -> Option<(String, bool)> {
    let device = beebeeb_engine::device_word!();
    if leave.then == Then::Quit && locked(s) && !leave.saving {
        return Some(if kept_as_draft(s) && !typing(s) {
            (format!("Your unsaved changes are kept on {device}. Open the file again to restore them."), true)
        } else {
            ("Unlock Beebeeb to save your changes. Nothing was closed.".to_string(), false)
        });
    }
    Some(match (leave.stopped.as_ref()?, leave.then) {
        // A sign-out deletes what this PC kept.
        (Some(at), Then::Quit | Then::Update | Then::FinishUpdate) => {
            let kept = format!("Your changes up to {at} are kept on {device}. Open the file again to restore them.");
            (format!("The editor stopped. {kept}"), true)
        }
        _ => ("The editor stopped, and your last changes were not saved.".to_string(), true),
    })
}

/// The question with nothing to save: `go` (Quit, Sign out, Update) when the ending may go on, and Cancel.
fn no_save_question(title: &str, words: &str, go: bool, t: &Theme) -> El {
    // The keys are [`question`]'s: Enter on a focused button presses that button.
    let cancel_b =
        banner::pressable(set::button("btn-3", "Cancel", None, Look::Plain, Size::Medium, false, t), on_cancel);
    let go_b = banner::pressable(set::button("btn-1", title, None, Look::Primary, Size::Medium, false, t), on_go);
    let card = if skin::current() == skin::Skin::Mac {
        // The keyboard arrives on the main button here too, though Cancel comes first.
        let go_b = go_b.autofocus();
        let buttons = if go { vec![cancel_b, go_b] } else { vec![cancel_b] };
        set::sheet_enter(title, 440.0, title, words, buttons, go.then_some(1), t)
    } else {
        let foot = if go { vec![(go_b, false), (cancel_b, true)] } else { vec![(cancel_b, true)] };
        set::dialog_enter(title, 440.0, title, words, Vec::new(), foot, go.then_some(0), t)
    };
    card.modal_tx(false, move |s: &mut State, tx: &mut Tx| on_cancel(s, tx))
}

/// The ending goes on from [`no_save_question`]: asked again here, what a lock kept may not hold any more.
fn on_go(s: &mut State, tx: &mut Tx) {
    let Some(leave) = s.viewer.leave.clone() else { return };
    if no_save_words(s, &leave).is_some_and(|(_, go)| go) {
        // The updater's gate counts the stopped document too. What this PC kept of it stays: the question said so.
        if leave.then == Then::Update
            && let Some(ui) = s.viewer.ui.as_mut()
        {
            ui.consent = Consent::of(ui);
        }
        proceed(s, tx, leave.then, true);
    }
}

/// The question: "You have unsaved changes in <name>." with Save, `discard` and Cancel.
#[allow(clippy::too_many_arguments)]
pub(crate) fn question(
    title: &str,
    words: &str,
    saving: bool,
    discard: &str,
    on_save: Press,
    on_discard: Press,
    on_cancel: Press,
    t: &Theme,
) -> El {
    let mut save_b = set::button("btn-1", "Save", None, Look::Primary, Size::Medium, saving, t);
    let mut discard_b = set::button("btn-2", discard, None, Look::Danger, Size::Medium, saving, t)
        .label(format!("{discard}, destructive"));
    // Cancel stays on while a save runs: it ends the question, not the save, so a save that never answers cannot hold
    // the app open.
    // Enter on a focused button presses THAT button: the question stands over windows without web focus too. Save
    // is one as well: on a Mac, Tab reaches only the buttons that hear their own keys.
    let cancel_b =
        banner::pressable(set::button("btn-3", "Cancel", None, Look::Plain, Size::Medium, false, t), on_cancel);
    if !saving {
        save_b = banner::pressable(save_b, on_save);
        discard_b = banner::pressable(discard_b, on_discard);
    }
    // From anywhere else Enter presses Save, in both orders.
    let card = if skin::current() == skin::Skin::Mac {
        // Cancel comes first in a sheet: the keyboard arrives on Save all the same.
        let save_b = if saving { save_b } else { save_b.autofocus() };
        set::sheet_enter(title, 440.0, title, words, vec![cancel_b, discard_b, save_b], Some(2), t)
    } else {
        let foot = vec![(save_b, false), (discard_b, false), (cancel_b, true)];
        set::dialog_enter(title, 440.0, title, words, Vec::new(), foot, Some(0), t)
    };
    card.modal_tx(false, move |s: &mut State, tx: &mut Tx| on_cancel(s, tx))
}

/// What the question says.
pub(crate) fn words(name: &str, saving: bool) -> String {
    if saving {
        format!("Saving {name}. Nothing is closed until it is saved.")
    } else {
        format!("You have unsaved changes in {name}.")
    }
}

/// An end of the editor was asked for. `true`: there are unsaved changes, so the question is up over the window and
/// the caller stops; `false`: nothing is unsaved, the caller goes on.
pub(crate) fn ask(s: &mut State, then: Then) -> bool {
    // The updater counts the document of an editor that stopped, so its Update asks about that one too.
    let update_over_stopped = then == Then::Update && !holds(s) && stopped(s);
    if !holds(s) && !update_over_stopped && !(then == Then::GateSignOut && (stopped(s) || refused_for_the_editor(s))) {
        return false;
    }
    if then == Then::Quit && (locked(s) || super::covered_without_plan(s)) {
        // The lock (and the no-plan screen) seals in the background: a quit right after it waits for that, for a moment.
        use crate::engine_host::viewer::viewer_office::text_draft;
        text_draft::wait_for_lock_seals();
        if !kept_as_draft(s) {
            // The window can be covered before the engine is locked, and a disk that was full may have room again.
            text_draft::seal_for_quit();
        }
        // Words in a cell that the editor did not take are in no draft.
        if kept_as_draft(s) && !typing(s) {
            s.viewer.leave = None;
            return false;
        }
    }
    if let Some(ui) = s.viewer.ui.as_mut() {
        ui.note_refusal_seen();
    }
    // A quit takes another question's place: its answer must quit, not start an update or sign out.
    if s.viewer.leave.as_ref().is_none_or(|l| {
        matches!(l.then, Then::Update | Then::FinishUpdate) || (then == Then::Quit && l.then != Then::Quit)
    }) {
        s.viewer.leave = Some(Leave {
            then,
            name: name(s),
            // A save already on its way is followed to its end, and then this goes on.
            saving: saving(s),
            refused: false,
            until: None,
            stopped: None,
            landing: None,
        });
    }
    if update_over_stopped {
        say_stopped(s);
    }
    // An open dialog would be drawn over the question.
    if s.shell.app.dialog().is_some() {
        crate::shell::host::dispatch(s, crate::shell::app::Event::Escape);
    }
    s.shell.open_main();
    true
}

/// The update is checked and waits for the app to quit. `false`: it quits now; what may go for the update is dropped
/// for good, but what this PC kept of an editor that stopped stays. `true`: something else is unsaved, and that is
/// asked, on a Mac until `by`.
pub(crate) fn holds_restart(s: &mut State, by: Option<Instant>) -> bool {
    // A question that is already up is newer than the consent.
    if s.viewer.leave.is_none() && consented(s) {
        if !stopped(s) {
            drop_for_good(s, "update prompt");
        }
        return false;
    }
    let then = if by.is_some() { Then::FinishUpdate } else { Then::Quit };
    if !ask(s, then) {
        return false;
    }
    if let Some(leave) = s.viewer.leave.as_mut().filter(|leave| leave.then == Then::FinishUpdate) {
        leave.until = by;
    }
    true
}

/// The question's time is over: it goes, and nothing else happens.
fn end_late(s: &mut State) -> bool {
    let late = s
        .viewer
        .leave
        .as_ref()
        .and_then(|leave| leave.until)
        .is_some_and(|until| Instant::now() >= until);
    if late {
        s.viewer.leave = None;
    }
    late
}

/// The ending goes on (Save landed, or Discard).
fn proceed(s: &mut State, tx: &mut Tx, then: Then, discard: bool) {
    s.viewer.leave = None;
    match then {
        Then::Quit => {
            // A quit the Mac waits for is answered; any other is asked here.
            if !crate::shell::macos_quit::answer(true) {
                tx.quit();
            }
        }
        Then::FinishUpdate => tx.quit(),
        Then::GateSignOut => crate::frames::signin::before_files::sign_out_now(s, discard),
        Then::Update => {
            // The gate on the updater's worker reads this at once: not what the last poll saw.
            publish(s);
            s.settings.press_update(crate::frames::settings::source::Press::Restart);
        }
    }
}

fn on_save(s: &mut State, _tx: &mut Tx) {
    if end_late(s) {
        return;
    }
    let asked = save_open_editor(s);
    if let Some(leave) = s.viewer.leave.as_mut() {
        if asked {
            leave.saving = true;
            leave.refused = false;
        } else {
            leave.refused = true;
        }
    }
}

/// What the person drops is dropped for good. The quit's own flush (`shell::host::on_quit`) seals every open editor's
/// unsaved work as a draft: it would put back, after this answer, the very draft that was discarded, and the next start
/// would offer it. The draft goes first and the editor's draft door is shut (mac-268). `how`: the log's word for it.
pub(super) fn drop_for_good(s: &mut State, how: &str) {
    // Words still in a cell go too: the quit that follows would keep them.
    sheet::reset(s);
    if let Some(ui) = s.viewer.ui.as_mut() {
        ui.office_discard_draft(how);
        ui.text_discard_draft(how);
        ui.discard_refused();
    }
    // Before the session or the process ends.
    crate::engine_host::viewer::viewer_office::wait_for_dropped_saves();
}

fn on_discard(s: &mut State, tx: &mut Tx) {
    if end_late(s) {
        return;
    }
    let Some(then) = s.viewer.leave.as_ref().map(|l| l.then) else {
        return;
    };
    match then {
        // The update may still fail: nothing goes before the app quits for it.
        Then::Update => {
            if let Some(ui) = s.viewer.ui.as_mut() {
                ui.consent = Consent::of(ui);
            }
        }
        Then::Quit => drop_for_good(s, "quit prompt"),
        Then::GateSignOut => drop_for_good(s, "sign-out prompt"),
        Then::FinishUpdate => drop_for_good(s, "update prompt"),
    }
    proceed(s, tx, then, true);
}

fn on_cancel(s: &mut State, _tx: &mut Tx) {
    s.viewer.leave = None;
    end_consent(s);
    crate::shell::macos_quit::answer(false);
}

/// Where the keyboard goes as the question closes, when what opened it (the b's menu row, the tray, a sign-out
/// button behind a gate) is gone with it: the text editor's field, else the office document's surface. An opener
/// that stays gets focus back from the modal itself.
pub(crate) fn back_key(s: &State) -> &'static str {
    match s.viewer.ui.as_ref() {
        Some(ui) if ui.editor.is_some() => super::EDITOR_KEY,
        Some(ui) => super::office_over::doc_key(&ui.file.name),
        None => super::EDITOR_KEY,
    }
}

/// The window with the question over it, while it is up; else `behind` as it is.
pub(crate) fn over(s: &State, cx: &mut Cx<State>, behind: El) -> El {
    let Some(leave) = s.viewer.leave.as_ref() else {
        return behind;
    };
    let t = tokens::theme(crate::theme::dark(cx));
    let words = if no_save_words(s, leave).is_some() {
        String::new()
    } else if leave.refused {
        format!("The changes were not saved. {}", leave.then.nothing_done())
    } else {
        // A locked app names no file.
        words(if locked(s) { "an open document" } else { &leave.name }, leave.saving)
    };
    let card = match no_save_words(s, leave) {
        Some((words, go)) => no_save_question(leave.then.title(), &words, go, &t),
        None => question(
            leave.then.title(),
            &words,
            leave.saving,
            leave.then.discard(),
            on_save,
            on_discard,
            on_cancel,
            &t,
        ),
    }
    .focus_return(back_key(s));
    // A Mac's sheet hangs under the 32 pt title bar.
    let top = if skin::current() == skin::Skin::Mac { 32.0 } else { 0.0 };
    rune::el()
        .key("window-with-unsaved")
        .w_full()
        .h_full()
        .child(behind)
        .child(rune::el().key("dialog-unsaved").pin(Some(0.0), Some(top), Some(0.0), Some(0.0)).child(card))
}

/// The editor stopped under the question: it says so from now on, and the person still answers.
fn say_stopped(s: &mut State) -> bool {
    let kept = s.viewer.ui.as_ref().and_then(|ui| ui.source.recovery(&ui.file.id)).map(|kept| kept.at);
    match s.viewer.leave.as_mut() {
        Some(leave) if leave.stopped.is_none() => {
            leave.saving = false;
            leave.stopped = Some(kept);
            true
        }
        _ => false,
    }
}

/// The Office save that was just made is still uploading.
fn uploading(s: &State) -> bool {
    let edit = s.viewer.ui.as_ref().and_then(|ui| ui.office.edit.as_ref());
    edit.is_some_and(|edit| edit.queued.is_some() && edit.uploading)
}

/// The poll: with nothing unsaved any more the ending goes on; while Save waits, it follows the save.
pub(crate) fn poll(s: &mut State, tx: &mut Tx) -> bool {
    if locked(s) {
        end_consent(s);
    }
    if end_late(s) {
        return true;
    }
    let Some(leave) = s.viewer.leave.clone() else {
        return false;
    };
    if let Some(until) = leave.until {
        tx.wake_after(until.saturating_duration_since(Instant::now()).min(Duration::from_secs(1)));
    }
    if !leave.saving {
        if holds(s) || (leave.then == Then::Quit && locked(s)) {
            return false;
        }
        if stopped(s) {
            return say_stopped(s);
        }
        // An edit still on its way: its answer says whether anything is unsaved.
        if leave.then == Then::GateSignOut && refused_for_the_editor(s) {
            if s.viewer.ui.as_ref().is_some_and(|ui| ui.office.edit.as_ref().is_some_and(|edit| edit.stopped)) {
                return say_stopped(s);
            }
            tx.wake_after(Duration::from_millis(100));
            return false;
        }
        proceed(s, tx, leave.then, false);
        return true;
    }
    match save_state(s) {
        None => {
            tx.wake_after(Duration::from_millis(100));
            false
        }
        // Nothing landed: the editor that was to save it stopped.
        Some(true) if stopped(s) => say_stopped(s),
        // Saved, and an edit after it is not answered yet: the question is back until it is.
        Some(true) if leave.then == Then::GateSignOut && refused_for_the_editor(s) => {
            if let Some(l) = s.viewer.leave.as_mut() {
                l.saving = false;
            }
            true
        }
        // An update is refused while a file uploads: the save it asked for lands first.
        Some(true)
            if leave.then == Then::Update
                && uploading(s)
                && leave.landing.is_none_or(|until| Instant::now() < until) =>
        {
            if let Some(l) = s.viewer.leave.as_mut() {
                l.landing.get_or_insert_with(|| Instant::now() + LANDS_WITHIN);
            }
            tx.wake_after(Duration::from_millis(100));
            false
        }
        Some(true) => {
            proceed(s, tx, leave.then, false);
            true
        }
        Some(false) => {
            // Saved, with newer typing left: the question is back as it was, not "not saved".
            let typed = s.viewer.ui.as_ref().is_some_and(|ui| ui.editor.as_ref().is_some_and(|e| e.typed_since));
            if let Some(l) = s.viewer.leave.as_mut() {
                l.saving = false;
                l.refused = !typed;
            }
            // The question says that save is not in: Discard answers for it too.
            if !typed && let Some(ui) = s.viewer.ui.as_mut() {
                ui.note_refusal_seen();
            }
            true
        }
    }
}
