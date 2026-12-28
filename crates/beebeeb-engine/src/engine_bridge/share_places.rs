//! 0.9.7: whose a folder directly in "Shared with me" is ([`crate::shared_container`]), by what is on disk.
//!
//! A row says where a share goes; a folder's identity says whose it is. A refresh reads the folders first, so that a share
//! gets no place that a folder of another item has ([`share_folders`]), and gives two shares whose rows have one place a
//! place each ([`EngineBridge::separate_shares`]). Where the two do not agree, nothing new in the folder is sent
//! ([`is_another_items_folder`], [`shares_in`]), and its place says nothing of an entry in it ([`place_decides`]).
//!
//! What was put in the folder of two shares does not become the one's when the other ends or gets another name: such a
//! folder is written down (`StateDb::shares_together`) until nothing in it could be of either
//! ([`EngineBridge::settle_shares_together`]).
//!
//! Only where the container is on disk: Windows, and test builds, which follow it.

use super::*;
use crate::shared_container::{is_directly_in, place_of, shared_item_of, shared_leaf, without_mark};
use crate::state_db::share_places::{EntryHere, SharesTogether};
use crate::unknown_check::{EntryIdentity, entry_identity_at};
use std::collections::BTreeMap;

/// A folder directly in the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShareFolder {
    /// Its path in the sync folder.
    pub rel: String,
    /// The item it names. `None`: it names none, or it could not be read.
    pub item: Option<String>,
    pub unread: bool,
}

/// The folders directly in the container.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[derive(Debug)]
pub(crate) enum ShareFolders {
    /// This build has no such folder on disk.
    NotOnDisk,
    /// The sync folder is not there, or could not be read.
    Unread,
    /// Each by its place ([`place_of`]).
    Here(PathBuf, HashMap<String, ShareFolder>),
}

impl ShareFolders {
    /// Whether the share `id` can have a folder here.
    pub fn can_have(&self, id: &str) -> bool {
        matches!(self, Self::Unread) || self.of(id).is_some()
    }

    /// The item each folder names, by its place.
    pub fn items(&self) -> HashMap<String, Option<String>> {
        match self {
            Self::Here(_, folders) => {
                folders.iter().map(|(place, folder)| (place.clone(), folder.item.clone())).collect()
            }
            Self::NotOnDisk | Self::Unread => HashMap::new(),
        }
    }

    /// Whether the folder at the place of the share `id`, called `leaf` here, names another item.
    pub fn is_anothers(&self, leaf: &str, id: &str) -> bool {
        let Self::Here(_, folders) = self else {
            return false;
        };
        folders.get(&place_of(leaf)).and_then(|folder| folder.item.as_deref()).is_some_and(|item| item != id)
    }

    /// Whether the folder at the place of a share called `leaf` here names no item, and is written down as one of several
    /// shares (`together`).
    pub fn is_of_several(&self, leaf: &str, together: &SharesTogether) -> bool {
        let Self::Here(_, folders) = self else {
            return false;
        };
        let place = place_of(leaf);
        folders.get(&place).is_some_and(|folder| folder.item.is_none()) && together.contains_key(&place)
    }

    /// The path of the folder that names the item `file_id`.
    pub fn of(&self, file_id: &str) -> Option<&str> {
        let Self::Here(_, folders) = self else {
            return None;
        };
        let named = folders.values().filter(|folder| folder.item.as_deref() == Some(file_id));
        named.map(|folder| folder.rel.as_str()).min()
    }
}

/// The sync folder, on a system where the app keeps entries in it. `None`: there is none, or it is not known now.
pub(super) fn sync_folder() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(sync_root) = folder_for_tests::get() {
        return Some(sync_root);
    }
    #[cfg(all(target_os = "windows", not(any(test, feature = "test-support"))))]
    {
        crate::windows_cf::sync_root()
    }
    #[cfg(not(all(target_os = "windows", not(any(test, feature = "test-support")))))]
    {
        None
    }
}

