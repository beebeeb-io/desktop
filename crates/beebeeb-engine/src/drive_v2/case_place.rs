//! One place on disk, two server items.
//!
//! The server keeps every item by its id and cannot compare names it never reads, so one folder can hold two items
//! whose names differ only by letter case (`Report.pdf` and `report.pdf`, from another device or the web), or even two
//! with the very same name. The local state keeps both rows, each by its id, and the window lists both: each is a
//! server item (D-T-15). The disk holds ONE entry for them, though: Windows and macOS compare names without case, and
//! no system holds two entries with one name. A placeholder is never created over an existing entry, so the entry is
//! the row's whose name it was created with, and its name on disk is that row's spelling.
//!
//! A press that reaches the disk by a row's path (open, show, rename, move, duplicate, a create or an upload into a
//! folder, a local read) therefore asks here first whether the place is another row's ([`place_is_another_rows`]):
//! another server item of its kind has exactly its path ([`shares_its_exact_path`]), or the entries on disk along the
//! path are spelled otherwise ([`spelled_as_on_disk`]) WHILE another row has that place. A row alone at its place is
//! never refused for its spelling: after a rename by case alone elsewhere its entry keeps the old spelling for a while
//! (a remote rename leaves the entry where it is, `engine_bridge::meta_2`), and the entry is still its own. A place
//! that is another row's is a [`DriveError::SharedPlace`]: the other row's bytes are never opened, renamed, moved, copied
//! or read as this row's. The row stays reachable through every press that goes by its id (Move to Trash, versions, a
//! link, the in-app viewer's download).

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use super::dto::{DriveItem, LocalState};
use super::DriveError;
use crate::engine_bridge::{entry_place, names_another, rows_where_they_are};
use crate::state_db::{FileContractState, FileEntry, FileStatus, PrunedRow, StateDb};

/// How the volume under the account's folder compares names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseRule {
    /// Windows (NTFS) and macOS (APFS as it is formatted by default): `report.pdf` and `Report.pdf` are one name.
    Insensitive,
    /// Linux and the rest: two names.
    Sensitive,
}

impl CaseRule {
    /// The rule of the system this build runs on.
    pub fn host() -> Self {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(rule) = TEST_RULE.with(std::cell::Cell::get) {
            return rule;
        }
        Self::of_os(std::env::consts::OS)
    }

    /// The rule of the system `os` names (as `std::env::consts::OS` names it).
    pub fn of_os(os: &str) -> Self {
        match os {
            "windows" | "macos" => Self::Insensitive,
            _ => Self::Sensitive,
        }
    }

    /// Whether `a` and `b` are one name under this rule.
    pub fn same_name(self, a: &str, b: &str) -> bool {
        match self {
            Self::Insensitive => a == b || a.to_lowercase() == b.to_lowercase(),
            Self::Sensitive => a == b,
        }
    }

    /// A path as this rule compares it: trimmed of its outer slashes, and without case where case does not count.
    pub fn fold(self, path: &str) -> String {
        let path = path.trim_matches('/');
        match self {
            Self::Insensitive => path.to_lowercase(),
            Self::Sensitive => path.to_string(),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_RULE: std::cell::Cell<Option<CaseRule>> = const { std::cell::Cell::new(None) };
}

/// Test builds only: run `f` with [`CaseRule::host`] answering `rule` on this thread (a test on Linux plays a volume
/// that compares names without case).
#[cfg(any(test, feature = "test-support"))]
pub fn with_rule_for_test<T>(rule: CaseRule, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<CaseRule>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_RULE.with(|cell| cell.set(self.0));
        }
    }
    let _reset = Reset(TEST_RULE.with(|cell| cell.replace(Some(rule))));
    f()
}

