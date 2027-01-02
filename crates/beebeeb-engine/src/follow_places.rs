//! 0.9.4: the entry follows a rename or move made elsewhere. The pull moves the row, a trigger writes down where the
//! entry still is (`state_db::moved_places`), and this pass renames the entry to its row's place. What to do is decided
//! here, over a small trait ([`Disk`]); the Win32 calls are in `windows_cf::follow_places`.
//!
//! It never replaces, never deletes and never touches bytes: one rename per entry, through a handle on which the entry
//! was found to be the item. What is in a folder goes with it and needs no work. The folder an entry goes to is made by
//! the placeholder pass (it becomes a placeholder, not a plain folder), so an entry that is ahead of it waits a tick.
//!
//! Two entries in each other's place: when every entry of a ring waits for the next one, one of them gets a temporary
//! name in its own folder. That name is made of its id, ends in `.tmp` (the engine never sends such a name) and is
//! looked for whenever an entry is not where its line says.
//!
//! What a crash (or a stop) leaves, step by step:
//! - before the rename: nothing changed; the line is due again.
//! - after the rename, before the line is removed: the entry is at its row's place; the next look finds it there and the
//!   line ends.
//! - after the rename to a temporary name, before the line says so: the line still has the old name; the next look finds
//!   the entry beside it, by its temporary name. (Written down before the rename, a crash in between would leave a line
//!   with a name nothing has, and the old name would be lost.)
//! - at the temporary name, which its line says: the next pass moves it on, or puts it back when the ring still waits.
//! - a row changed during the rename: the line takes the place the entry was just put at, and it moves on from there.
//! - an entry that is nowhere: its row is made online only first and the line goes after that, so a stop between the two
//!   leaves a line that ends the same way.
//!
//! An ordinary file where the line says is the item's newest save (Word writes a new file). It has no identity to move
//! it by, so its line waits, for as long as the file lies there, until its upload gave it one.

use crate::drive_v2::case_place::CaseRule;
use crate::state_db::{FileEntry, FileStatus, MovedPlace, PlaceWait, StateDb, first_walk_owed};
use std::collections::{BTreeSet, HashMap, HashSet};

/// Lines one pass looks at, at most: the pull and the placeholder pass wait for it. The rest is due the next tick.
const LINES_PER_PASS: usize = 1_000;
/// The longest pause before an entry is tried again, and the pause for a name something else has.
const LONGEST_WAIT_SECS: i64 = 600;
/// The pause before the second look for an entry that was at neither place.
const SECOND_LOOK_SECS: i64 = 60;

/// More folders than this around the places of one pass: which rows are in them is not asked.
const FOLDERS_PER_PASS: usize = 200;

const TEMPORARY_PREFIX: &str = ".bb-moving-";
const TEMPORARY_SUFFIX: &str = ".tmp";

/// The name an entry has while another takes its place.
fn temporary_name(file_id: &str) -> String {
    format!("{TEMPORARY_PREFIX}{file_id}{TEMPORARY_SUFFIX}")
}

/// Whether `name` is a temporary name of ours (whatever its case): a rename to or from it is never a person's.
pub fn is_temporary_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.strip_prefix(TEMPORARY_PREFIX)
        .and_then(|rest| rest.strip_suffix(TEMPORARY_SUFFIX))
        .is_some_and(|id| !id.is_empty())
}

/// Whether moving an online-only item's entry ends with it in sync: only when nothing of it waits to be sent. What is on
/// disk of it is not known here: the mover looks at that itself.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn mark_in_sync_after_move(db: &StateDb, file_id: &str, renames_waiting: &RenamesWaiting<'_>) -> bool {
    let Ok(Some(row)) = db.get_file(file_id) else {
        return false;
    };
    if row.is_dir() || row.status != FileStatus::CloudOnly || renames_waiting.holds(file_id) {
        return false;
    }
    let waiting = |asked: rusqlite::Result<bool>| asked.unwrap_or(true);
    !waiting(db.has_finder_write(file_id))
        && !waiting(db.sync_folder_upload_queued(file_id))
        && !waiting(db.has_queued_local_rename(file_id))
}

