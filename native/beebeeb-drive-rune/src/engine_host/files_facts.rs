//! What the Files window says beside its list, on the real engine: [`Facts`], the part of `EngineFilesSource`
//! behind `counts`, `storage_split`, `sort_of`, `set_sort` and `changed_label`.
//!
//! - `counts`: files kept on this PC, from the signed-in account's local state ([`Engine::files_facts_since`]). The two
//!   other counts (shares that wait for an answer, items in Trash) are not known here: the engine has no count
//!   call for either, and counting means listing and decrypting each from Beebeeb, which a badge must not do.
//!   They are 0, and the sidebar draws no badge for 0.
//! - `storage_split`: the bytes of files, of photos and videos, and of Backups, from the same read.
//! - `sort_of` / `set_sort`: each folder's sort, kept here in memory for the session (the engine has no setting
//!   for it): a folder keeps its sort for as long as the account is signed in and the app runs.
//! - `changed_label`: "Just now" for an item changed within the last minute, from the row's own time. [`JustNow`]
//!   remembers when the words stop being true, so the window can be woken then: it does not draw by itself.
//!
//! When it reads: never from a draw. `counts` and `storage_split` only hand out what is held and note that it is
//! wanted; [`Facts::pump`] (the window's poll, through `FilesSource::changes`) starts the read, on a worker: the
//! first time it is wanted in a session, after a change this source made was answered, and when the engine's sync
//! word changes (something synced), except from "Up to date" to "Checking": nothing has synced yet, and the end of
//! that check is a word change of its own. The end still asks, changed or not: the window's view carries no count
//! of the engine's changes, and a file deleted in Explorer passes through "Checking" alone. What is asked with is the
//! number of the last read, so the worker reads the rows only when one of them changed since. A read that fails keeps
//! nothing and is tried again at the next of those.
//!
//! Whose: what is held carries the session AND the account it was read under. A look under another drops it, the
//! sorts with it; an answer that lands under another is dropped.
//!
//! Must not: log a name, an id or a figure.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use beebeeb_engine::app::files_facts_api::{FactsRead, FilesFacts};
use beebeeb_engine::app::{CredentialStores, Engine};
use chrono::{DateTime, TimeDelta, Utc};

use super::stamp::{Stamp, stamp};
use super::{log, sync};
use crate::frames::files::Sort;
use crate::frames::files::source::{Counts, StorageSplit};
use crate::source::DriveItem;
use crate::ui::status_line as words;

#[cfg(test)]
#[path = "files_facts_tests.rs"]
mod tests;

/// An item changed this recently reads "Just now".
const JUST_NOW_SECONDS: i64 = 60;

/// The wake for the end of "Just now" is this much late, so the wall clock is past the end when it rings.
const WAKE_SLACK: Duration = Duration::from_millis(50);

/// See the module's doc.
pub struct Facts<C: CredentialStores> {
    engine: Arc<Engine<C>>,
    answers: mpsc::Sender<(Stamp, Option<FactsRead>)>,
    inbox: mpsc::Receiver<(Stamp, Option<FactsRead>)>,
    /// The session and account the last look saw: when they move, everything held goes.
    seen: Option<Stamp>,
    held: Option<FilesFacts>,
    /// The number `held` was read at. It goes with `held`.
    mark: Option<i64>,
    /// A draw asked for a figure since the last pump.
    wanted: Cell<bool>,
    /// A read is on its way.
    reading: bool,
    /// What is held is older than something that happened: read again.
    old: bool,
    /// Part of that is a change made here: it is read at once, also while files are on their way.
    made_here: bool,
    /// The engine's sync word at the last pump.
    word: Option<&'static str>,
    /// Each folder's sort (`None`: the root), for this session.
    sorts: HashMap<Option<String>, Sort>,
    /// Test builds only: the next read waits on its worker for the first before it asks the engine anything, and
    /// says on the second that its answer is in the inbox.
    #[cfg(test)]
    next_read: Option<(mpsc::Receiver<()>, mpsc::Sender<()>)>,
}

impl<C: CredentialStores> Facts<C> {
    /// Starts no thread and reads nothing.
    pub fn new(engine: Arc<Engine<C>>) -> Self {
        let (answers, inbox) = mpsc::channel();
        Self {
            engine,
            answers,
            inbox,
            seen: None,
            held: None,
            mark: None,
            wanted: Cell::new(false),
            reading: false,
            old: true,
            made_here: false,
            word: None,
            sorts: HashMap::new(),
            #[cfg(test)]
            next_read: None,
        }
    }

    /// What is held, if it is the session's and the account's that are here now.
    fn current(&self) -> Option<&FilesFacts> {
        self.wanted.set(true);
        let now = stamp(&self.engine);
        self.held
            .as_ref()
            .filter(|facts| self.engine.has_session() && self.seen.as_ref() == Some(&now) && facts.session == now.0)
    }

    pub fn counts(&self) -> Option<Counts> {
        self.current().map(|facts| Counts {
            shared_waiting: 0,
            trash: 0,
            available_offline: facts.available_offline,
        })
    }

    pub fn storage_split(&self) -> Option<StorageSplit> {
        self.current().map(|facts| StorageSplit {
            files_bytes: facts.files_bytes,
            photos_bytes: facts.photos_bytes,
            backups_bytes: facts.backups_bytes,
        })
    }

    pub fn sort_of(&self, folder: Option<&str>) -> Option<Sort> {
        if !self.engine.has_session() || self.seen.as_ref() != Some(&stamp(&self.engine)) {
            return None;
        }
        self.sorts.get(&folder.map(str::to_string)).copied()
    }

