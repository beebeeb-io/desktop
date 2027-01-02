//! Save and its three states for all three editors (DW-1552 to DW-1554): what the dot, Save and the status line
//! say while the revision differs from the last landed save's, a save on its way, and how its answer is told apart
//! when it comes later (a save leaves the window's thread: `Settled`, applied by `viewers::settle`).
//!
//! The revision a save was asked at is kept here ([`Sent`], in `OfficeUi.save`): what the person types while it is
//! on its way stays unsaved after it lands. The presses and the answers' wiring are `viewers/office_over.rs`'s.

use crate::frames::viewers::{Ui, office::Keeping};
use super::EditUi;

/// The toast while a save is on its way.
pub const SAVING: &str = "Saving\u{2026}";

/// The toast, and the status line, of a save kept on this PC while Beebeeb cannot be reached.
pub const QUEUED_TOAST: &str = concat!("Saved on ", beebeeb_engine::device_word!(), ", uploads when online");

/// mac-254: the toast, and the status line, of a save that is durable on this PC and uploading now (the line changes in
/// place to "saved as version N" when it lands). Not the offline words.
pub const UPLOADING_TOAST: &str = concat!("Saved on ", beebeeb_engine::device_word!(), ", uploading\u{2026}");

/// The toast, and the status line, of a save in a new file that this version does not send (it is in a folder somebody
/// else shared): it is on this PC, and nothing uploads it.
pub const ONLY_HERE_TOAST: &str = concat!("Saved on ", beebeeb_engine::device_word!(), " only");

/// The status line says the same.
pub const QUEUED_STATUS: &str = QUEUED_TOAST;

/// The status line of a document whose last save is a new file in Files.
pub const IN_FILES_STATUS: &str = "saved in Files as a new file";

/// A save that was asked and has not answered: the revision it holds, and the file as it was then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub revision: u64,
    /// The content state the save holds: what "unsaved" is compared with after it lands.
    pub content: u64,
    pub id: String,
    pub version: u32,
    /// How the engine answered, once it has (`viewers::settle`). Never read from a toast: any other part of the
    /// window (Save a copy) may say "Saved" or "Not saved" while this save is still on its way.
    pub answer: Option<Seen>,
    /// Save was pressed again while this one was on its way: asked when this one has answered.
    pub again: bool,
}

/// What the window can tell of a save on its way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    Waiting,
    Landed,
    /// Kept on this PC, not sent yet (offline): the file has not moved.
    Queued,
    /// Kept on this PC and uploading now (online).
    Uploading,
    /// Kept on this PC, and nothing sends it.
    OnlyHere,
    Failed,
    /// Not saved, and the words why are in the toast already.
    Refused,
}

/// A save may begin: there is something to save, and none is on its way.
pub fn can_begin(edit: &EditUi) -> bool {
    !edit.stopped && !edit.saving && edit.unsaved()
}

/// The save of `sent` landed: the editor is saved up to the revision it held, no further.
pub fn landed(edit: &mut EditUi, sent: &Sent) {
    edit.saved_revision = sent.revision;
    edit.saved_content = sent.content;
    edit.saving = false;
    edit.queued = None;
    edit.uploading = false;
    edit.only_here = false;
    edit.in_files = false;
    edit.refusal_seen = false;
}

/// The save of `sent` is kept on this PC only: nothing is unsaved, but it is not a version yet.
pub fn queued(edit: &mut EditUi, sent: &Sent) {
    landed(edit, sent);
    edit.queued = Some(sent.version);
}

/// The save of `sent` is kept on this PC and uploading now: the same as [`queued`], said as uploading.
pub fn uploading(edit: &mut EditUi, sent: &Sent) {
    queued(edit, sent);
    edit.uploading = true;
}

/// The save of `sent` is kept on this PC and nothing sends it: the same as [`queued`], said as only here.
pub fn only_here(edit: &mut EditUi, sent: &Sent) {
    queued(edit, sent);
    edit.only_here = true;
}

