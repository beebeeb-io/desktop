//! The Files window's changes on a Mac, through the engine's own Finder-write queue.
//!
//! On a Mac the engine's sync root is an empty app-private folder: the person's files live in the system's File Provider
//! storage, and nothing watches a folder (`runner.rs`: macOS gets its creates over `ipc_socket` from the extension). So
//! a New folder, New file, Rename, Move, Duplicate or dropped file that did `std::fs` under that root either failed
//! (ENOENT) or went into a folder nothing reads. Here each one is the SAME queued write Finder's own create, rename or
//! move makes (`EngineBridge::queue_file_provider_create_from`, `queue_app_rename`): the row is written in the
//! transaction that queues the upload or op ("record the completion first"), so the list shows it at once, and the
//! caller tells Finder at once (`Engine::queued_files`: [`crate::file_provider_port::tell_finder`]).
//!
//! The checks are `file_ops`' own, read from the state alone (nothing under the sync root is looked at): the name rules,
//! a read-only share, the Backups tree (`backup_protect`), and a taken name in the folder (case-insensitive). The 8.3
//! short-name check (`name_alias::conflict_below`) guards a name on a disk folder; here there is none.
//! Windows queues these too when nothing on disk would change: the rename of an item whose name it allows no file for,
//! and a rename or move to where the entry still is (`has_the_name_on_disk`). That rename does look at the
//! disk, at the new name ([`refuse_anothers_place`], [`online_only_where_nothing_is`]).
//! The bridge itself refuses a read-only share and the Backups tree again for a rename and a move, as for Finder's.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{
    backup_protect, copy_name, folder_rel, join_rel, refuse_if_protected, refuse_if_shared_read_only,
    refuse_somebody_elses, validate_name, vault_tree, Mutation,
};
use crate::drive_v2::{case_place, DriveError};
use crate::engine_bridge::{
    entry_place, is_ignored_finder_name, same_place, EngineBridge, FinderWriteItemKind, FinderWriteOutcome, FinderWriteTarget,
};
use crate::state_db::{FileEntry, FileStatus, StateDb};
use crate::unknown_check::{entry_identity_at, ownership, EntryIdentity, Ownership};
use crate::watcher::{goes_into_a_share, leaves_its_share};

/// The label the staged copy of a window's bytes is journaled under (never a path, never opened).
const LABEL: &str = "files-window";

fn queue_error(error: anyhow::Error) -> DriveError {
    if crate::engine_bridge::engine_cause::<crate::engine_bridge::AcceptsClosed>(&error).is_some() {
        return DriveError::SignedOut;
    }
    if crate::engine_bridge::engine_cause::<crate::engine_bridge::UnknownItem>(&error).is_some() {
        return DriveError::NotFound;
    }
    let text = error.to_string();
    if text.contains("read-only") {
        DriveError::ReadOnly
    } else if crate::engine_bridge::engine_cause::<std::io::Error>(&error)
        .is_some_and(|e| e.kind() == std::io::ErrorKind::StorageFull)
    {
        DriveError::Quota
    } else {
        DriveError::Failed("queue")
    }
}

fn id_of(outcome: FinderWriteOutcome) -> Result<String, DriveError> {
    match outcome {
        FinderWriteOutcome::Queued {
            file_id: Some(id),
            ignored: false,
            ..
        } => Ok(id),
        _ => Err(DriveError::Failed("queue")),
    }
}

/// Refuse work inside a folder that has no path (its name could not be read): what is made there would be stored as an
/// item of the top level.
fn refuse_unplaced(folder: Option<&FileEntry>) -> Result<(), DriveError> {
    match folder {
        Some(folder) if folder.path.trim_matches('/').is_empty() => Err(DriveError::NotFound),
        _ => Ok(()),
    }
}

/// A name that is free in `parent` (case-insensitive, from the state), after every check a create has.
fn checked_new_child(
    db: &StateDb,
    parent: Option<&FileEntry>,
    name: &str,
    names: &mut Names,
) -> Result<(String, String), DriveError> {
    let name = validate_name(name)?;
    refuse_if_shared_read_only(db, parent)?;
    refuse_unplaced(parent)?;
    let rel = join_rel(&folder_rel(parent), &name);
    if backup_protect::protected_destination(db, &rel).is_some() {
        return Err(DriveError::ReadOnly);
    }
    if names.taken(db, parent, &name) {
        return Err(DriveError::NameTaken);
    }
    names.add(parent, &name);
    Ok((name, rel))
}

