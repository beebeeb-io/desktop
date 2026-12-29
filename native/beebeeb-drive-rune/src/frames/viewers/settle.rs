//! What a change that left the window's thread became, applied to the open file.

use super::source::{Beside, OpenFile, SaveOutcome, Settled};
#[cfg(test)]
use super::source::SavedAt;
use super::office_over::Over;
use super::{Dialog, Ui};
use crate::frames::office::edit::save::Seen;

/// A copy was made, or the other version kept, while newer typing stayed in the editor.
pub(super) const STILL_HERE: &str = "Your text is still here: you typed after that choice";

/// The save of a received file made a new file, and the window went to it.
pub(super) const BESIDE: &str = "Saved as a new file next to the one you received. That one stays as it was.";

/// The same, while newer typing stayed in the editor.
const BESIDE_TYPED_SINCE: &str = "Saved as a new file next to this one. What you typed since is not saved yet.";

/// The save of a file that can not be changed any more made a new one, and the window went to it.
pub(super) const IN_FILES: &str = "You can\u{2019}t change this file any more. Your version is in Files as a new file.";

/// The same, while newer typing stayed in the editor.
const IN_FILES_TYPED_SINCE: &str = "Your version is in Files as a new file. What you typed since is not saved yet.";

/// Nothing is left of the save but what the window holds.
const NOT_HERE: &str = "You can\u{2019}t change this file any more. What you typed is still open here: Save puts it in Files as a new file.";

/// What is said of a save that made a new file. `moved`: the window went to it.
fn beside_words(beside: Beside, moved: bool) -> &'static str {
    match (beside, moved) {
        (Beside::Received, true) => BESIDE,
        (Beside::Received, false) => BESIDE_TYPED_SINCE,
        (Beside::NotYours, true) => IN_FILES,
        (Beside::NotYours, false) => IN_FILES_TYPED_SINCE,
    }
}

/// A save met a newer version and its editor is closed: nothing is asked. With the save kept on this PC, where it is.
const NOT_SAVED_BEHIND: &str = "Not saved: another version came first";
const NOT_SAVED_BEHIND_KEPT: &str = "Not saved: another version came first. Your save is kept in Sync history.";

/// `file` with the size its text has now, in its head and its details (as `engine_host::viewer` writes both).
fn sized(mut file: OpenFile, bytes: usize) -> OpenFile {
    let size = crate::source::format_size(i64::try_from(bytes).unwrap_or(i64::MAX));
    file.facts = format!("{} \u{00B7} {size}", file.details.kind);
    file.details.size = size;
    file
}

/// [`sized`] by the text a save sent; an Office document sends none, and its texts stay.
fn sized_as_sent(file: OpenFile, sent: Option<usize>) -> OpenFile {
    match sent {
        Some(bytes) => sized(file, bytes),
        None => file,
    }
}

impl Ui {
    /// What a save, a keep or its answer came to, applied.
    pub(super) fn outcome(&mut self, outcome: SaveOutcome) {
        match outcome {
            SaveOutcome::Saved { file, at } => {
                self.toast = Some(format!("Saved \u{00B7} encrypted \u{00B7} version {}", file.version));
                self.saved_at = Some(at);
                if let Err(file) = self.keep_live_office(file) {
                    // A Keep both is another file: the edit is not based on it.
                    let same = file.id == self.file.id;
                    self.show_saved(file, same);
                }
            }
            // Keep theirs.
            SaveOutcome::Opened(file) => self.show_theirs(file),
            SaveOutcome::Conflict(other) => self.ask(Dialog::Conflict(other)),
            // Not saved: the edit stays as it is, and so does what the status line says.
            SaveOutcome::Failed => self.dialog = None,
            // On its way: the edit stays as it is until the engine answers. An earlier refusal was the last press's.
            SaveOutcome::Working => {
                self.dialog = None;
                self.toast = Some("Saving\u{2026}".to_string());
                if let Some(editor) = self.editor.as_mut() {
                    editor.refused = None;
                }
            }
        }
    }