/// The items whose entry was renamed or moved on this PC and is not sent yet (`EngineBridge::renames_waiting`). An item
/// with nothing at its place is given up only when none of them can have taken its entry along.
pub(crate) struct RenamesWaiting<'a> {
    db: &'a StateDb,
    ids: HashSet<String>,
    /// The same items and every folder above one, asked for once. `None`: it could not be read.
    with_above: std::cell::OnceCell<Option<HashSet<String>>>,
}

impl<'a> RenamesWaiting<'a> {
    pub(crate) fn new(db: &'a StateDb, ids: HashSet<String>) -> Self {
        Self { db, ids, with_above: std::cell::OnceCell::new() }
    }

    /// Whether `file_id` waits with one of them: it is one, a folder above it is, or it is a folder one is in. Asks nothing
    /// when none waits.
    pub(crate) fn holds(&self, file_id: &str) -> bool {
        self.takes_along(file_id)
            || !self.ids.is_empty()
                && self
                    .with_above
                    .get_or_init(|| with_folders_above(self.db, self.ids.iter().cloned()).ok())
                    .as_ref()
                    .is_none_or(|above| above.contains(file_id))
    }

    /// Whether the entry of `file_id` is somewhere else for one of them: it is one, or a folder above it is.
    pub(crate) fn takes_along(&self, file_id: &str) -> bool {
        !self.ids.is_empty()
            && with_folders_above(self.db, [file_id.to_string()]).map_or(true, |mine| !mine.is_disjoint(&self.ids))
    }
}

/// `items` and every folder above them: the one the row is in, and the one the entry is in when a line says another.
fn with_folders_above(db: &StateDb, items: impl IntoIterator<Item = String>) -> rusqlite::Result<HashSet<String>> {
    let mut found = HashSet::new();
    let mut todo: Vec<String> = items.into_iter().collect();
    while let Some(id) = todo.pop() {
        if !found.contains(&id) {
            todo.extend(db.get_file(&id)?.and_then(|row| row.parent_id));
            todo.extend(db.moved_place(&id)?.and_then(|line| line.parent_id));
            found.insert(id);
        }
    }
    Ok(found)
}

/// What is at a place in the sync folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seen {
    Nothing,
    /// A placeholder, with the id its identity names (before any alias).
    Names(String),
    /// A folder of this place's own name that is not a placeholder.
    PlainFolder,
    /// An ordinary file of this place's own name: a program's save, or one that is new here.
    PlainFile,
    /// Something that is no entry of an item: a link, or what another name reaches.
    Other,
    /// It could not be read: nothing is concluded from it.
    Unreadable,
}

/// What a rename came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Renamed {
    Done,
    /// The entry is not there (any more), or it is no longer the item's.
    Gone,
    Taken,
    Refused,
    InUse,
    /// The folder it goes to is not there.
    NoFolder,
}

/// The sync folder. Every path is relative to it, with `/`, and holds only names [`allowed`] accepts.
pub trait Disk {
    fn seen(&self, rel: &str) -> Seen;
    /// Whether the entry at `rel` is listed under exactly that name (case, and not an 8.3 short name).
    fn spelled(&self, rel: &str) -> bool;
    /// Rename `from` to `to` through one handle, when `is_it` accepts what that handle is. Never replaces.
    fn rename(&self, from: &str, to: &str, is_it: &dyn Fn(&Seen) -> bool) -> Renamed;
    /// Whether the line of `row`, whose entry is nowhere, may end now; what was in a folder is made online only first,
    /// while the line still says where that was. `false`: not certain, ask again later.
    fn let_go(&self, row: &FileEntry) -> bool;
}

/// What a pass did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Followed {
    pub moved: usize,
    /// Lines that ended without a rename: the entry was there already, or there is none.
    pub ended: usize,
    pub waiting: usize,
    /// The places in the sync folder that an entry left, or that a line which ended had held.
    pub left: BTreeSet<String>,
    /// The places an entry was put at, and those of the rows whose line ended without a move.
    pub filled: BTreeSet<String>,
    /// These places do not say everything that may get an entry now.
    pub unsure: bool,
}

