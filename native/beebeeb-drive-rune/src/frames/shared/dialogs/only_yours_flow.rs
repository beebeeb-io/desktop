//! The question about files only the person can open yet, as it runs: when it opens by itself, what each answer does,
//! and what the engine's answers change in it. What it shows and its words are `only_yours`; its picture is
//! `only_yours_view`.
//!
//! Must not: share anything but what is ticked in the question that shows, or start a share without its button.

use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, Mutex};

use beebeeb_engine::app::shares_api::{OnlyYours, OnlyYoursItem, ShareRefused, Shared, WhyNot};
use rune::Tx;

use super::Dialog;
use super::only_yours::{self, Ask, Banner, Held, Screen};
use crate::State;
use crate::frames::shared::SharedUi;
use crate::shell::app::GateState;
use crate::shell::tray::NotShared;

/// A batch is asked about when nothing came in for this long, or its oldest item waits this long, in seconds.
const QUIET_SECS: i64 = 30;
const LONGEST_SECS: i64 = 10 * 60;

/// What was worked out, with the source's answers it was worked out from.
type KnownFor = ((u64, Option<u64>), Arc<Known>);

/// What the shell and the poll keep about the question beside its dialog.
#[derive(Default)]
pub struct Waiting {
    /// The items the person was told about in this session, by the question or by a notification.
    told: BTreeSet<String>,
    /// The source's items (`SharedSource::only_yours_mark`) that were all told about, when last looked at.
    all_told: Option<u64>,
    /// What the clock and the rows ask of the items, for the source's answers it was worked out from (`SharedUi::known`).
    known: Mutex<Option<KnownFor>>,
    /// A notification is due (`SharedUi::take_only_yours_notice`).
    notice: bool,
    /// The person asked for the question (the notification, "Review…"): it opens as soon as it can.
    review: bool,
    /// The window has the keyboard.
    pub front: bool,
    /// What the toast says (`files::Toast::OnlyYours`).
    pub toast: String,
}

/// What is asked of the items at every poll and at every frame: there may be thousands of them.
struct Known {
    /// The files of each shared folder that wait for an answer.
    waiting: Vec<NotShared>,
    /// The items nobody but the person has ([`only_the_persons`]), whether they are shared by themselves or not.
    persons: HashSet<String>,
}

/// Asked about by itself: it can be shared, and it was not answered "Not now".
fn askable(item: &OnlyYoursItem) -> bool {
    !item.not_now && item.can_share.is_ok()
}

/// A folder as the question asks about it: without what was answered "Not now". `None`: nothing to ask.
fn asked_of(folder: &OnlyYours) -> Option<OnlyYours> {
    let mut shown = folder.clone();
    shown.items.retain(|item| !item.not_now);
    shown.items.iter().any(askable).then_some(shown)
}

/// One noted item: noted again later, it is another one.
fn told_key(root: &str, item: &OnlyYoursItem) -> String {
    format!("{root}:{}:{}", item.id, item.added_at.unwrap_or(0))
}

/// How long the batch of items that came in at these times still waits; `None`: it is ready.
fn batch_waits(added: &[i64], now: i64) -> Option<i64> {
    let (newest, oldest) = (added.iter().max()?, added.iter().min()?);
    // A clock that was set back: no time to wait for.
    if *newest > now {
        return None;
    }
    let left = (QUIET_SECS - (now - newest)).min(LONGEST_SECS - (now - oldest));
    (left > 0).then_some(left)
}

/// What the details of an item in a shared folder say of who can open it.
pub struct Note {
    pub line: String,
    /// The button's words and the folder its question is about; `None`: it can't be shared now.
    pub share: Option<(String, String)>,
    /// Beside "Shared" in the details; `None`: what stands there is right.
    pub shared: Option<String>,
}

/// Nobody but the person has it: not what somebody else added.
fn only_the_persons(item: &OnlyYoursItem) -> bool {
    !matches!(item.can_share, Err(WhyNot::AddedBySomebodyElse(_)))
}

impl SharedUi {
    /// The person asked for the question (a click on the notification, "Review…").
    pub fn review_only_yours(&mut self) {
        self.waiting.review = true;
    }

    /// Whether a notification about files not shared yet is due; once.
    pub fn take_only_yours_notice(&mut self) -> bool {
        std::mem::take(&mut self.waiting.notice)
    }