/// The folders directly in the container now.
pub(crate) fn share_folders(db: &StateDb) -> ShareFolders {
    #[cfg(test)]
    if let Some(sync_root) = folder_for_tests::get() {
        return read(db, &sync_root).unwrap_or(ShareFolders::Unread);
    }
    #[cfg(all(target_os = "windows", not(any(test, feature = "test-support"))))]
    {
        crate::windows_cf::sync_root().and_then(|sync_root| read(db, &sync_root)).unwrap_or(ShareFolders::Unread)
    }
    #[cfg(not(all(target_os = "windows", not(any(test, feature = "test-support")))))]
    {
        let _ = db;
        ShareFolders::NotOnDisk
    }
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn read(db: &StateDb, sync_root: &Path) -> Option<ShareFolders> {
    let mut folders = HashMap::new();
    let here = |folders| Some(ShareFolders::Here(sync_root.to_path_buf(), folders));
    if !std::fs::symlink_metadata(sync_root).is_ok_and(|meta| meta.is_dir()) {
        return None;
    }
    let listing = match std::fs::read_dir(sync_root.join(crate::shared_container::NAME)) {
        Ok(listing) => listing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return here(folders),
        Err(_) => return None,
    };
    for entry in listing {
        let entry = entry.ok()?;
        // Whatever it is that cannot be read, no share gets its name.
        if entry.file_type().is_ok_and(|kind| !kind.is_dir()) {
            continue;
        }
        let identity = entry_identity_at(&entry.path());
        let unread = identity == EntryIdentity::Unreadable;
        let item = match identity {
            EntryIdentity::Names(id) => Some(item_id_of(db, &id).ok()?),
            _ => None,
        };
        let leaf = entry.file_name().to_string_lossy().into_owned();
        let rel = format!("{}/{leaf}", crate::shared_container::NAME);
        folders.insert(place_of(&leaf), ShareFolder { rel, item, unread });
    }
    here(folders)
}

/// Whether the shared item that `rel` (on disk) is in, or is itself, has a folder that names another item than the row at
/// its place: that place says nothing of what is in the folder. One that cannot be read may be such a one.
pub(crate) fn is_another_items_folder(db: &StateDb, sync_root: &Path, rel: &str) -> Result<bool, rusqlite::Error> {
    let Some(shared) = shared_item_of(rel).filter(|_| crate::state_db::FOLLOWS_PLACES) else {
        return Ok(false);
    };
    match entry_identity_at(&on_disk(sync_root, shared)) {
        EntryIdentity::Names(named) => is_no_row_there(db, shared, &named),
        EntryIdentity::Unreadable => Ok(true),
        EntryIdentity::NotPlaceholder | EntryIdentity::Nameless => Ok(false),
    }
}

fn on_disk(sync_root: &Path, rel: &str) -> PathBuf {
    sync_root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR))
}

/// Whether the folder at `shared`, directly in the container, names (`named`) another item than each row at its place.
pub(crate) fn is_no_row_there(db: &StateDb, shared: &str, named: &str) -> Result<bool, rusqlite::Error> {
    let item = item_id_of(db, named)?;
    let rows = db.file_rows_at_disk(shared)?;
    Ok(!rows.is_empty() && rows.iter().all(|row| row.file_id != item))
}

/// How many shares a folder directly in the container is the folder of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SharesIn {
    One,
    /// It is or was the place of more than one: nothing new in it is sent, as nobody can say for whom it is.
    Several,
    /// Not known before the list of shares was read.
    NotKnown,
}