/// Whether the entries already on disk along `rel` (below `sync_root`) carry the names `rel` gives them. An entry
/// that is the same name under `rule` but spelled otherwise (`Report.pdf` where `rel` says `report.pdf`) answers
/// `false`, and so does a name the system reaches with no entry spelled so (an 8.3 short name, another Unicode form):
/// the place is then another entry's, or this row's own under an older spelling. A name with no entry ends the walk
/// (nothing is there yet; a create makes exactly that name), and so does a folder that is not there. `Err`: a folder on
/// the way could not be read.
pub fn spelled_as_on_disk(sync_root: &Path, rel: &str, rule: CaseRule) -> io::Result<bool> {
    spelled_in(&mut Listings::default(), sync_root, rel, rule)
}

#[cfg(test)]
thread_local! {
    /// Test seam: how many folders `spelled_in` read from disk on this thread.
    static READ_DIRS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The names of each folder read so far, so a pass over many rows reads each folder once. `None`: not there.
#[derive(Default)]
struct Listings(HashMap<PathBuf, Option<Names>>);

/// One folder's names: as spelled, and as [`CaseRule::Insensitive`] compares them (a name is looked up once, however
/// many entries the folder holds).
struct Names {
    spelled: HashSet<String>,
    folded: HashSet<String>,
}

fn spelled_in(listings: &mut Listings, sync_root: &Path, rel: &str, rule: CaseRule) -> io::Result<bool> {
    if rule == CaseRule::Sensitive {
        // Every name is its own entry: nothing to read.
        return Ok(true);
    }
    let mut dir = sync_root.to_path_buf();
    for name in rel.trim_matches('/').split('/').filter(|name| !name.is_empty()) {
        if !listings.0.contains_key(&dir) {
            #[cfg(test)]
            READ_DIRS.with(|n| n.set(n.get() + 1));
            let names = match std::fs::read_dir(&dir) {
                Ok(entries) => {
                    let spelled = entries
                        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
                        .collect::<io::Result<HashSet<_>>>()?;
                    let folded = spelled.iter().map(|name| rule.fold(name)).collect();
                    Some(Names { spelled, folded })
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
            listings.0.insert(dir.clone(), names);
        }
        let Some(names) = &listings.0[&dir] else {
            return Ok(true);
        };
        if names.spelled.contains(name) {
            dir.push(name);
            continue;
        }
        // The same name under `rule`, or one the system reaches although no entry is spelled so.
        let other = names.folded.contains(&rule.fold(name)) || std::fs::symlink_metadata(dir.join(name)).is_ok();
        return Ok(!other);
    }
    Ok(true)
}

/// On a Mac Finder keeps items by their id, and what others share is in a folder of its own: an own item and a shared one
/// are never one entry there, also when an own folder at the top is called "Shared with me".
fn apart_in_finder(db: &StateDb, a: &str, b: &str) -> Result<bool, DriveError> {
    if !crate::file_provider_port::local_copies_are_finders() {
        return Ok(false);
    }
    let shared = |id: &str| -> Result<bool, DriveError> {
        Ok(db.get_file_contract_state(id).map_err(DriveError::db)?.is_some_and(|contract| contract.is_shared()))
    };
    Ok(shared(a)? != shared(b)?)
}

/// Whether another server item of `entry`'s kind has exactly its path. The two are one entry on disk on every system,
/// and nothing in the local state says whose it is. A row the server never confirmed is not such an item: it folds
/// into the server's row at its path (`model::live_rows`), and the server's row keeps its presses.
pub fn shares_its_exact_path(db: &StateDb, entry: &FileEntry) -> Result<bool, DriveError> {
    let path = entry.path.trim_matches('/');
    if entry.remote_updated_at <= 0 || path.is_empty() {
        return Ok(false);
    }
    if db.any_moved_place().map_err(DriveError::db)? {
        // The entry there is the row's whose line says so, else the row's with that path.
        let disk = db.disk_path_of(&entry.file_id, path).map_err(DriveError::db)?;
        return another_entry_at(db, &disk, &entry.file_id, Some(entry.is_dir()));
    }
    for stored in [path.to_string(), format!("/{path}")] {
        let rows = db.file_rows_at_path(&stored).map_err(DriveError::db)?;
        for other in rows.iter().filter(|other| {
            other.file_id != entry.file_id
                && other.status != FileStatus::Trashing
                && other.remote_updated_at > 0
                && other.is_dir() == entry.is_dir()
                && other.path.trim_matches('/') == path
        }) {
            if !apart_in_finder(db, &entry.file_id, &other.file_id)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The place of every row still in the local state (not being trashed) under `rule`, with the ids of the rows there.
/// Reads every row: asked only when the disk spells a place otherwise, which is rare.
fn places_held(db: &StateDb, rule: CaseRule) -> Result<HashMap<String, Vec<String>>, DriveError> {
    let mut held: HashMap<String, Vec<String>> = HashMap::new();
    let rows = db.file_overview_rows().and_then(|rows| rows_where_they_are(db, rows)).map_err(DriveError::db)?;
    for (row, _) in rows {
        if row.status != FileStatus::Trashing && !row.path.trim_matches('/').is_empty() {
            held.entry(rule.fold(&row.path)).or_default().push(row.file_id);
        }
    }
    Ok(held)
}

/// Whether every name on `rel` (server path, `/`-separated) holds only characters Windows allows in a file name. The
/// characters alone; [`has_place_on_windows`] asks every rule.
pub fn windows_allows(rel: &str) -> bool {
    !rel.chars()
        .any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\' | '\u{0}'..='\u{1f}'))
}

/// Whether an item at `rel` (server path) can have an entry on this Windows (`stored_path::has_place_on_windows`): the
/// characters, a trailing dot or space, a device name, the length.
pub fn has_place_on_windows(rel: &str) -> bool {
    crate::stored_path::has_place_on_windows(rel)
}

/// Why a row has no entry of its own at its place on disk: it is another row's, or there can be none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clash {
    /// Another server item of its kind has exactly its name in its folder: one entry on every system, and nothing in
    /// the local state says whose.
    SameName,
    /// Another row has its name but for letter case, and the entry on disk carries a spelling that is not this row's
    /// (a volume that compares names without case).
    Case,
    /// This system allows no entry with that name (Windows, [`has_place_on_windows`]): the item is only in the cloud.
    NotAllowed,
}

/// Many places asked in one pass (a folder's listing, a reclaim over many files): each folder on the way is read once,
/// and the places every row holds are read once, the first time a place on disk is spelled otherwise.
pub struct PlaceCheck<'a> {
    db: &'a StateDb,
    sync_root: &'a Path,
    rule: CaseRule,
    listings: Listings,
    held: Option<HashMap<String, Vec<String>>>,
    /// When set: the folded places that more than one row of the folder holds (a case twin). A row at any other place
    /// has no row to clash with by case, so the disk is not read for it.
    twins: Option<HashSet<String>>,
    /// When set: the places more than one live row holds ([`StateDb::doubled_live_places`]); a row at any other place
    /// shares no exact path, so its two reads are skipped.
    doubled: Option<HashSet<(String, bool)>>,
    /// When set: whether any entry is not at its row's place, read once with the rows of the pass.
    moved: Option<bool>,
}

impl<'a> PlaceCheck<'a> {
    pub fn new(db: &'a StateDb, sync_root: &'a Path, rule: CaseRule) -> Self {
        Self {
            db,
            sync_root,
            rule,
            listings: Listings::default(),
            held: None,
            twins: None,
            doubled: None,
            moved: None,
        }
    }

    /// Ask for an exact-path twin only of rows whose place is in `doubled`.
    fn with_doubled(mut self, doubled: HashSet<(String, bool)>) -> Self {
        self.doubled = Some(doubled);
        self
    }

    /// Read the disk only for rows whose folded place is in `twins`.
    fn with_twins(mut self, twins: HashSet<String>) -> Self {
        self.twins = Some(twins);
        self
    }

    pub fn sync_root(&self) -> &'a Path {
        self.sync_root
    }

    /// Whether the entry at `entry`'s place is another row's, and why ([`place_is_another_rows`]). `Err`: a folder on
    /// the way or the local state could not be read.
    pub fn clash(&mut self, entry: &FileEntry) -> Result<Option<Clash>, DriveError> {
        // 0.9.4: asked where the entry is on disk, which is not always the row's path (`state_db::moved_places`): an item
        // renamed elsewhere to a name Windows refuses keeps its entry, and its bytes, under the old one.
        let moved = match self.moved {
            Some(moved) => moved,
            None => self.db.any_moved_place().map_err(DriveError::db)?,
        };
        let on_disk = if moved {
            self.db.disk_path_of(&entry.file_id, &entry.path).map_err(DriveError::db)?
        } else {
            entry.path.clone()
        };
        if cfg!(target_os = "windows") && !entry.path.is_empty() && !has_place_on_windows(&on_disk) {
            return Ok(Some(Clash::NotAllowed));
        }
        let may_share = moved
            || self.doubled.as_ref().is_none_or(|doubled| {
                !doubled.is_empty() && doubled.contains(&(entry.path.trim_matches('/').to_string(), entry.is_dir()))
            });
        if may_share && shares_its_exact_path(self.db, entry)? {
            return Ok(Some(Clash::SameName));
        }
        if !moved
            && self
                .twins
                .as_ref()
                .is_some_and(|twins| twins.is_empty() || !twins.contains(&self.rule.fold(&entry.path)))
        {
            return Ok(None);
        }
        match spelled_in(&mut self.listings, self.sync_root, &on_disk, self.rule) {
            Ok(true) => Ok(None),
            Ok(false) => {
                if self.held.is_none() {
                    self.held = Some(places_held(self.db, self.rule)?);
                }
                let another = self.held.as_ref().is_some_and(|held| {
                    held.get(&self.rule.fold(&on_disk))
                        .is_some_and(|ids| ids.iter().any(|id| *id != entry.file_id))
                });
                Ok(another.then_some(Clash::Case))
            }
            Err(error) => Err(DriveError::io(error)),
        }
    }

    /// [`Self::clash`] for a press or a pass that acts on the entry itself: also when its placeholder names another item,
    /// which no path says (a rename made elsewhere that no walk has met yet).
    fn clash_or_names_another(&mut self, entry: &FileEntry) -> Result<Option<Clash>, DriveError> {
        if let Some(clash) = self.clash(entry)? {
            return Ok(Some(clash));
        }
        let Some(place) = entry_place(self.db, self.sync_root, &entry.file_id, &entry.path) else {
            return Ok(None);
        };
        let another = names_another(self.db, &place, &entry.file_id).map_err(DriveError::db)?;
        Ok(another.then_some(Clash::SameName))
    }

    /// Where the row `file_id`, stored at `rel`, has its entry below the sync folder.
    pub fn rel_on_disk(&self, file_id: &str, rel: &str) -> Option<String> {
        self.db.disk_path_of(file_id, rel).ok()
    }

    /// Whether the row `file_id` has its own entry at its place: `false` for a row whose place is another row's, for a
    /// row that is not there, and when that cannot be read.
    pub fn is_own_place(&mut self, file_id: &str) -> bool {
        match self.db.get_file(file_id) {
            Ok(Some(entry)) => matches!(self.clash_or_names_another(&entry), Ok(None)),
            _ => false,
        }
    }
}

/// Whether the entry at `entry`'s place below `sync_root` is another row's: another server item of its kind has exactly
/// its path, or the disk spells the place otherwise while another row has it under [`CaseRule::host`]. `Err`: a folder
/// on the way or the local state could not be read.
pub fn place_is_another_rows(db: &StateDb, sync_root: &Path, entry: &FileEntry) -> Result<bool, DriveError> {
    Ok(PlaceCheck::new(db, sync_root, CaseRule::host())
        .clash_or_names_another(entry)?
        .is_some())
}

/// Mark the rows of a listing whose place on disk is another row's ([`PlaceCheck::clash`]): their `local` says so
/// ([`LocalState::NameShared`], [`LocalState::NameSharedButCase`]), as their presses on disk are refused. One pass over
/// `sync_root` under [`CaseRule::host`]: each folder on the way is read once. A row whose place cannot be read, or that
/// the local state does not have, keeps the state it had.
pub fn mark_shared_places(db: &StateDb, sync_root: &Path, items: &mut [DriveItem]) {
    let rule = CaseRule::host();
    let ids: Vec<&str> = items.iter().map(|item| item.id.as_str()).collect();
    let Ok(entries) = db.get_files_by_ids(&ids) else {
        return;
    };
    let mut places = PlaceCheck::new(db, sync_root, rule);
    // One read for the whole listing; if it cannot be read, every row is asked, as before.
    // Asked for the folders the rows are in (mac-253), not the whole table; the whole table only where the index
    // that makes that cheap is not there yet.
    let mut folders: Vec<Option<&str>> = entries.values().map(|entry| entry.parent_id.as_deref()).collect();
    folders.sort_unstable();
    folders.dedup();
    let scoped: Result<HashSet<(String, bool)>, _> = folders.iter().try_fold(HashSet::new(), |mut all, folder| {
        all.extend(db.doubled_live_places_in_folder(*folder)?);
        Ok::<_, rusqlite::Error>(all)
    });
    if let Ok(doubled) = scoped.or_else(|_| db.doubled_live_places()) {
        places = places.with_doubled(doubled);
    }
    if rule == CaseRule::Insensitive {
        // The disk is read only for a row that has a case twin: one query per parent folder, none per row.
        let mut twins = HashSet::new();
        let mut parents: HashSet<Option<&str>> = HashSet::new();
        for entry in entries.values() {
            if !parents.insert(entry.parent_id.as_deref()) {
                continue;
            }
            let Ok((children, _)) = db.children_paged(entry.parent_id.as_deref(), 0, -1) else {
                return;
            };
            add_case_twins(&mut twins, &children, rule);
        }
        places = places.with_twins(twins);
    }
    mark_clashes(&mut places, items, |id| entries.get(id));
}

/// [`mark_shared_places`] for the listing of ONE folder (`None`: the top) whose rows the caller has just read: every one
/// of `children` that is not being trashed, listed or not. Nothing of them is read again, and what the whole folder has
/// one answer for is asked once, not once per row. For a caller that holds the local state (`model::folder_read`).
pub(super) fn mark_shared_places_in_folder(
    db: &StateDb,
    sync_root: &Path,
    folder: Option<&str>,
    children: &[(FileEntry, FileContractState, i64)],
    items: &mut [DriveItem],
) {
    if items.is_empty() {
        return;
    }
    let rule = CaseRule::host();
    let mut places = PlaceCheck::new(db, sync_root, rule);
    places.moved = db.any_moved_place().ok();
    if let Ok(doubled) = db.doubled_live_places_in_folder(folder).or_else(|_| db.doubled_live_places()) {
        places = places.with_doubled(doubled);
    }
    if rule == CaseRule::Insensitive {
        let mut twins = HashSet::new();
        add_case_twins(&mut twins, children, rule);
        places = places.with_twins(twins);
    }
    let entries: HashMap<&str, &FileEntry> =
        children.iter().map(|(entry, _, _)| (entry.file_id.as_str(), entry)).collect();
    mark_clashes(&mut places, items, |id| entries.get(id).copied());
}

/// The folded places that more than one of `children` (the rows of one folder) holds.
fn add_case_twins(twins: &mut HashSet<String>, children: &[(FileEntry, FileContractState, i64)], rule: CaseRule) {
    let mut seen = HashSet::with_capacity(children.len());
    for (child, _, _) in children {
        let folded = rule.fold(&child.path);
        if seen.contains(&folded) {
            twins.insert(folded);
        } else {
            seen.insert(folded);
        }
    }
}

fn mark_clashes<'e>(places: &mut PlaceCheck<'_>, items: &mut [DriveItem], entry_of: impl Fn(&str) -> Option<&'e FileEntry>) {
    for item in items {
        let Some(entry) = entry_of(&item.id) else {
            continue;
        };
        match places.clash(entry) {
            Ok(Some(Clash::SameName)) => item.local = Some(LocalState::NameShared),
            Ok(Some(Clash::Case)) => item.local = Some(LocalState::NameSharedButCase),
            Ok(Some(Clash::NotAllowed)) => item.local = Some(LocalState::NameNotAllowed),
            Ok(None) | Err(_) => {}
        }
    }
}

/// Refuse a press on the place of `entry` (`None`: the account's folder itself, always its own) when it is another
/// row's ([`place_is_another_rows`]), with why ([`DriveError::SharedPlace`]), or when it has none (its name could not be
/// read): its empty path would be the account's folder itself.
pub fn refuse_shared_place(db: &StateDb, sync_root: &Path, entry: Option<&FileEntry>) -> Result<(), DriveError> {
    match entry {
        Some(entry) if entry.path.trim_matches('/').is_empty() => Err(DriveError::NotFound),
        Some(entry) => match PlaceCheck::new(db, sync_root, CaseRule::host()).clash_or_names_another(entry)? {
            Some(clash) => Err(DriveError::SharedPlace(clash)),
            None => Ok(()),
        },
        None => Ok(()),
    }
}

/// Of `pruned` (rows a snapshot no longer has, already gone from `db`), the ones whose entry on disk may be removed:
/// not one whose place on disk is spelled otherwise while a row still in the local state has that place under `rule`.
/// That entry is the other row's (`Report.pdf` is still there when the server's `report.pdf` went to Trash), and it
/// stays. A place whose folder cannot be read counts as spelled otherwise, and a local state that cannot be read leaves
/// every such place alone. Each folder is read once. The order (children before parents) is kept.
pub fn removable_places(db: &StateDb, sync_root: &Path, pruned: &[PrunedRow], rule: CaseRule) -> Vec<PrunedRow> {
    let mut listings = Listings::default();
    let spelled_otherwise: Vec<bool> = pruned
        .iter()
        .map(|row| !matches!(spelled_in(&mut listings, sync_root, row.entry_path(), rule), Ok(true)))
        .collect();
    if !spelled_otherwise.contains(&true) {
        return pruned.to_vec();
    }
    // Rare (two items at one place, one of them gone): read every remaining place once.
    let held = places_held(db, rule).ok();
    pruned
        .iter()
        .zip(&spelled_otherwise)
        .filter(|(row, otherwise)| {
            !**otherwise
                || held
                    .as_ref()
                    .is_some_and(|held| !held.contains_key(&rule.fold(row.entry_path())))
        })
        .map(|(row, _)| row.clone())
        .collect()
}

/// Whether the entry at `disk` in the sync folder is another server item's than `file_id` (of the kind `dir` says, when
/// it does), asked of the lines (`state_db::moved_places`).
fn another_entry_at(db: &StateDb, disk: &str, file_id: &str, dir: Option<bool>) -> Result<bool, DriveError> {
    let rows = db.file_rows_at_disk(disk.trim_matches('/')).map_err(DriveError::db)?;
    Ok(rows.iter().any(|other| {
        other.file_id != file_id
            && other.status != FileStatus::Trashing
            && other.remote_updated_at > 0
            && dir.is_none_or(|dir| other.is_dir() == dir)
    }))
}

/// Whether another server item still in the local state (not being trashed) has exactly `path`, besides `file_id`.
/// `Err`: the local state could not be read.
fn another_server_item_at(db: &StateDb, path: &str, file_id: &str) -> Result<bool, DriveError> {
    if db.any_moved_place().map_err(DriveError::db)? {
        return another_entry_at(db, path, file_id, None);
    }
    for stored in [path.to_string(), format!("/{path}")] {
        let rows = db.file_rows_at_path(&stored).map_err(DriveError::db)?;
        if rows.iter().any(|other| {
            other.file_id != file_id
                && other.status != FileStatus::Trashing
                && other.remote_updated_at > 0
                && other.path.trim_matches('/') == path
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Of `pruned` (rows a snapshot no longer has, already gone from `db`), the ones whose entry may be removed when another
/// server item still in the local state has exactly the pruned row's path: two server items with one name are one
/// entry on every system, and nothing in the local state says whose it is. Then the entry goes only when `identity_at`
/// reads the pruned row's own id on it (a placeholder's identity, Windows). An entry that names the other row, names
/// nothing or cannot be read stays: it may be the other row's file. The pruned row is logged by its id. A row with no
/// such twin passes as it is, and the order (children before parents) is kept.
pub fn removable_by_identity(
    db: &StateDb,
    sync_root: &Path,
    pruned: Vec<PrunedRow>,
    identity_at: &dyn Fn(&Path) -> Option<String>,
) -> Vec<PrunedRow> {
    pruned
        .into_iter()
        .filter(|row| {
            let path = row.entry_path().trim_matches('/');
            if path.is_empty() || !another_server_item_at(db, path, &row.file_id).unwrap_or(true) {
                return true;
            }
            let own = crate::stored_path::path_under(sync_root, path)
                .is_some_and(|place| identity_at(&place).as_deref() == Some(row.file_id.as_str()));
            if !own {
                tracing::warn!(
                    file_id = %row.file_id,
                    "pruned row not removed: the placeholder identity there is another item or unknown"
                );
            }
            own
        })
        .collect()
}

#[cfg(test)]
mod read_dir_tests {
    use super::*;
    use crate::state_db::ItemKind;

    fn put(db: &StateDb, id: &str, path: &str) {
        let entry = FileEntry {
            file_id: id.to_string(),
            path: path.to_string(),
            status: FileStatus::CloudOnly,
            size_bytes: 1,
            modified_at: 1_700_000_000,
            content_hash: None,
            remote_updated_at: 1_700_000_000,
            parent_id: None,
            item_kind: ItemKind::File,
        };
        db.upsert_file_with_contract(&entry, |c| c.item_kind = ItemKind::File)
            .unwrap();
    }

    fn mark(db: &StateDb, root: &Path, ids: &[&str]) -> Vec<Option<LocalState>> {
        let mut items: Vec<DriveItem> = ids
            .iter()
            .map(|id| {
                let entry = db.get_file(id).unwrap().unwrap();
                super::super::model::item_from(&entry, None, None)
            })
            .collect();
        with_rule_for_test(CaseRule::Insensitive, || mark_shared_places(db, root, &mut items));
        items.into_iter().map(|i| i.local).collect()
    }

    #[test]
    fn a_folder_without_case_twins_reads_no_directory() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        let root = tempfile::tempdir().unwrap();
        let ids: Vec<String> = (0..50).map(|i| format!("f{i}")).collect();
        for id in &ids {
            put(&db, id, &format!("{id}.txt"));
        }
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        READ_DIRS.with(|n| n.set(0));
        mark(&db, root.path(), &refs);
        assert_eq!(READ_DIRS.with(std::cell::Cell::get), 0);
    }

    #[test]
    fn a_case_twin_still_reads_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("Report.pdf"), b"x").unwrap();
        put(&db, "upper", "Report.pdf");
        put(&db, "lower", "report.pdf");
        READ_DIRS.with(|n| n.set(0));
        let marks = mark(&db, root.path(), &["upper", "lower"]);
        assert!(READ_DIRS.with(std::cell::Cell::get) >= 1);
        assert_ne!(marks[0], Some(LocalState::NameSharedButCase));
        assert_eq!(marks[1], Some(LocalState::NameSharedButCase));
    }
}
