//! The text editor's draft, as the window has it: what is typed is told to the source, which keeps it encrypted on this
//! PC (`engine_host/viewer_office/text_draft.rs`), and a draft found when the file opens is offered in the reader with the
//! Office editor's band (`frames/office/edit/recovery.rs`): Restore opens the editor on it, Discard drops it.
//!
//! A draft of this very window (typed before a lock, not saved) is put back by itself, with no question, when the file
//! is the version it was typed on (`own_draft`); another version, or a run of the app before this one, keeps its band.
//! And where the person was in the text is put back once its reader or editor is on screen (`place.rs`).
//!
//! Must not: put a file's name in a log.

use rune::El;

use super::place::TextAt;
use super::source::{Body, KeptText, OpenFile};
use super::{EDITOR_KEY, Editor, Intent, Ui};
use crate::frames::office::edit::recovery::{self, Banner};
use crate::theme::tokens::Theme;

/// Edit was pressed while an earlier draft waits for its answer.
pub const ANSWER_FIRST: &str = "Restore or discard your unsaved changes first";

/// The band over the reader. `None`: nothing was kept.
pub(super) fn band(ui: &Ui, t: &Theme) -> Option<El> {
    let kept = ui.text_offer.as_ref()?;
    let at = kept.at.clone();
    let banner = if ui.set_aside { Banner::SetAside { at } } else { Banner::Offer { at } };
    Some(recovery::view(&banner, &ui.file.name, t))
}

/// The caret's byte in `text` at `line` and character `column` (from 0), or the end of a line that is shorter by now,
/// or in the last line of a text that is. Numbers only: the text is never copied out.
fn caret_byte(text: &str, line: usize, column: usize) -> usize {
    let last = text.split('\n').count().saturating_sub(1);
    let line = line.min(last);
    let mut start = 0usize;
    for _ in 0..line {
        match text[start..].find('\n') {
            Some(i) => start += i + 1,
            None => break,
        }
    }
    let end = text[start..].find('\n').map_or(text.len(), |i| start + i);
    text[start..end].char_indices().nth(column).map_or(end, |(i, _)| start + i)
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

    /// Put the caret at `spot`'s line and column in `editor` (the text is shorter by now: the last line, the end of its
    /// line) and answer the line to put at the top. The scroller itself ends at the last line of a shorter text.
    fn apply_spot(editor: &mut Editor, spot: TextAt) -> usize {
        let byte = caret_byte(&editor.edit.text, spot.caret_line, spot.caret_column);
        editor.edit.set_caret(byte);
        editor.edit.focused = true;
        spot.first_line
    }

    /// The text is on screen again at `spot`'s place: the editor as it was, the caret there, the line at the top; or
    /// the reader at its line, also when the text cannot be edited now. Returns the line to put at the top, or `None`
    /// while an earlier draft's band waits for its answer (the spot then waits in `text_restore` for `restore_text`).
    fn put_text_spot(&mut self, spot: TextAt) -> Option<usize> {
        if spot.editing {
            if self.text_offer.is_some() {
                return None;
            }
            // Nobody pressed Edit: where it would not open the editor, nothing is said about it.
            if self.source.can_save() && !self.source.saving() {
                self.edit();
            }
            if let Some(editor) = self.editor.as_mut() {
                self.focus = Some(EDITOR_KEY);
                return Some(Self::apply_spot(editor, spot));
            }
        }
        Some(spot.first_line)
    }

    /// A draft of this very window, typed on the version on screen: back in its editor by itself, with no question, at
    /// `spot`.
    fn put_own_draft(&mut self, opened: &str, kept: KeptText, spot: Option<TextAt>) {
        self.set_aside = false;
        self.text_offer = None;
        self.source.draft_begin(&self.file.id, opened, &kept.text, kept.base, true);
        let mut editor = Editor::new(kept.text.to_string(), opened.to_string());
        if let Some(at) = spot {
            self.text_top = Some(Self::apply_spot(&mut editor, at));
        }
        self.editor = Some(editor);
        self.toast = None;
        self.focus = Some(EDITOR_KEY);
    }

    /// Between presses: the source is told what the editor holds; with no editor open, a draft of the text on screen is
    /// asked for, once per open. `open`: the session gate is (a locked app asks nothing). Where the person was in the
    /// text (`text_restore`) is put back once the reader or the editor is on screen. `true`: the view must run again.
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
        let own = self.own_draft.take();
        let mut spot = self.text_restore.take();
        let mut changed = false;
        if let Some(kept) = kept {
            // Only the draft of this very window, typed on the version on screen; any other is offered in the band, and
            // so is one that could not be saved from the editor now.
            if own == Some(kept.base) && kept.base == self.file.version && self.source.can_save() {
                self.put_own_draft(&text, kept, spot.take());
            } else {
                self.text_offer = Some(kept);
            }
            changed = true;
        }
        if let Some(at) = spot
            && self.editor.is_none()
        {
            match self.put_text_spot(at) {
                Some(top) => {
                    self.text_top = Some(top);
                    changed = true;
                }
                None if self.text_offer.is_some() => {
                    self.text_restore = Some(at); // after the band's answer
                }
                None => {}
            }
        }
        changed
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

    /// The other version takes the editor's place, and what the editor held is offered over it once. Typed since that
    /// answer: the editor stays, as before.
    pub(super) fn show_theirs(&mut self, file: OpenFile) {
        let held = self.editor.as_ref().filter(|editor| {
            let sent = editor.sent.as_ref();
            sent.is_none_or(|sent| **sent == editor.edit.text)
        });
        let Some(editor) = held else {
            self.show_saved(file, false);
            return;
        };
        let text = zeroize::Zeroizing::new(editor.edit.text.clone());
        let base = editor.from.unwrap_or(self.file.version);
        let at = self.source.draft_set_aside();
        self.show(file);
        self.toast = None;
        match self.editable_text() {
            // Nothing in it that the other version does not say.
            Some(theirs) if theirs == *text => {
                let id = self.file.id.clone();
                self.source.discard_unsaved(&id, "reopen");
            }
            // The base is kept: a save of the restored text asks again.
            Some(_) => {
                self.text_offer = Some(KeptText { text, base, at });
                self.text_offer_read = true;
                self.set_aside = true;
            }
            // Not a text the editor takes any more, so Restore could not open it: the draft stays on this PC.
            None => {}
        }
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
        self.set_aside = false;
        self.source.draft_begin(&self.file.id, &opened, &kept.text, kept.base, true);
        let mut editor = Editor::new(kept.text.to_string(), opened.to_string());
        editor.from = (kept.base != self.file.version).then_some(kept.base);
        if let Some(at) = self.text_restore.take() {
            self.text_top = Some(Self::apply_spot(&mut editor, at));
        }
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