/// How the document is kept, as the status line says it after Encrypted (Word, sheet and deck alike).
pub fn kept_words(edit: &EditUi, version: u32) -> String {
    if edit.unsaved() {
        "unsaved changes".to_string()
    } else if edit.in_files {
        IN_FILES_STATUS.to_string()
    } else if edit.queued == Some(version) && edit.only_here {
        ONLY_HERE_TOAST.to_string()
    } else if edit.queued == Some(version) && edit.uploading {
        UPLOADING_TOAST.to_string()
    } else if edit.queued == Some(version) {
        QUEUED_STATUS.to_string()
    } else {
        format!("saved as version {version}")
    }
}

/// The edit was dropped (the leave question's Discard changes): nothing is unsaved any more.
pub fn dropped(edit: &mut EditUi) {
    edit.saved_revision = edit.revision;
    edit.saved_content = edit.content;
    edit.saving = false;
    edit.refusal_seen = false;
    // Words still on their way to the editor were dropped too: they are not asked about again, and no Save waits for them.
    edit.cell_sent = None;
    edit.save_typed = None;
}

/// What became of `sent`: the engine's answer if it came ([`Sent::answer`]), else a moved version (or another
/// file: a Keep both) is a landing. The toast is never read.
pub fn seen(sent: &Sent, file_id: &str, version: u32) -> Seen {
    if let Some(answer) = sent.answer {
        return answer;
    }
    if sent.id != file_id || sent.version != version {
        return Seen::Landed;
    }
    Seen::Waiting
}

