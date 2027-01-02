//! What the Files window says of the Backups tree on the real engine: [`Places`], the part of `EngineFilesSource`
//! behind `folder_shown`, `protection`, `read_only` (a shared folder to look at only), `in_share`, `not_shared_yet` and
//! `backup_entry`.
//!
//! - When the window shows a folder it tells the source (`folder_shown`, once per folder and per session, and
//!   `folder_read_again` when its rows were read again and differ: what is held stays until that answer is in); the
//!   source reads, on a worker, the place of that folder and of its rows in the Backups tree
//!   ([`Engine::backup_places_for`]: the app rule is asked there, never re-derived here) and holds that ONE answer.
//! - `protection` and `backup_entry` only look at what is held, on every frame and for every row: nothing is read,
//!   opened or locked in them. Before an answer landed they say nothing; a change the window then sends is refused
//!   by the engine (`DriveError::ReadOnly`), so the answer is the early word, never the enforcement.
//! - Whose: the answer carries the session AND the account it was asked under (both read on the window's thread at
//!   the event, before the worker started). A look under another drops it, here, now; an answer that lands under
//!   another is dropped, as is an answer for a folder that is no longer the one asked.
//!
//! Must not: log a name, a path or an id; answer "outside the tree" because nothing is known yet (nothing known is
//! `None`, and the engine decides); name a device's kind or status it does not know (this PC's is the only one).

use std::collections::HashMap;
use std::sync::{mpsc, Arc};

use beebeeb_engine::app::backup_places_api::{BackupPlace, BackupPlaces};
use beebeeb_engine::app::{CredentialStores, Engine, LocalStateRefused};

use super::log;
use super::stamp::{stamp, Stamp};
use crate::frames::files::protected::{BackupEntry, BackupKind, Protection};
use crate::source::DriveItem;

#[cfg(test)]
#[path = "files_places_tests.rs"]
mod tests;

/// What a worker sends back: the number of its read, the stamp of its event and what the engine said.
struct Answer {
    number: u64,
    pressed: Stamp,
    places: Result<Held, LocalStateRefused>,
}

/// The one answer held, and where in it each row stands: a menu over a whole selection asks for every one of its rows.
struct Held {
    places: BackupPlaces,
    row_of: HashMap<String, usize>,
}

impl Held {
    fn new(places: BackupPlaces) -> Self {
        let row_of = places.rows.iter().enumerate().map(|(row, (id, _))| (id.clone(), row)).collect();
        Self { places, row_of }
    }

    /// The place of the row with this id; `None`: the read does not hold it.
    fn place_of(&self, id: &str) -> Option<&BackupPlace> {
        let (_, place) = self.places.rows.get(*self.row_of.get(id)?)?;
        Some(place)
    }

    /// `folder` is the one that was read, or a row of it.
    fn holds(&self, folder: Option<&str>) -> bool {
        folder == self.places.folder.as_deref() || folder.is_some_and(|id| self.row_of.contains_key(id))
    }
}

impl std::ops::Deref for Held {
    type Target = BackupPlaces;

    fn deref(&self) -> &BackupPlaces {
        &self.places
    }
}

/// See the module's doc.
pub struct Places<C: CredentialStores> {
    engine: Arc<Engine<C>>,
    answers: mpsc::Sender<Answer>,
    inbox: mpsc::Receiver<Answer>,
    /// The session and account the last look saw: when they move, everything held goes.
    seen: Option<Stamp>,
    /// The folder the last event asked for (`Some(None)`: the top of Files); only its answer is held.
    asked: Option<Option<String>>,
    /// The one answer held: the folder shown and its rows.
    held: Option<Held>,
    /// How many reads were asked for, and the newest whose answer was taken in.
    asked_no: u64,
    taken_no: u64,
    /// Tests only: the next read waits on the first, on its worker, before it asks the engine anything, and says on
    /// the second that its answer is in the inbox.
    #[cfg(test)]
    next_call: Option<(mpsc::Receiver<()>, mpsc::Sender<()>)>,
}

impl<C: CredentialStores> Places<C> {
    /// Starts no thread and reads nothing.
    pub fn new(engine: Arc<Engine<C>>) -> Self {
        let (answers, inbox) = mpsc::channel();
        Self {
            engine,
            answers,
            inbox,
            seen: None,
            asked: None,
            held: None,
            asked_no: 0,
            taken_no: 0,
            #[cfg(test)]
            next_call: None,
        }
    }

    /// The session or the account is not the one the last look saw: nothing of the earlier one is kept, here, now.
    fn look(&mut self, now: &Stamp) {
        if self.seen.as_ref() == Some(now) {
            return;
        }
        self.seen = Some(now.clone());
        self.held = None;
    }

    /// The window shows `folder` now: read the places of it and of its rows.
    pub fn shown(&mut self, folder: Option<&str>) {
        let pressed = stamp(&self.engine);
        self.look(&pressed);
        self.held = None;
        self.asked = None;
        self.read(folder, pressed);
    }

    /// The rows of the folder shown were read again and differ: what is held stays until the new answer is in.
    pub fn again(&mut self, folder: Option<&str>) {
        if self.asked != Some(folder.map(str::to_string)) {
            return;
        }
        let pressed = stamp(&self.engine);
        self.look(&pressed);
        self.read(folder, pressed);
    }