    /// Another account: what the person was told is not about it.
    pub(crate) fn forget_only_yours(&mut self) {
        let front = self.waiting.front;
        self.waiting = Waiting { front, ..Waiting::default() };
    }

    /// What is asked of the items at every poll and at every frame, worked out once per answer of the source. A source
    /// that cannot say when its items change is asked each time.
    fn known(&self) -> Arc<Known> {
        let read = || {
            let folders = self.source.only_yours();
            let waiting = folders.iter().filter_map(|folder| {
                let files = folder.items.iter().filter(|item| askable(item)).count();
                (files > 0).then(|| NotShared {
                    folder: folder.folder_name.clone(),
                    files: u32::try_from(files).unwrap_or(u32::MAX),
                    somebody_else: folder.items.iter().any(|item| askable(item) && self.others_may_open(item)),
                })
            });
            let items = folders.iter().flat_map(|folder| &folder.items);
            Arc::new(Known {
                waiting: waiting.collect(),
                persons: items.filter(|item| only_the_persons(item)).map(|item| item.id.clone()).collect(),
            })
        };
        let Some(mark) = self.source.only_yours_mark() else {
            return read();
        };
        // Whether an item is shared by itself is in the lists.
        let of = (mark, self.source.rev());
        let mut held = self.waiting.known.lock().unwrap_or_else(|e| e.into_inner());
        match held.as_ref() {
            Some((have, known)) if *have == of => known.clone(),
            _ => {
                let known = read();
                *held = Some((of, known.clone()));
                known
            }
        }
    }

    /// The files of each shared folder that wait for an answer, for the line by the clock (DW-0532), with whether
    /// somebody may have opened one of them already.
    pub fn only_yours_by_the_clock(&self) -> Vec<NotShared> {
        self.known().waiting.clone()
    }

    /// The line in the window about files that wait for an answer (DW-0533); `None`: nothing waits.
    pub fn only_yours_line(&self) -> Option<String> {
        let known = self.known();
        let count = known.waiting.iter().map(|one| one.files as usize).sum();
        let others = known.waiting.iter().any(|one| one.somebody_else);
        match known.waiting.as_slice() {
            [] => None,
            [one] => Some(only_yours::waiting_line(count, Some(&one.folder), 1, others)),
            folders => Some(only_yours::waiting_line(count, None, folders.len(), others)),
        }
    }

    /// Somebody may be able to open it already: a moved item where it was before, one that is shared by itself or has a
    /// link of its own, and one of which that is not known. "Only you" is not said then.
    fn others_may_open(&self, item: &OnlyYoursItem) -> bool {
        item.moved || self.source.shared_by_itself(&item.id) != Some(false)
    }

    /// The item with its shared folder, while its members cannot open it.
    fn only_yours_item(&self, id: &str) -> Option<(&OnlyYours, &OnlyYoursItem)> {
        self.source
            .only_yours()
            .iter()
            .find_map(|folder| folder.items.iter().find(|item| item.id == id).map(|item| (folder, item)))
    }

    /// Whether the row of this item in Files says "Only you", also after "Not now": never for an item that is shared by
    /// itself or has a link of its own, nor while that is not known. Only the rows in view ask, and nothing is read.
    pub fn is_only_yours(&self, id: &str) -> bool {
        !self.source.only_yours().is_empty()
            && self.known().persons.contains(id)
            && self.source.shared_by_itself(id) == Some(false)
    }

    /// What the details of this item say; `None`: its folder's members can open it, or it is in no shared folder.
    pub fn only_yours_note(&self, id: &str) -> Option<Note> {
        let (folder, item) = self.only_yours_item(id)?;
        // Shared by itself already, or not known: "Only you" would not be true.
        let alone = self.source.shared_by_itself(id) == Some(false);
        let others = self.snapshot().people.iter().find(|share| share.id == id).map(|share| share.names.clone());
        let line = match &item.can_share {
            Ok(()) if item.moved || !alone => {
                format!("The people in {} can't open this until you share it.", folder.folder_name)
            }
            Ok(()) => "Only you can open this until you share it.".to_string(),
            Err(WhyNot::Uploading) if alone => {
                "Only you can open this. You can share it when it is uploaded.".to_string()
            }
            Err(why) => only_yours::why_not(why),
        };
        let share = item
            .can_share
            .is_ok()
            .then(|| (only_yours::share_with_words(folder.people.len(), folder.by_link), folder.root_id.clone()));
        let shared = others.or_else(|| (alone && only_the_persons(item)).then(|| only_yours::MARK.to_string()));
        Some(Note { line, share, shared })
    }