/// How the open live document is kept, for the dot, Save and the status line.
pub fn keeping(ui: &Ui) -> Keeping {
    use crate::frames::viewers::office_over::Over;
    match (&ui.office.edit, &ui.office.over) {
        (None, _) if ui.office.copy_only_here => Keeping::OnlyHere,
        (None, _) => Keeping::Saved,
        (Some(_), Some(Over::Conflict(_))) => Keeping::Conflict,
        (Some(edit), _) if edit.saving => Keeping::Saving,
        (Some(edit), _) if edit.unsaved() => Keeping::Unsaved,
        (Some(edit), _) if edit.in_files => Keeping::InFiles,
        (Some(edit), _) if edit.queued.is_some() && edit.only_here => Keeping::OnlyHere,
        (Some(edit), _) if edit.queued.is_some() && edit.uploading => Keeping::Uploading,
        (Some(edit), _) if edit.queued.is_some() => Keeping::Queued,
        _ => Keeping::Saved,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frames::office::edit::EditKind;
    use crate::frames::viewers::source::{board, EditAnswer, FixtureViewerSource, ViewerSource};
    use beebeeb_office_protocol::office::EditOp;

    fn sent() -> Sent {
        Sent { revision: 3, content: 3, id: "f1".into(), version: 7, answer: None, again: false }
    }

    #[test]
    fn only_the_engines_answer_settles_a_save_never_a_toast() {
        assert_eq!(seen(&sent(), "f1", 7), Seen::Waiting);
        assert_eq!(seen(&Sent { answer: Some(Seen::Queued), ..sent() }, "f1", 7), Seen::Queued);
        assert_eq!(seen(&Sent { answer: Some(Seen::Failed), ..sent() }, "f1", 7), Seen::Failed);
        assert_eq!(seen(&sent(), "f1", 8), Seen::Landed);
    }

    /// mac-259: the four words of the status line: saved, uploading, offline (queued) and conflict.
    #[test]
    fn the_four_states_say_their_own_words() {
        let device = beebeeb_engine::device_word!();
        let mut edit = EditUi::new(EditKind::Docx);
        edit.revision = 3;
        edit.content = 3;
        landed(&mut edit, &sent());
        assert_eq!(kept_words(&edit, 7), "saved as version 7");
        uploading(&mut edit, &sent());
        assert_eq!(kept_words(&edit, 7), format!("Saved on {device}, uploading\u{2026}"));
        assert!(!kept_words(&edit, 7).contains("uploads when online"));
        queued(&mut edit, &sent());
        assert_eq!(kept_words(&edit, 7), format!("Saved on {device}, uploads when online"));
        // A landing clears both.
        uploading(&mut edit, &sent());
        landed(&mut edit, &sent());
        assert_eq!(kept_words(&edit, 7), "saved as version 7");
    }

    #[test]
    fn offline_the_status_says_where_the_save_is_not_a_version() {
        let mut edit = EditUi::new(EditKind::Docx);
        edit.revision = 3;
        edit.content = 3;
        queued(&mut edit, &sent());
        assert!(!edit.unsaved());
        assert_eq!(kept_words(&edit, 7), concat!("Saved on ", beebeeb_engine::device_word!(), ", uploads when online"));
        // Typing on after it is unsaved again, and a later landing is a version again.
        edit.revision = 4;
        edit.content = 4;
        assert_eq!(kept_words(&edit, 7), "unsaved changes");
        landed(&mut edit, &Sent { revision: 4, content: 4, ..sent() });
        assert_eq!(kept_words(&edit, 8), "saved as version 8");
    }

    /// The fixture's helper answering `op`: what the window's `EditUi` takes from it.
    fn run(fixture: &mut FixtureViewerSource, edit: &mut EditUi, op: EditOp) {
        assert!(fixture.edit(board::DOCX, op));
        while let Some(answer) = fixture.poll_edit(board::DOCX) {
            if let EditAnswer::Edited(e) = answer {
                edit.apply(&e);
            }
        }
    }

    /// A save that lands now: what the window holds is what was sent.
    fn save_now(edit: &mut EditUi) {
        assert!(can_begin(edit));
        let sent = Sent { revision: edit.revision, content: edit.content, ..sent() };
        landed(edit, &sent);
    }

    #[test]
    fn undo_back_to_the_opened_state_is_not_unsaved() {
        let mut fixture = FixtureViewerSource::new();
        let mut edit = EditUi::new(EditKind::Docx);
        assert!(!edit.unsaved());
        run(&mut fixture, &mut edit, EditOp::InsertText("a".into()));
        run(&mut fixture, &mut edit, EditOp::InsertText("b".into()));
        assert!(edit.unsaved() && can_begin(&edit));
        run(&mut fixture, &mut edit, EditOp::Undo);
        assert!(edit.unsaved(), "one step back is still not the opened text");
        run(&mut fixture, &mut edit, EditOp::Undo);
        assert!(edit.revision > 0, "the revision only rises");
        assert!(!edit.unsaved(), "the opened text again: Save off, nothing to ask");
        assert!(!can_begin(&edit));
        assert_eq!(keeping_words(&edit), "saved as version 7");
        run(&mut fixture, &mut edit, EditOp::InsertText("c".into()));
        assert!(edit.unsaved(), "typing again: Save on");
    }

    #[test]
    fn undo_back_to_what_was_saved_is_not_unsaved() {
        let mut fixture = FixtureViewerSource::new();
        let mut edit = EditUi::new(EditKind::Docx);
        run(&mut fixture, &mut edit, EditOp::InsertText("a".into()));
        save_now(&mut edit);
        assert!(!edit.unsaved());
        run(&mut fixture, &mut edit, EditOp::InsertText("b".into()));
        assert!(edit.unsaved());
        run(&mut fixture, &mut edit, EditOp::Undo);
        assert!(!edit.unsaved(), "the saved text again: Save off");
        run(&mut fixture, &mut edit, EditOp::Undo);
        assert!(edit.unsaved(), "before the save is not what is kept");
        run(&mut fixture, &mut edit, EditOp::Redo);
        assert!(!edit.unsaved());
    }

    #[test]
    fn a_restored_document_is_unsaved_whatever_ids_come_after() {
        let mut edit = EditUi::new(EditKind::Docx);
        edit.content = 5;
        edit.saved_content = u64::MAX;
        edit.content = 0;
        assert!(edit.unsaved());
    }

    fn keeping_words(edit: &EditUi) -> String {
        kept_words(edit, 7)
    }
}
