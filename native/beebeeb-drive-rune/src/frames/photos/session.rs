//! Photos on a source that answers later (the engine's), and the window's poll.
//!
//! One path for both kinds of source. A source that answers in the call (a fixture) is drawn at once, as the board
//! draws it. A source that answers later (`PhotosSource::answers_later`) is only ASKED at the press: no photo
//! leaves, none comes back and no message says a change was made until the source said, per item, what Beebeeb or
//! this PC did ([`Ui::answered`], from [`poll`]). Items are found by id then, never by the place they had.
//!
//! Try again asks for exactly the items that were left, never "what is selected now".
//!
//! Whose: the moment the gate or the account changes, everything that names a photo goes, here on the window's
//! side ([`poll`]): the selection, the open photo, the message, what Undo holds, the device shown.

use rune::{El, Tx, col};

use super::source::{Answered, Kind, Left, Loaded, OriginalAnswer, PhotoId, Shape, Viewing};
use super::{Intent, Original, Toast, Ui, Viewer, icons};
use crate::State;
use crate::frames::files::dialogs::{Dialog, Purpose};
use crate::frames::files::shared_delete::Asked;
use crate::frames::files::source::ActionError;
use crate::shell::app::GateState;
use crate::source::DriveItem;
use crate::theme::tokens::Theme;
use crate::ui::view_state::{ViewState, try_again, view_state};

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;

/// What was asked for, in the words a refusal uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Trash,
    Restore,
    /// Keep on this PC (`true`) or stop keeping it.
    Keep(bool),
}

/// What Files' folder dialog is opened for, from Photos (`poll` opens it; the dialog hands its answer back through
/// [`Ui::folder_chosen`] and [`Ui::moved`]).
pub enum Pick {
    /// Add a folder… in Photo sources (DW-0604).
    Folder,
    /// Move… on these photos' files (DW-0409).
    Move(Vec<DriveItem>),
}

/// What the window keeps for a source that answers later. All of it is the session's.
#[derive(Default)]
pub struct Later {
    /// The gate and the account the last poll saw.
    seen: Option<(GateState, Option<String>)>,
    was_open: bool,
    /// The open photo a move to Trash was asked for, as it was at the press, and the one that comes in after it.
    open_trash: Option<(Viewing, Option<PhotoId>)>,
    /// A press on Add a folder… or Move… waits here for the poll, which opens Files' folder dialog over the window.
    pick: Option<Pick>,
    /// The shell's session gate was closed at the last poll (`shell::session_gate`): a source that answers later
    /// is not asked for a change. The second line; the source's own look at the session at the press is the first.
    closed: bool,
    /// The photo whose original was opened by itself because it has no picture to show (once per photo).
    auto_original: Option<PhotoId>,
    /// What Undo (Ctrl+Z) puts back: the photos the source said Beebeeb moved to Trash and that it can bring back.
    pub(super) undo: Vec<PhotoId>,
    /// The photos whose move to Trash was accepted and is not answered yet: Move… on one of them is refused, as in
    /// Files (the file is renamed on this PC while the request runs).
    trashing: Vec<PhotoId>,
    /// The photos a move to Trash was left for until the person said yes: the poll opens Files' question for them.
    ask: Vec<PhotoId>,
    /// How many answers of a selection's Keep are still to come: their failures are ONE message with a count.
    several: usize,
    /// A sync check finished and the library is to be read again: waits while a menu or a dialog is open, and while
    /// Photos is not on screen.
    reread_due: bool,
    /// When the window was first there for this session, until the source was asked to have Photos ready
    /// (`PhotosSource::ahead`), and whether that is done, or Photos was opened before it.
    ready_since: Option<std::time::Instant>,
    ahead: bool,
}

/// How often the window looks again while something is on its way.
const POLL_EVERY: std::time::Duration = std::time::Duration::from_millis(120);
/// How long the window is there before Photos is made ready behind it: the first list and its pictures go first.
const AHEAD_AFTER: std::time::Duration = std::time::Duration::from_millis(1500);

impl Ui {
    /// Asks for a move to Trash. `true`: asked (or, for a fixture, made). A refusal is said at once.
    fn ask_trash(&mut self, ids: &[PhotoId]) -> bool {
        let asked = if self.later.closed {
            Err(Left::Unavailable)
        } else {
            self.source.trash(ids)
        };
        match asked {
            Ok(()) => {
                if self.source.answers_later() {
                    let new: Vec<PhotoId> = ids
                        .iter()
                        .copied()
                        .filter(|id| !self.later.trashing.contains(id))
                        .collect();
                    self.later.trashing.extend(new);
                }
                true
            }
            Err(why) => {
                self.toast = Some(Toast::Left {
                    what: What::Trash,
                    why,
                    count: ids.len(),
                    again: ids.to_vec(),
                });
                false
            }
        }
    }