    fn read(&mut self, folder: Option<&str>, pressed: Stamp) {
        if !self.engine.has_session() {
            return;
        }
        self.asked_no += 1;
        let number = self.asked_no;
        let (engine, answers) = (self.engine.clone(), self.answers.clone());
        let folder_id = folder.map(str::to_string);
        #[cfg(test)]
        let hooks = self.next_call.take();
        let started = std::thread::Builder::new().name("files-places".into()).spawn(move || {
            #[cfg(test)]
            if let Some((hold, _)) = &hooks {
                let _ = hold.recv();
            }
            // The press's session is handed to the engine, which refuses a read for another one.
            let places = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                engine.backup_places_for(pressed.0, folder_id.as_deref())
            }))
            .unwrap_or_else(|_| {
                log("files: a read of the Backups places ended early");
                Err(LocalStateRefused::Unreadable)
            })
            .map(Held::new);
            let _ = answers.send(Answer { number, pressed, places });
            #[cfg(test)]
            if let Some((_, ended)) = &hooks {
                let _ = ended.send(());
            }
            engine.wake_host();
        });
        if started.is_err() {
            log("files: could not start the read of the Backups places");
            return;
        }
        self.asked = Some(folder.map(str::to_string));
    }

    /// Take in what the worker answered. An answer counts only for the session AND the account of its event, and only
    /// for the folder asked last, never after a newer one. `true`: what is held is not what it was, so the marks may be
    /// drawn differently.
    pub fn pump(&mut self) -> bool {
        let now = stamp(&self.engine);
        let had = self.held.is_some();
        self.look(&now);
        let mut drawn = had && self.held.is_none();
        let here = self.engine.has_session();
        while let Ok(answer) = self.inbox.try_recv() {
            if !(here && answer.pressed == now) {
                log("files: the answer of an earlier session was dropped");
                continue;
            }
            match answer.places {
                Ok(places) if self.asked.as_ref() == Some(&places.folder) && answer.number > self.taken_no => {
                    self.taken_no = answer.number;
                    drawn |= self.held.as_ref().map(|held| &held.places) != Some(&places.places);
                    self.held = Some(places);
                }
                // A read that failed, or an older one: what is held stays as it is. With nothing held `protection` says
                // nothing and the engine refuses a change.
                _ => {}
            }
        }
        drawn
    }

    /// What is held, only while it is the session's and the account's that are here now.
    fn current(&self) -> Option<&Held> {
        let now = stamp(&self.engine);
        self.held
            .as_ref()
            .filter(|_| self.engine.has_session() && self.seen.as_ref() == Some(&now))
    }

    /// Why `item` (with no item: anything in `folder`) cannot be renamed, moved or created in.
    pub fn protection(&self, folder: Option<&str>, item: Option<&DriveItem>) -> Option<Protection> {
        let held = self.current()?;
        let place = match item {
            Some(item) => match held.place_of(&item.id) {
                Some(place) => place.clone(),
                // A row the read does not hold, in the folder it read (the list was read again after a sync): it
                // takes the folder's own place. Never "outside" inside the tree.
                None if item.parent_id.as_deref() == held.folder.as_deref() => held.of_folder.clone(),
                None => return None,
            },
            None if folder == held.folder.as_deref() => held.of_folder.clone(),
            // A drop on a row: the row is the destination.
            None => held.place_of(folder?)?.clone(),
        };
        match place {
            BackupPlace::Outside => None,
            BackupPlace::Root => Some(Protection::BackupsRoot),
            BackupPlace::Device { id, .. } => Some(Protection::DeviceBackup(id)),
            BackupPlace::Inside { device, .. } => Some(Protection::DeviceBackup(device)),
        }
    }

    /// `folder` (the one shown, or a row of it) is shared to be looked at only: nothing in it can be added or changed.
    pub fn read_only(&self, folder: Option<&str>) -> bool {
        self.current()
            .is_some_and(|held| held.shared_read_only && held.holds(folder))
    }

    /// `folder` (the one shown, or a row of it) is one somebody else shared, or is in one.
    pub fn in_share(&self, folder: Option<&str>) -> bool {
        self.current().is_some_and(|held| held.in_share && held.holds(folder))
    }

    /// The row with this id is somebody else's and not shared with this account yet: its name does not open here.
    pub fn not_shared_yet(&self, id: &str) -> bool {
        self.current().is_some_and(|held| held.not_shared_yet.contains(id))
    }

    /// This PC's own backup says so; another device's kind and status are not known here (they live in that
    /// device's manifest, which is not read), so every other row draws as the folder it is.
    pub fn backup_entry(&self, item: &DriveItem) -> Option<BackupEntry> {
        let held = self.current()?;
        match held.place_of(&item.id) {
            Some(BackupPlace::Device { this_pc: true, .. }) => Some(BackupEntry {
                kind: BackupKind::Laptop,
                status: Some(concat!(beebeeb_engine::device_word_cap!()).into()),
                managed: false,
                note: None,
            }),
            _ => None,
        }
    }
}