    /// "3 files not shared yet" on the folder's row in Shared (DW-0525b): everything its window People lists under
    /// "Only you can open".
    pub fn only_yours_pill(&self, root_id: &str) -> Option<String> {
        let folder = self.source.only_yours().iter().find(|folder| folder.root_id == root_id)?;
        (!folder.items.is_empty()).then(|| only_yours::not_shared_yet(&folder.items))
    }

    /// Opens the question, one folder after the other. `false`: there is nothing to ask.
    pub fn open_only_yours(&mut self) -> bool {
        let folders: Vec<OnlyYours> = self.source.only_yours().iter().filter_map(asked_of).collect();
        if folders.is_empty() {
            return false;
        }
        for folder in &folders {
            for item in folder.items.iter().filter(|item| askable(item)) {
                self.waiting.told.insert(told_key(&folder.root_id, item));
            }
        }
        self.waiting.notice = false;
        self.open_dialog(Dialog::OnlyYours);
        self.fields.only_yours = Held {
            asks: folders.into_iter().map(Ask::all_ticked).collect(),
            ..Held::default()
        };
        true
    }

    /// The question about one folder, from its window People: with what was answered "Not now" too.
    pub fn open_only_yours_of(&mut self, root_id: &str) -> bool {
        let Some(folder) = self.source.only_yours_of(root_id).filter(|folder| !folder.items.is_empty()) else {
            return false;
        };
        self.open_dialog(Dialog::OnlyYours);
        self.fields.only_yours = Held {
            from_people: true,
            ..Held::single(folder)
        };
        true
    }

    /// Share: sends exactly what is ticked in the folder that shows. Nothing while a share is out, or while the list is
    /// read again.
    pub fn only_yours_share(&mut self) {
        let held = &mut self.fields.only_yours;
        if held.busy || held.wait.is_some() {
            return;
        }
        let Some(ask) = held.asks.get(held.at).filter(|ask| !ask.none_chosen()) else {
            return;
        };
        held.banner = None;
        if self.source.share_these(&ask.shown.root_id, &ask.chosen_ids(), &ask.shown) {
            held.busy = true;
            held.screen = Screen::Busy;
        } else {
            held.banner = Some(Banner::Failed);
        }
    }

    /// Not now: written down for what the question shows of this folder (what still uploads, or has a name that can't be
    /// read yet, was no choice), then the next folder, or the dialog closes. Returns the line that says so.
    fn only_yours_not_now(&mut self) -> Option<String> {
        self.fields.access_menu = None;
        let held = &self.fields.only_yours;
        if held.busy {
            return None;
        }
        let line = held.current().map(only_yours::not_shared_line);
        if let Some(ask) = held.current() {
            let ids: Vec<String> = ask
                .shown
                .items
                .iter()
                // Can be shared later: that was no choice. What never can be here is not shown again.
                .filter(|item| !matches!(item.can_share, Err(WhyNot::Uploading | WhyNot::NameUnreadable)))
                .map(|item| item.id.clone())
                .chain(ask.left_out.iter().cloned())
                .collect();
            let root = ask.shown.root_id.clone();
            self.source.only_yours_not_now(&root, &ids);
        }
        self.next_only_yours();
        line
    }

    /// The next folder's question, or the dialog closes.
    fn next_only_yours(&mut self) {
        if self.fields.only_yours.last() {
            self.close_dialog();
        } else {
            let held = &mut self.fields.only_yours;
            *held = Held {
                asks: std::mem::take(&mut held.asks),
                at: held.at + 1,
                from_people: held.from_people,
                ..Held::default()
            };
        }
    }