/// The names in the folders one press looks in, lowercased: read once for each folder, never once for each file that
/// goes in. A folder that could not be read is asked again, and its names count as taken.
#[derive(Default)]
pub struct Names(HashMap<Option<String>, (Instant, HashSet<String>)>);

/// Many files take minutes to go in, and a name can come from elsewhere meanwhile: after this long they are read again.
const NAMES_STAND_FOR: Duration = Duration::from_secs(2);

impl Names {
    /// Whether something in `parent` has the name `name`.
    fn taken(&mut self, db: &StateDb, parent: Option<&FileEntry>, name: &str) -> bool {
        let id = parent.map(|p| p.file_id.as_str());
        if crate::shared_container::has_the_name(id, name) {
            return true;
        }
        let (_, names) = match self.0.entry(id.map(str::to_string)) {
            Entry::Occupied(read) if read.get().0.elapsed() < NAMES_STAND_FOR => read.into_mut(),
            unread => match db.child_names_lowercase(id) {
                Ok(names) => unread.insert_entry((Instant::now(), names)).into_mut(),
                Err(_) => return true,
            },
        };
        names.contains(&name.to_lowercase())
    }

    /// `name` goes into `parent` with this press.
    fn add(&mut self, parent: Option<&FileEntry>, name: &str) {
        if let Some((_, names)) = self.0.get_mut(&parent.map(|p| p.file_id.clone())) {
            names.insert(name.to_lowercase());
        }
    }
}

fn taken_in(db: &StateDb, parent_id: Option<&str>, name: &str) -> bool {
    crate::shared_container::has_the_name(parent_id, name)
        || db
            .child_names_lowercase(parent_id)
            .map(|names| names.contains(&name.to_lowercase()))
            .unwrap_or(true)
}

fn create_target(parent: Option<&FileEntry>, name: &str, rel: String, kind: FinderWriteItemKind) -> FinderWriteTarget {
    let file = kind == FinderWriteItemKind::File;
    FinderWriteTarget {
        file_id: None,
        parent_id: parent.map(|p| p.file_id.clone()),
        filename: name.to_string(),
        rel_path: Some(rel),
        kind,
        contents_path: file.then(|| LABEL.to_string()),
        content_type: None,
        base_version_identifier: None,
    }
}

/// New folder in `parent` (`None`: the top). Returns the folder's id.
pub fn create_folder(bridge: &EngineBridge, parent: Option<&FileEntry>, name: &str) -> Result<String, DriveError> {
    create_folder_in(bridge, parent, name, &mut Names::default())
}

fn create_folder_in(
    bridge: &EngineBridge,
    parent: Option<&FileEntry>,
    name: &str,
    names: &mut Names,
) -> Result<String, DriveError> {
    let (name, rel) = checked_new_child(bridge.db(), parent, name, names)?;
    let target = create_target(parent, &name, rel, FinderWriteItemKind::Folder);
    let write = bridge
        .queue_file_provider_create_from(target, None)
        .map_err(queue_error)?;
    id_of(write.outcome)
}

/// A new file holding `held` (read from the start), named `name`, in `parent`. Returns the file's id.
fn create_file_from(
    bridge: &EngineBridge,
    parent: Option<&FileEntry>,
    name: &str,
    held: &File,
    names: &mut Names,
) -> Result<String, DriveError> {
    let (name, rel) = checked_new_child(bridge.db(), parent, name, names)?;
    let target = create_target(parent, &name, rel, FinderWriteItemKind::File);
    let write = bridge
        .queue_file_provider_create_from(target, Some(held))
        .map_err(queue_error)?;
    id_of(write.outcome)
}