    /// These photos are not the account's to delete: said, with nothing asked and nothing to try again.
    fn not_ours_to_trash(&mut self, ids: &[PhotoId]) {
        let shared_itself = ids.iter().all(|id| self.source.shared_itself(*id));
        self.toast = Some(Toast::Left {
            what: What::Trash,
            why: if shared_itself { Left::SomebodyElses } else { Left::Failed },
            count: ids.len(),
            again: Vec::new(),
        });
    }

    /// The open photo, as it is now, and the one that comes in when it leaves.
    fn open_and_next(&self) -> Option<(Viewing, Option<PhotoId>)> {
        let viewer = self.viewer.as_ref().filter(|viewer| viewer.gone.is_none())?;
        let was = self.source.viewing(viewer.id)?;
        let at = was.strip.iter().position(|item| item.current).unwrap_or(0);
        let next = was
            .strip
            .get(at + 1)
            .or_else(|| at.checked_sub(1).and_then(|i| was.strip.get(i)))
            .map(|item| item.id);
        Some((was, next))
    }

    /// Trash on an open photo: no question, the next one comes in, Undo is offered.
    pub fn trash_open(&mut self) {
        let Some((was, next)) = self.open_and_next() else {
            return;
        };
        self.menu = None;
        if !self.source.can_trash(was.id) {
            return self.not_ours_to_trash(&[was.id]);
        }
        if !self.ask_trash(&[was.id]) {
            return;
        }
        if self.source.answers_later() {
            // Accepted, not done: the photo stays on the stage until the source says Beebeeb moved it.
            self.later.open_trash = Some((was, next));
            return;
        }
        self.left_the_stage(was, next);
    }

    /// "Moved to Trash", with Undo for those of `done` it can bring back; without it when it can bring back none. Returns
    /// what Undo is for.
    fn say_trashed(&mut self, done: &[PhotoId]) -> Vec<PhotoId> {
        let back: Vec<PhotoId> = done.iter().copied().filter(|id| self.source.can_restore(*id)).collect();
        self.toast = Some(if back.is_empty() {
            Toast::Words("Moved to Trash")
        } else {
            Toast::Trashed(back.clone())
        });
        back
    }

    /// The open photo was moved to Trash: the next one comes in, and Undo is offered where it can bring the photo back.
    fn left_the_stage(&mut self, was: Viewing, next: Option<PhotoId>) {
        self.selected.remove(&was.id);
        let undo_offered = !self.say_trashed(&[was.id]).is_empty();
        let next = next.filter(|next| self.source.holds(*next));
        match (next, &mut self.viewer) {
            (Some(next), Some(viewer)) => {
                viewer.id = next;
                viewer.original = Original::Preview;
                viewer.gone = undo_offered.then_some(was);
            }
            // The last one: back to the grid, where Undo is still offered.
            _ => {
                self.leave_the_stage();
            }
        }
        self.relayout();
    }

    /// Move to Trash on a selection. What is not the account's to delete stays selected; the others go.
    pub fn trash_selected(&mut self) {
        let (ids, left): (Vec<_>, Vec<_>) = self.selected_ids().into_iter().partition(|id| self.source.can_trash(*id));
        if !left.is_empty() {
            self.not_ours_to_trash(&left);
        }
        if ids.is_empty() || !self.ask_trash(&ids) {
            return;
        }
        // Accepted, not done: the tiles stay checked until the source says which Beebeeb moved.
        if self.source.answers_later() {
            return;
        }
        self.end_selecting();
        self.toast = Some(Toast::Trashed(ids));
        self.relayout();
    }

    /// Delete, in the question before a delete in somebody else's folder: as the press that was left for it.
    pub(crate) fn trash_agreed(&mut self, ids: &[PhotoId]) {
        match self.viewer.as_ref().filter(|viewer| viewer.gone.is_none()) {
            Some(viewer) if ids == [viewer.id] => self.trash_open(),
            _ => {
                self.ask_trash(ids);
            }
        }
    }