impl Followed {
    /// An entry went from `from` to `to`. What is in a folder went with it.
    fn renamed(&mut self, from: &str, to: &str, is_dir: bool) {
        if is_dir && !self.unsure {
            // A place noted in that folder has another path now.
            let inside = format!("{}/", from.to_lowercase());
            let mut noted = self.left.iter().chain(&self.filled);
            self.unsure = noted.any(|place| place.to_lowercase().starts_with(&inside));
        }
        self.leaves(from);
        if !is_temporary_name(split(to).1) {
            self.filled.insert(to.to_string());
        }
    }

    /// `place` is free, or was not taken. No row waits for a temporary name, or for one Windows does not allow.
    fn leaves(&mut self, place: &str) {
        if allowed(place) && !is_temporary_name(split(place).1) {
            self.left.insert(place.to_string());
        }
    }
}

/// Whether Windows lets an entry have every name on `rel`: the one rule every place in the sync folder is asked by.
pub(crate) fn allowed(rel: &str) -> bool {
    crate::stored_path::has_place_on_windows(rel)
}

/// The folder part and the name of `rel`.
fn split(rel: &str) -> (&str, &str) {
    rel.rsplit_once('/').unwrap_or(("", rel))
}

fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_string()
    } else {
        format!("{folder}/{name}")
    }
}

/// What one look at an item came to.
enum Step {
    Moved,
    Ended,
    Waits,
    /// Its name is held by the entry of this item, which waits to move itself.
    Behind(String),
    /// The row changed meanwhile.
    Again,
}

/// Where an item's entry is.
enum Here {
    At(String),
    /// An ordinary file has its place: the item's newest save, which is not moved before it has its identity again.
    Saved,
    Gone,
    Unsure,
}

/// One pass over the lines that are due at `now` (Unix seconds), folders first. `stopping` is asked before every item.
pub fn follow(db: &StateDb, disk: &dyn Disk, now: i64, stopping: &dyn Fn() -> bool) -> rusqlite::Result<Followed> {
    let mut todo: Vec<String> = db
        .due_moved_places(now, LINES_PER_PASS)?
        .into_iter()
        .rev()
        .map(|(place, _)| place.file_id)
        .collect();
    let pass = Pass { db, disk, now };
    let mut done = Followed::default();
    let mut in_pass: HashSet<String> = todo.iter().cloned().collect();
    // Who waits for whom: tried again right after that one moved, so a chain costs one look more per item.
    let mut behind: HashMap<String, Vec<String>> = HashMap::new();
    let mut blocked_by: HashMap<String, String> = HashMap::new();
    let mut aside: HashMap<String, MovedPlace> = HashMap::new();
    let mut failed = None;
    // A stop or an error ends the round, never what follows it: an entry that stepped aside gets its name back.
    let stopped = 'round: loop {
        while let Some(id) = todo.pop() {
            if stopping() {
                break 'round true;
            }
            blocked_by.remove(&id);
            let step = match pass.look(&id, &mut done) {
                Ok(step) => step,
                Err(e) => {
                    failed = Some(e);
                    break 'round true;
                }
            };
            match step {
                Step::Moved | Step::Ended => {
                    todo.extend(behind.remove(&id).unwrap_or_default());
                }
                Step::Waits => done.waiting += 1,
                Step::Behind(by) => {
                    // One that is not due yet is looked at too: a ring is only seen with all of it in one pass.
                    if in_pass.insert(by.clone()) {
                        todo.push(by.clone());
                    }
                    behind.entry(by.clone()).or_default().push(id.clone());
                    blocked_by.insert(id, by);
                }
                Step::Again => todo.push(id),
            }
        }
        let Some(id) = ring_member(&blocked_by, &aside) else {
            break false;
        };
        let step = match pass.step_aside(&id, &mut done) {
            Ok(Some(old)) => {
                aside.insert(id.clone(), old);
                todo.extend(behind.remove(&id).unwrap_or_default());
                Ok(())
            }
            Ok(None) => {
                // Open in another program, most likely: the whole ring waits.
                blocked_by.remove(&id);
                done.waiting += 1;
                pass.waits_quietly(&id)
            }
            Err(e) => Err(e),
        };
        if let Err(e) = step {
            failed = Some(e);
            break true;
        }
    };
    for (id, old) in &aside {
        if let Err(e) = pass.put_back(id, old, &mut done) {
            failed = failed.or(Some(e));
        }
    }
    if let Some(e) = failed {
        return Err(e);
    }
    if stopped {
        done.unsure = true;
        return Ok(done);
    }
    for id in blocked_by.keys() {
        done.waiting += 1;
        pass.waits_quietly(id)?;
    }
    if done.moved > 0 {
        // What waited for one of these (its folder, its name) need not sit out its pause.
        db.wake_quiet_places()?;
    }
    done.unsure = done.unsure || !folders_are_known(db, &done)?;
    Ok(done)
}

