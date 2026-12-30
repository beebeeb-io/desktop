//! The live editor's frame (W2 of the editor epic): the state the editor keeps while a document is open for
//! editing, the poll that drains the source's answers, and `chrome`, the ribbon and status line around a live body.
//! Every later task owns one file below and hangs its tests under that file with `#[path]`; nobody edits this
//! file again.

use beebeeb_office_protocol::office::{EditKind, Edited, Marks, PageRect};
use rune::{Cx, El, Tx, col};

use crate::State;
use crate::frames::viewers::place;
use crate::frames::viewers::{self, Ui, source::EditAnswer};
use crate::theme::tokens;

pub mod clipboard;
pub mod ime;
pub mod new_document;
pub mod palette;
pub mod recovery;
pub mod save;
pub mod sheet;
pub mod sheet_ribbon;
pub mod slide;
pub mod slide_ribbon;
pub mod word;
pub mod word_insert;
pub mod word_ribbon;

/// Keys of the editor's focusable surfaces start with this; `has_keyboard` reads it from `Tx::focused()`.
pub const FOCUS_PREFIX: &str = "edit-";

/// What the editor keeps while a document is open for editing (`OfficeUi.edit`).
#[derive(Debug, Clone)]
pub struct EditUi {
    pub kind: EditKind,
    /// The revision the helper last answered.
    pub revision: u64,
    /// The revision of the last save that landed.
    pub saved_revision: u64,
    /// The content state the helper last answered (`Edited.content`): Undo back to a state gives back its id.
    pub content: u64,
    /// The content state of the last save that landed (`SaveReady.content`; `u64::MAX`: no save holds this
    /// document). `content != saved_content`: unsaved.
    pub saved_content: u64,
    pub caret: Option<PageRect>,
    pub selection: Vec<PageRect>,
    pub marks: Option<Marks>,
    pub can_undo: bool,
    pub can_redo: bool,
    /// A save is on its way (typing during it stays unsaved).
    pub saving: bool,
    /// The last save is kept on this PC only (offline), made on this version: not yet a version of its own.
    pub queued: Option<u32>,
    /// `queued` is uploading now (online), not waiting for Beebeeb to be reached (mac-259).
    pub uploading: bool,
    /// ... or that nothing sends: the file is a new one in a folder somebody else shared.
    pub only_here: bool,
    /// The last save is a new file in Files: the one that is open can not be changed any more.
    pub in_files: bool,
    /// The person saw that a save of this document was refused (DW-1554), and no later save is stored: dropping the
    /// edit drops that save too.
    pub refusal_seen: bool,
    /// An editor surface has the keyboard.
    pub has_keyboard: bool,
    /// The input method's text not yet committed.
    pub preedit: Option<String>,
    /// The last copy's text and html, until the clipboard code took it.
    pub clip: Option<(String, Option<String>)>,
    /// The slide layouts' names, once asked.
    pub layouts: Vec<String>,
    /// The editor stopped: the body is no longer live.
    pub stopped: bool,
    /// A recovery was restored, saved at this time.
    pub restored: Option<String>,
    /// Restore (the kept editing) was pressed and its answer is not here yet.
    pub restore_asked: bool,
    /// `restored` is the person's own Restore of kept changes, not a helper restart: no editor stopped.
    pub restored_by_you: bool,
    /// The helper restarted with nothing typed since the last save: the document is the saved copy, so there is
    /// nothing unsaved and Save stays off until an edit changes it.
    pub restored_clean: bool,
    /// Save was pressed while an edit was on its way (words of a cell, a paste, typing): the revision before it. The save
    /// is asked when the editor answered it, however long a large workbook takes to.
    pub save_typed: Option<u64>,
    /// Words of a cell were sent and the editor has not answered them yet: the revision before them. They count as unsaved.
    pub cell_sent: Option<u64>,
}