    /// Undo, Ctrl+Z: brings back what the message is about.
    pub fn undo(&mut self) -> bool {
        let ids = match &self.toast {
            Some(Toast::Trashed(ids)) => ids.clone(),
            _ if !self.later.undo.is_empty() => self.later.undo.clone(),
            _ => return false,
        };
        let asked = if self.later.closed {
            Err(Left::Unavailable)
        } else {
            self.source.restore(&ids)
        };
        if let Err(why) = asked {
            self.toast = Some(Toast::Left {
                what: What::Restore,
                why,
                count: ids.len(),
                again: ids,
            });
            return true;
        }
        self.toast = None;
        // Accepted, not done: the photos come back when the source says Beebeeb put them back.
        if self.source.answers_later() {
            self.later.undo.clear();
            return true;
        }
        if let Some(viewer) = &mut self.viewer
            && let Some(was) = viewer.gone.take()
        {
            viewer.id = was.id;
        }
        self.relayout();
        true
    }

    /// Offline: keeps the original on this PC; pressed again, asks to offer its removal.
    pub fn press_offline(&mut self) {
        let Some(id) = self.viewer.as_ref().map(|v| v.id) else {
            return;
        };
        if self.source.kept_offline(id) {
            self.ask(Intent::OfferRemoveFromPc(id));
        } else {
            self.keep(id, true);
        }
    }

    /// Asks for a Keep. `Ok(true)`: accepted, said when this PC answers; `Ok(false)`: made (a fixture).
    fn ask_keep(&mut self, id: PhotoId, keep: bool) -> Result<bool, Left> {
        if self.later.closed {
            return Err(Left::Unavailable);
        }
        self.source.keep_offline(id, keep)?;
        Ok(self.source.answers_later())
    }

    fn keep(&mut self, id: PhotoId, keep: bool) {
        let asked = if self.later.closed {
            Err(Left::Unavailable)
        } else {
            self.source.keep_offline(id, keep)
        };
        match asked {
            Err(why) => {
                self.toast = Some(Toast::Left {
                    what: What::Keep(keep),
                    why,
                    count: 1,
                    again: vec![id],
                });
            }
            // Accepted, not done: the message comes when this PC said it keeps it.
            Ok(()) if self.source.answers_later() => {}
            Ok(()) if keep => self.toast = Some(Toast::Kept),
            Ok(()) => {}
        }
    }

    /// Try again, on a message that says something was left: exactly the items it names.
    pub fn try_again(&mut self) {
        let Some(Toast::Left { what, again, .. }) = self.toast.clone() else {
            return;
        };
        if again.is_empty() {
            return;
        }
        self.toast = None;
        match what {
            What::Trash => {
                // The open photo among them: as a press on Trash over it.
                let open = self.open_and_next().filter(|(was, _)| again.contains(&was.id));
                if self.ask_trash(&again) {
                    match open {
                        Some(open) if self.source.answers_later() => self.later.open_trash = Some(open),
                        Some((was, next)) => self.left_the_stage(was, next),
                        None if self.source.answers_later() => {}
                        None => {
                            self.end_selecting();
                            self.toast = Some(Toast::Trashed(again));
                            self.relayout();
                        }
                    }
                }
            }
            What::Restore => {
                self.later.undo = again;
                self.undo();
            }
            What::Keep(keep) => self.keep(again[0], keep),
        }
    }

    /// A source that answers later said what a change did, per item.
    /// What the original's download did: the bar, the swap, or the preview kept.
    pub(super) fn original_answered(&mut self, answer: OriginalAnswer) {
        match answer {
            OriginalAnswer::Progress { id, done, total } => {
                if total == 0 {
                    return;
                }
                // The last byte is not "whole": the picture is swapped in at `Done`, once decoded.
                self.original_progress(id, done.min(total - 1), total);
            }
            OriginalAnswer::Done(id) => {
                let total = self.source.viewing(id).map_or(0, |viewing| viewing.original_bytes);
                self.original_progress(id, total, total);
            }
            OriginalAnswer::Failed(id) => {
                if let Some(viewer) = &mut self.viewer
                    && viewer.id == id
                {
                    // The preview stays.
                    viewer.original = Original::Preview;
                    self.toast = Some(Toast::Words(WORDS_ORIGINAL));
                }
            }
            OriginalAnswer::CannotShow(id) => {
                if let Some(viewer) = &mut self.viewer
                    && viewer.id == id
                {
                    // It came down; no picture could be made of it. The preview stays, and the words say so.
                    viewer.original = Original::Preview;
                    self.toast = Some(Toast::Words(WORDS_ORIGINAL_SHOW));
                }
            }
        }
    }

