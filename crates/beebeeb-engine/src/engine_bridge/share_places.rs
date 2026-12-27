//! 0.9.7: whose a folder directly in "Shared with me" is ([`crate::shared_container`]), by what is on disk.
//!
//! A row says where a share goes; a folder's identity says whose it is. A refresh reads the folders first, so that a share
//! gets no place that a folder of another item has ([`share_folders`]), and gives two shares whose rows have one place a
//! place each ([`EngineBridge::separate_shares`]). Where the two do not agree, nothing new in the folder is sent
//! ([`is_another_items_folder`], [`EngineBridge::has_two_shares`]).
//!
//! Only where the container is on disk: Windows, and test builds, which follow it.

use super::*;
use crate::shared_container::{is_directly_in, place_of, shared_item_of, shared_leaf, without_mark};
use crate::state_db::share_places::EntryHere;
use crate::unknown_check::{EntryIdentity, entry_identity_at};
use std::collections::BTreeMap;

/// A folder directly in the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShareFolder {
    /// Its path in the sync folder.
    pub rel: String,
    /// The item it names. `None`: it names none, or it could not be read.
    pub item: Option<String>,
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

    /// The path of the folder that names the item `file_id`.
    pub fn of(&self, file_id: &str) -> Option<&str> {
        let Self::Here(_, folders) = self else {
            return None;
        };
        let named = folders.values().filter(|folder| folder.item.as_deref() == Some(file_id));
        named.map(|folder| folder.rel.as_str()).min()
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
        let item = match entry_identity_at(&entry.path()) {
            EntryIdentity::Names(id) => Some(item_id_of(db, &id).ok()?),
            _ => None,
        };
        let leaf = entry.file_name().to_string_lossy().into_owned();
        let rel = format!("{}/{leaf}", crate::shared_container::NAME);
        folders.insert(place_of(&leaf), ShareFolder { rel, item });
    }
    here(folders)
}

/// Whether the shared item that `rel` (on disk) is in, or is itself, has a folder that names another item than the row at
/// its place: that place says nothing of what is in the folder. One that cannot be read may be such a one.
pub(crate) fn is_another_items_folder(db: &StateDb, sync_root: &Path, rel: &str) -> Result<bool, rusqlite::Error> {
    let Some(shared) = shared_item_of(rel).filter(|_| crate::state_db::FOLLOWS_PLACES) else {
        return Ok(false);
    };
    let folder = sync_root.join(shared.replace('/', std::path::MAIN_SEPARATOR_STR));
    let item = match entry_identity_at(&folder) {
        EntryIdentity::Names(id) => item_id_of(db, &id)?,
        EntryIdentity::Unreadable => return Ok(true),
        EntryIdentity::NotPlaceholder | EntryIdentity::Nameless => return Ok(false),
    };
    let rows = db.file_rows_at_disk(shared)?;
    Ok(!rows.is_empty() && rows.iter().all(|row| row.file_id != item))
}

/// What is in the folder at `dir`, which names `folder`, at any depth: every entry with the item its folder names, when each
/// of them is the entry of an item of `shares`. `Err`: the first one that is not, or that is not certain now.
///
/// What the system and the Office apps make for themselves (`desktop.ini`, `Thumbs.db`) is never sent, so it says nothing:
/// it stays where it is.
fn entries_in(
    db: &StateDb,
    sync_root: &Path,
    dir: &Path,
    folder: &str,
    shares: &[&str],
    found: &mut Vec<EntryHere>,
) -> Result<(), PathBuf> {
    let not_certain = || dir.to_path_buf();
    for entry in std::fs::read_dir(dir).map_err(|_| not_certain())? {
        let entry = entry.map_err(|_| not_certain())?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|_| path.clone())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if kind.is_file() && is_system_file_name(&name) && !name.starts_with("~$") {
            continue;
        }
        let Some(own) = own_entry(db, sync_root, &path, shares).map_err(|_| path.clone())? else {
            return Err(path);
        };
        if kind.is_dir() {
            let before = found.len();
            entries_in(db, sync_root, &path, &own.0, shares, found)?;
            // No line can say that an entry is in the copy of a folder.
            if !own.1 && found.len() > before {
                return Err(path);
            }
        }
        // A copy that was left behind goes with the folder it is in; the item's entry is the other one.
        if own.1 {
            found.push(EntryHere { file_id: own.0, folder_id: folder.to_string(), name });
        }
    }
    Ok(())
}