/// How many shares the folder has that `rel` (on disk) is in, or is itself. Several rows at its place are written down at
/// once: they can be gone before the next look, and what is in the folder is still there.
pub(crate) fn shares_in(db: &StateDb, sync_root: &Path, rel: &str) -> Result<SharesIn, rusqlite::Error> {
    let Some(shared) = shared_item_of(rel).filter(|_| crate::state_db::FOLLOWS_PLACES) else {
        return Ok(SharesIn::One);
    };
    let place = shared.to_lowercase();
    let item = match entry_identity_at(&on_disk(sync_root, shared)) {
        EntryIdentity::Names(named) => Some(item_id_of(db, &named)?),
        _ => None,
    };
    let together = db.shares_together()?;
    if db.share_folder_places()?.iter().filter(|(_, at)| *at == place).count() > 1 {
        let key = item.unwrap_or(place);
        if together.get(&key) != Some(&true) {
            db.change_shares_together(|together| {
                together.insert(key, true);
            })?;
        }
        return Ok(SharesIn::Several);
    }
    let noted = [item.as_ref().and_then(|item| together.get(item)), together.get(&place)];
    Ok(match noted.into_iter().flatten().max() {
        Some(true) => SharesIn::Several,
        Some(false) => SharesIn::NotKnown,
        None => SharesIn::One,
    })
}

/// Whether the row at the place `rel` (on disk) says what an entry there is that names no live item. Not in the folder of
/// another item, or of two shares: there it can be a file of the person's that only has the name of a row. Nor when that
/// folder is gone: nothing says whose it was. Whoever deletes, moves or renames an item by its place asks this first.
///
/// For something in a share's folder. Of that folder itself the caller knows more.
pub(crate) fn place_decides(db: &StateDb, sync_root: &Path, rel: &str) -> Result<bool, rusqlite::Error> {
    let Some(shared) = shared_item_of(rel).filter(|_| crate::state_db::FOLLOWS_PLACES) else {
        return Ok(true);
    };
    Ok(std::fs::symlink_metadata(on_disk(sync_root, shared)).is_ok()
        && shares_in(db, sync_root, rel)? == SharesIn::One
        && !is_another_items_folder(db, sync_root, rel)?)
}

/// Whether a copy of the entry at `place` may go in the folder `dir`: not when that is a share's folder and the entry is not
/// certain to be an item of that share. A new file there goes to the people of the share.
pub(super) fn takes_a_copy_of(db: &StateDb, sync_root: &Path, dir: &Path, place: &Path) -> Result<bool, rusqlite::Error> {
    let (Some(rel), Some(dir_rel)) = (relative_db_path(sync_root, place), relative_db_path(sync_root, dir)) else {
        return Ok(true);
    };
    if shared_item_of(&rel).is_none() || !crate::state_db::FOLLOWS_PLACES {
        return Ok(true);
    }
    // Nothing is directly in the container but the shares.
    if shared_item_of(&dir_rel).is_none() || shares_in(db, sync_root, &dir_rel)? != SharesIn::One {
        return Ok(false);
    }
    let EntryIdentity::Names(named) = entry_identity_at(place) else {
        return place_decides(db, sync_root, &rel);
    };
    let ParentFolder::Live(folder) = folder_at(db, sync_root, dir) else {
        return Ok(false);
    };
    let share_of = |id: &str| Ok::<_, rusqlite::Error>(db.get_file_contract_state(id)?.and_then(|item| item.shared_root_id));
    let share = share_of(&item_id_of(db, &named)?)?;
    Ok(share.is_some() && share == share_of(&folder)?)
}

/// A folder in the container that is looked through ([`Look::through`]).
struct Look<'a> {
    db: &'a StateDb,
    sync_root: &'a Path,
    /// The shares whose rows are at its place. None: only whether anything in it could be of more than one share is asked.
    shares: &'a [&'a str],
    /// The one that keeps the folder. `None`: it is of none of `shares`, and they all leave it.
    keeper: Option<&'a str>,
    /// Whether what may be anybody's keeps them all where they are. Else it stays in the folder, which is nobody's.
    all_certain: bool,
    /// The entries of their items.
    found: Vec<EntryHere>,
    /// The folders in it that name an item which is gone.
    left: Vec<String>,
}