    /// A photo whose stored preview is settled as missing and which has no thumbnail shows nothing on the stage:
    /// its original is asked for (once per photo), unless it is one this PC cannot show. `true`: it was asked.
    pub(super) fn open_original_for_empty_stage(&mut self) -> bool {
        let Some(viewer) = &self.viewer else { return false };
        let id = viewer.id;
        if viewer.original != Original::Preview || viewer.gone.is_some() || self.later.auto_original == Some(id) {
            return false;
        }
        let Some(viewing) = self.source.viewing(id) else { return false };
        if viewing.kind != Kind::Photo
            || viewing.preview_format != "No preview"
            || self.source.original_refused(id).is_some()
            || self.source.thumbnail(id, Shape::Preview).is_some()
        {
            return false;
        }
        self.later.auto_original = Some(id);
        self.show_original();
        true
    }

    pub(super) fn answered(&mut self, answer: Answered) {
        let split = |items: &[(PhotoId, Option<Left>)]| {
            let done: Vec<PhotoId> = items
                .iter()
                .filter(|item| item.1.is_none())
                .map(|item| item.0)
                .collect();
            let left: Vec<(PhotoId, Left)> = items.iter().filter_map(|(id, why)| why.map(|why| (*id, why))).collect();
            (done, left)
        };
        match answer {
            Answered::Trashed(items) => {
                self.later.trashing.retain(|id| !items.iter().any(|item| item.0 == *id));
                let (done, mut left) = split(&items);
                // Asked about first: not a failure, its question says it.
                self.later
                    .ask
                    .extend(left.extract_if(.., |item| item.1 == Left::AskFirst).map(|item| item.0));
                let open = self
                    .later
                    .open_trash
                    .take_if(|(was, _)| items.iter().any(|item| item.0 == was.id));
                for id in &done {
                    self.selected.remove(id);
                }
                if self.selecting && self.selected.is_empty() && !done.is_empty() {
                    self.end_selecting();
                }
                if !done.is_empty() {
                    self.later.undo = self.say_trashed(&done);
                }
                match open {
                    // Still on the stage: it leaves now, as the board draws it.
                    Some((was, next))
                        if done.contains(&was.id)
                            && self
                                .viewer
                                .as_ref()
                                .is_some_and(|viewer| viewer.id == was.id && viewer.gone.is_none()) =>
                    {
                        self.left_the_stage(was, next);
                    }
                    _ => {
                        // An open photo that is no longer there (moved from the grid's menu, or stepped to).
                        if self
                            .viewer
                            .as_ref()
                            .is_some_and(|viewer| viewer.gone.is_none() && done.contains(&viewer.id))
                        {
                            self.leave_the_stage();
                        }
                    }
                }
                self.say_left(What::Trash, &left);
            }
            Answered::Restored(items) => {
                let (done, left) = split(&items);
                if let Some(viewer) = &mut self.viewer
                    && let Some(was) = viewer.gone.take_if(|was| done.contains(&was.id))
                {
                    viewer.id = was.id;
                }
                // Not put back: still in Trash, and still what Undo is for, but for what it cannot reach.
                self.later
                    .undo
                    .extend(left.iter().filter(|item| !matches!(item.1, Left::ForGood | Left::OwnersTrash)).map(|item| item.0));
                self.say_left(What::Restore, &left);
            }
            Answered::Kept { id, keep, left } => match left {
                Some(why) => {
                    let of_selection = self.later.several > 0;
                    self.later.several = self.later.several.saturating_sub(1);
                    match &mut self.toast {
                        // One more of the same selection: the message counts it.
                        Some(Toast::Left {
                            what: What::Keep(was),
                            count,
                            again,
                            ..
                        }) if of_selection && *was == keep && !again.contains(&id) => {
                            *count += 1;
                            again.push(id);
                        }
                        _ => {
                            self.toast = Some(Toast::Left {
                                what: What::Keep(keep),
                                why,
                                count: 1,
                                again: vec![id],
                            });
                        }
                    }
                }
                None if self.later.several > 0 => {
                    self.later.several -= 1;
                    if keep && self.viewer.as_ref().is_some_and(|viewer| viewer.id == id) {
                        self.toast = Some(Toast::Kept);
                    }
                }
                None if keep && self.viewer.as_ref().is_some_and(|viewer| viewer.id == id) => {
                    self.toast = Some(Toast::Kept);
                }
                None => {}
            },
        }
        self.relayout();
    }

    /// One message per answer: where some were left, that is the one (Ctrl+Z still undoes the rest). It counts and
    /// gives the reason of what asking again can change; where there is none of that, of the others.
    fn say_left(&mut self, what: What, left: &[(PhotoId, Left)]) {
        let again: Vec<(PhotoId, Left)> = left
            .iter()
            .copied()
            .filter(|item| !matches!(item.1, Left::Protected | Left::ForGood | Left::OwnersTrash | Left::SomebodyElses))
            .collect();
        let Some(first) = again.first().or(left.first()) else {
            return;
        };
        self.toast = Some(Toast::Left {
            what,
            why: first.1,
            count: if again.is_empty() { left.len() } else { again.len() },
            again: again.iter().map(|item| item.0).collect(),
        });
    }