    /// A save or a keep of the text answered with `file`. Nothing typed since it was sent: the reader on `file`.
    /// Else the editor stays as typed, caret and all, and unsaved. `landed`: `file` is this file as it was sent, so the
    /// edit is based on it now; if not (Keep theirs, Keep both), the file under the editor stays and the next Save asks
    /// the two-versions question again.
    pub(super) fn show_saved(&mut self, file: OpenFile, landed: bool) {
        let typed = self
            .editor
            .as_mut()
            .filter(|editor| editor.sent.as_ref().is_some_and(|sent| editor.edit.text != **sent));
        let Some(editor) = typed else {
            self.show(file);
            return;
        };
        let sent = editor.sent.take();
        editor.typed_since = true;
        // This answer ended the refusal the person saw: a later one is theirs to see before Discard may drop it.
        editor.refusal_seen = false;
        // Leaving was asked while the save ran: that question is still the person's to answer.
        if !matches!(self.dialog, Some(Dialog::Unsaved)) {
            self.dialog = None;
        }
        if landed {
            editor.from = None;
            if let Some(mut sent) = sent {
                use zeroize::Zeroize;
                self.source.draft_saved(&sent, file.version);
                editor.base.zeroize();
                editor.base = std::mem::take(&mut *sent);
            }
            self.replace(file);
        } else {
            let mut file = file;
            file.wipe();
            // What the answer saved is not the file under the editor: its time is not this version's.
            self.saved_at = None;
            self.toast = Some(STILL_HERE.to_string());
        }
    }

    /// Keep both of an Office document made the copy `id`, and something was typed after the bytes were taken: the first
    /// document stays open, unsaved, with its draft. `true`: it did, and the copy is only said.
    fn stays_after_a_copy(&mut self, id: &str) -> bool {
        let sent = self.office.save.as_ref().filter(|sent| sent.id != id).map(|sent| sent.content);
        let (Some(sent), Some(edit)) = (sent, self.office.edit.as_ref()) else { return false };
        let (same, live, cell_sent) = (sent == edit.content, !edit.stopped, edit.cell_sent.is_some());
        // Words still in a cell's editor, or an edit the editor has not answered yet: neither the copy nor a draft has
        // them. The source is asked only while the content is the one that was sent.
        let more = same
            && live
            && (cell_sent
                || crate::frames::office::edit::sheet::holds_typed(self)
                || self.source.counts_unsaved(&self.file.id, true));
        if same && !more {
            return false;
        }
        let Some(edit) = self.office.edit.as_mut() else { return false };
        edit.saving = false;
        self.office.save = None;
        // The question that was answered goes; Back's own stays the person's to answer.
        if matches!(self.office.over, Some(Over::Conflict(_))) {
            self.office.over = None;
        }
        self.toast = Some(STILL_HERE.to_string());
        true
    }

    /// The save on its way is over with nothing written that the window can name: it can be asked again.
    fn end_save(&mut self) {
        if let Some(editor) = self.editor.as_mut() {
            editor.sent = None;
        }
        if let Some(edit) = self.office.edit.as_mut() {
            edit.saving = false;
            self.office.save = None;
        }
    }