/// The folder an entry is in.
#[derive(Clone, Copy)]
struct Above<'a> {
    /// The item of `shares` it is the entry of.
    folder: Option<&'a str>,
    /// Whether it goes to another place, with everything in it.
    moves: bool,
}

/// The entry that keeps everything as it is, with the folder it is in ([`Above`]).
#[derive(Clone)]
struct InTheWay {
    path: PathBuf,
    folder: Option<String>,
    moves: bool,
}

/// What an entry in such a folder is.
enum What {
    /// Not certain now: all stays as it is.
    InTheWay,
    /// Of nobody, or of an item that nothing here is asked about. It stays.
    Stays,
    /// An item of `shares`, and its own entry.
    Own(String),
    /// A copy that was left behind of such an item: it goes with the folder it is in, and the item's entry is the other one.
    Copy,
}

impl Look<'_> {
    /// Look through the folder at `dir`, at any depth. `Err`: the first entry that keeps everything as it is.
    ///
    /// A file with a name that is never sent (`desktop.ini`, the owner file of Office) says nothing: it stays where it is.
    fn through(&mut self, dir: &Path, above: Above<'_>) -> Result<(), InTheWay> {
        let stuck = |path: &Path| InTheWay { path: path.into(), folder: above.folder.map(str::to_string), moves: above.moves };
        for entry in std::fs::read_dir(dir).map_err(|_| stuck(dir))? {
            let path = entry.map_err(|_| stuck(dir))?.path();
            let is_dir = std::fs::symlink_metadata(&path).map_err(|_| stuck(&path))?.is_dir();
            let rel = relative_db_path(self.sync_root, &path).ok_or_else(|| stuck(&path))?;
            let what = self.what(&path, &rel, is_dir, above).map_err(|_| stuck(&path))?;
            let own = match what {
                What::InTheWay => return Err(stuck(&path)),
                What::Own(id) => Some(id),
                What::Stays | What::Copy => None,
            };
            if let Some(id) = &own {
                // A line can say where an entry is by the item of its folder, or by its whole path while no folder on it moves.
                let name = match above.folder {
                    Some(_) => rel.rsplit('/').next().unwrap_or(&rel).to_string(),
                    None if above.moves || self.all_certain => return Err(stuck(&path)),
                    None => rel.clone(),
                };
                self.found.push(EntryHere { file_id: id.clone(), folder_id: above.folder.map(str::to_string), name });
            }
            if is_dir {
                if own.is_none() && !self.names_something(&path).map_err(|_| stuck(&path))? {
                    self.left.push(rel.clone());
                }
                let moves = above.moves
                    || match &own {
                        Some(id) => !self.is_the_keepers(id).map_err(|_| stuck(&path))?,
                        None => false,
                    };
                let folder = match own {
                    None if above.folder.is_some() => self.folder_by_place(&path, &rel, moves).map_err(|_| stuck(&path))?,
                    own => own,
                };
                self.through(&path, Above { folder: folder.as_deref(), moves })?;
            }
        }
        Ok(())
    }

    fn what(&self, path: &Path, rel: &str, is_dir: bool, above: Above<'_>) -> Result<What, rusqlite::Error> {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        // The app's own name for an entry it puts aside is no such name: that is an item's.
        if !is_dir
            && is_ignored_finder_name(name)
            && !is_left_out_only_when_new(name)
            && !crate::follow_places::is_temporary_name(name)
        {
            return Ok(What::Stays);
        }
        // What stays in a folder that moves would not stay where it is.
        let all_certain = self.all_certain || above.moves;
        let named = match entry_identity_at(path) {
            EntryIdentity::Unreadable => return Ok(What::InTheWay),
            EntryIdentity::NotPlaceholder | EntryIdentity::Nameless => {
                let in_the_way = all_certain || (!is_dir && self.is_a_save(rel)?);
                return Ok(if in_the_way { What::InTheWay } else { What::Stays });
            }
            EntryIdentity::Names(named) => named,
        };
        let id = item_id_of(self.db, &named)?;
        let Some(row) = self.db.get_file(&id)? else {
            // The item is gone. Its entry is never sent as new, but its place could make it another item's
            // ([`item_by_place`]), and a change in it goes nowhere.
            let in_the_way = all_certain
                && !is_dir
                && (!matches!(item_by_place(self.db, &named, rel)?, ByPlace::No)
                    || (above.moves && super::local_classify::entry_state(path).1 != Some(true)));
            return Ok(if in_the_way { What::InTheWay } else { What::Stays });
        };
        if !self.is_of_them(&id)? {
            // One that was moved to another share and is not there yet: its line says where it is by a folder that would go.
            let folder = self.db.moved_place(&id)?.and_then(|line| line.parent_id);
            let waits = match &folder {
                Some(folder) => self.is_of_them(folder)? && !self.is_the_keepers(folder)?,
                None => false,
            };
            return Ok(if waits { What::InTheWay } else { What::Stays });
        }
        if row.status == FileStatus::Trashing {
            return Ok(What::InTheWay);
        }
        let place = self.db.disk_path_of(&id, &row.path)?;
        if same_place(&place, rel) {
            return Ok(What::Own(id));
        }
        let own = EngineBridge::placeholder_path_under(self.sync_root, &place);
        let there = own.map_or(EntryIdentity::NotPlaceholder, |own| entry_identity_at(&own));
        Ok(match there {
            EntryIdentity::Names(other) if item_id_of(self.db, &other)? == id => What::Copy,
            _ => What::InTheWay,
        })
    }

    /// The folder of `shares` whose entries are in the one at `path`, which still names an item that is gone (the new one of
    /// that name was not made here while the old one is there). It stays with the folder it is in, as that one does.
    fn folder_by_place(&self, path: &Path, rel: &str, moves: bool) -> Result<Option<String>, rusqlite::Error> {
        if self.names_something(path)? {
            return Ok(None);
        }
        let mut rows = self.db.file_rows_at_disk(rel)?;
        rows.retain(|row| row.status != FileStatus::Trashing);
        let Some(row) = rows.pop().filter(|row| rows.is_empty() && row.is_dir()) else {
            return Ok(None);
        };
        Ok((self.is_of_them(&row.file_id)? && self.is_the_keepers(&row.file_id)? != moves).then_some(row.file_id))
    }

    fn is_of_them(&self, id: &str) -> Result<bool, rusqlite::Error> {
        let share = self.db.get_file_contract_state(id)?.and_then(|item| item.shared_root_id);
        Ok(share.is_some_and(|share| self.shares.contains(&share.as_str())))
    }

    fn is_the_keepers(&self, id: &str) -> Result<bool, rusqlite::Error> {
        let share = self.db.get_file_contract_state(id)?.and_then(|item| item.shared_root_id);
        Ok(self.keeper.is_some() && share.as_deref() == self.keeper)
    }

    /// Whether the ordinary file at `rel` may be a save of an item of `shares` that is not sent yet.
    fn is_a_save(&self, rel: &str) -> Result<bool, rusqlite::Error> {
        for row in self.db.file_rows_at_disk(rel)? {
            if !row.is_dir()
                && matches!(row.status, FileStatus::Local | FileStatus::Error)
                && self.is_of_them(&row.file_id)?
                && !self.db.nothing_known_here(&row.file_id)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether the folder at `path` is an ordinary one, or names an item that has a row.
    fn names_something(&self, path: &Path) -> Result<bool, rusqlite::Error> {
        Ok(match entry_identity_at(path) {
            EntryIdentity::Names(named) => self.db.get_file(&item_id_of(self.db, &named)?)?.is_some(),
            _ => true,
        })
    }

    /// Look through the whole folder at `rel`, directly in the container. `false`: something in it is not certain. That entry
    /// is asked first the next time: a large folder is not read through at every refresh.
    fn is_certain(&mut self, rel: &str) -> Result<bool, rusqlite::Error> {
        let dir = on_disk(self.sync_root, rel);
        let before = in_the_way().get(&dir).cloned();
        if let Some(InTheWay { path, folder, moves }) = before.filter(|before| before.path != dir)
            && let (Ok(meta), Some(rel)) = (std::fs::symlink_metadata(&path), relative_db_path(self.sync_root, &path))
            && matches!(
                self.what(&path, &rel, meta.is_dir(), Above { folder: folder.as_deref(), moves })?,
                What::InTheWay
            )
        {
            return Ok(false);
        }
        match self.through(&dir, Above { folder: self.keeper, moves: false }) {
            Ok(()) => {
                in_the_way().remove(&dir);
                Ok(true)
            }
            Err(entry) => {
                in_the_way().insert(dir, entry);
                Ok(false)
            }
        }
    }
}

/// The entry that was not certain at the last look, by the folder it is in ([`Look::is_certain`]).
static IN_THE_WAY: std::sync::Mutex<BTreeMap<PathBuf, InTheWay>> = std::sync::Mutex::new(BTreeMap::new());

fn in_the_way() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, InTheWay>> {
    IN_THE_WAY.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl EngineBridge {
    /// How many shares the folder has that what is at `path` is in ([`shares_in`]).
    pub(crate) fn shares_around(&self, sync_root: &Path, path: &Path) -> Result<SharesIn, rusqlite::Error> {
        match path.parent().and_then(|dir| relative_db_path(sync_root, dir)) {
            Some(rel) => shares_in(&self.db, sync_root, &rel),
            None => Ok(SharesIn::One),
        }
    }

    /// Before a refresh writes a row: the folders that several shares have by the rows as they are now, and each one whose
    /// item has no row before every place is known. Which shares have that one's name, only the list says
    /// ([`Self::settle_shares_together`]). Whether the list of them was known when the refresh began
    /// (`StateDb::keep_shares_together_beside`).
    pub(crate) fn note_shares_together(&self, folders: &ShareFolders) -> Result<bool, rusqlite::Error> {
        let known = self.db.keep_shares_together_beside()?;
        let ShareFolders::Here(_, here) = folders else {
            return Ok(known);
        };
        let several = self.folders_of_several(here)?;
        let places_known = self.db.places_known()?;
        let mut not_known = Vec::new();
        for item in here.values().filter_map(|folder| folder.item.as_ref()).filter(|_| !places_known) {
            if self.db.get_file(item)?.is_none() {
                not_known.push(item.clone());
            }
        }
        self.db.change_shares_together(|together| {
            for item in not_known {
                together.entry(item).or_insert(false);
            }
            together.extend(several.into_iter().map(|key| (key, true)));
        })?;
        Ok(known)
    }

    /// The folders of `here` that are the place of several shares, as `StateDb::shares_together` has them: more than one row
    /// is at the place, or the one that is there is not the folder's own.
    fn folders_of_several(&self, here: &HashMap<String, ShareFolder>) -> Result<Vec<String>, rusqlite::Error> {
        let mut rows = HashMap::<String, HashSet<String>>::new();
        for (id, place) in self.db.share_folder_places()? {
            rows.entry(place).or_default().insert(id);
        }
        let mut several = Vec::new();
        for (place, folder) in here {
            let Some(mut shares) = rows.remove(place) else { continue };
            shares.extend(folder.item.clone());
            if shares.len() > 1 {
                several.push(folder.item.clone().unwrap_or_else(|| place.clone()));
            }
        }
        Ok(several)
    }

    /// After a refresh: the folders that were not known are of several shares when another share of the list, without a folder
    /// here, has the same name. Also with one, when the folder's own share is not in the list: where the other one was before,
    /// nothing says. `names`: what the owner of each share calls it; `None`: that is not known now, so it may be the same.
    /// Not when the list was `known` ([`Self::note_shares_together`]): it has every folder that had two, and only the same
    /// name adds one.
    /// Each is looked through at once, so only one with something in it that is not certain stays among them. And a
    /// folder that has one share now, and nothing in it that could be of another, is that one's from here on.
    pub(crate) fn settle_shares_together(
        &self,
        folders: &ShareFolders,
        names: &HashMap<String, Option<String>>,
        known: bool,
    ) -> Result<(), rusqlite::Error> {
        let ShareFolders::Here(sync_root, here) = folders else {
            return Ok(());
        };
        let mut together = self.db.shares_together()?;
        if together.is_empty() {
            return Ok(());
        }
        let mut now = SharesTogether::new();
        for (item, _) in together.iter().filter(|(_, known)| !**known) {
            let Some(folder) = here.values().find(|folder| folder.item.as_ref() == Some(item)) else {
                continue;
            };
            let leaf = folder.rel.rsplit('/').next().unwrap_or_default();
            let mut called = vec![place_of(without_mark(leaf, item))];
            called.extend(names.get(item).cloned().flatten().map(|name| place_of(&name)));
            let of_another = names.iter().any(|(id, name)| {
                id != item
                    && (folders.of(id).is_none() || !names.contains_key(item))
                    && name.as_ref().map_or(!known, |name| called.contains(&place_of(name)))
            });
            if of_another {
                now.insert(item.clone(), true);
            }
        }
        together.retain(|_, known| *known);
        together.extend(now);
        let several = self.folders_of_several(here)?;
        let mut done = Vec::new();
        for (key, _) in together.iter().filter(|(key, known)| **known && !several.contains(key)) {
            let mut at = here.iter().filter(|(place, folder)| folder.item.as_ref() == Some(key) || *place == key).peekable();
            // Its folder is not here now. One that names its item can come back with what is in it.
            let mut certain = at.peek().is_some() || is_directly_in(key);
            for (_, folder) in at {
                let mut look = Look {
                    db: &self.db,
                    sync_root,
                    shares: &[],
                    keeper: None,
                    all_certain: true,
                    found: Vec::new(),
                    left: Vec::new(),
                };
                certain = certain && !folder.unread && look.is_certain(&folder.rel)?;
            }
            if certain {
                done.push(key.clone());
            }
        }
        together.retain(|key, _| !done.contains(key));
        self.db.change_shares_together(|before| {
            // One that was written down meanwhile stays.
            before.retain(|key, known| *known && !done.contains(key));
            before.extend(together);
        })
    }

    /// Shares of `active` (ids of shared folders in the list, with their keys) that do not have the folder at their place to
    /// themselves get a place each: the one that the folder names keeps it, and each other one gets the place [`shared_leaf`]
    /// has for it. When the folder is of none of them (it names an item that is gone, or it is an ordinary one at the place
    /// of several) they all do. What is in the folder follows by its identity, and nothing else is moved.
    ///
    /// Not now, and looked at again by the next refresh, when anything of theirs there is not certain: the folder or
    /// something in it cannot be read, an operation of one of them is in the queue, or a rename made here is not sent. Nor
    /// while something in the folder of one that keeps it, or in a folder that would move, is no entry of an item (an
    /// ordinary file, a new folder).
    ///
    /// `listed`: every share in the list. One that is not in it ended, also when it has a row for a change that was not sent.
    pub(crate) fn separate_shares(
        &self,
        active: &[&str],
        listed: &[String],
        folders: &ShareFolders,
    ) -> Result<(), rusqlite::Error> {
        let ShareFolders::Here(sync_root, here) = folders else {
            return Ok(());
        };
        let (mut places, mut rows) = (HashMap::new(), BTreeMap::<String, Vec<(&str, String)>>::new());
        for id in active {
            let Some(row) = self.db.get_file(id)? else { continue };
            let path = row.path.trim_matches('/');
            if row.is_dir() && row.status != FileStatus::Trashing && is_directly_in(path) {
                places.insert(id.to_string(), path.to_lowercase());
                let leaf = path.rsplit('/').next().unwrap_or(path).to_string();
                let at = rows.entry(path.to_lowercase()).or_default();
                if at.iter().all(|(other, _)| other != id) {
                    at.push((id, leaf));
                }
            }
        }
        let mut leaves = Vec::new();
        let together = self.db.shares_together()?;
        for (place, shares) in rows {
            let Some(folder) = here.get(&place).filter(|folder| !folder.unread) else { continue };
            let keeper = folder.item.as_deref().filter(|item| shares.iter().any(|(id, _)| id == item));
            let leaves_it = match (&folder.item, keeper) {
                (_, Some(_)) => shares.len() > 1,
                // An ordinary folder that was the place of several is of none of them, also when one is left.
                (None, None) => shares.len() > 1 || together.contains_key(&place),
                // One in the list that has a row is on its way to another place.
                (Some(item), None) => !listed.contains(item) || self.db.get_file(item)?.is_none(),
            };
            if leaves_it {
                leaves.push((place, shares, folder, keeper));
            }
        }
        // Until then an entry can be at another place than its row and the lines say.
        if leaves.is_empty()
            || crate::state_db::first_walk_owed()
            || !self.db.places_known()?
            || self.any_renamed_here()
        {
            return Ok(());
        }
        // No delete, rename or move of an entry is taken in meanwhile.
        let _landing = trash_landing();
        let items = folders.items();
        for (place, shares, folder, keeper) in leaves {
            let ids: Vec<&str> = shares.iter().map(|(id, _)| *id).collect();
            // One with a folder of its own under another name, which no line knows of: the next walk says what that is.
            let mut has_another = false;
            for other in ids.iter().filter(|id| Some(**id) != keeper) {
                has_another |= folders.of(other).is_some() && self.db.moved_place(other)?.is_none();
            }
            if has_another || !self.db.shares_at_rest(&ids)? {
                continue;
            }
            let mut look = Look {
                db: &self.db,
                sync_root,
                shares: &ids,
                keeper,
                all_certain: keeper.is_some(),
                found: Vec::new(),
                left: Vec::new(),
            };
            if !look.is_certain(&folder.rel)? {
                tracing::debug!(shares = ids.len(), "shared folders with one name stay together for now");
                continue;
            }
            let Look { found, mut left, .. } = look;
            let mut others = Vec::new();
            for (id, leaf) in shares.iter().filter(|(id, _)| Some(*id) != keeper) {
                places.remove(*id);
                let leaf = shared_leaf(without_mark(leaf, id).to_string(), id, &places, &items);
                places.insert(id.to_string(), place_of(&leaf));
                others.push((id.to_string(), format!("{}/{leaf}", crate::shared_container::NAME)));
            }
            if self.db.separate_shares(&place, keeper, &others, &found)? {
                tracing::info!(shares = ids.len(), "shared folders with one name have a place each");
                if keeper.is_none() {
                    // The folders of what is gone go once nothing is in them.
                    left.extend(folder.item.is_some().then(|| folder.rel.clone()));
                    for rel in left {
                        self.db.record_removed_folder(&rel, now_secs())?;
                    }
                }
                // Their new folders are made by the next placeholder pass.
                crate::state_db::note_places_freed();
            }
        }
        Ok(())
    }
}

/// The sync folder a test has its shares in. Per thread: a test's own calls read it.
#[cfg(test)]
pub(crate) mod folder_for_tests {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    thread_local! {
        static FOLDER: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    pub(crate) fn set(sync_root: &Path) {
        FOLDER.with(|folder| *folder.borrow_mut() = Some(sync_root.to_path_buf()));
    }

    pub(super) fn get() -> Option<PathBuf> {
        FOLDER.with(|folder| folder.borrow().clone())
    }
}