/// Whether every folder around the places of `done` is one folder with one row. Two rows whose paths differ only in case
/// share a folder on disk: a row in the other one can wait for a name in it, and no place of `done` leads to that row.
fn folders_are_known(db: &StateDb, done: &Followed) -> rusqlite::Result<bool> {
    let mut folders: BTreeSet<&str> = BTreeSet::new();
    for place in done.left.iter().chain(&done.filled) {
        folders.extend(place.match_indices('/').map(|(at, _)| &place[..at]));
        if folders.len() > FOLDERS_PER_PASS {
            return Ok(false);
        }
    }
    for folder in folders {
        if !db.is_the_only_folder_at(folder)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// An item of a ring (each waits for the next one's name), in which none stepped aside yet.
fn ring_member(blocked_by: &HashMap<String, String>, aside: &HashMap<String, MovedPlace>) -> Option<String> {
    let mut looked_at: HashSet<&str> = HashSet::new();
    for start in blocked_by.keys() {
        let mut on_the_way: HashSet<&str> = HashSet::new();
        let mut at = start.as_str();
        while !looked_at.contains(at) && !aside.contains_key(at) {
            if !on_the_way.insert(at) {
                return Some(at.to_string());
            }
            match blocked_by.get(at) {
                Some(next) => at = next,
                None => break,
            }
        }
        looked_at.extend(on_the_way);
    }
    None
}

struct Pass<'a> {
    db: &'a StateDb,
    disk: &'a dyn Disk,
    now: i64,
}

impl Pass<'_> {
    /// [`Self::one`], with what it came to in `done`.
    fn look(&self, file_id: &str, done: &mut Followed) -> rusqlite::Result<Step> {
        let was_at = match self.db.get_file(file_id)? {
            Some(row) => Some(self.db.disk_path_of(file_id, &row.path)?),
            None => None,
        };
        let step = self.one(file_id, done)?;
        match step {
            Step::Moved => done.moved += 1,
            Step::Ended => {
                done.ended += 1;
                self.ended(file_id, done)?;
            }
            Step::Waits | Step::Behind(_) | Step::Again => return Ok(step),
        }
        if let Some(was_at) = was_at {
            // Also when the entry was found beside it, or nowhere.
            done.leaves(was_at.trim_matches('/'));
        }
        Ok(step)
    }

    /// The line of `file_id` ended without a move: its row's place may need an entry. What is in a folder can have waited
    /// with it, or have been made online only ([`Disk::let_go`]), so that asks for everything, as a row that is gone does.
    fn ended(&self, file_id: &str, done: &mut Followed) -> rusqlite::Result<()> {
        let Some(row) = self.db.get_file(file_id)? else {
            done.unsure = true;
            return Ok(());
        };
        let place = self.db.disk_path_of(file_id, &row.path)?;
        let place = place.trim_matches('/');
        if row.is_dir() || !allowed(place) {
            done.unsure = true;
        }
        if allowed(place) {
            done.filled.insert(place.to_string());
        }
        Ok(())
    }

    /// Look at one item and move its entry when it can be. Holds the lock of a trash that lands: between the mark on
    /// the row and the removal on disk, the entry stays where the removal looks for it.
    fn one(&self, file_id: &str, done: &mut Followed) -> rusqlite::Result<Step> {
        let _landing = crate::engine_bridge::trash_landing();
        let Some(mut seen) = self.db.moved_place(file_id)? else {
            return Ok(Step::Ended);
        };
        let Some(row) = self.db.get_file(file_id)? else {
            self.db.forget_moved_place(file_id)?;
            return Ok(Step::Ended);
        };
        let path = row.path.trim_matches('/');
        let here = self.find(&mut seen, &row)?;
        if row.status == FileStatus::Trashing {
            return match here {
                Here::Gone => {
                    self.db.settle_moved_place(&seen)?;
                    Ok(Step::Ended)
                }
                // Its removal is not done, or the entry was kept: it stays where that looks for it.
                _ => self.waits(&seen, None),
            };
        }
        let (folder, name) = split(path);
        let Some(to_folder) = self.folder_on_disk(&row, folder)? else {
            return self.waits(&seen, None);
        };
        let to = join(&to_folder, name);
        let can_be_there = allowed(&to);
        let at = match here {
            Here::At(at) => at,
            Here::Unsure => return self.waits(&seen, Some(PlaceWait::InUse)),
            Here::Saved | Here::Gone => {
                let saved = matches!(here, Here::Saved);
                if can_be_there {
                    match self.disk.seen(&to) {
                        Seen::Unreadable if !saved => return self.waits(&seen, Some(PlaceWait::InUse)),
                        there if self.is_item(&there, &row, &to)? => return self.is_there(&seen, &row, Step::Ended, true),
                        // Moved, and saved through a new file before the line went: this file is the item's. Not for one
                        // that was only online: nothing of it was here to save, so the file is a new one, and the line
                        // stays until that has a row (a file at the place of an online-only item is not looked at).
                        Seen::PlainFile if !saved && !row.is_dir() && self.other_row_at(&to, file_id)?.is_none() => {
                            return if row.status == FileStatus::CloudOnly {
                                self.waits(&seen, None)
                            } else {
                                self.is_there(&seen, &row, Step::Ended, false)
                            };
                        }
                        _ => {}
                    }
                }
                if saved {
                    // Its upload gives it its identity (`upload_finalization`, `stamp_if_agreed`), which makes the line
                    // due. Nothing a person has to do, and nobody has it open for certain.
                    return self.waits(&seen, None);
                }
                // A name Windows does not allow never had an entry; nothing is looked for.
                let from = self.db.disk_path_of(file_id, &row.path)?;
                let looked_twice = seen.wait == Some(PlaceWait::Missing) && !first_walk_owed();
                if looked_twice || !allowed(from.trim_matches('/')) {
                    return self.no_entry(&seen, &row);
                }
                self.db
                    .moved_place_waits(file_id, Some(PlaceWait::Missing), self.now + SECOND_LOOK_SECS)?;
                return Ok(Step::Waits);
            }
        };
        if !can_be_there {
            return self.waits(&seen, Some(PlaceWait::NameRefused));
        }
        let same_place = CaseRule::Insensitive.same_name(&at, &to);
        if same_place && self.db.goes_with_another_folder(&seen, &row)? {
            // That folder goes first, and this entry comes back out of it.
            return self.waits(&seen, None);
        }
        if same_place && self.disk.spelled(&to) {
            return self.is_there(&seen, &row, Step::Ended, true);
        }
        if !same_place {
            let own_place = format!("{}/", at.to_lowercase());
            if to.to_lowercase().starts_with(&own_place) {
                // Into a folder that is in it for now: that folder moves out first.
                return self.waits(&seen, None);
            }
            match self.disk.seen(&to) {
                Seen::Nothing => {}
                Seen::Unreadable => return self.waits(&seen, Some(PlaceWait::InUse)),
                there if matches!(there, Seen::Names(_)) && self.is_item(&there, &row, &to)? => {
                    // Its row's place has an entry of the item already, so the other one is a leftover. (Reached by its
                    // short name it is this same entry, which gets its new name.)
                    if self.disk.spelled(&to) {
                        return self.is_there(&seen, &row, Step::Ended, true);
                    }
                }
                there => return self.name_taken(&seen, &there, &to),
            }
        }
        let renamed = self.disk.rename(&at, &to, &|found| {
            self.is_item(found, &row, &at).unwrap_or(false)
        });
        match renamed {
            Renamed::Done => {
                done.renamed(&at, &to, row.is_dir());
                self.is_there(&seen, &row, Step::Moved, true)
            }
            Renamed::Gone | Renamed::NoFolder => self.waits(&seen, None),
            Renamed::Taken => self.waits(&seen, Some(PlaceWait::NameTaken)),
            Renamed::Refused => self.waits(&seen, Some(PlaceWait::NameRefused)),
            Renamed::InUse => self.waits(&seen, Some(PlaceWait::InUse)),
        }
    }

    /// The disk place of the folder of `row`. `None`: it is in the Trash, and nothing is put in it.
    fn folder_on_disk(&self, row: &FileEntry, folder: &str) -> rusqlite::Result<Option<String>> {
        if folder.is_empty() {
            return Ok(Some(String::new()));
        }
        let parent = match row.parent_id.as_deref() {
            Some(parent) => self.db.get_file(parent)?,
            None => None,
        };
        let place = match parent {
            Some(parent) if parent.status == FileStatus::Trashing => return Ok(None),
            Some(parent) if parent.path.trim_matches('/') == folder => {
                self.db.disk_path_of(&parent.file_id, &parent.path)?
            }
            _ => self.db.disk_path_at(folder)?,
        };
        Ok(Some(place.trim_matches('/').to_string()))
    }

    /// Where the entry of `row` is: where its line says, or beside that under its temporary name (a crash before the
    /// line said so), which the line `seen` then takes.
    fn find(&self, seen: &mut MovedPlace, row: &FileEntry) -> rusqlite::Result<Here> {
        let at = self.db.disk_path_of(&row.file_id, &row.path)?;
        let at = at.trim_matches('/');
        let mut nothing = Here::Gone;
        if allowed(at) {
            match self.disk.seen(at) {
                Seen::Unreadable => return Ok(Here::Unsure),
                there if self.is_item(&there, row, at)? => return Ok(Here::At(at.to_string())),
                Seen::PlainFile if !row.is_dir() && self.other_row_at(at, &row.file_id)?.is_none() => {
                    nothing = Here::Saved;
                }
                _ => {}
            }
        }
        let beside = join(split(at).0, &temporary_name(&row.file_id));
        if beside != at && allowed(&beside) {
            match self.disk.seen(&beside) {
                Seen::Unreadable => return Ok(Here::Unsure),
                there if self.is_item(&there, row, &beside)? => {
                    self.put_aside(seen)?;
                    if let Some(now) = self.db.moved_place(&row.file_id)? {
                        *seen = now;
                    }
                    return Ok(Here::At(beside));
                }
                _ => {}
            }
        }
        Ok(nothing)
    }

    /// The entry of the line `seen` has its temporary name now, in the same folder.
    fn put_aside(&self, seen: &MovedPlace) -> rusqlite::Result<()> {
        let name = join(split(&seen.name).0, &temporary_name(&seen.file_id));
        self.db.set_moved_place(&seen.file_id, seen.parent_id.as_deref(), &name)
    }

    /// Whether what is at `at` is the entry of `row`: its identity names the item. A folder without an identity (made
    /// here and not marked yet), or with that of a folder that is gone while things were put in this one, counts only
    /// for a folder row, and only when no other live row's entry is at that place. A file with an id nothing knows is
    /// its place's item (`item_by_place`).
    fn is_item(&self, there: &Seen, row: &FileEntry, at: &str) -> rusqlite::Result<bool> {
        match there {
            Seen::Names(identity) => {
                let id = crate::engine_bridge::item_id_of(self.db, identity)?;
                if id == row.file_id {
                    return Ok(true);
                }
                if self.is_in_another_share(at)? {
                    return Ok(false);
                }
                if !row.is_dir() {
                    return Ok(matches!(crate::engine_bridge::item_by_place(self.db, identity, at)?,
                        crate::engine_bridge::ByPlace::Item(item) if item.file_id == row.file_id));
                }
                Ok(self.db.get_file(&id)?.is_none_or(|other| other.status == FileStatus::Trashing)
                    && self.db.moved_place(&id)?.is_none()
                    && self.db.has_items_put_in(&row.file_id)?
                    && self.other_row_at(at, &row.file_id)?.is_none())
            }
            Seen::PlainFolder => Ok(row.is_dir()
                && self.other_row_at(at, &row.file_id)?.is_none()
                && (crate::shared_container::is_directly_in(at) || !self.is_in_another_share(at)?)),
            Seen::Nothing | Seen::PlainFile | Seen::Other | Seen::Unreadable => Ok(false),
        }
    }

    /// Whether `at` is in a share's folder that names another item than the row there, or that several shares have, or is
    /// itself such a folder: its place says nothing of an entry that names no live item.
    fn is_in_another_share(&self, at: &str) -> rusqlite::Result<bool> {
        let Some(shared) = crate::shared_container::shared_item_of(at) else {
            return Ok(false);
        };
        if shared == at.trim_matches('/') {
            return Ok(true);
        }
        let together = self.db.shares_together()?;
        Ok(match self.disk.seen(shared) {
            Seen::Names(named) => {
                together.contains_key(&crate::engine_bridge::item_id_of(self.db, &named)?)
                    || crate::engine_bridge::is_no_row_there(self.db, shared, &named)?
            }
            _ => together.contains_key(&shared.to_lowercase()),
        })
    }

    /// A live row other than `own` whose entry belongs at `disk`: by its line, or by its path. Not one that is only online
    /// and has no line: it has no entry there yet (made elsewhere under a name whose item was renamed), so it does not
    /// make `own`'s file or folder there another's.
    fn other_row_at(&self, disk: &str, own: &str) -> rusqlite::Result<Option<FileEntry>> {
        let (folder, name) = split(disk);
        let folder = match folder {
            "" => String::new(),
            folder => self.db.row_path_at_disk(folder)?,
        };
        let mut rows = self.db.file_rows_at_disk(disk)?;
        rows.extend(self.db.file_rows_at_path(&join(folder.trim_matches('/'), name))?);
        for row in rows {
            if row.file_id != own
                && row.status != FileStatus::Trashing
                && (row.status != FileStatus::CloudOnly || self.db.moved_place(&row.file_id)?.is_some())
                && self.db.disk_path_of(&row.file_id, &row.path)?.trim_matches('/') == disk
            {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }

    /// `to` has something else. One that waits to move itself goes first; one in the Trash is being removed; any other
    /// is told to the person.
    fn name_taken(&self, seen: &MovedPlace, there: &Seen, to: &str) -> rusqlite::Result<Step> {
        let other = match there {
            Seen::Names(identity) => self.db.get_file(&crate::engine_bridge::item_id_of(self.db, identity)?)?,
            _ => self.other_row_at(to, &seen.file_id)?,
        };
        if let Some(other) = other {
            if other.status == FileStatus::Trashing {
                return self.waits(seen, None);
            }
            if self.db.moved_place(&other.file_id)?.is_some()
                && CaseRule::Insensitive
                    .same_name(self.db.disk_path_of(&other.file_id, &other.path)?.trim_matches('/'), to)
            {
                return Ok(Step::Behind(other.file_id));
            }
        }
        self.waits(seen, Some(PlaceWait::NameTaken))
    }

    /// The entry is at its row's place: its line ends, unless the row was changed meanwhile. `its_own`: it names the item,
    /// so its version's number counts again; said first, as a stop between the two leaves the line.
    fn is_there(&self, seen: &MovedPlace, row: &FileEntry, step: Step, its_own: bool) -> rusqlite::Result<Step> {
        if its_own {
            self.db.placeholder_came_along(&row.file_id)?;
        }
        Ok(if self.db.moved_place_followed(seen, row)? { step } else { Step::Again })
    }

    /// There is no entry to move: the item is only online, its line ends, and the placeholder pass makes an entry at the
    /// row's place. In that order (a stop between the two leaves the line). A row whose upload waits, failed or met a
    /// conflict keeps its status and its line: once that landed the row reads as on this PC, and it ends here.
    fn no_entry(&self, seen: &MovedPlace, row: &FileEntry) -> rusqlite::Result<Step> {
        if matches!(row.status, FileStatus::Uploading | FileStatus::Error | FileStatus::Conflict) || !self.disk.let_go(row) {
            return self.waits(seen, None);
        }
        if row.status == FileStatus::Local
            && !self.db.set_status_if(&row.file_id, FileStatus::Local, FileStatus::CloudOnly)?
        {
            // An edit was queued meanwhile, or the row is gone.
            return Ok(Step::Again);
        }
        self.db.placeholder_is_gone(&row.file_id)?;
        self.db.settle_moved_place(seen)?;
        Ok(Step::Ended)
    }

    /// The entry stays where it is for now. `None`: for something of our own, tried again at the next tick first.
    fn waits(&self, seen: &MovedPlace, wait: Option<PlaceWait>) -> rusqlite::Result<Step> {
        let before = if seen.wait == wait { seen.attempts } else { 0 };
        let doubling = |times: u32| (30i64 << times.min(5)).min(LONGEST_WAIT_SECS);
        let retry_at = match wait {
            // Until its row's path changes (the trigger).
            Some(PlaceWait::NameRefused) => i64::MAX,
            Some(PlaceWait::NameTaken) => self.now + LONGEST_WAIT_SECS,
            None if before == 0 => self.now,
            None => self.now + doubling(before - 1),
            _ => self.now + doubling(before),
        };
        self.db.moved_place_waits(&seen.file_id, wait, retry_at)?;
        Ok(Step::Waits)
    }

    /// [`Self::waits`] for something of our own, for an item whose line may be gone or changed.
    fn waits_quietly(&self, file_id: &str) -> rusqlite::Result<()> {
        if let Some(seen) = self.db.moved_place(file_id)? {
            self.waits(&seen, None)?;
        }
        Ok(())
    }

    /// Give the entry of `file_id` its temporary name, so the next one of its ring can take its place. The place it had;
    /// `None`: it could not be done.
    fn step_aside(&self, file_id: &str, done: &mut Followed) -> rusqlite::Result<Option<MovedPlace>> {
        let _landing = crate::engine_bridge::trash_landing();
        let (Some(mut seen), Some(row)) = (self.db.moved_place(file_id)?, self.db.get_file(file_id)?) else {
            return Ok(None);
        };
        if row.status == FileStatus::Trashing {
            return Ok(None);
        }
        let Here::At(at) = self.find(&mut seen, &row)? else {
            return Ok(None);
        };
        let beside = join(split(&at).0, &temporary_name(file_id));
        if at == beside || self.disk.seen(&beside) != Seen::Nothing {
            return Ok(None);
        }
        let renamed = self.disk.rename(&at, &beside, &|found| {
            self.is_item(found, &row, &at).unwrap_or(false)
        });
        if renamed != Renamed::Done {
            return Ok(None);
        }
        done.renamed(&at, &beside, row.is_dir());
        self.put_aside(&seen)?;
        Ok(Some(seen))
    }

    /// An entry that stepped aside and could not go on (another one of its ring is open) gets its name back, when that
    /// is still free. Else it keeps the temporary one until the next pass.
    fn put_back(&self, file_id: &str, old: &MovedPlace, done: &mut Followed) -> rusqlite::Result<()> {
        let _landing = crate::engine_bridge::trash_landing();
        let (Some(mut seen), Some(row)) = (self.db.moved_place(file_id)?, self.db.get_file(file_id)?) else {
            return Ok(());
        };
        if !is_temporary_name(split(&seen.name).1) {
            return Ok(());
        }
        let Here::At(at) = self.find(&mut seen, &row)? else {
            return Ok(());
        };
        let back = join(split(&at).0, split(&old.name).1);
        if self.disk.seen(&back) != Seen::Nothing {
            return Ok(());
        }
        let renamed = self.disk.rename(&at, &back, &|found| {
            self.is_item(found, &row, &at).unwrap_or(false)
        });
        if renamed == Renamed::Done {
            done.renamed(&at, &back, row.is_dir());
            // As it was: nothing became free, and nothing new is there.
            done.left.remove(&back);
            done.filled.remove(&back);
            self.db.set_moved_place(file_id, old.parent_id.as_deref(), &old.name)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "follow_places_tests.rs"]
mod tests;