impl EditUi {
    pub fn new(kind: EditKind) -> Self {
        EditUi {
            kind,
            revision: 0,
            saved_revision: 0,
            content: 0,
            saved_content: 0,
            caret: None,
            selection: Vec::new(),
            marks: None,
            can_undo: false,
            can_redo: false,
            saving: false,
            queued: None,
            uploading: false,
            only_here: false,
            in_files: false,
            refusal_seen: false,
            has_keyboard: false,
            preedit: None,
            clip: None,
            layouts: Vec::new(),
            stopped: false,
            restored: None,
            restore_asked: false,
            restored_by_you: false,
            restored_clean: false,
            save_typed: None,
            cell_sent: None,
        }
    }

    pub fn unsaved(&self) -> bool {
        self.content != self.saved_content
    }

    /// Leaving now would lose something: changes no version holds, or words of a cell that are still on their way.
    pub fn holds_changes(&self) -> bool {
        self.unsaved() || self.cell_sent.is_some()
    }

    /// A Save was pressed while an edit was on its way, and the editor has not answered it yet: it is still to be asked.
    pub fn save_waits(&self) -> bool {
        !self.stopped && self.save_typed.is_some()
    }

    /// The document is another one now (a snapshot, or the kept editing): its revisions start again, nothing of the
    /// old one's caret or undo holds. A helper restart that reopened the saved document (`content`, the reopened
    /// snapshot's content id, is the last landed save's) opens the saved copy again: nothing is unsaved until the
    /// content differs from it. Otherwise no version holds it until it is saved (a snapshot of edits, even if the
    /// person had undone them before the crash, is not the saved copy).
    pub fn on_restored(&mut self, at: String, content: Option<u64>) {
        let saved = content == Some(self.saved_content) && self.saved_content != u64::MAX;
        self.restored = Some(at);
        self.restored_by_you = std::mem::take(&mut self.restore_asked);
        self.restored_clean = saved && !self.restored_by_you;
        self.save_typed = None;
        self.cell_sent = None;
        self.revision = 0;
        self.content = 0;
        if self.restored_clean {
            self.saved_revision = 0;
            self.saved_content = 0;
        } else {
            self.saved_revision = u64::MAX;
            self.saved_content = u64::MAX;
        }
        self.caret = None;
        self.selection.clear();
        self.can_undo = false;
        self.can_redo = false;
    }

    /// Take what an `Edited` says. Pictures and cells are the viewer's (`viewer_office`), not kept here.
    pub fn apply(&mut self, e: &Edited) {
        self.revision = e.revision;
        self.content = e.content;
        self.caret = e.caret;
        self.selection = e.selection.clone();
        self.marks = Some(e.marks);
        self.can_undo = e.can_undo;
        self.can_redo = e.can_redo;
    }
}

/// Drain the source's editor answers into `EditUi`, and note whether an editor surface has the keyboard.
/// `true`: something changed, the view must run again.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let focused = tx.focused().is_some_and(|key| key.starts_with(FOCUS_PREFIX));
    let Some(ui) = viewers::ui(s) else { return false };
    let Some(mut edit) = ui.office.edit.take() else { return false };
    let mut changed = edit.has_keyboard != focused;
    edit.has_keyboard = focused;
    let mut save = false;
    loop {
        let (source, id) = ui.edit_source();
        let id = id.to_string();
        let Some(answer) = source.poll_edit(&id) else { break };
        changed = true;
        match answer {
            EditAnswer::Edited(e) => {
                save |= edit.save_typed.take_if(|before| e.revision > *before).is_some();
                edit.cell_sent.take_if(|before| e.revision > *before);
                edit.apply(&e);
            }
            EditAnswer::Clip { text, html } => edit.clip = Some((text, html)),
            EditAnswer::Layouts(names) => edit.layouts = names,
            EditAnswer::Stopped => {
                edit.stopped = true;
                edit.cell_sent = None;
            }
            EditAnswer::Restored { at, content } => {
                // The new helper stands at the document's beginning.
                if ui.office.back.is_none() {
                    ui.office.back = place::Back::of(&ui.file.body, edit.caret.as_ref());
                }
                edit.on_restored(at, content);
            }
            EditAnswer::CopyTooLarge => {
                clipboard::cancel_cut();
                ui.toast = Some(crate::frames::viewers::source::COPY_TOO_LARGE.to_string());
            }
            EditAnswer::NotDone => ui.toast = Some(crate::frames::viewers::source::NOT_DONE.to_string()),
        }
    }
    ui.office.edit = Some(edit);
    changed |= sheet::give_back(ui, tx);
    changed |= slide::settle(ui);
    place::tell(ui);
    if save {
        ui.office_save_kept();
    } else if ui
        .office
        .edit
        .as_ref()
        .is_some_and(|edit| edit.save_typed.is_some() && !edit.unsaved())
        && !ui.office_owes_an_answer()
        && let Some(edit) = ui.office.edit.as_mut()
    {
        // The edit this Save waited for changed nothing: there is nothing to save.
        edit.save_typed = None;
        changed = true;
    }
    clipboard::flush_clip(s, tx);
    changed
}