/// The item of `shares` that the entry at `path` names, and whether this is its entry (else that one is at its own place).
/// `None`: it names none of them, or the item's entry is not where it is known to be.
fn own_entry(
    db: &StateDb,
    sync_root: &Path,
    path: &Path,
    shares: &[&str],
) -> Result<Option<(String, bool)>, rusqlite::Error> {
    let (EntryIdentity::Names(named), Some(rel)) = (entry_identity_at(path), relative_db_path(sync_root, path)) else {
        return Ok(None);
    };
    let id = item_id_of(db, &named)?;
    let of_them = db
        .get_file_contract_state(&id)?
        .and_then(|contract| contract.shared_root_id)
        .is_some_and(|share| shares.contains(&share.as_str()));
    let Some(row) = db.get_file(&id)?.filter(|row| of_them && row.status != FileStatus::Trashing) else {
        return Ok(None);
    };
    let place = db.disk_path_of(&id, &row.path)?;
    if same_place(&place, &rel) {
        return Ok(Some((id, true)));
    }
    let own = EngineBridge::placeholder_path_under(sync_root, &place);
    let there = own.map_or(EntryIdentity::NotPlaceholder, |own| entry_identity_at(&own));
    Ok(match there {
        EntryIdentity::Names(other) if item_id_of(db, &other)? == id => Some((id, false)),
        _ => None,
    })
}

/// The entry that kept the shares at a place together at the last look, by its folder. While it is there no other one is
/// asked: a large folder is not read through at every refresh.
static IN_THE_WAY: std::sync::Mutex<BTreeMap<PathBuf, PathBuf>> = std::sync::Mutex::new(BTreeMap::new());

fn in_the_way() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, PathBuf>> {
    IN_THE_WAY.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl EngineBridge {
    /// Whether the folder in the container that `path` is in has the rows of two shares: nothing new in it is sent, as
    /// nobody can say for whom it is.
    pub(crate) fn has_two_shares(&self, sync_root: &Path, path: &Path) -> Result<bool, rusqlite::Error> {
        if !crate::state_db::FOLLOWS_PLACES {
            return Ok(false);
        }
        let Some(rel) = path.parent().and_then(|dir| relative_db_path(sync_root, dir)) else {
            return Ok(false);
        };
        match shared_item_of(&rel) {
            Some(shared) => Ok(self.db.share_folders_at(&shared.to_lowercase())? > 1),
            None => Ok(false),
        }
    }

    /// Shares of `active` (ids of shared folders in the list, with their keys) whose rows have one place: the one that the
    /// folder there names keeps it, and each other one gets the place [`shared_leaf`] has for it. What is in the folder
    /// follows by its identity.
    ///
    /// Not now, and looked at again by the next refresh, when anything there is not certain: the folder names none of them
    /// or cannot be read, something in it is no entry of one of their items (an ordinary file, a new folder), an operation
    /// of one of them is in the queue, or a rename made here is not sent.
    pub(crate) fn separate_shares(&self, active: &[&str], folders: &ShareFolders) -> Result<(), rusqlite::Error> {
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
        rows.retain(|_, shares| shares.len() > 1);
        if rows.is_empty() {
            in_the_way().clear();
            return Ok(());
        }
        // Until then an entry can be at another place than its row and the lines say.
        if crate::state_db::first_walk_owed() || !self.db.places_known()? || self.any_renamed_here() {
            return Ok(());
        }
        // No delete, rename or move of an entry is taken in meanwhile.
        let _landing = trash_landing();
        let items = folders.items();
        for (place, shares) in rows {
            let ids: Vec<&str> = shares.iter().map(|(id, _)| *id).collect();
            let Some(folder) = here.get(&place) else { continue };
            let Some(keeper) = folder.item.as_deref().filter(|item| ids.contains(item)) else {
                continue;
            };
            // One with a folder of its own under another name, which no line knows of: the next walk says what that is.
            let mut has_another = false;
            for other in ids.iter().filter(|id| **id != keeper) {
                has_another |= folders.of(other).is_some() && self.db.moved_place(other)?.is_none();
            }
            if has_another || !self.db.shares_at_rest(&ids)? {
                continue;
            }
            let dir = sync_root.join(folder.rel.replace('/', std::path::MAIN_SEPARATOR_STR));
            let before = in_the_way().get(&dir).cloned();
            if let Some(entry) = before.filter(|entry| *entry != dir)
                && std::fs::symlink_metadata(&entry).is_ok()
                && own_entry(&self.db, sync_root, &entry, &ids)?.is_none()
            {
                continue;
            }
            let mut entries = Vec::new();
            if let Err(entry) = entries_in(&self.db, sync_root, &dir, keeper, &ids, &mut entries) {
                in_the_way().insert(dir, entry);
                tracing::debug!(shares = ids.len(), "shared folders with one name stay together for now");
                continue;
            }
            in_the_way().remove(&dir);
            let mut others = Vec::new();
            for (id, leaf) in shares.iter().filter(|(id, _)| *id != keeper) {
                places.remove(*id);
                let leaf = shared_leaf(without_mark(leaf, id).to_string(), id, &places, &items);
                places.insert(id.to_string(), place_of(&leaf));
                others.push((id.to_string(), format!("{}/{leaf}", crate::shared_container::NAME)));
            }
            if self.db.separate_shares(&place, keeper, &others, &entries)? {
                tracing::info!(shares = ids.len(), "shared folders with one name have a place each");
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