    /// The engine's answer to a Share of the folder `root`; `rev`: the source's list when it came in, so that only a
    /// list read after it counts. Returns the words of the toast.
    pub fn only_yours_answered(&mut self, root: &str, result: Result<Shared, ShareRefused>, rev: u64) -> Option<String> {
        let held = &mut self.fields.only_yours;
        let here = matches!(self.dialog, Some(Dialog::OnlyYours))
            && held.busy
            && held.current().is_some_and(|ask| ask.shown.root_id == root);
        if !here {
            // Another folder's question, or none: only that it went is said, and how many.
            return match result {
                Ok(done) if done.not_shared.is_empty() && done.unknown.is_empty() && !done.shared.is_empty() => {
                    Some(only_yours::count_line(done.shared.len()))
                }
                _ => None,
            };
        }
        held.busy = false;
        held.screen = Screen::Ask;
        match result {
            Ok(done) if !done.unknown.is_empty() => {
                if let Some(ask) = held.current_mut() {
                    ask.take_shared(&done.shared);
                }
                held.screen = Screen::Unanswered;
                held.wait = Some(rev);
                None
            }
            Ok(done) => self.only_yours_landed(&done.shared, &done.not_shared, done.dropped),
            Err(ShareRefused::Changed) => {
                held.banner = Some(Banner::FilesChanged);
                held.wait = Some(rev);
                None
            }
            Err(ShareRefused::Offline) => {
                held.banner = Some(Banner::Offline);
                None
            }
            Err(ShareRefused::Refused) => {
                held.banner = Some(Banner::Failed);
                None
            }
            Err(ShareRefused::NotSignedIn | ShareRefused::SessionEnded) => {
                self.close_dialog();
                None
            }
        }
    }

    /// These items of the folder that shows are shared, those are not. All of them shared: its line, and the next
    /// folder.
    fn only_yours_landed(&mut self, shared: &[String], left: &[String], dropped: bool) -> Option<String> {
        let held = &mut self.fields.only_yours;
        let ask = held.current_mut()?;
        ask.take_shared(shared);
        if left.is_empty() {
            let line = only_yours::shared_line(&ask.done, &ask.shown.people, ask.shown.by_link);
            let (root, left_out) = (ask.shown.root_id.clone(), std::mem::take(&mut ask.left_out));
            if !left_out.is_empty() {
                // Left out before a first part went: the engine saw only the rest.
                self.source.only_yours_not_now(&root, &left_out);
            }
            self.next_only_yours();
            return Some(line);
        }
        if ask.done.is_empty() {
            held.banner = Some(if dropped { Banner::Dropped } else { Banner::Failed });
            return None;
        }
        ask.keep_only(left);
        let (shared, of) = (ask.done.len(), ask.done.len() + left.len());
        held.banner = Some(Banner::Part { shared, of });
        None
    }

    /// The list was read again after a refusal or a share without an answer: the question goes on with it.
    fn only_yours_read_again(&mut self) -> (bool, Option<String>) {
        let rev = self.source.only_yours_rev();
        if !self.fields.only_yours.wait.is_some_and(|waits_for| rev > waits_for) {
            return (false, None);
        }
        let held = &mut self.fields.only_yours;
        let unanswered = held.screen == Screen::Unanswered;
        if self.source.only_yours_failed() {
            if unanswered {
                // Still not known: the next read may say it.
                held.wait = Some(rev);
            } else {
                held.wait = None;
                held.banner = Some(Banner::Offline);
            }
            return (true, None);
        }
        held.wait = None;
        let Some(ask) = held.current() else {
            self.close_dialog();
            return (true, None);
        };
        let folder = self.source.only_yours().iter().find(|folder| folder.root_id == ask.shown.root_id);
        if unanswered {
            let Some(folder) = folder else {
                // Nothing of it is owed any more, or the folder is not shared any more: which of the two is not known,
                // so nothing is said to be shared.
                self.next_only_yours();
                return (true, None);
            };
            let owed: HashSet<&String> = folder.items.iter().map(|item| &item.id).collect();
            let chosen: HashSet<String> = ask.chosen_ids().into_iter().collect();
            // The engine did not get to write down what was left out, since it did not know the answer. What could not
            // be shared was no choice.
            let left_out: Vec<String> = ask
                .shown
                .items
                .iter()
                .filter(|item| item.can_share.is_ok() && !chosen.contains(&item.id))
                .map(|item| item.id.clone())
                .collect();
            let (left, shared): (Vec<String>, Vec<String>) =
                ask.chosen_ids().into_iter().partition(|id| owed.contains(id));
            held.screen = Screen::Ask;
            if left.is_empty()
                && let Some(ask) = held.current_mut()
            {
                ask.left_out.extend(left_out);
            }
            let line = self.only_yours_landed(&shared, &left, true);
            return (true, line);
        }
        let fresh = match folder {
            Some(folder) if held.from_people => Some(folder.clone()).filter(|folder| !folder.items.is_empty()),
            Some(folder) => asked_of(folder),
            None => None,
        };
        let Some(fresh) = fresh else {
            self.next_only_yours();
            return (true, None);
        };
        held.take_fresh(fresh);
        (true, None)
    }
}