    pub fn set_sort(&mut self, folder: Option<&str>, sort: Sort) {
        let now = stamp(&self.engine);
        self.look(&now);
        // Signed out it is kept for nobody: `sort_of` answers nothing, and a sign-in is another session.
        self.sorts.insert(folder.map(str::to_string), sort);
    }

    /// The session or the account is not the one the last look saw: nothing of the earlier one is kept.
    fn look(&mut self, now: &Stamp) {
        if self.seen.as_ref() == Some(now) {
            return;
        }
        self.seen = Some(now.clone());
        self.held = None;
        self.mark = None;
        self.sorts.clear();
        self.old = true;
        // A read that is on its way is the earlier session's: its answer will be dropped.
        self.reading = false;
    }

    /// The window's poll. `changed`: a change this source made was answered since the last call. `true`: a figure
    /// the window draws may have changed.
    pub fn pump(&mut self, changed: bool) -> bool {
        let now = stamp(&self.engine);
        self.look(&now);
        let here = self.engine.has_session();
        let mut drawn = false;
        while let Ok((read_under, answer)) = self.inbox.try_recv() {
            // Only for the session AND the account it was started under, and only while they are here.
            if !(here && read_under == now) {
                continue;
            }
            self.reading = false;
            match answer {
                // The read's own session is looked at where the figures are handed out (`current`).
                Some(FactsRead::Read { facts, mark }) => {
                    drawn |= self.held != Some(facts);
                    self.held = Some(facts);
                    self.mark = mark;
                }
                // What is held is still what is true.
                Some(FactsRead::Same) => {}
                // Not read: nothing is kept, and the next change or sync asks again.
                None => {
                    drawn |= self.held.take().is_some();
                    self.mark = None;
                }
            }
        }
        let word = sync::sync_word(&self.engine.view());
        let began_checking = self.word == Some(words::UP_TO_DATE) && word == Some(words::CHECKING);
        if changed || (word != self.word && !began_checking) {
            self.old = true;
        }
        self.word = word;
        // Every row of the account may be read for these: while files are on their way what is held stays drawn, and the end
        // of that is a change of word too.
        self.made_here |= changed;
        let midway = !self.made_here && self.held.is_some() && word == Some(crate::ui::status_line::SYNCING);
        if here && self.old && !midway && !self.reading && self.wanted.replace(false) {
            self.read(now);
        }
        drawn
    }

    fn read(&mut self, read_under: Stamp) {
        let (engine, answers) = (self.engine.clone(), self.answers.clone());
        let mark = self.held.is_some().then_some(self.mark).flatten();
        #[cfg(test)]
        let hook = self.next_read.take();
        let started = std::thread::Builder::new().name("files-facts".into()).spawn(move || {
            #[cfg(test)]
            let ended = hook.map(|(hold, ended)| {
                let _ = hold.recv_timeout(std::time::Duration::from_secs(30));
                ended
            });
            let answer =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.files_facts_since(mark).ok()))
                    .unwrap_or(None);
            let _ = answers.send((read_under, answer));
            #[cfg(test)]
            if let Some(ended) = ended {
                let _ = ended.send(());
            }
            engine.wake_host();
        });
        if started.is_err() {
            log("files: could not start the read of the sidebar's figures");
            return;
        }
        self.reading = true;
        self.old = false;
        self.made_here = false;
    }

    /// Is a read on its way?
    #[cfg(test)]
    fn busy(&self) -> bool {
        self.reading
    }
}

/// "Just now" for an item changed within the last minute of `now`; the list's own words otherwise.
pub fn changed_label(item: &DriveItem, now: DateTime<Utc>) -> Option<String> {
    let changed = DateTime::parse_from_rfc3339(&item.modified_at).ok()?;
    let ago = now.signed_duration_since(changed).num_seconds();
    (0..JUST_NOW_SECONDS).contains(&ago).then(|| "Just now".to_string())
}

/// "Just now" ends by itself. A window that draws only when something changed would keep the words for good, so
/// the draw that hands them out notes when they end and the poll has the window woken once for it.
#[derive(Default)]
pub struct JustNow {
    /// When the latest "Just now" handed out since the last end stops being true.
    until: Cell<Option<DateTime<Utc>>>,
    /// When the wake that is out rings: one at a time, however many rows and polls there are.
    wake_due: Option<Instant>,
}

impl JustNow {
    /// [`changed_label`], with its end noted.
    pub fn label(&self, item: &DriveItem, now: DateTime<Utc>) -> Option<String> {
        let label = changed_label(item, now)?;
        if let Ok(changed) = DateTime::parse_from_rfc3339(&item.modified_at) {
            let end = changed.with_timezone(&Utc) + TimeDelta::seconds(JUST_NOW_SECONDS);
            self.until.set(self.until.get().max(Some(end)));
        }
        Some(label)
    }

    /// The window's poll. The first value: the end passed, so one frame is to be drawn. The second: wake the window
    /// after this long (no wake is out for an end that is still to come).
    pub fn poll(&mut self, now: DateTime<Utc>) -> (bool, Option<Duration>) {
        let Some(until) = self.until.get() else {
            return (false, None);
        };
        if now >= until {
            self.until.set(None);
            self.wake_due = None;
            return (true, None);
        }
        if self.wake_due.is_some_and(|due| Instant::now() < due) {
            // An end that moved later is armed again once this one rang.
            return (false, None);
        }
        let wait = (until - now).to_std().unwrap_or_default() + WAKE_SLACK;
        self.wake_due = Some(Instant::now() + wait);
        (false, Some(wait))
    }
}