/// A new file of `bytes` (empty for a new text file). Over [`super::CREATE_FILE_LIMIT`] is [`DriveError::TooLarge`].
pub fn create_file(
    bridge: &EngineBridge,
    parent: Option<&FileEntry>,
    name: &str,
    bytes: &[u8],
) -> Result<String, DriveError> {
    if bytes.len() as u64 > super::CREATE_FILE_LIMIT {
        return Err(DriveError::TooLarge);
    }
    let held = held_bytes(bytes)?;
    create_file_from(bridge, parent, name, &held, &mut Names::default())
}

fn held_bytes(bytes: &[u8]) -> Result<File, DriveError> {
    use std::io::{Seek, SeekFrom, Write};
    let mut file = tempfile::tempfile().map_err(DriveError::io)?;
    file.write_all(bytes).map_err(DriveError::io)?;
    file.flush().map_err(DriveError::io)?;
    file.seek(SeekFrom::Start(0)).map_err(DriveError::io)?;
    Ok(file)
}

/// The row's path in the form the state stores it (a leading `/` when the row's has one).
fn stored_like(entry: &FileEntry, rel: &str) -> String {
    if entry.path.starts_with('/') {
        format!("/{rel}")
    } else {
        rel.to_string()
    }
}

fn kind_of(entry: &FileEntry) -> FinderWriteItemKind {
    if entry.is_dir() {
        FinderWriteItemKind::Folder
    } else {
        FinderWriteItemKind::File
    }
}

fn rename_queue(
    bridge: &EngineBridge,
    entry: &FileEntry,
    name: &str,
    parent_id: Option<String>,
    new_rel: &str,
) -> Result<String, DriveError> {
    let content_type = bridge
        .db()
        .get_file_contract_state(&entry.file_id)
        .map_err(DriveError::db)?
        .and_then(|c| c.content_type);
    let target = FinderWriteTarget {
        file_id: Some(entry.file_id.clone()),
        parent_id,
        filename: name.to_string(),
        rel_path: None,
        kind: kind_of(entry),
        contents_path: None,
        content_type,
        base_version_identifier: None,
    };
    let write = bridge
        .queue_app_rename(target, &entry.path, &stored_like(entry, new_rel))
        .map_err(queue_error)?;
    id_of(write)
}

/// Rename `entry`. Returns its id (the same row).
pub fn rename(bridge: &EngineBridge, entry: &FileEntry, name: &str) -> Result<String, DriveError> {
    let db = bridge.db();
    let name = validate_name(name)?;
    let old_rel = entry.path.trim_matches('/').to_string();
    let parent_rel = old_rel.rsplit_once('/').map_or("", |(p, _)| p).to_string();
    let leaf = vault_tree::folder_leaf_name(&old_rel).ok_or(DriveError::NotFound)?;
    if leaf == name {
        return Ok(entry.file_id.clone());
    }
    refuse_if_shared_read_only(db, Some(entry))?;
    refuse_if_protected(db, &old_rel, Mutation::Rename)?;
    let case_only = leaf.to_lowercase() == name.to_lowercase();
    if !case_only {
        // The entry's own parent id, never the root's names when that parent row is missing.
        if taken_in(db, entry.parent_id.as_deref(), &name) {
            return Err(DriveError::NameTaken);
        }
    }
    let new_rel = join_rel(&parent_rel, &name);
    rename_queue(bridge, entry, &name, entry.parent_id.clone(), &new_rel)
}

/// Windows, before the queued [`rename`] of an item whose name it allows no file for: `NameTaken` when something that
/// is not known to be the item's own is on disk at the new name (a file that is not listed yet, an entry another item
/// left behind). The row would take that entry for its own.
pub fn refuse_anothers_place(
    db: &StateDb,
    sync_root: &Path,
    entry: &FileEntry,
    name: &str,
) -> Result<(), DriveError> {
    // A name the rename refuses itself.
    let Ok(name) = validate_name(name) else { return Ok(()) };
    let old_rel = entry.path.trim_matches('/');
    let rel = join_rel(old_rel.rsplit_once('/').map_or("", |(parent, _)| parent), &name);
    if anothers_entry_at(db, sync_root, entry, &rel)? {
        return Err(DriveError::NameTaken);
    }
    Ok(())
}