/// Enter on the question, whatever has the keyboard, and Escape: Not now; nothing while a share is out; without an
/// answer the dialog closes, and nothing is written down about files whose state is not known.
pub(crate) fn enter(s: &mut State, tx: &mut Tx) {
    if s.frames.shared.fields.only_yours.screen == Screen::Unanswered {
        s.frames.shared.close_dialog();
        return;
    }
    if let Some(line) = s.frames.shared.only_yours_not_now() {
        say(s, line, tx);
    }
}

fn say(s: &mut State, line: String, tx: &mut Tx) {
    s.frames.shared.waiting.toast = line;
    s.show_toast(crate::frames::files::Toast::OnlyYours, tx);
}

/// The window's poll, after the source took in what arrived: a Share's answer, a list that was read again, and the
/// question or the notification for what came in. `true`: something drawn changed.
pub(crate) fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let mut changed = false;
    while let Some((root, result, rev)) = s.frames.shared.source.take_shared_answer() {
        if let Some(line) = s.frames.shared.only_yours_answered(&root, result, rev) {
            say(s, line, tx);
        }
        changed = true;
    }
    if matches!(s.frames.shared.dialog, Some(Dialog::OnlyYours)) {
        let (moved, line) = s.frames.shared.only_yours_read_again();
        if let Some(line) = line {
            say(s, line, tx);
        }
        // What comes in while a question is open is the next one's.
        return changed | moved;
    }
    if s.shell.app.gate() != GateState::Ready
        || crate::shell::registry::covered(s)
        || s.frames.shared.source.only_yours_reading()
        || s.frames.shared.source.only_yours_rev() == 0
    {
        return changed;
    }
    let free = !s.reread_waits()
        && s.viewer.ui.is_none()
        && s.viewer.leave.is_none()
        && s.guide.step.is_none()
        && s.frames.shared.dialog.is_none()
        && s.frames.shared.menu.is_none();
    if s.frames.shared.waiting.review && free {
        s.frames.shared.waiting.review = false;
        return s.frames.shared.open_only_yours() | changed;
    }
    let ui = &mut s.frames.shared;
    // The person was told about all of these: nothing to look for until the source has others.
    let mark = ui.source.only_yours_mark();
    if mark.is_some() && ui.waiting.all_told == mark {
        return changed;
    }
    let untold: Vec<(String, Option<i64>)> = ui
        .source
        .only_yours()
        .iter()
        .flat_map(|folder| {
            folder
                .items
                .iter()
                .filter(|item| askable(item))
                .map(|item| (told_key(&folder.root_id, item), item.added_at))
        })
        .filter(|(key, _)| !ui.waiting.told.contains(key))
        .collect();
    if untold.is_empty() {
        ui.waiting.all_told = mark;
        return changed;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(i64::MAX));
    // What was in the folder already has no time to wait for: what is still coming in sets it.
    let added: Vec<i64> = untold.iter().filter_map(|(_, at)| *at).collect();
    if let Some(secs) = batch_waits(&added, now) {
        tx.wake_after(std::time::Duration::from_secs(secs.unsigned_abs()));
        return changed;
    }
    if ui.waiting.front && free {
        return ui.open_only_yours() | changed;
    }
    ui.waiting.told.extend(untold.into_iter().map(|(key, _)| key));
    ui.waiting.notice = true;
    changed
}

#[cfg(test)]
mod tests {
    use super::batch_waits;

    #[test]
    fn a_batch_waits_for_thirty_quiet_seconds_and_ten_minutes_at_most() {
        assert_eq!(batch_waits(&[100, 110], 115), Some(25));
        assert_eq!(batch_waits(&[100, 110], 140), None);
        assert_eq!(batch_waits(&[100, 690], 695), Some(5));
        assert_eq!(batch_waits(&[100, 699], 700), None);
        assert_eq!(batch_waits(&[0], 700), None);
        assert_eq!(batch_waits(&[900], 700), None);
        assert_eq!(batch_waits(&[], 700), None);
    }
}