/// A live page, grid or slide with the ribbon above it and the status line under it.
pub fn chrome(_s: &State, cx: &mut Cx<State>, ui: &Ui, kind: EditKind, body: El) -> El {
    let t = tokens::theme(crate::theme::dark(cx));
    let unsaved = ui.office.edit.as_ref().is_some_and(EditUi::unsaved);
    let keeping = save::keeping(ui);
    // The tools of the kind's ribbon come from its own file once that task lands; until then the shared ribbon.
    let ribbon = match kind {
        EditKind::Docx => word_ribbon::ribbon(ui, unsaved, &t),
        EditKind::Xlsx => sheet_ribbon::ribbon(ui, unsaved, &t),
        EditKind::Pptx => slide_ribbon::ribbon(ui, unsaved, &t),
    };
    col()
        .key("edit-chrome")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .child(super::band(ribbon, super::PANE_RIBBON))
        .child(body)
        .child(super::band(viewers::office::status_live(ui, keeping, &t), super::PANE_STATUS))
}

#[cfg(test)]
mod restore_tests {
    use super::*;

    #[test]
    fn a_restart_with_no_edits_leaves_nothing_unsaved() {
        let mut edit = EditUi::new(EditKind::Docx);
        edit.on_restored("14:32".into(), Some(0));
        assert!(!edit.unsaved(), "Save stays off");
        assert!(edit.restored_clean);
        // An edit that changes the content turns Save on.
        edit.content = 3;
        assert!(edit.unsaved());
    }

    #[test]
    fn a_restart_with_unsaved_edits_stays_unsaved() {
        let mut edit = EditUi::new(EditKind::Docx);
        edit.content = 5;
        edit.on_restored("14:32".into(), Some(5));
        assert!(edit.unsaved());
        assert!(!edit.restored_clean);
    }

    #[test]
    fn the_persons_own_restore_is_unsaved() {
        let mut edit = EditUi::new(EditKind::Docx);
        edit.restore_asked = true;
        edit.on_restored("14:32".into(), None);
        assert!(edit.unsaved());
        assert!(!edit.restored_clean);
    }

    #[test]
    fn a_restart_onto_a_snapshot_that_is_not_the_saved_content_is_not_clean() {
        // Typed (content 5), snapshotted, undone back to the saved content (0), then the helper died: the restart
        // reopens the snapshot of the typed text, which no save holds.
        let mut edit = EditUi::new(EditKind::Docx);
        edit.content = 0;
        edit.on_restored("14:32".into(), Some(5));
        assert!(edit.unsaved(), "the restored text is not the saved one: Save stays on");
        assert!(!edit.restored_clean);
        // Not known: never called clean.
        let mut edit = EditUi::new(EditKind::Docx);
        edit.on_restored("14:32".into(), None);
        assert!(edit.unsaved() && !edit.restored_clean);
    }

    #[test]
    fn a_restart_onto_the_last_saved_content_is_clean_even_after_unsaved_typing() {
        // Saved at content 4, typed on (content 6) and the helper died before a snapshot: the restart reopens the
        // saved document (the save's own bytes are what the worker holds).
        let mut edit = EditUi::new(EditKind::Docx);
        edit.content = 6;
        edit.saved_content = 4;
        edit.on_restored("14:32".into(), Some(4));
        assert!(!edit.unsaved() && edit.restored_clean);
    }
}