    /// What the group asked of the shell, on a source that answers later: what this source can do is done, and a
    /// control whose work is not connected in this build says so instead of doing nothing.
    fn take_in_intents(&mut self) -> (bool, Vec<Intent>) {
        let intents = self.take_intents();
        let any = !intents.is_empty();
        let mut left_over = Vec::new();
        for intent in intents {
            match intent {
                // "On this PC", pressed again: it stops being kept (asked; said once this PC answered).
                Intent::OfferRemoveFromPc(id) => self.keep(id, false),
                // A selection: every photo is asked, the ones refused at the press are ONE message with a count, and the
                // answers that come later add to it instead of replacing it.
                Intent::KeepSeveral(ids) => {
                    let (mut left, mut waiting, mut made) = (Vec::new(), 0, false);
                    for id in ids {
                        match self.ask_keep(id, true) {
                            Err(why) => left.push((id, why)),
                            Ok(true) => waiting += 1,
                            Ok(false) => made = true,
                        }
                    }
                    self.toast = None;
                    self.later.several = waiting;
                    if made {
                        self.toast = Some(Toast::Kept);
                    }
                    self.say_left(What::Keep(true), &left);
                }
                // Kept in this window for as long as it is open.
                Intent::RememberAcross(_) => {}
                // The folder dialog of Files opens over the window at the next poll; its answer comes back as
                // `folder_chosen` / `moved`. What is not there to ask (no session, a photo that left) is said.
                Intent::AddFolder if self.later.closed => self.toast = Some(Toast::Words(WORDS_FOLDER)),
                Intent::AddFolder => self.later.pick = Some(Pick::Folder),
                // A move to Trash of one of them is still on its way: nothing is moved, as Files refuses it.
                Intent::Move(ids) if ids.iter().any(|id| self.later.trashing.contains(id)) => {
                    self.toast = Some(Toast::Words(WORDS_MOVE_IN_FLIGHT))
                }
                Intent::Move(ids) => match self.source.file_items(&ids) {
                    Some(items) if !items.is_empty() && !self.later.closed => self.later.pick = Some(Pick::Move(items)),
                    _ => self.toast = Some(Toast::Words(WORDS_MOVE)),
                },
                // Everything else goes to the route of its feature (`route.rs`), which has the State and Tx.
                other => left_over.push(other),
            }
        }
        (any, left_over)
    }

    /// The folder of Files that the dialog chose goes to Photo sources. What the Sources dialog's switches say now is
    /// kept first (the list changes when the engine answers, and a switch is by its place in it).
    pub fn folder_chosen(&mut self, folder_id: &str) {
        self.keep_the_switches();
        if !self.source.add_folder(folder_id) {
            self.toast = Some(Toast::Words(WORDS_FOLDER));
        }
        self.relayout();
    }

    /// Remove, on a folder row of Photo sources (DW-0604): out of the sources, nothing moved or deleted.
    pub fn remove_folder(&mut self, index: usize) {
        self.keep_the_switches();
        self.source.remove_folder(super::source::SourceRef::Folder(index));
        self.relayout();
    }

    /// The photos moved: the selection is over and the library is read again (a moved photo may have left a folder
    /// that Photos shows).
    pub fn moved(&mut self) {
        self.end_selecting();
        self.source.refresh();
        self.relayout();
    }

    /// The move was refused (not the name-taken case, which the dialog says itself).
    pub fn move_left(&mut self, why: ActionError) {
        self.toast = Some(Toast::Words(match why {
            ActionError::SomebodyElses => beebeeb_engine::drive_v2::status::SOMEBODY_ELSES,
            _ => WORDS_MOVE,
        }));
    }

    /// Done on the Sources dialog, without leaving it to the caller: only when that dialog is the open one.
    fn keep_the_switches(&mut self) {
        if matches!(self.dialog, Some(super::Dialog::Sources(_))) {
            self.confirm_dialog();
        }
    }

    /// Nothing that names a photo of the account that was here stays.
    fn end_session(&mut self) {
        self.later.pick = None;
        self.source.forget();
        self.selecting = false;
        self.selected.clear();
        self.cursor = None;
        self.menu = None;
        self.dialog = None;
        self.viewer = None;
        self.back_to = None;
        self.toast = None;
        self.filter = None;
        self.later.open_trash = None;
        self.later.trashing.clear();
        self.later.ask.clear();
        self.later.undo.clear();
        self.later.several = 0;
        self.later.ready_since = None;
        self.later.ahead = false;
        self.relayout();
    }