/// Whether an entry that is not known to be `entry`'s is on disk at `rel`, or, in a folder that is there, at the place
/// of one of the items in it.
fn anothers_entry_at(db: &StateDb, sync_root: &Path, entry: &FileEntry, rel: &str) -> Result<bool, DriveError> {
    if !case_place::has_place_on_windows(rel) {
        // Its own name, or a folder's above it: nothing can be there.
        return Ok(false);
    }
    let on_disk = db.disk_path_at(rel).map_err(DriveError::db)?;
    let Some(place) = EngineBridge::placeholder_path_under(sync_root, &on_disk) else {
        return Ok(true);
    };
    let meta = match std::fs::symlink_metadata(&place) {
        Ok(meta) => meta,
        Err(error) => return Ok(error.kind() != std::io::ErrorKind::NotFound),
    };
    let identity = entry_identity_at(&place);
    let own = match &identity {
        // A folder made on this PC stays a plain folder: it may be this one's own, left at its old name.
        // An ordinary file where the item's entry is: its newest save.
        EntryIdentity::NotPlaceholder => {
            (entry.is_dir() && meta.is_dir())
                || (!entry.is_dir()
                    && meta.is_file()
                    && db.moved_place(&entry.file_id).map_err(DriveError::db)?.is_some()
                    && same_place(&db.disk_path_of(&entry.file_id, &entry.path).map_err(DriveError::db)?, &on_disk))
        }
        EntryIdentity::Names(_) => ownership(db, &identity, &entry.file_id, &on_disk) == Ownership::Own,
        EntryIdentity::Nameless | EntryIdentity::Unreadable => false,
    };
    if !own {
        return Ok(true);
    }
    if entry.is_dir() {
        for (child, _) in db.children_of(Some(entry.file_id.as_str())).map_err(DriveError::db)? {
            let path = child.path.trim_matches('/');
            let leaf = path.rsplit('/').next().unwrap_or(path);
            if anothers_entry_at(db, sync_root, &child, &join_rel(rel, leaf))? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Windows, after the queued [`rename`] of an item whose name it allowed no file for: a file of it that was downloaded
/// under an older name has nothing at its new place, so it is online only there and the placeholder pass makes its
/// entry. One whose entry is still at its old place, as its line says, has it there: the mover brings it over.
pub fn online_only_where_nothing_is(db: &StateDb, sync_root: &Path, id: &str) -> Result<(), DriveError> {
    let Some(entry) = db.get_file(id).map_err(DriveError::db)? else {
        return Ok(());
    };
    if !sync_root.is_dir() {
        return Ok(());
    }
    for (file_id, path) in db.local_rows_at_or_under(&entry.path).map_err(DriveError::db)? {
        if !case_place::has_place_on_windows(&path) {
            continue;
        }
        let Some(place) = entry_place(db, sync_root, &file_id, &path) else {
            continue;
        };
        // Read before the look at the disk: a fetch recorded since is not wiped.
        let Some(seq) = db.content_seq(&file_id).map_err(DriveError::db)? else {
            continue;
        };
        let missing =
            std::fs::symlink_metadata(&place).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
        if missing {
            // While the row is still `Local`: the change to online only moves the agreed content into the fetch record.
            db.wipe_fetched_content_if_unchanged(&file_id, seq)
                .map_err(DriveError::db)?;
            db.set_status_if(&file_id, FileStatus::Local, FileStatus::CloudOnly)
                .map_err(DriveError::db)?;
        }
    }
    Ok(())
}

/// Move `entries` into `target` (`None`: the top). All are checked before the first is queued.
pub fn move_items(
    bridge: &EngineBridge,
    entries: &[FileEntry],
    target: Option<&FileEntry>,
    ids: &mut Vec<String>,
) -> Result<(), DriveError> {
    let db = bridge.db();
    let target_rel = folder_rel(target);
    let target_id = target.map(|t| t.file_id.as_str());
    refuse_if_shared_read_only(db, target)?;
    refuse_unplaced(target)?;
    let mut plan = Vec::new();
    let mut names = Names::default();
    let mut batch_names = HashSet::new();
    for entry in entries {
        if entry.parent_id.as_deref() == target_id {
            continue;
        }
        let old_rel = entry.path.trim_matches('/').to_string();
        let (lower_old, lower_target) = (old_rel.to_lowercase(), target_rel.to_lowercase());
        if entry.is_dir() && (lower_target == lower_old || lower_target.starts_with(&format!("{lower_old}/"))) {
            return Err(DriveError::Conflict);
        }
        refuse_somebody_elses(db, entry)?;
        // The server refuses both, always, as in the sync folder: a queued one would show the item at the wrong place.
        if leaves_its_share(db, &entry.file_id, target_id)
            || goes_into_a_share(db, entry, target_id).map_err(DriveError::db)?
        {
            return Err(DriveError::ReadOnly);
        }
        let name = vault_tree::folder_leaf_name(&old_rel).ok_or(DriveError::NotFound)?;
        let new_rel = join_rel(&target_rel, &name);
        let own = backup_protect::own_backups();
        if backup_protect::move_refusal(db, &own, &old_rel, Mutation::Move, Some(&new_rel)).is_some() {
            return Err(DriveError::ReadOnly);
        }
        if names.taken(db, target, &name) {
            return Err(DriveError::NameTaken);
        }
        // Two items of one batch with the same name (case-insensitive) would meet in the folder.
        if !batch_names.insert(name.to_lowercase()) {
            return Err(DriveError::NameTaken);
        }
        plan.push((entry, name, new_rel));
    }
    for (entry, name, new_rel) in plan {
        ids.push(rename_queue(
            bridge,
            entry,
            &name,
            target_id.map(str::to_string),
            &new_rel,
        )?);
    }
    Ok(())
}

/// Where a file's bytes come from for [`duplicate`]: asked for each file of the copy, one at a time.
pub type BytesOf<'a> = dyn Fn(&FileEntry) -> Result<Vec<u8>, DriveError> + 'a;

/// A copy of `entry` next to it, named as `file_ops::copy_name` names it. A folder is copied with what is in it.
/// The ids queued are added to `ids`, the copy's first.
pub fn duplicate(
    bridge: &EngineBridge,
    entry: &FileEntry,
    bytes_of: &BytesOf<'_>,
    ids: &mut Vec<String>,
) -> Result<(), DriveError> {
    let db = bridge.db();
    let old_rel = entry.path.trim_matches('/').to_string();
    let name = vault_tree::folder_leaf_name(&old_rel).ok_or(DriveError::NotFound)?;
    // A parent id whose row is missing: the copy is not made at the top.
    let parent = match entry.parent_id.as_deref() {
        Some(p) => Some(db.get_file(p).map_err(DriveError::db)?.ok_or(DriveError::NotFound)?),
        None => None,
    };
    // Every file of the tree is checked before the first create: no partial copy for a file that is too large.
    check_copyable(db, entry)?;
    // A file's bytes can take minutes to come: its copy is named after that. Another copy of the same file can have
    // taken a name meanwhile.
    let held = if entry.is_dir() { None } else { Some(held_bytes(&bytes_of(entry)?)?) };
    let mut names = Names::default();
    for attempt in 1..1000 {
        let candidate = copy_name(&name, attempt);
        if names.taken(db, parent.as_ref(), &candidate) {
            continue;
        }
        if let Some(held) = &held {
            ids.push(create_file_from(bridge, parent.as_ref(), &candidate, held, &mut names)?);
            return Ok(());
        }
        copy_tree(bridge, entry, parent.as_ref(), &candidate, bytes_of, ids, &mut names)?;
        return Ok(());
    }
    Err(DriveError::NameTaken)
}

fn check_copyable(db: &StateDb, entry: &FileEntry) -> Result<(), DriveError> {
    if !entry.is_dir() {
        let size = u64::try_from(entry.size_bytes).unwrap_or(0);
        return if size > crate::app::queued_files_api::DUPLICATE_MAX {
            Err(DriveError::TooLarge)
        } else {
            Ok(())
        };
    }
    for (child, _) in db.children_of(Some(entry.file_id.as_str())).map_err(DriveError::db)? {
        let leaf = vault_tree::folder_leaf_name(child.path.trim_matches('/')).ok_or(DriveError::NotFound)?;
        if !is_ignored_finder_name(&leaf) {
            check_copyable(db, &child)?;
        }
    }
    Ok(())
}

fn copy_tree(
    bridge: &EngineBridge,
    entry: &FileEntry,
    parent: Option<&FileEntry>,
    name: &str,
    bytes_of: &BytesOf<'_>,
    ids: &mut Vec<String>,
    names: &mut Names,
) -> Result<(), DriveError> {
    let db = bridge.db();
    if !entry.is_dir() {
        // Names read before the bytes came are read again when that took long ([`NAMES_STAND_FOR`]).
        let held = held_bytes(&bytes_of(entry)?)?;
        ids.push(create_file_from(bridge, parent, name, &held, names)?);
        return Ok(());
    }
    let id = create_folder_in(bridge, parent, name, names)?;
    ids.push(id.clone());
    let made = db.get_file(&id).map_err(DriveError::db)?.ok_or(DriveError::NotFound)?;
    for (child, _) in db.children_of(Some(entry.file_id.as_str())).map_err(DriveError::db)? {
        let leaf = vault_tree::folder_leaf_name(child.path.trim_matches('/')).ok_or(DriveError::NotFound)?;
        // A name the bridge ignores (a `.DS_Store`) was never uploaded: it is not copied either.
        if is_ignored_finder_name(&leaf) {
            continue;
        }
        copy_tree(bridge, &child, Some(&made), &leaf, bytes_of, ids, names)?;
    }
    Ok(())
}

/// Files and folders from this PC into `parent` (the window's upload and a drop). A clash gets a numeric suffix.
/// Returns how many top-level items went in. The bytes are read from each file as the queue stages them.
pub fn copy_in(
    bridge: &EngineBridge,
    parent: Option<&FileEntry>,
    sources: &[PathBuf],
    ids: &mut Vec<String>,
    names: &mut Names,
) -> Result<usize, DriveError> {
    refuse_if_shared_read_only(bridge.db(), parent)?;
    let mut started = 0;
    for source in sources {
        let Ok(meta) = std::fs::symlink_metadata(source) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let Some(name) = source.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        // A name the bridge ignores (`.DS_Store`, `~$x.docx`) is never queued, so never an error either.
        if validate_name(&name).is_err() || is_ignored_finder_name(&name) {
            continue;
        }
        let free = free_name(bridge.db(), parent, &name, names)?;
        copy_in_tree(bridge, source, parent, &free, ids, names)?;
        started += 1;
    }
    Ok(started)
}

fn free_name(
    db: &StateDb,
    parent: Option<&FileEntry>,
    name: &str,
    names: &mut Names,
) -> Result<String, DriveError> {
    if !names.taken(db, parent, name) {
        return Ok(name.to_string());
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, Some(ext)),
        _ => (name, None),
    };
    for n in 2..1000 {
        let candidate = match ext {
            Some(ext) => format!("{stem} ({n}).{ext}"),
            None => format!("{stem} ({n})"),
        };
        if !names.taken(db, parent, &candidate) {
            return Ok(candidate);
        }
    }
    Err(DriveError::NameTaken)
}

fn copy_in_tree(
    bridge: &EngineBridge,
    source: &Path,
    parent: Option<&FileEntry>,
    name: &str,
    ids: &mut Vec<String>,
    names: &mut Names,
) -> Result<(), DriveError> {
    let meta = std::fs::symlink_metadata(source).map_err(DriveError::io)?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if !meta.is_dir() {
        let file = File::open(source).map_err(DriveError::io)?;
        ids.push(create_file_from(bridge, parent, name, &file, names)?);
        return Ok(());
    }
    let id = create_folder_in(bridge, parent, name, names)?;
    ids.push(id.clone());
    let made = bridge
        .db()
        .get_file(&id)
        .map_err(DriveError::db)?
        .ok_or(DriveError::NotFound)?;
    let mut children: Vec<_> = std::fs::read_dir(source).map_err(DriveError::io)?.flatten().collect();
    children.sort_by_key(|c| c.file_name());
    for child in children {
        let child_name = child.file_name().to_string_lossy().into_owned();
        if validate_name(&child_name).is_err() || is_ignored_finder_name(&child_name) {
            continue;
        }
        copy_in_tree(bridge, &child.path(), Some(&made), &child_name, ids, names)?;
    }
    Ok(())
}