    /// What a change that left the window's thread became.
    pub(super) fn settle(&mut self, settled: Settled) {
        // How long the text of the save on its way is: the file's size once that save is the file.
        let sent = self.editor.as_ref().and_then(|editor| editor.sent.as_ref()).map(|text| text.len());
        match settled {
            Settled::Offline { on, done } => {
                if done {
                    self.file.details.offline = on;
                } else {
                    self.toast = Some("Could not change Available offline".to_string());
                }
            }
            Settled::Saved {
                id,
                name,
                body,
                version,
                at,
                only_here,
            } => {
                let beside = self.source.saved_beside();
                if self.stays_after_a_copy(&id) {
                    let mut body = body;
                    body.wipe();
                    if let Some(beside) = beside {
                        self.toast = Some(beside_words(beside, false).to_string());
                    }
                    return;
                }
                let copy = id.clone();
                let file = OpenFile {
                    id,
                    name,
                    version,
                    newer: None,
                    ..self.file.with_body(body)
                };
                let file = sized_as_sent(file, sent);
                self.office_answer(Seen::Landed);
                if only_here {
                    // A Keep both copy that is not sent: another file, with no version to name.
                    self.saved_at = None;
                    self.office.copy_only_here = true;
                    self.toast = Some(crate::frames::office::edit::save::ONLY_HERE_TOAST.to_string());
                    self.show_saved(file, false);
                } else {
                    self.outcome(SaveOutcome::Saved { file, at });
                }
                if let Some(beside) = beside {
                    let moved = self.file.id == copy;
                    self.toast = Some(beside_words(beside, moved).to_string());
                }
            }
            // Stored here, not sent yet: a newer version noticed while the save waited stays offered (its banner is
            // drawn once the editor closes, below).
            // Labelled with the version it was saved from: the text on screen is based on that one.
            Settled::Queued { body, version } => {
                let file = OpenFile {
                    version,
                    ..self.file.with_body(body)
                };
                let file = sized_as_sent(file, sent);
                // mac-263: a live document stays as it is (page, zoom, caret); only the version changes.
                if let Err(file) = self.keep_live_office(file) {
                    self.show_saved(file, true);
                }
                self.office_answer(Seen::Queued);
                self.toast = Some(crate::frames::office::edit::save::QUEUED_TOAST.to_string());
            }
            Settled::Uploading { body, version } => {
                let file = OpenFile {
                    version,
                    ..self.file.with_body(body)
                };
                let file = sized_as_sent(file, sent);
                if let Err(file) = self.keep_live_office(file) {
                    self.show_saved(file, true);
                }
                self.office_answer(Seen::Uploading);
                self.toast = Some(crate::frames::office::edit::save::UPLOADING_TOAST.to_string());
            }
            Settled::OnlyHere { body, version } => {
                let file = OpenFile {
                    version,
                    ..self.file.with_body(body)
                };
                let file = sized_as_sent(file, sent);
                if let Err(file) = self.keep_live_office(file) {
                    self.show_saved(file, true);
                }
                self.office_answer(Seen::OnlyHere);
                self.toast = Some(crate::frames::office::edit::save::ONLY_HERE_TOAST.to_string());
            }
            Settled::Opened { body, version } => {
                let file = OpenFile {
                    version,
                    newer: None,
                    ..self.file.with_body(body)
                };
                self.outcome(SaveOutcome::Opened(file));
            }
            // An Office document's words are kept on this PC: the other version opens now.
            Settled::SetAside => self.office_set_aside(),
            // A live office editor asked: its question is DW-1554's, over the document, not the text editor's dialog.
            Settled::Conflict(other) if self.office.edit.is_some() => {
                self.dialog = None;
                self.office.save = None;
                if let Some(edit) = self.office.edit.as_mut() {
                    edit.saving = false;
                    // The upload that was on its way came back as this conflict: no longer "uploading".
                    edit.queued = None;
                    edit.uploading = false;
                    // That save became no version: what is on screen is unsaved, whatever it was compared with.
                    edit.saved_content = u64::MAX;
                }
                self.office.over = Some(Over::Conflict(other));
            }
            // Its editor was closed meanwhile (the edit was dropped): no answer could do anything with it.
            Settled::Conflict(other) if self.editor.is_none() && self.office.save.is_none() => {
                let words = if other.refused.is_some() { NOT_SAVED_BEHIND_KEPT } else { NOT_SAVED_BEHIND };
                self.toast = Some(words.to_string());
            }
            Settled::Conflict(other) => {
                self.end_save();
                self.outcome(SaveOutcome::Conflict(other));
            }
            // The save on its way was made from this revision: that is what it lands as.
            Settled::SavedRevision(at) => {
                if let Some(sent) = self.office.save.as_mut() {
                    sent.revision = at.revision;
                    sent.content = at.content;
                }
            }
            // The version on screen stays until Show it; a second one replaces the first banner's time.
            Settled::Newer(newer) => self.file.newer = Some(newer),
            // mac-263: the upload landed. The version moves, queued and uploading are cleared, nothing reloads. The
            // number is the one the server gave THAT save, said as it is: never lower than one already shown (an older
            // landing that comes late is a stale answer, not news, and says nothing), and while a newer save is being
            // made its own answer is the next word, not this landing.
            Settled::Landed { version } => {
                if version >= self.file.version {
                    self.file.version = version;
                    let mut making = false;
                    if let Some(sent) = self.office.save.as_mut().filter(|sent| sent.answer.is_none()) {
                        // The save on its way is labelled with the version the window holds, so this landing is not
                        // taken for its own answer (`Ui::office_settle_save`).
                        sent.version = version;
                        making = true;
                    }
                    if let Some(edit) = self.office.edit.as_mut()
                        && edit.queued.is_some()
                        && !edit.saving
                    {
                        edit.queued = None;
                        edit.uploading = false;
                    }
                    if !making {
                        self.toast = Some(format!("Saved as version {version}"));
                    }
                }
                crate::office_log::save_landed(self.office.saves, version, self.file.version);
            }
            // The file of the save that waited is not here any more. The document stays open as it is; the status line says
            // where that save is, or that nothing but the window holds it.
            Settled::NotHere { copy } => match self.office.edit.as_mut() {
                Some(edit) => {
                    edit.queued = None;
                    edit.uploading = false;
                    edit.in_files = copy;
                    let words = if !copy {
                        // Leaving asks, and Save is on.
                        edit.saved_content = u64::MAX;
                        NOT_HERE
                    } else if edit.unsaved() {
                        IN_FILES_TYPED_SINCE
                    } else {
                        IN_FILES
                    };
                    self.toast = Some(words.to_string());
                }
                None if copy => self.toast = Some(IN_FILES.to_string()),
                None => {}
            },
            // A change of an earlier opening: said, nothing on screen changes.
            // A save crossed by the screen lock answers this way: with nothing else on its way, it is over (else the
            // editor stays "saving" for good).
            Settled::Said(words) => {
                if !self.source.saving() {
                    self.end_save();
                }
                self.toast = Some(words);
            }
            Settled::Failed => {
                if let Some(editor) = self.editor.as_mut() {
                    editor.sent = None;
                }
                self.office_answer(Seen::Failed);
                self.dialog = None;
                self.toast = Some("Not saved".to_string());
            }
            // Not saved, and why: the edit stays as it is. The words go in the editor's banner, which offers Save a
            // copy (task 2530, item 1); said once, never also as a toast. An Office document says them in the toast.
            Settled::Refused(words) => {
                self.office_answer(Seen::Refused);
                self.dialog = None;
                match self.editor.as_mut() {
                    Some(editor) => {
                        editor.sent = None;
                        editor.refused = Some(words);
                        self.toast = None;
                    }
                    None => self.toast = Some(words),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frames::office::edit::EditUi;
    use crate::frames::viewers::office_over::Over;
    use crate::frames::viewers::source::{Body, Conflict, FixtureViewerSource, OpenError, ViewerSource, board};
    use beebeeb_office_protocol::office::EditKind;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    type Answers = Rc<RefCell<VecDeque<Settled>>>;

    /// The fixture whose office save is handed to the engine and answers as the test queues it.
    struct Later {
        inner: FixtureViewerSource,
        settled: Answers,
        /// The refused saves the window said the person was asked about.
        asked: Rc<RefCell<Vec<String>>>,
        /// The drafts the window dropped: how.
        dropped: Rc<RefCell<Vec<String>>>,
    }

    impl ViewerSource for Later {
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
        fn save_document(&mut self, _: &str, _: u32) -> SaveOutcome {
            SaveOutcome::Working
        }
        fn settled(&mut self, _: &str) -> Option<Settled> {
            self.settled.borrow_mut().pop_front()
        }
        fn note_refused(&mut self, _: &str, save: &str) {
            self.asked.borrow_mut().push(save.to_string());
        }
        fn draft_set_aside(&mut self) -> String {
            "14:32".into()
        }
        fn discard_unsaved(&mut self, _: &str, how: &str) {
            self.dropped.borrow_mut().push(how.to_string());
        }
    }

    /// A live Word editor at revision 1, saved up to 0.
    fn live() -> (Ui, Answers) {
        let (ui, settled, _) = live_asked();
        (ui, settled)
    }

    fn live_asked() -> (Ui, Answers, Rc<RefCell<Vec<String>>>) {
        let (settled, asked) = (Answers::default(), Rc::default());
        let source = Later {
            inner: FixtureViewerSource::new(),
            settled: settled.clone(),
            asked: Rc::clone(&asked),
            dropped: Rc::default(),
        };
        let mut ui = Ui::open(Box::new(source), board::DOCX).expect("the fixture opens it");
        let mut edit = EditUi::new(EditKind::Docx);
        edit.revision = 1;
        edit.content = 1;
        ui.office.edit = Some(edit);
        (ui, settled, asked)
    }

    /// A note open in the editor, with a save of 2,048 bytes on its way.
    fn text_on_its_way() -> (Ui, Answers) {
        let (ui, settled, _) = text_and_drops();
        (ui, settled)
    }

    fn text_and_drops() -> (Ui, Answers, Rc<RefCell<Vec<String>>>) {
        let (settled, dropped) = (Answers::default(), Rc::default());
        let source = Later {
            inner: FixtureViewerSource::new(),
            settled: settled.clone(),
            asked: Rc::default(),
            dropped: Rc::clone(&dropped),
        };
        let mut ui = Ui::open(Box::new(source), board::NOTES).expect("the fixture opens it");
        let text = "a".repeat(2048);
        let mut editor = crate::frames::viewers::Editor::new(text.clone(), String::new());
        editor.sent = Some(zeroize::Zeroizing::new(text));
        ui.editor = Some(editor);
        (ui, settled, dropped)
    }

    /// The other version of the text answers, as the file has it now.
    fn theirs(ui: &Ui) -> Settled {
        Settled::Opened {
            body: ui.file.body.clone(),
            version: ui.file.version + 1,
        }
    }

    #[test]
    fn the_other_version_of_a_text_offers_the_words_once() {
        let (mut ui, settled, dropped) = text_and_drops();
        let base = ui.file.version;
        let answer = theirs(&ui);
        settled.borrow_mut().push_back(answer);
        assert!(ui.pump());
        assert!(ui.editor.is_none() && ui.has_text_offer() && ui.set_aside);
        assert_eq!(ui.file.version, base + 1);
        assert!(!ui.draft_poll(true), "offered already");
        assert!(ui.restore_text());
        let editor = ui.editor.as_ref().expect("the editor");
        assert_eq!(editor.edit.text, "a".repeat(2048));
        assert_eq!(editor.from, Some(base), "a save of it asks again");
        assert!(!ui.has_text_offer() && !ui.set_aside);
        assert!(dropped.borrow().is_empty());
    }

    #[test]
    fn the_other_version_that_says_the_same_offers_nothing() {
        let (mut ui, settled, dropped) = text_and_drops();
        let Body::Markdown(doc) = &ui.file.body else { panic!("the note is Markdown") };
        let text = doc.source.clone();
        let mut editor = crate::frames::viewers::Editor::new(text.clone(), String::new());
        editor.sent = Some(zeroize::Zeroizing::new(text));
        ui.editor = Some(editor);
        let answer = theirs(&ui);
        settled.borrow_mut().push_back(answer);
        assert!(ui.pump());
        assert!(ui.editor.is_none() && !ui.has_text_offer() && !ui.set_aside);
        assert_eq!(*dropped.borrow(), ["reopen"]);
    }

    /// The head and the details both say 2,048 bytes.
    fn assert_new_size(ui: &Ui) {
        let size = crate::source::format_size(2048);
        assert!(ui.editor.is_none(), "nothing was typed since: the reader is back");
        assert!(ui.file.facts.ends_with(&size), "{}", ui.file.facts);
        assert_eq!(ui.file.details.size, size);
    }

    #[test]
    fn a_saved_text_has_its_new_size() {
        let (mut ui, settled) = text_on_its_way();
        settled.borrow_mut().push_back(Settled::Saved {
            id: ui.file.id.clone(),
            name: ui.file.name.clone(),
            body: ui.file.body.clone(),
            version: ui.file.version + 1,
            at: "09:41".into(),
            only_here: false,
        });
        assert!(ui.pump());
        assert_new_size(&ui);
    }

    #[test]
    fn a_text_that_waits_to_be_sent_has_its_new_size() {
        let (mut ui, settled) = text_on_its_way();
        settled.borrow_mut().push_back(Settled::Queued {
            body: ui.file.body.clone(),
            version: ui.file.version,
        });
        assert!(ui.pump());
        assert_new_size(&ui);
    }

    /// The question names the refused save, so a dropped edit drops that one; a question asked before anything was
    /// stored names none.
    #[test]
    fn only_the_save_the_question_is_about_is_noted() {
        let (mut ui, settled, asked) = live_asked();
        for refused in [None, Some("op-refused".to_string())] {
            settled.borrow_mut().push_back(Settled::Conflict(Conflict {
                from: String::new(),
                at: "09:14".into(),
                version: 8,
                refused: refused.clone(),
            }));
            assert!(ui.pump());
            assert!(asked.borrow().is_empty(), "nothing is noted before the question is answered");
            ui.office_close_over();
            assert_eq!(asked.borrow().first().cloned(), refused);
        }
    }

    /// A Keep both whose copy is ready after more typing leaves the first document open and unsaved.
    #[test]
    fn typing_after_keep_both_keeps_the_first_document_open() {
        let (mut ui, settled) = live();
        ui.office_save();
        let (id, name) = (ui.file.id.clone(), ui.file.name.clone());
        ui.office.edit.as_mut().expect("edit").content = 3;
        settled.borrow_mut().push_back(Settled::SavedRevision(SavedAt { revision: 1, content: 1 }));
        settled.borrow_mut().push_back(Settled::Saved {
            id: "the-copy".into(),
            name: "The copy.docx".into(),
            body: ui.file.body.clone(),
            version: 1,
            at: "09:41".into(),
            only_here: false,
        });
        assert!(ui.pump() && ui.pump());
        assert!(!ui.office_settle_save(), "that save is over");
        assert_eq!((&ui.file.id, &ui.file.name), (&id, &name));
        let edit = ui.office.edit.as_ref().expect("the editor stays");
        assert!(edit.unsaved() && !edit.saving);
        assert_eq!(ui.toast.as_deref(), Some(STILL_HERE));
    }

    /// A conflict whose editor is closed asks nothing: it is said, with where the refused save is.
    #[test]
    fn a_conflict_with_no_editor_is_said_and_asks_nothing() {
        let (mut ui, settled) = live();
        ui.office.edit = None;
        for (refused, words) in [(None, NOT_SAVED_BEHIND), (Some("op".to_string()), NOT_SAVED_BEHIND_KEPT)] {
            settled.borrow_mut().push_back(Settled::Conflict(Conflict {
                from: String::new(),
                at: "09:14".into(),
                version: 8,
                refused,
            }));
            assert!(ui.pump());
            assert!(ui.dialog.is_none() && ui.office.over.is_none());
            assert_eq!(ui.toast.as_deref(), Some(words));
        }
    }

    #[test]
    fn the_saved_revision_is_what_the_save_lands_as() {
        let (mut ui, settled) = live();
        ui.office_save();
        // Typed during the save, and the helper had serialised revision 1.
        ui.office.edit.as_mut().expect("edit").revision = 3;
        ui.office.edit.as_mut().expect("edit").content = 3;
        settled.borrow_mut().push_back(Settled::SavedRevision(SavedAt { revision: 1, content: 1 }));
        settled.borrow_mut().push_back(Settled::Saved {
            id: ui.file.id.clone(),
            name: ui.file.name.clone(),
            body: ui.file.body.clone(),
            version: 8,
            at: "09:41".into(),
            only_here: false,
        });
        assert!(ui.pump());
        assert!(ui.pump());
        assert!(ui.office_settle_save());
        let edit = ui.office.edit.as_ref().expect("edit");
        assert_eq!(edit.saved_revision, 1);
        assert_eq!(edit.saved_content, 1);
        assert!(edit.unsaved(), "revision 3 is still unsaved");
    }

    #[test]
    fn an_online_save_says_uploading_keeps_the_document_and_the_landing_flips_it_in_place() {
        use crate::frames::viewers::source::Body;
        let (mut ui, settled) = live();
        let mut doc = crate::frames::office::docs::DocBody::new(crate::frames::office::docs::docs_fixture::view(), "English (UK)");
        doc.view.zoom = 146;
        ui.file.body = Body::Doc(doc);
        let before = ui.file.body.clone();
        ui.office_save();
        settled.borrow_mut().push_back(Settled::Uploading {
            body: Body::OfficeState(crate::frames::office::states::StateBody::new(
                crate::frames::office::states::OfficeState::Opening,
                false,
            )),
            version: 7,
        });
        assert!(ui.pump());
        assert!(ui.office_settle_save());
        assert!(ui.file.body == before, "no Opening state: the live body stays, zoom 146");
        let edit = ui.office.edit.as_ref().expect("edit");
        assert!(edit.uploading && edit.queued.is_some());
        let words = crate::frames::office::edit::save::kept_words(edit, ui.file.version);
        assert!(words.ends_with("uploading\u{2026}"), "{words}");
        assert!(ui.toast.as_deref().is_some_and(|t| t.ends_with("uploading\u{2026}")));
        settled.borrow_mut().push_back(Settled::Landed { version: 9 });
        assert!(ui.pump());
        assert!(ui.file.body == before);
        let edit = ui.office.edit.as_ref().expect("edit");
        assert!(edit.queued.is_none() && !edit.uploading);
        assert_eq!(ui.file.version, 9);
        assert_eq!(crate::frames::office::edit::save::kept_words(edit, 9), "saved as version 9");
        assert_eq!(ui.toast.as_deref(), Some("Saved as version 9"));
    }

    /// [`live`] with the live Word document as the window's body: what a save keeps in place.
    fn live_doc() -> (Ui, Answers) {
        let (mut ui, settled) = live();
        let doc = crate::frames::office::docs::DocBody::new(
            crate::frames::office::docs::docs_fixture::view(),
            "English (UK)",
        );
        ui.file.body = Body::Doc(doc);
        (ui, settled)
    }

    /// The file of a save that was on its way is not here any more: the document stays open and says where that save is, or
    /// that nothing but the window holds it.
    #[test]
    fn a_save_whose_file_is_gone_says_where_it_is() {
        for (copy, typed_since, toast, status) in [
            (true, false, IN_FILES, "saved in Files as a new file"),
            (true, true, IN_FILES_TYPED_SINCE, "unsaved changes"),
            (false, false, NOT_HERE, "unsaved changes"),
            (false, true, NOT_HERE, "unsaved changes"),
        ] {
            let (mut ui, settled) = live_doc();
            let (id, version) = (ui.file.id.clone(), ui.file.version);
            ui.office_save();
            settled.borrow_mut().push_back(stored(version));
            assert!(ui.pump() && ui.office_settle_save());
            if typed_since {
                ui.office.edit.as_mut().expect("edit").content += 1;
            }
            settled.borrow_mut().push_back(Settled::NotHere { copy });
            assert!(ui.pump());
            assert_eq!((&ui.file.id, ui.toast.as_deref()), (&id, Some(toast)));
            let edit = ui.office.edit.as_ref().expect("the editor stays");
            assert!(edit.queued.is_none() && !edit.uploading);
            assert_eq!(crate::frames::office::edit::save::kept_words(edit, ui.file.version), status);
            assert_eq!(edit.unsaved(), typed_since || !copy, "copy {copy}, typed since {typed_since}");
        }
    }

    /// A save of a note that became a new file in Files, with and without something typed since.
    #[test]
    fn a_note_that_became_a_new_file_in_files_says_so() {
        assert_eq!(beside_words(Beside::NotYours, true), IN_FILES);
        assert_eq!(beside_words(Beside::NotYours, false), IN_FILES_TYPED_SINCE);
        assert_eq!(beside_words(Beside::Received, true), BESIDE);
        assert_eq!(beside_words(Beside::Received, false), BESIDE_TYPED_SINCE);
    }

    /// The answer of a stored save, as the engine words it: made from `version`.
    fn stored(version: u32) -> Settled {
        Settled::Uploading {
            body: Body::OfficeState(crate::frames::office::states::StateBody::new(
                crate::frames::office::states::OfficeState::Opening,
                false,
            )),
            version,
        }
    }

    /// mac-269: a landing older than the version on screen is a stale answer: it says nothing and moves nothing, and the
    /// log says what the server gave and what the line still names.
    #[test]
    fn a_landing_older_than_the_version_shown_says_nothing() {
        let (mut ui, settled) = live();
        ui.file.version = 5;
        ui.toast = None;
        let _ = crate::office_log::take_said();
        settled.borrow_mut().push_back(Settled::Landed { version: 4 });
        assert!(ui.pump());
        assert_eq!(ui.file.version, 5, "never a number lower than one already shown");
        assert_eq!(ui.toast, None, "no toast for a stale landing");
        assert_eq!(crate::office_log::take_said(), ["office save: save 0 landed as version 4, shown 5"]);
    }

    /// mac-269: a landing of an earlier save arrives while a newer save is being made. It moves the version; it is not the
    /// newer save's answer (the window would have said that save landed while it was still on its way).
    #[test]
    fn a_landing_while_a_newer_save_is_being_made_is_not_that_saves_answer() {
        let (mut ui, settled) = live_doc();
        ui.file.version = 3;
        ui.office_save();
        assert!(ui.office.edit.as_ref().is_some_and(|e| e.saving));
        settled.borrow_mut().push_back(Settled::Landed { version: 4 });
        assert!(ui.pump());
        assert_eq!(ui.file.version, 4);
        assert!(!ui.office_settle_save(), "the save on its way is still on its way");
        assert!(ui.office.edit.as_ref().is_some_and(|e| e.saving), "still saving");
        assert_eq!(ui.toast.as_deref(), Some("Saving\u{2026}"), "its own answer is the next word");
        // Its own answer: stored from 4, then landed as 5.
        settled.borrow_mut().push_back(stored(4));
        assert!(ui.pump() && ui.office_settle_save());
        let edit = ui.office.edit.as_ref().expect("edit");
        assert!(edit.uploading && edit.queued == Some(4), "labelled with the version the engine named");
        settled.borrow_mut().push_back(Settled::Landed { version: 5 });
        assert!(ui.pump());
        assert_eq!(ui.file.version, 5);
        assert_eq!(ui.toast.as_deref(), Some("Saved as version 5"));
        assert_eq!(
            crate::frames::office::edit::save::kept_words(ui.office.edit.as_ref().expect("edit"), ui.file.version),
            "saved as version 5"
        );
    }

    /// mac-269: a stored answer that names an older version than the one shown (it comes after a newer landing) does not
    /// take the label back.
    #[test]
    fn a_stored_answer_that_comes_after_a_newer_landing_does_not_take_the_label_back() {
        let (mut ui, settled) = live_doc();
        ui.file.version = 4;
        ui.office_save();
        settled.borrow_mut().push_back(stored(3));
        assert!(ui.pump());
        assert_eq!(ui.file.version, 4, "never a number lower than one already shown");
    }

    /// mac-269: the log's line for the VM run: the save's number in this opening, the version the server gave it, and the
    /// version the status line names, which are the same number when the window is right.
    #[test]
    fn the_landing_says_in_the_log_what_the_server_gave_and_what_is_shown() {
        let (mut ui, settled) = live_doc();
        ui.file.version = 3;
        ui.office_save();
        settled.borrow_mut().push_back(stored(3));
        assert!(ui.pump() && ui.office_settle_save());
        let _ = crate::office_log::take_said();
        settled.borrow_mut().push_back(Settled::Landed { version: 4 });
        assert!(ui.pump());
        assert_eq!(crate::office_log::take_said(), ["office save: save 1 landed as version 4, shown 4"]);
        assert_eq!(ui.toast.as_deref(), Some("Saved as version 4"));
    }

    #[test]
    fn a_conflict_from_the_engine_goes_to_the_documents_question() {
        let (mut ui, settled) = live();
        ui.office_save();
        assert!(ui.office.edit.as_ref().is_some_and(|e| e.saving));
        settled.borrow_mut().push_back(Settled::Conflict(Conflict {
            from: "Anna's iPhone".into(),
            at: "09:14".into(),
            version: 8,
            refused: None,
        }));
        assert!(ui.pump());
        assert!(matches!(ui.office.over, Some(Over::Conflict(_))));
        assert!(ui.dialog.is_none(), "the text editor's question is not asked");
        assert!(ui.office.edit.as_ref().is_some_and(|e| !e.saving && e.unsaved()));
    }
}