    /// Once a session, a moment after the window is there and before anybody opened Photos: the source has the library
    /// and the newest pictures ready. `shows`: signed in, unlocked, and the window on screen.
    /// `awaited`: the account's first file list is still on its way.
    fn make_ready(&mut self, shows: bool, awaited: bool, tx: &mut Tx) {
        // The account's first file list is not in yet: Photos is made ready once it is, also when it was before.
        if awaited {
            (self.later.ahead, self.later.ready_since) = (false, None);
            return;
        }
        if self.later.ahead || !shows || !self.source.answers_later() {
            return;
        }
        let there = self.later.ready_since.get_or_insert_with(std::time::Instant::now).elapsed();
        if there < AHEAD_AFTER {
            tx.wake_after(AHEAD_AFTER - there);
            return;
        }
        self.later.ahead = true;
        self.source.ahead();
    }
}

/// What is said when a folder could not be added, and when photos could not be moved.
const WORDS_FOLDER: &str = "Couldn\u{2019}t add that folder \u{00B7} not available right now";
const WORDS_ORIGINAL: &str = "Couldn\u{2019}t download the original";
/// The original came down and no picture could be made of it: said apart from a download that failed.
const WORDS_ORIGINAL_SHOW: &str = concat!("Couldn\u{2019}t show the original on ", beebeeb_engine::device_word!());
const WORDS_CHANGE: &str = "Couldn\u{2019}t change that folder";
/// Move… while a move to Trash of the photo is on its way: what did not happen, then Files' own sentence.
const WORDS_MOVE_IN_FLIGHT: &str = "Couldn\u{2019}t move. The last change is still on its way.";
const WORDS_MOVE: &str = "Couldn\u{2019}t move \u{00B7} not available right now";

impl Toast {
    /// The words of a message that says something was left.
    pub(super) fn left_words(what: What, why: Left, count: usize) -> String {
        if why == Left::InFlight {
            return "Still on its way \u{00B7} nothing was sent twice".into();
        }
        if why == Left::SomebodyElses {
            return beebeeb_engine::drive_v2::status::SOMEBODY_ELSES.into();
        }
        if why == Left::OwnersTrash {
            return "Couldn\u{2019}t put it back. It\u{2019}s in the owner\u{2019}s Trash, and only the owner can restore it."
                .into();
        }
        let several = count > 1;
        let base = match what {
            What::Trash if several => format!("Couldn\u{2019}t move {count} to Trash"),
            What::Trash => "Couldn\u{2019}t move to Trash".into(),
            What::Restore if several => format!("Couldn\u{2019}t put {count} back"),
            What::Restore => "Couldn\u{2019}t put it back".into(),
            What::Keep(true) if several => format!("Couldn\u{2019}t keep {count} on {device}", device = beebeeb_engine::device_word!()),
            What::Keep(true) => concat!("Couldn\u{2019}t keep it on ", beebeeb_engine::device_word!()).into(),
            What::Keep(false) if several => format!("Couldn\u{2019}t remove {count} from {device}", device = beebeeb_engine::device_word!()),
            What::Keep(false) => concat!("Couldn\u{2019}t remove it from ", beebeeb_engine::device_word!()).into(),
        };
        let reason = match why {
            Left::Offline => " \u{00B7} you\u{2019}re offline",
            Left::Protected => " \u{00B7} backups can\u{2019}t be changed here",
            Left::Unavailable => " \u{00B7} not available right now",
            Left::Failed | Left::InFlight | Left::ForGood | Left::OwnersTrash | Left::SomebodyElses | Left::AskFirst => "",
        };
        base + reason
    }

    /// Whether the message offers Try again.
    pub(super) fn can_retry(&self) -> bool {
        matches!(self, Toast::Left { why, again, .. } if !again.is_empty() && *why != Left::InFlight)
    }
}

/// The status line's words for an open item. A video that cannot be played here (no player or no playback on this
/// PC) says so instead of "Streaming"; one not started yet, or refused by the player (its bar says why),
/// is only a video.
pub(super) fn status(ui: &Ui, viewing: &Viewing) -> String {
    if ui.source.answers_later() && matches!(viewing.kind, super::source::Kind::Video(_)) {
        let started = ui.playing.as_ref().filter(|(id, _)| Some(*id) == ui.viewer.as_ref().map(|v| v.id));
        let refused = started.is_some_and(|(_, handle)| {
            let state = ui.playing_file.as_deref().and_then(|file| handle.state_of(file));
            state.is_some_and(|state| state.refused.is_some())
        });
        if refused {
            return "Video".into();
        }
        if !ui.viewer.as_ref().is_some_and(|v| ui.source.can_play_video(v.id)) {
            return "Video \u{00B7} playing it here is not available in this version yet".into();
        }
        if started.is_none() {
            return "Video".into();
        }
    }
    super::viewer::status(viewing)
}

