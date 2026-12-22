//! The text editor's draft, as the window has it: what is typed is told to the source, which keeps it encrypted on this
//! PC (`engine_host/viewer_office/text_draft.rs`), and a draft found when the file opens is offered in the reader with the
//! Office editor's band (`frames/office/edit/recovery.rs`): Restore opens the editor on it, Discard drops it.
//!
//! Must not: put a file's name in a log.

use rune::El;

use super::{EDITOR_KEY, Editor, Intent, Ui, source::Body};
use crate::frames::office::edit::recovery::{self, Banner};
use crate::theme::tokens::Theme;

/// Edit was pressed while an earlier draft waits for its answer.
pub const ANSWER_FIRST: &str = "Restore or discard your unsaved changes first";

/// The band over the reader. `None`: nothing was kept.
pub(super) fn band(ui: &Ui, t: &Theme) -> Option<El> {
    let kept = ui.text_offer.as_ref()?;
    Some(recovery::view(&Banner::Offer { at: kept.at.clone() }, &ui.file.name, t))
}

impl Ui {
    /// The text the editor would open on. `None`: not a text, or not one the editor takes.
    fn editable_text(&self) -> Option<String> {
        match &self.file.body {
            Body::Text(doc) if doc.truncated.is_none() => Some(doc.plain()),
            Body::Markdown(doc) => Some(doc.source.clone()),
            _ => None,
        }
    }

    /// Between presses: the source is told what the editor holds; with no editor open, a draft of the text on screen is
    /// asked for, once per open. `open`: the session gate is (a locked app asks nothing). `true`: a band came.
    pub(super) fn draft_poll(&mut self, open: bool) -> bool {
        self.note_draft();
        if self.editor.is_some() || self.text_offer_read || !open {
            return false;
        }
        let Some(text) = self.editable_text() else { return false };
        // Not known now: asked again at the next poll.
        let Ok(kept) = self.source.kept_text(&self.file.id, &text) else {
            return false;
        };
        self.text_offer_read = true;
        self.text_offer = kept;
        self.text_offer.is_some()
    }

    /// What the text editor holds now goes to its draft (also right before the app ends or hides).
    pub(crate) fn note_draft(&self) {
        if let Some(editor) = &self.editor {
            self.source.draft_note(&editor.edit.text, editor.dirty());
        }
    }

    pub(crate) fn has_text_offer(&self) -> bool {
        self.text_offer.is_some()
    }

    /// The band is answered.
    pub(crate) fn end_text_offer(&mut self) {
        self.text_offer = None;
    }

    /// Restore: the editor opens on the draft. It keeps the version it was typed on, so a save of it over a newer one
    /// asks. `false`: not now; the band stays.
    pub(crate) fn restore_text(&mut self) -> bool {
        let Some(opened) = self.editable_text().filter(|_| self.editor.is_none()) else {
            return false;
        };
        if self.source.saving() {
            self.toast = Some(super::EDIT_WHILE_SAVING.to_string());
            return false;
        }
        if !self.source.can_save() {
            self.intent(Intent::Edit);
            return false;
        }
        let Some(kept) = self.text_offer.take() else { return false };
        self.source.draft_begin(&self.file.id, &opened, &kept.text, kept.base, true);
        let mut editor = Editor::new(kept.text.to_string(), opened);
        editor.from = (kept.base != self.file.version).then_some(kept.base);
        self.editor = Some(editor);
        self.toast = Some(recovery::brought_words(&kept.at));
        self.focus = Some(EDITOR_KEY);
        true
    }

    /// The quit's or the sign-out's Discard: the text's draft goes for good.
    pub(crate) fn text_discard_draft(&mut self, how: &str) {
        if self.editor.is_some() {
            // The last letters too: noted after the discard they would be typed after it, and kept.
            self.note_draft();
            let id = self.file.id.clone();
            self.source.discard_unsaved(&id, how);
        }
    }

    /// Whether what is unsaved here is sealed on this PC (asked while the app is locked).
    pub(crate) fn draft_safe(&self) -> bool {
        self.source.draft_safe(&self.file.id)
    }
}

#[cfg(test)]
#[path = "text_draft_tests.rs"]
mod tests;
