//! The one unsaved-changes question for every path that ends an open editor: the sign-outs (Security's, all
//! apps, the no-plan gate's), the update's press, and the quit (the b's menu, a close with no b, the sync-off dialog's
//! Quit, an installer's `quit-for-update`, a started update).
//! Save (then goes on), Discard and continue (the only way the edits are dropped), Cancel (Enter presses Save).
//!
//! The sign-out of this app is asked by the engine (it refuses with `UnsavedEdits`) and drawn by Security's
//! confirm; both use [`question`] and [`save_open_editor`], so the words, the buttons and the Save are one.

use std::sync::atomic::{AtomicBool, Ordering};

use rune::{Cx, El, Tx};

use crate::State;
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
}

impl Then {
    fn title(self) -> &'static str {
        match self {
            Then::Quit => "Quit",
            Then::GateSignOut => "Sign out",
            Then::Update => "Update",
        }
    }
    fn discard(self) -> &'static str {
        match self {
            Then::Quit => "Discard and quit",
            Then::GateSignOut => "Discard and sign out",
            Then::Update => "Discard and continue",
        }
    }
    fn nothing_done(self) -> &'static str {
        match self {
            Then::Quit => "Nothing was closed.",
            Then::GateSignOut => "Nothing was signed out.",
            Then::Update => "Nothing was installed.",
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
}

/// What the answer to a question does (the buttons' presses).
pub(crate) type Press = fn(&mut State, &mut Tx);

/// The open document holds changes no save has landed.
pub(crate) fn holds(s: &State) -> bool {
    s.viewer.ui.as_ref().is_some_and(|ui| {
        ui.dirty()
            || ui
                .office
                .edit
                .as_ref()
                .is_some_and(|e| !e.stopped && e.unsaved())
    })
}

/// What [`holds`] last said on the window's thread, for the update's gate on its worker.
static HELD: AtomicBool = AtomicBool::new(false);

pub(crate) fn publish(s: &State) {
    HELD.store(holds(s), Ordering::Relaxed);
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
        (ui.editor.is_some() && ui.source.saving()) || ui.office.edit.as_ref().is_some_and(|e| e.saving)
    })
}

/// While Save waits for the editor. `Some(true)`: it landed, go on; `Some(false)`: it did not; `None`: still going.
pub(crate) fn save_state(s: &State) -> Option<bool> {
    if saving(s) {
        return None;
    }
    Some(!holds(s))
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
    if !holds(s) {
        return false;
    }
    if let Some(ui) = s.viewer.ui.as_mut() {
        ui.note_refusal_seen();
    }
    // A quit takes another question's place: its answer must quit, not start an update or sign out.
    if s.viewer.leave.as_ref().is_none_or(|l| l.then == Then::Update || (then == Then::Quit && l.then != Then::Quit)) {
        s.viewer.leave = Some(Leave {
            then,
            name: name(s),
            // A save already on its way is followed to its end, and then this goes on.
            saving: saving(s),
            refused: false,
        });
    }
    // An open dialog would be drawn over the question.
    if s.shell.app.dialog().is_some() {
        crate::shell::host::dispatch(s, crate::shell::app::Event::Escape);
    }
    s.shell.open_main();
    true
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
        Then::GateSignOut => crate::frames::signin::before_files::sign_out_now(s, discard),
        Then::Update => {
            // The gate on the updater's worker reads this at once: not what the last poll saw.
            publish(s);
            s.settings.press_update(crate::frames::settings::source::Press::Restart);
        }
    }
}

fn on_save(s: &mut State, _tx: &mut Tx) {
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

/// The update goes on in this app, so what is dropped leaves the editor now: the text's edit ends, an office
/// document's kept draft is deleted and the document closes.
fn drop_edits(s: &mut State) {
    if let Some(ui) = s.viewer.ui.as_mut() {
        // A refused save the person saw goes as on a quit; `discard` and `discard_changes` below take it with them.
        if ui.dirty() {
            ui.discard();
        } else if ui.office.edit.is_none() {
            ui.discard_refused();
        }
    }
    if s.viewer.ui.as_ref().is_some_and(|ui| ui.office.edit.is_some()) {
        super::office_over::discard_changes(s);
    }
}

fn on_discard(s: &mut State, tx: &mut Tx) {
    if let Some(then) = s.viewer.leave.as_ref().map(|l| l.then) {
        if then == Then::Update {
            drop_edits(s);
            // The update ends this process: what was dropped is out of the queue before.
            crate::engine_host::viewer::viewer_office::wait_for_dropped_saves();
            proceed(s, tx, then, true);
            return;
        }
        // What the person drops is dropped for good. The quit's own flush (`shell::host::on_quit`) seals every open
        // editor's unsaved work as a draft: it would put back, after this answer, the very draft that was discarded, and
        // the next start would offer it. The draft goes first and the editor's draft door is shut (mac-268).
        let how = match then {
            Then::Quit => "quit prompt",
            Then::GateSignOut => "sign-out prompt",
            Then::Update => "prompt",
        };
        if let Some(ui) = s.viewer.ui.as_mut() {
            ui.office_discard_draft(how);
            ui.discard_refused();
        }
        // Before the session or the process ends.
        crate::engine_host::viewer::viewer_office::wait_for_dropped_saves();
        proceed(s, tx, then, true);
    }
}

fn on_cancel(s: &mut State, _tx: &mut Tx) {
    s.viewer.leave = None;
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
    let words = if leave.refused {
        format!("The changes were not saved. {}", leave.then.nothing_done())
    } else {
        // A locked app names no file.
        let locked = s.shell.app.gate() == crate::shell::app::GateState::Locked || crate::shell::registry::covered(s);
        words(if locked { "an open document" } else { &leave.name }, leave.saving)
    };
    let card = question(
        leave.then.title(),
        &words,
        leave.saving,
        leave.then.discard(),
        on_save,
        on_discard,
        on_cancel,
        &t,
    )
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

/// The poll: the question goes with its editor; while Save waits, the ending follows the save.
pub(crate) fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let Some(leave) = s.viewer.leave.clone() else {
        return false;
    };
    if !leave.saving {
        if !holds(s) {
            s.viewer.leave = None;
            // A quit the Mac waits for goes on: nothing is unsaved any more.
            crate::shell::macos_quit::answer(true);
            return true;
        }
        return false;
    }
    match save_state(s) {
        None => {
            tx.wake_after(std::time::Duration::from_millis(100));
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
            true
        }
    }
}