/// "Link copied" said by Files' poll for a link the engine's source made on Photos' press (`files::link::poll` puts
/// it on the clipboard and sets Files' toast, which Photos does not draw): the same words over Photos, for as long as
/// Files' toast lives, unless Photos has a message of its own.
pub(super) fn link_toast(s: &State) -> Option<Toast> {
    (s.photos.toast.is_none() && s.live_toast() == Some(crate::frames::files::Toast::LinkCopied))
        .then_some(Toast::Words("Link copied"))
}

/// A sync check finished (`shell::host::poll`): what this PC knows of the account may have changed.
pub fn after_a_check(s: &mut State) {
    s.photos.later.reread_due = true;
    reread_if_free(s);
}

/// The read a finished check asked for, when the library is on screen and nothing is open over it: no menu, no dialog
/// (`after_a_check`, and every poll: a read that waited runs on the first poll after it closed). It reads every row of
/// the account, so with another section or no window on screen it waits: for the window to show, or for Photos to open.
fn reread_if_free(s: &mut State) {
    let ready = s.shell.app.gate() == GateState::Ready;
    let shown = s.sidebar_section == crate::ui::sidebar::SidebarSection::Photos && s.shell.main_is_shown();
    let ui = &mut s.photos;
    if ui.later.reread_due && ready && shown && ui.later.was_open && ui.menu.is_none() && ui.dialog.is_none() {
        ui.later.reread_due = false;
        ui.source.refresh();
    }
}

/// The library's place while there is none: what is going on, in words. `None`: there is a library; draw it.
pub(super) fn not_here_body(ui: &Ui, t: &Theme) -> Option<El> {
    let loaded = ui.source.loaded();
    let said = |title: &'static str, body: &'static str| ViewState::Empty {
        key: "ph-not-here",
        icon: &icons::PHOTOS,
        title,
        body,
        action: None,
    };
    let state = match loaded {
        Loaded::Ready => return None,
        Loaded::Loading => ViewState::Loading {
            words: concat!("Loading your photos\u{2026} Reading what ", beebeeb_engine::device_word!(), " knows of your Beebeeb."),
        },
        Loaded::SignedOut => said("Signed out", "Sign in to see your photos."),
        Loaded::SessionEnded => said("Your session ended", "Sign in again to see your photos."),
        Loaded::NothingSynced => said(
            concat!("Nothing has synced to ", beebeeb_engine::device_word!(), " yet"),
            concat!("Photos shows your photos and videos once ", beebeeb_engine::device_word!(), " has synced with Beebeeb."),
        ),
        Loaded::NotThisAccounts => said(
            concat!(beebeeb_engine::device_word_cap!(), " holds another account\u{2019}s files"),
            concat!("Photos shows your photos once ", beebeeb_engine::device_word!(), " has synced with your account."),
        ),
        Loaded::Failed => ViewState::Failed {
            key: "ph-not-here",
            title: "Couldn\u{2019}t load your photos",
            why: concat!("Beebeeb couldn\u{2019}t read the library on ", beebeeb_engine::device_word!(), "."),
            retry: Some(try_again("ph-not-here", t).on_press(|s: &mut State| s.photos.source.refresh())),
        },
    };
    let mut body = col().key("ph-body").grow(1.0);
    if loaded != Loaded::Loading {
        body = body.center();
    }
    body = body.child(view_state(state, t));
    if let Some(toast) = &ui.toast {
        body = body.child(super::overlay::toast_layer(toast, 24.0, true, t));
    }
    Some(body)
}

/// The window's poll (`shell::host::poll`): a gate or account change drops everything that names a photo at once,
/// on the window's side; the Photos section coming on screen asks for the library (the source decides whether it
/// is old); what arrived is taken in. `true`: something drawn changed.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let gate = (s.shell.app.gate(), s.shell.app.account().map(str::to_owned));
    let open = s.sidebar_section == crate::ui::sidebar::SidebarSection::Photos && gate.0 == GateState::Ready;
    // Asked of the shell's gate with the engine as it is now; kept for the presses until the next poll.
    let closed = !crate::shell::session_gate::open(s);
    reread_if_free(s);
    let shows = gate.0 == GateState::Ready && !closed && s.shell.main_is_shown();
    let awaited = super::grid::list_state(s) != super::grid::ListState::Here;
    let ui = &mut s.photos;
    ui.later.closed = closed && ui.source.answers_later();
    let mut changed = false;
    if ui.later.seen.as_ref() != Some(&gate) {
        if ui.later.seen.is_some() {
            ui.end_session();
            // The section must open again on the next poll so a new read starts.
            ui.later.was_open = false;
            ui.later.reread_due = false;
            changed = true;
        }
        ui.later.seen = Some(gate);
    }
    if open && !ui.later.was_open {
        if std::mem::take(&mut ui.later.reread_due) {
            ui.source.outdated();
        }
        ui.source.opened();
        ui.later.ahead = true;
        changed = true;
    }
    if !open && ui.later.was_open {
        ui.leave_the_section();
    }
    ui.later.was_open = open;
    ui.make_ready(shows, awaited, tx);
    let later = ui.source.answers_later();
    let mut left_over = Vec::new();
    if later {
        let (any, rest) = ui.take_in_intents();
        changed |= any;
        left_over = rest;
    }
    for intent in left_over {
        changed |= super::route::route(s, tx, intent);
    }
    let ui = &mut s.photos;
    // The tile the arrow keys are on, by its photo: a read that lands puts photos before it.
    let cursor_on = ui
        .cursor
        .and_then(|(day, index)| ui.source.photo(ui.filter, day, index))
        .map(|p| p.id);
    ui.source.on_screen(open);
    let pumped = ui.source.pump();
    // A folder change the engine refused (it answers after the press): said, not only logged.
    if later && ui.source.folder_refused() {
        ui.toast = Some(Toast::Words(WORDS_CHANGE));
        changed = true;
    }
    if pumped.busy {
        tx.wake_after(POLL_EVERY);
    }
    // A video this window started: the stage reads the player's state once it names the file, then the poll ends.
    let (settled, waiting) = ui.settle_playing();
    changed |= settled;
    if waiting {
        tx.wake_after(POLL_EVERY);
    }
    changed |= pumped.changed || !pumped.answered.is_empty() || !pumped.originals.is_empty();
    for answer in pumped.originals {
        ui.original_answered(answer);
    }
    // A picture that came in is drawn, and moves nothing: the days are cut again only when the library changed.
    let moved = pumped.changed && !pumped.only_pictures;
    if moved {
        ui.relayout();
        if later {
            ui.cursor = cursor_on.and_then(|id| ui.place_of(id));
        }
    }
    // An open photo with no stored preview and no thumbnail opens its original by itself, so the stage is a picture.
    // win-14: its download is asked in this same poll, while the photo it is for is still the one open (a later
    // poll could come only after a step, and download the photo before).
    if ui.open_original_for_empty_stage() {
        changed = true;
        if later {
            let (_, rest) = ui.take_in_intents();
            for intent in rest {
                super::route::route(s, tx, intent);
            }
        }
    }
    let ui = &mut s.photos;
    // What the changes did, first: an open photo that Beebeeb moved to Trash leaves the stage its own way.
    for answer in pumped.answered {
        ui.answered(answer);
    }
    if moved && later {
        // An open photo that is no longer in the library (it left some other way) closes, and a checked one is
        // no longer checked: a change asked for it would be refused for all of them.
        if ui
            .viewer
            .as_ref()
            .is_some_and(|viewer: &Viewer| viewer.gone.is_none() && !ui.source.holds(viewer.id))
        {
            ui.leave_the_stage();
        }
        let Ui { selected, source, .. } = ui;
        selected.retain(|id, _| source.holds(*id));
    }
    // On screen with nothing read and nothing on its way (the session moved on under an unchanged gate): read.
    if open && later && !pumped.busy && ui.source.loaded() == Loaded::Loading {
        ui.source.opened();
        changed = true;
    }
    // Add a folder… / Move… pressed: Files' folder dialog opens over the window.
    if let Some(pick) = s.photos.later.pick.take() {
        match pick {
            Pick::Folder => s.open_move_for(Vec::new(), Purpose::PhotosFolder),
            Pick::Move(items) => s.open_move_for(items, Purpose::PhotosMove),
        }
        changed = true;
    }
    // The question before a delete in somebody else's folder: not over something else that is open.
    if open
        && !s.photos.later.ask.is_empty()
        && s.free_for_a_question()
        && s.photos.dialog.is_none()
        && s.photos.menu.is_none()
    {
        let ids = std::mem::take(&mut s.photos.later.ask);
        s.actions.dialog = Some(Dialog::SharedDelete(Asked::Photos(ids)));
        changed = true;
    }
    changed
}
