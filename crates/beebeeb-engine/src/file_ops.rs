//! File operations on a sync root: create, rename, move, duplicate and copy-in.
//!
//! Ported from `src-tauri/src/drive_v2/fsops.rs` as text: the same rules, the same checks, in the
//! engine crate so the native shell can reach them through `Engine` without Tauri. No network, no
//! key: the engine's watcher uploads changes from the sync root, and core encrypts.
//!
//! Every path is built from a state DB path, never from the UI, and checked twice: the string checks
//! of [`path_safety::reject_unsafe_rel_path`], then containment under the sync root. The Backups tree
//! keeps its protection (LD-0113): [`backup_protect`] answers before anything is changed.

use std::path::{Path, PathBuf};

use beebeeb_core::backup::Mutation;

use crate::backup_protect;
use crate::drive_v2::DriveError;
use crate::drive_v2::case_place;
use crate::path_safety;
use crate::state_db::{FileEntry, FileStatus, Namespace, PERMISSION_WRITE, StateDb};
use crate::vault_tree;

mod create_file;
pub mod queued;
pub use create_file::{CREATE_FILE_LIMIT, create_file, list_new_file};

// ---------------------------------------------------------------------------
// Name validation (same rules as `fsops::validate_name`)
// ---------------------------------------------------------------------------

const WINDOWS_RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1", "lpt2",
    "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// A name the user typed, or the one a file that is added has: one path segment. A Mac takes what Finder takes in the
/// Beebeeb folder (`Really?.pdf`; Finder shows `12:3.pdf` as `12/3.pdf`), or a file dropped on the window would be left out
/// without a word; a PC marks an item whose name it doesn't allow (`drive_v2::case_place`). Elsewhere: a name that
/// Windows, macOS and Linux all accept.
pub fn validate_name(name: &str) -> Result<String, DriveError> {
    let name = name.trim();
    let mac = cfg!(target_os = "macos");
    let bad_char = |c: char| {
        c.is_control() || matches!(c, '/' | '\\') || (!mac && matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    };
    let stem = name.split('.').next().unwrap_or("").to_ascii_lowercase();
    let windows_refuses = name.ends_with('.') || WINDOWS_RESERVED.contains(&stem.as_str());
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.len() > 255
        || name.chars().any(bad_char)
        || (!mac && windows_refuses)
    {
        return Err(DriveError::InvalidName);
    }
    Ok(name.to_string())
}

// ---------------------------------------------------------------------------
// Path helpers
// ---------------------------------------------------------------------------

fn join_rel(parent_rel: &str, name: &str) -> String {
    let parent = parent_rel.trim_matches('/');
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

/// The state DB path of a folder (`""` for the root).
pub fn folder_rel(folder: Option<&FileEntry>) -> String {
    folder.map(|f| f.path.trim_matches('/').to_string()).unwrap_or_default()
}

/// `sync_root` + a state DB path, refused when it could leave the root or reaches another entry than the one it names
/// (`name_alias::conflict_below`: an 8.3 short name, a link).
pub fn full_path(sync_root: &Path, rel: &str) -> Result<PathBuf, DriveError> {
    let rel = rel.trim_matches('/');
    if rel.is_empty() {
        return Ok(sync_root.to_path_buf());
    }
    path_safety::reject_unsafe_rel_path(rel).map_err(|_| DriveError::NotFound)?;
    if cfg!(target_os = "windows") && !crate::stored_path::has_place_on_windows(rel) {
        return Err(DriveError::NotFound);
    }
    let full = sync_root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    // Not on disk yet (a new name, or a folder the engine has not placed): the nearest ancestor that
    // is must be inside the root; the segments below it passed the string checks.
    let anchor = full
        .ancestors()
        .find(|p| p.exists())
        .map(Path::to_path_buf)
        .unwrap_or_default();
    if !path_safety::is_contained(sync_root, &anchor) {
        return Err(DriveError::NotFound);
    }
    match crate::name_alias::conflict_below(sync_root, &full) {
        Ok(None) => Ok(full),
        Ok(Some(_)) => Err(DriveError::NameTaken),
        Err(_) => Err(DriveError::Failed("name check")),
    }
}

/// [`full_path`] of an item that is already there: when that place is another entry's, no new name is the one taken.
fn source_path(sync_root: &Path, rel: &str) -> Result<PathBuf, DriveError> {
    full_path(sync_root, rel).map_err(|refused| match refused {
        DriveError::NameTaken => DriveError::Failed("name check"),
        other => other,
    })
}

/// Where the row's entry is inside the sync root: its state DB path, or the place it still has while a rename or move
/// made elsewhere waits here (`state_db::moved_places`).
pub fn entry_path(db: &StateDb, sync_root: &Path, entry: &FileEntry) -> Result<PathBuf, DriveError> {
    source_path(sync_root, &rel_on_disk(db, entry)?)
}

/// [`entry_path`], below the sync root.
fn rel_on_disk(db: &StateDb, entry: &FileEntry) -> Result<String, DriveError> {
    let rel = db.disk_path_of(&entry.file_id, &entry.path).map_err(DriveError::db)?;
    Ok(rel.trim_matches('/').to_string())
}

/// The place on disk of a child named `name` in the folder `parent_id` at the state DB path `parent_rel`.
fn child_path(
    db: &StateDb,
    sync_root: &Path,
    parent_id: Option<&str>,
    parent_rel: &str,
    name: &str,
) -> Result<PathBuf, DriveError> {
    full_path(sync_root, &join_rel(&folder_on_disk(db, parent_id, parent_rel)?, name))
}

/// Where the folder `parent_id` at the state DB path `parent_rel` is inside the sync root.
fn folder_on_disk(db: &StateDb, parent_id: Option<&str>, parent_rel: &str) -> Result<String, DriveError> {
    let rel = match parent_id {
        Some(id) if !parent_rel.is_empty() => db.disk_path_of(id, parent_rel),
        _ => db.disk_path_at(parent_rel),
    };
    Ok(rel.map_err(DriveError::db)?.trim_matches('/').to_string())
}

/// Whether a child named `name` exists in `parent_rel`, as Windows and macOS compare names
/// (case-insensitively): on disk, or in the mirror (a cloud-only item has no bytes but has a name).
pub fn name_taken(db: &StateDb, sync_root: &Path, parent_id: Option<&str>, parent_rel: &str, name: &str) -> bool {
    crate::shared_container::has_the_name(parent_id, name)
        || names_in(db, sync_root, parent_id, parent_rel).is_none_or(|names| names.contains(&name.to_lowercase()))
}

/// The names in `parent_rel`, lowercased, on disk and in the mirror ([`name_taken`]). `None`: where the folder is on disk
/// can't be told, so no name is known to be free there.
fn names_in(
    db: &StateDb,
    sync_root: &Path,
    parent_id: Option<&str>,
    parent_rel: &str,
) -> Option<std::collections::HashSet<String>> {
    let mut names = db.child_names_lowercase(parent_id).unwrap_or_default();
    let dir = folder_on_disk(db, parent_id, parent_rel).and_then(|rel| full_path(sync_root, &rel)).ok()?;
    if let Ok(entries) = std::fs::read_dir(dir) {
        names.extend(entries.flatten().map(|e| e.file_name().to_string_lossy().to_lowercase()));
    }
    Some(names)
}

// ---------------------------------------------------------------------------
// Protection checks
// ---------------------------------------------------------------------------

fn refuse_if_protected(db: &StateDb, rel: &str, mutation: Mutation) -> Result<(), DriveError> {
    let own = backup_protect::own_backups();
    match backup_protect::protected_reason(db, &own, rel, mutation) {
        Some(_) => Err(DriveError::ReadOnly),
        None => Ok(()),
    }
}

fn refuse_if_shared_read_only(db: &StateDb, entry: Option<&FileEntry>) -> Result<(), DriveError> {
    let Some(entry) = entry else { return Ok(()) };
    if is_shared_read_only(db, &entry.file_id)? { Err(DriveError::ReadOnly) } else { Ok(()) }
}

/// Whether `entry` may be moved or deleted. What was shared itself is its owner's, whatever this account may change in it;
/// something in it is not to be changed when it is to be looked at only.
fn refuse_somebody_elses(db: &StateDb, entry: &FileEntry) -> Result<(), DriveError> {
    match db.get_file_contract_state(&entry.file_id).map_err(DriveError::db)? {
        Some(item) if item.is_share_root() => Err(DriveError::SomebodyElses),
        Some(item) if item.is_shared() && !item.can_write() => Err(DriveError::ReadOnly),
        _ => Ok(()),
    }
}

/// Whether the item is someone else's, shared to be looked at only.
pub(crate) fn is_shared_read_only(db: &StateDb, id: &str) -> Result<bool, DriveError> {
    let contract = db.get_file_contract_state(id).map_err(DriveError::db)?;
    Ok(contract.is_some_and(|c| c.namespace == Namespace::SharedWithMe && c.permission_bits & PERMISSION_WRITE == 0))
}

// ---------------------------------------------------------------------------
// Operations
// ---------------------------------------------------------------------------

/// Create a new folder in `parent`. Returns its state DB path.
pub fn create_folder(
    db: &StateDb,
    sync_root: &Path,
    parent: Option<&FileEntry>,
    name: &str,
) -> Result<String, DriveError> {
    let name = validate_name(name)?;
    refuse_if_shared_read_only(db, parent)?;
    let parent_rel = folder_rel(parent);
    let rel = join_rel(&parent_rel, &name);
    if backup_protect::protected_destination(db, &rel).is_some() {
        return Err(DriveError::ReadOnly);
    }
    // Into a folder whose place on disk is another row's, the new folder would land in that row's folder.
    case_place::refuse_shared_place(db, sync_root, parent)?;
    if name_taken(db, sync_root, parent.map(|p| p.file_id.as_str()), &parent_rel, &name) {
        return Err(DriveError::NameTaken);
    }
    let place = child_path(db, sync_root, parent.map(|p| p.file_id.as_str()), &parent_rel, &name)?;
    std::fs::create_dir(place).map_err(DriveError::io)?;
    Ok(rel)
}

/// Rename an item. Returns the new state DB path.
pub fn rename(db: &StateDb, sync_root: &Path, entry: &FileEntry, name: &str) -> Result<String, DriveError> {
    let name = validate_name(name)?;
    let old_rel = entry.path.trim_matches('/').to_string();
    let parent_rel = old_rel.rsplit_once('/').map_or("", |(p, _)| p).to_string();
    if vault_tree::folder_leaf_name(&old_rel).as_deref() == Some(name.as_str()) {
        return Ok(old_rel);
    }
    refuse_if_shared_read_only(db, Some(entry))?;
    refuse_if_protected(db, &old_rel, Mutation::Rename)?;
    // The entry at the row's place is renamed: never one that is another row's (`case_place`).
    case_place::refuse_shared_place(db, sync_root, Some(entry))?;
    let at = rel_on_disk(db, entry)?;
    let from = source_path(sync_root, &at)?;
    // A change of case only is the same name to Windows: no clash with itself.
    let same_but_case =
        vault_tree::folder_leaf_name(&old_rel).is_some_and(|old| old.to_lowercase() == name.to_lowercase());
    if !same_but_case && name_taken(db, sync_root, entry.parent_id.as_deref(), &parent_rel, &name) {
        return Err(DriveError::NameTaken);
    }
    let new_rel = join_rel(&parent_rel, &name);
    // Renamed where its entry is; the folder it is in there may be one it has left elsewhere, with other names in it.
    // Only the name is sent of it (`watcher::send_rename`), so the item stays in the folder the account has it in.
    let to = full_path(sync_root, &join_rel(at.rsplit_once('/').map_or("", |(folder, _)| folder), &name))?;
    refuse_onto_another(&from, &to)?;
    std::fs::rename(from, to).map_err(DriveError::io)?;
    Ok(new_rel)
}

/// Whether the entry of `entry` still has the name `name` on disk, while the account calls it otherwise (renamed
/// elsewhere, not done here yet): a rename back to it changes nothing on disk, so it is queued ([`queued::rename`]).
pub fn has_the_name_on_disk(db: &StateDb, entry: &FileEntry, name: &str) -> Result<bool, DriveError> {
    if db.moved_place(&entry.file_id).map_err(DriveError::db)?.is_none() {
        return Ok(false);
    }
    let on_disk = db.disk_path_of(&entry.file_id, &entry.path).map_err(DriveError::db)?;
    let leaf = on_disk.trim_matches('/').rsplit('/').next().unwrap_or_default();
    Ok(leaf.to_lowercase() == name.trim().to_lowercase())
}

/// [`has_the_name_on_disk`] for a move: whether its entry is still in the folder `target` (`None`: the top) on disk,
/// while the account has it in another ([`queued::move_items`]).
pub fn is_in_the_folder_on_disk(
    db: &StateDb,
    entry: &FileEntry,
    target: Option<&FileEntry>,
) -> Result<bool, DriveError> {
    let target_id = target.map(|folder| folder.file_id.as_str());
    if entry.parent_id.as_deref() == target_id {
        return Ok(false);
    }
    let on_disk = db.disk_path_of(&entry.file_id, &entry.path).map_err(DriveError::db)?;
    // A name the account has and Windows refuses has no entry on disk: there is nothing to move there, and the move
    // is sent through the queue, which keeps the account's name (`queued::move_items`).
    if cfg!(target_os = "windows") && !entry.path.is_empty() && !crate::stored_path::has_place_on_windows(on_disk.trim_matches('/')) {
        return Ok(true);
    }
    if db.moved_place(&entry.file_id).map_err(DriveError::db)?.is_none() {
        return Ok(false);
    }
    let folder = on_disk.trim_matches('/').rsplit_once('/').map_or("", |(folder, _)| folder);
    Ok(folder.to_lowercase() == folder_on_disk(db, target_id, &folder_rel(target))?.to_lowercase())
}

/// `NameTaken` when something else is at `to`: [`name_taken`] asked for the row's name and folder, and a rename replaces
/// a file. `Conflict` when the entry is there already: that rename would change nothing on disk, so nothing would be
/// sent of it.
fn refuse_onto_another(from: &Path, to: &Path) -> Result<(), DriveError> {
    if from == to {
        return Err(DriveError::Conflict);
    }
    let folded = |path: &Path| path.to_string_lossy().to_lowercase();
    match std::fs::symlink_metadata(to) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        // A change of case only.
        _ if folded(from) == folded(to) => Ok(()),
        _ => Err(DriveError::NameTaken),
    }
}

/// Move items into `target`. All are checked before the first one moves.
pub fn move_items(
    db: &StateDb,
    sync_root: &Path,
    entries: &[FileEntry],
    target: Option<&FileEntry>,
) -> Result<(), DriveError> {
    let target_rel = folder_rel(target);
    let target_id = target.map(|t| t.file_id.as_str());
    refuse_if_shared_read_only(db, target)?;
    // Into a folder whose place on disk is another row's, the items would land in that row's folder.
    case_place::refuse_shared_place(db, sync_root, target)?;
    let mut plan = Vec::new();
    // Read once for all of them: a folder can hold tens of thousands.
    let mut in_target = None;
    // Two items of one press with the same name, from two folders: the second would replace the first.
    let mut names = std::collections::HashSet::new();
    let mut places = std::collections::HashSet::new();
    for entry in entries {
        if entry.parent_id.as_deref() == target_id {
            continue;
        }
        let old_rel = entry.path.trim_matches('/').to_string();
        // A folder never moves into itself or below itself.
        let lower_old = old_rel.to_lowercase();
        let lower_target = target_rel.to_lowercase();
        if entry.is_dir() && (lower_target == lower_old || lower_target.starts_with(&format!("{lower_old}/"))) {
            return Err(DriveError::Conflict);
        }
        refuse_somebody_elses(db, entry)?;
        let name = vault_tree::folder_leaf_name(&old_rel).ok_or(DriveError::NotFound)?;
        let new_rel = join_rel(&target_rel, &name);
        let own = backup_protect::own_backups();
        if backup_protect::move_refusal(db, &own, &old_rel, Mutation::Move, Some(&new_rel)).is_some() {
            return Err(DriveError::ReadOnly);
        }
        let there = in_target.get_or_insert_with(|| names_in(db, sync_root, target_id, &target_rel));
        if crate::shared_container::has_the_name(target_id, &name)
            || there.as_ref().is_none_or(|there| there.contains(&name.to_lowercase()))
        {
            return Err(DriveError::NameTaken);
        }
        case_place::refuse_shared_place(db, sync_root, Some(entry))?;
        // The name on disk is kept, so only the move is this press's: a rename made elsewhere may still wait here, and the
        // account's name goes with the move (`watcher::send_rename`).
        let from = entry_path(db, sync_root, entry)?;
        let leaf = from.file_name().ok_or(DriveError::NotFound)?.to_string_lossy().into_owned();
        let to = child_path(db, sync_root, target_id, &target_rel, &leaf)?;
        refuse_onto_another(&from, &to)?;
        if !names.insert(name.to_lowercase()) || !places.insert(to.to_string_lossy().to_lowercase()) {
            return Err(DriveError::NameTaken);
        }
        plan.push((from, to));
    }
    for (from, to) in plan {
        // Again right before the move: a program can have made a file of that name meanwhile.
        refuse_onto_another(&from, &to)?;
        std::fs::rename(from, to).map_err(DriveError::io)?;
    }
    Ok(())
}

/// The copy's name as File Explorer makes it: `Report - Copy.pdf`, then `Report - Copy (2).pdf`.
pub fn copy_name(name: &str, attempt: u32) -> String {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, Some(ext)),
        _ => (name, None),
    };
    let suffix = if attempt <= 1 {
        " - Copy".to_string()
    } else {
        format!(" - Copy ({attempt})")
    };
    match ext {
        Some(ext) => format!("{stem}{suffix}.{ext}"),
        None => format!("{stem}{suffix}"),
    }
}

fn copy_recursive(from: &Path, to: &Path) -> std::io::Result<usize> {
    let meta = std::fs::symlink_metadata(from)?;
    if meta.file_type().is_symlink() {
        return Ok(0);
    }
    if meta.is_dir() {
        std::fs::create_dir(to)?;
        let mut n = 0;
        for child in std::fs::read_dir(from)? {
            let child = child?;
            n += copy_recursive(&child.path(), &to.join(child.file_name()))?;
        }
        Ok(n)
    } else {
        std::fs::copy(from, to)?;
        Ok(1)
    }
}

/// Duplicate an item: a copy next to it. Returns the copy's state DB path.
pub fn duplicate(db: &StateDb, sync_root: &Path, entry: &FileEntry) -> Result<String, DriveError> {
    let old_rel = entry.path.trim_matches('/').to_string();
    let parent_rel = old_rel.rsplit_once('/').map_or("", |(p, _)| p).to_string();
    let name = vault_tree::folder_leaf_name(&old_rel).ok_or(DriveError::NotFound)?;
    let parent = match entry.parent_id.as_deref() {
        Some(p) => db.get_file(p).map_err(DriveError::db)?,
        None => None,
    };
    refuse_if_shared_read_only(db, parent.as_ref())?;
    if backup_protect::protected_destination(db, &join_rel(&parent_rel, &name)).is_some() {
        return Err(DriveError::ReadOnly);
    }
    // The copy is made from the entry at the row's place: never from another row's bytes.
    case_place::refuse_shared_place(db, sync_root, Some(entry))?;
    let from = entry_path(db, sync_root, entry)?;
    for attempt in 1..1000 {
        let candidate = copy_name(&name, attempt);
        if name_taken(db, sync_root, entry.parent_id.as_deref(), &parent_rel, &candidate) {
            continue;
        }
        let new_rel = join_rel(&parent_rel, &candidate);
        let to = child_path(db, sync_root, entry.parent_id.as_deref(), &parent_rel, &candidate)?;
        copy_recursive(&from, &to).map_err(DriveError::io)?;
        return Ok(new_rel);
    }
    Err(DriveError::NameTaken)
}

/// Copy files and folders from this PC into `parent` (the UI's upload); the engine uploads them.
/// A clash gets a numeric suffix. Returns how many top-level items were copied in.
pub fn copy_in(
    db: &StateDb,
    sync_root: &Path,
    parent: Option<&FileEntry>,
    sources: &[PathBuf],
) -> Result<usize, DriveError> {
    refuse_if_shared_read_only(db, parent)?;
    case_place::refuse_shared_place(db, sync_root, parent)?;
    let parent_rel = folder_rel(parent);
    let dir = full_path(sync_root, &folder_on_disk(db, parent.map(|p| p.file_id.as_str()), &parent_rel)?)?;
    if !dir.is_dir() {
        return Err(DriveError::NotFound);
    }
    let canonical_root = std::fs::canonicalize(sync_root).ok();
    let mut started = 0;
    for source in sources {
        let Ok(meta) = std::fs::symlink_metadata(source) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        // A file already in the Beebeeb folder is not uploaded again from itself.
        if let Some(root) = &canonical_root
            && std::fs::canonicalize(source).is_ok_and(|s| s.starts_with(root))
        {
            continue;
        }
        let Some(name) = source.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        if validate_name(&name).is_err() {
            continue;
        }
        if backup_protect::protected_destination(db, &join_rel(&parent_rel, &name)).is_some() {
            return Err(DriveError::ReadOnly);
        }
        let destination = unused_child_path(&dir, &name)?;
        copy_recursive(source, &destination).map_err(DriveError::io)?;
        started += 1;
    }
    Ok(started)
}

/// A path inside `dir` for a child named `name`, with a numeric suffix if taken.
fn unused_child_path(dir: &Path, name: &str) -> Result<PathBuf, DriveError> {
    let direct = dir.join(name);
    if !direct.exists() {
        return Ok(direct);
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, Some(ext)),
        _ => (name, None),
    };
    for n in 2..10_000 {
        let candidate = match ext {
            Some(ext) => format!("{stem} {n}.{ext}"),
            None => format!("{stem} {n}"),
        };
        let path = dir.join(&candidate);
        if !path.exists() {
            return Ok(path);
        }
    }
    Err(DriveError::NameTaken)
}

/// A file or folder that the server knows (has been synced), that is not mid-upload or in
/// conflict, outside the protected Backups tree, and not read-only shared. 0.9.4: nor a folder something was moved out of
/// while that move is still to be sent: the server has it in the folder until then, and would trash it too.
pub fn check_trashable(db: &StateDb, entry: &FileEntry) -> Result<(), DriveError> {
    if entry.remote_updated_at == 0 || matches!(entry.status, FileStatus::Uploading | FileStatus::Conflict) {
        return Err(DriveError::Conflict);
    }
    let own = backup_protect::own_backups();
    if backup_protect::protected_reason(db, &own, entry.path.trim_matches('/'), Mutation::Trash).is_some() {
        return Err(DriveError::ReadOnly);
    }
    refuse_somebody_elses(db, entry)?;
    if entry.is_dir() && db.has_unsent_move_out_of(&entry.file_id).map_err(DriveError::db)? {
        return Err(DriveError::Conflict);
    }
    Ok(())
}

/// Resolve a file or folder by id from the state DB (local mirror).
pub fn resolve(db: &StateDb, id: &str) -> Result<FileEntry, DriveError> {
    crate::drive_v2::model::resolve(db, id)
}

/// Resolve a folder by id (or `None` for the root) from the state DB.
pub fn resolve_folder(db: &StateDb, id: Option<&str>) -> Result<Option<FileEntry>, DriveError> {
    crate::drive_v2::model::resolve_folder(db, id)
}

/// The item's on-disk path inside the sync root (sync_root + state-DB relative path), for a press that hands the entry
/// to the system (Open, Show in File Explorer), asked of the local state: refused when the entry at that place is
/// another row's (`drive_v2::case_place`: two items whose names differ only by case, or two with one name). That entry
/// is never handed over as this one. There is no way to the path without the local state.
pub fn item_path_for(db: &StateDb, sync_root: &Path, entry: &FileEntry) -> Result<PathBuf, DriveError> {
    case_place::refuse_shared_place(db, sync_root, Some(entry))?;
    entry_path(db, sync_root, entry)
}

/// Whether the file has an extension the old shell refused to launch via "Open"
/// (`src-tauri/src/file_open_commands.rs::is_dangerous_executable`). Such files are revealed in
/// the folder instead of opened; the list matches the old shell exactly.
///
/// Windows strips trailing dots and spaces from file names before resolving them, so `x.exe.` and
/// `x.exe ` both execute as `x.exe`. The check strips them too, matching the name Windows sees.
pub fn is_dangerous_executable(path: &Path) -> bool {
    const DANGEROUS_EXTS: &[&str] = &[
        "exe",
        "bat",
        "cmd",
        "com",
        "scr",
        "lnk",
        "url",
        "hta",
        "ps1",
        "vbs",
        "vbe",
        "js",
        "jse",
        "wsf",
        "wsh",
        "msi",
        "reg",
        "cpl",
        "pif",
        "msc",
        "jar",
        // Dc-009: interpreter scripts, web pages, shell-launched manifests and library/search kinds.
        "py",
        "pyw",
        "sh",
        "html",
        "htm",
        "appref-ms",
        "settingcontent-ms",
        "application",
        "xbap",
        "library-ms",
        "search-ms",
        "chm",
        "iqy",
        "slk",
        // Macro Office kinds: open only in the app's viewer or editor, never handed over.
        "docm",
        "xlsm",
        "pptm",
        "dotm",
        "xltm",
        "potm",
        "xlam",
        "ppam",
        "ppsm",
        "sldm",
    ];
    // Strip trailing dots and spaces (Windows ignores them) before extracting the extension.
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().trim_end_matches(['.', ' ']).to_string())
        .unwrap_or_default();
    let ext = Path::new(&name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    DANGEROUS_EXTS.contains(&ext.as_str())
}

#[cfg(test)]
#[path = "file_ops_containment_tests.rs"]
mod file_ops_containment_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_db::{FileEntry, FileStatus, ItemKind, StateDb};

    fn temp_db() -> (tempfile::TempDir, StateDb) {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("state.db");
        let db = StateDb::open(&db_path).unwrap();
        (dir, db)
    }

    fn seed(db: &StateDb, id: &str, path: &str, parent: Option<&str>, folder: bool) {
        let entry = FileEntry {
            file_id: id.to_string(),
            path: path.to_string(),
            status: FileStatus::CloudOnly,
            size_bytes: if folder { 0 } else { 1_200 },
            modified_at: 1_794_000_000,
            content_hash: None,
            remote_updated_at: 1_794_000_000,
            parent_id: parent.map(str::to_string),
            item_kind: if folder { ItemKind::Folder } else { ItemKind::File },
        };
        db.upsert_file_with_contract(&entry, |contract| {
            contract.parent_id = entry.parent_id.clone();
            contract.item_kind = entry.item_kind.clone();
        })
        .unwrap();
    }

    fn sync_root() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    // ── new_folder ──────────────────────────────────────────────────

    #[test]
    fn new_folder_creates_directory_and_engine_sees_it() {
        let root = sync_root();
        let (_d, db) = temp_db();
        let result = create_folder(&db, root.path(), None, "Plans");
        assert!(result.is_ok(), "create_folder succeeded");
        assert_eq!(result.unwrap(), "Plans");
        assert!(root.path().join("Plans").is_dir(), "the directory exists on disk");
    }

    // RD-b: the root of a mirrored account (cloud-only rows at the root, a same-named folder nested) takes a new folder.
    #[test]
    fn create_folder_in_the_root_of_a_mirrored_account() {
        let root = sync_root();
        let (_d, db) = temp_db();
        seed(&db, "d-docs", "/Docs", None, true);
        seed(&db, "d-nested", "/Docs/Untitled folder", Some("d-docs"), true);
        seed(&db, "f-1", "/notes.txt", None, false);
        std::fs::create_dir(root.path().join("Docs")).unwrap();
        let parent = resolve_folder(&db, None).unwrap();
        assert!(parent.is_none(), "the root has no entry");
        let rel = create_folder(&db, root.path(), parent.as_ref(), "Untitled folder").unwrap();
        assert_eq!(rel, "Untitled folder");
        assert!(root.path().join("Untitled folder").is_dir());
    }

    #[test]
    fn new_folder_with_taken_name_fails() {
        let root = sync_root();
        let (_d, db) = temp_db();
        std::fs::create_dir(root.path().join("Work")).unwrap();
        let result = create_folder(&db, root.path(), None, "Work");
        assert_eq!(result.unwrap_err(), DriveError::NameTaken);
    }

    #[test]
    fn new_folder_with_invalid_name_fails() {
        let root = sync_root();
        let (_d, db) = temp_db();
        assert!(create_folder(&db, root.path(), None, "").is_err());
        assert!(create_folder(&db, root.path(), None, "..").is_err());
        assert!(create_folder(&db, root.path(), None, "a/b").is_err());
        // Finder makes it too.
        assert_eq!(
            create_folder(&db, root.path(), None, "CON").is_ok(),
            cfg!(target_os = "macos")
        );
    }

    // ── rename ──────────────────────────────────────────────────────

    #[test]
    fn rename_changes_the_file_on_disk() {
        let root = sync_root();
        let (_d, db) = temp_db();
        std::fs::write(root.path().join("notes.txt"), b"hello").unwrap();
        seed(&db, "f-1", "/notes.txt", None, false);
        let new_rel = rename(&db, root.path(), &resolve(&db, "f-1").unwrap(), "memo.txt").unwrap();
        assert_eq!(new_rel, "memo.txt");
        assert!(!root.path().join("notes.txt").exists());
        assert!(root.path().join("memo.txt").exists());
        assert_eq!(std::fs::read_to_string(root.path().join("memo.txt")).unwrap(), "hello");
    }

    #[test]
    fn rename_to_same_name_is_a_noop() {
        let root = sync_root();
        let (_d, db) = temp_db();
        std::fs::write(root.path().join("notes.txt"), b"hello").unwrap();
        seed(&db, "f-1", "/notes.txt", None, false);
        let result = rename(&db, root.path(), &resolve(&db, "f-1").unwrap(), "notes.txt").unwrap();
        assert_eq!(result, "notes.txt");
    }

    #[test]
    fn rename_to_taken_name_fails() {
        let root = sync_root();
        let (_d, db) = temp_db();
        std::fs::write(root.path().join("a.txt"), b"a").unwrap();
        std::fs::write(root.path().join("b.txt"), b"b").unwrap();
        seed(&db, "f-a", "/a.txt", None, false);
        seed(&db, "f-b", "/b.txt", None, false);
        assert_eq!(
            rename(&db, root.path(), &resolve(&db, "f-a").unwrap(), "b.txt").unwrap_err(),
            DriveError::NameTaken
        );
    }

    // ── move_to ─────────────────────────────────────────────────────

    #[test]
    fn move_to_moves_the_file_on_disk() {
        let root = sync_root();
        let (_d, db) = temp_db();
        std::fs::create_dir(root.path().join("Dest")).unwrap();
        std::fs::write(root.path().join("a.txt"), b"content").unwrap();
        seed(&db, "d-dest", "/Dest", None, true);
        seed(&db, "f-a", "/a.txt", None, false);
        let entries = vec![resolve(&db, "f-a").unwrap()];
        let target = resolve_folder(&db, Some("d-dest")).unwrap();
        move_items(&db, root.path(), &entries, target.as_ref()).unwrap();
        assert!(!root.path().join("a.txt").exists());
        assert!(root.path().join("Dest").join("a.txt").exists());
    }

    #[test]
    fn move_to_wrong_parent_is_detected() {
        let root = sync_root();
        let (_d, db) = temp_db();
        std::fs::create_dir(root.path().join("A")).unwrap();
        std::fs::create_dir(root.path().join("A").join("B")).unwrap();
        seed(&db, "d-a", "/A", None, true);
        seed(&db, "d-b", "/A/B", Some("d-a"), true);
        // Moving A into its child B should fail.
        let entries = vec![resolve(&db, "d-a").unwrap()];
        let target = resolve_folder(&db, Some("d-b")).unwrap();
        assert_eq!(
            move_items(&db, root.path(), &entries, target.as_ref()).unwrap_err(),
            DriveError::Conflict,
            "a folder cannot be moved into itself"
        );
    }

    // ── the names of trashed items ──────────────────────────────────

    /// 0.9.3: an item in the Trash holds no name: New folder, New file, Rename, Move and Duplicate take it.
    #[test]
    fn the_name_of_a_trashed_item_is_free() {
        let root = sync_root();
        let (_d, db) = temp_db();
        std::fs::create_dir(root.path().join("Dest")).unwrap();
        std::fs::write(root.path().join("a.txt"), b"a").unwrap();
        seed(&db, "d-dest", "Dest", None, true);
        seed(&db, "f-a", "a.txt", None, false);
        for (id, path, parent, folder) in [
            ("t-1", "Reports", None, true),
            ("t-2", "old.txt", None, false),
            ("t-3", "b.txt", None, false),
            ("t-4", "Dest/b.txt", Some("d-dest"), false),
            ("t-5", "Dest/b (copy).txt", Some("d-dest"), false),
        ] {
            seed(&db, id, path, parent, folder);
            db.set_status(id, FileStatus::Trashing).unwrap();
        }
        assert_eq!(create_folder(&db, root.path(), None, "reports").unwrap(), "reports");
        assert_eq!(create_file(&db, root.path(), None, "old.txt", b"new").unwrap(), "old.txt");
        assert_eq!(rename(&db, root.path(), &resolve(&db, "f-a").unwrap(), "b.txt").unwrap(), "b.txt");
        // The engine moves the row after the rename on disk; here the test does, and its entry is there already.
        seed(&db, "f-a", "b.txt", None, false);
        db.forget_moved_place("f-a").unwrap();
        let dest = resolve_folder(&db, Some("d-dest")).unwrap();
        move_items(&db, root.path(), &[resolve(&db, "f-a").unwrap()], dest.as_ref()).unwrap();
        assert!(root.path().join("Dest").join("b.txt").exists());
        seed(&db, "f-a", "Dest/b.txt", Some("d-dest"), false);
        db.forget_moved_place("f-a").unwrap();
        let copy = duplicate(&db, root.path(), &resolve(&db, "f-a").unwrap()).unwrap();
        assert_eq!(copy, format!("Dest/{}", copy_name("b.txt", 1)));
    }

    // ── trash ───────────────────────────────────────────────────────

    #[test]
    fn trash_check_rejects_uploading_and_unsynced() {
        let (_d, db) = temp_db();
        // An uploading file: not trashable.
        let uploading = FileEntry {
            file_id: "f-up".to_string(),
            path: "/uploading.txt".to_string(),
            status: FileStatus::Uploading,
            size_bytes: 100,
            modified_at: 1_000_000,
            content_hash: None,
            remote_updated_at: 1_000_000,
            parent_id: None,
            item_kind: ItemKind::File,
        };
        db.upsert_file_with_contract(&uploading, |c| {
            c.item_kind = ItemKind::File;
        })
        .unwrap();
        assert_eq!(
            check_trashable(&db, &resolve(&db, "f-up").unwrap()).unwrap_err(),
            DriveError::Conflict,
            "uploading file cannot be trashed"
        );

        // A file the server has never seen: not trashable.
        let local_only = FileEntry {
            file_id: "f-local".to_string(),
            path: "/local.txt".to_string(),
            status: FileStatus::CloudOnly,
            size_bytes: 50,
            modified_at: 1_000_000,
            content_hash: None,
            remote_updated_at: 0,
            parent_id: None,
            item_kind: ItemKind::File,
        };
        db.upsert_file_with_contract(&local_only, |c| {
            c.item_kind = ItemKind::File;
        })
        .unwrap();
        assert_eq!(
            check_trashable(&db, &resolve(&db, "f-local").unwrap()).unwrap_err(),
            DriveError::Conflict,
            "unsynced file cannot be trashed"
        );
    }

    #[test]
    fn trash_check_accepts_synced_file() {
        let (_d, db) = temp_db();
        seed(&db, "f-ok", "/ok.txt", None, false);
        assert!(check_trashable(&db, &resolve(&db, "f-ok").unwrap()).is_ok());
    }

    // ── duplicate ───────────────────────────────────────────────────

    #[test]
    fn duplicate_creates_a_copy_with_a_suffix() {
        let root = sync_root();
        let (_d, db) = temp_db();
        std::fs::write(root.path().join("plan.pdf"), b"data").unwrap();
        seed(&db, "f-plan", "/plan.pdf", None, false);
        let copy_rel = duplicate(&db, root.path(), &resolve(&db, "f-plan").unwrap()).unwrap();
        assert_eq!(copy_rel, "plan - Copy.pdf");
        assert!(root.path().join("plan.pdf").exists(), "original still exists");
        assert!(root.path().join("plan - Copy.pdf").exists(), "copy exists");
        assert_eq!(
            std::fs::read(root.path().join("plan - Copy.pdf")).unwrap(),
            b"data",
            "copy has same content"
        );
    }

    // ── upload (copy_in) ────────────────────────────────────────────

    #[test]
    fn upload_copies_files_into_the_sync_root() {
        let root = sync_root();
        let source_dir = tempfile::tempdir().unwrap();
        let source_file = source_dir.path().join("report.pdf");
        std::fs::write(&source_file, b"pdf bytes").unwrap();
        let (_d, db) = temp_db();
        let count = copy_in(&db, root.path(), None, &[source_file]).unwrap();
        assert_eq!(count, 1);
        assert!(root.path().join("report.pdf").exists());
        assert_eq!(std::fs::read(root.path().join("report.pdf")).unwrap(), b"pdf bytes");
    }

    #[test]
    fn upload_skips_files_already_inside_sync_root() {
        let root = sync_root();
        let inside = root.path().join("already.txt");
        std::fs::write(&inside, b"inside").unwrap();
        let (_d, db) = temp_db();
        let count = copy_in(&db, root.path(), None, &[inside]).unwrap();
        assert_eq!(count, 0, "a file already in the sync root is not re-copied");
    }

    // ── open check ──────────────────────────────────────────────────

    #[test]
    fn dangerous_executable_blocks_open() {
        assert!(is_dangerous_executable(Path::new("virus.exe")));
        assert!(is_dangerous_executable(Path::new("script.bat")));
        assert!(is_dangerous_executable(Path::new("hack.ps1")));
        assert!(!is_dangerous_executable(Path::new("doc.pdf")));
        assert!(!is_dangerous_executable(Path::new("photo.jpg")));
    }

    // ── mutants ─────────────────────────────────────────────────────

    // Mutant: trash turned into hard delete.
    // The check_trashable function validates BEFORE the API call happens; the actual delete is
    // done by the API's `DELETE /api/v1/files/{id}` which is a soft delete (Trash). A hard delete
    // uses a DIFFERENT endpoint (`DELETE /api/v1/files/{id}/permanent` with a confirm token).
    // `Engine::trash_items_for` (the only trash call the handle has) sends `ApiClient::trash_file_sent`, which is the
    // file endpoint without a confirm token: the server treats that as Trash.
    #[test]
    fn the_trash_api_call_is_not_a_hard_delete() {
        let source = include_str!("app/trash_api.rs");
        let trash_fn = &source[source.find("pub fn trash_items_for").unwrap()..];
        let trash_fn = &trash_fn[..trash_fn.find("\n    }").unwrap()];
        assert!(
            trash_fn.contains("api.trash_file_sent("),
            "trash uses the file endpoint's call"
        );
        assert!(
            !trash_fn.contains("permanent"),
            "trash does NOT use the permanent endpoint"
        );
        let client = include_str!("api_client/files.rs");
        let call = &client[client.find("pub async fn trash_file_sent").unwrap()..];
        let call = &call[..call.find("\n    }").unwrap()];
        assert!(
            call.contains("self.file_url(") && call.contains(".delete(&url)"),
            "the file endpoint"
        );
        assert!(
            !call.contains("permanent") && !call.contains("X-Confirm-Token"),
            "trash does NOT send a confirm token"
        );
    }

    // Mutant: rename dropping the encryption of the name.
    // The rename function works on the LOCAL filesystem. The engine's watcher detects the change
    // and the sync engine encrypts the name when it uploads. So no name encryption happens here;
    // the plaintext name is correct at the filesystem level.

    // Mutant: move to the wrong parent.
    #[test]
    fn move_to_puts_in_the_right_parent() {
        let root = sync_root();
        let (_d, db) = temp_db();
        std::fs::create_dir(root.path().join("Correct")).unwrap();
        std::fs::create_dir(root.path().join("Wrong")).unwrap();
        std::fs::write(root.path().join("file.txt"), b"content").unwrap();
        seed(&db, "d-correct", "/Correct", None, true);
        seed(&db, "d-wrong", "/Wrong", None, true);
        seed(&db, "f-1", "/file.txt", None, false);
        let entries = vec![resolve(&db, "f-1").unwrap()];
        let target = resolve_folder(&db, Some("d-correct")).unwrap();
        move_items(&db, root.path(), &entries, target.as_ref()).unwrap();
        assert!(
            root.path().join("Correct").join("file.txt").exists(),
            "file is in the correct folder"
        );
        assert!(
            !root.path().join("Wrong").join("file.txt").exists(),
            "file is not in the wrong folder"
        );
    }

    // Mutant: upload sending the plaintext (not encrypted).
    // The copy_in function copies files into the sync root as plaintext — this is correct.
    // The encryption is done by the sync engine when it picks up the change. The user's files
    // are plaintext on their own disk. This is the same as the old shell's upload path.

    // Mutant: an error mapped to Ok.
    #[test]
    fn error_on_nonexistent_folder_is_surfaced() {
        let root = sync_root();
        let (_d, db) = temp_db();
        // No folder "d-gone" in the DB.
        let result = create_folder(
            &db,
            root.path(),
            Some(&FileEntry {
                file_id: "d-gone".to_string(),
                path: "/gone".to_string(),
                status: FileStatus::CloudOnly,
                size_bytes: 0,
                modified_at: 0,
                content_hash: None,
                remote_updated_at: 0,
                parent_id: None,
                item_kind: ItemKind::Folder,
            }),
            "sub",
        );
        // The folder's parent path doesn't exist on disk, so create_dir fails.
        assert!(result.is_err(), "error is surfaced, never swallowed");
    }

    // ── injection safety ────────────────────────────────────────────

    #[test]
    fn open_refuses_script_web_and_macro_kinds() {
        for ext in [
            "py",
            "pyw",
            "sh",
            "html",
            "htm",
            "appref-ms",
            "settingcontent-ms",
            "application",
            "xbap",
            "library-ms",
            "search-ms",
            "chm",
            "iqy",
            "slk",
            "docm",
            "xlsm",
            "pptm",
        ] {
            assert!(
                is_dangerous_executable(Path::new(&format!("name.{ext}"))),
                "{ext} must be refused"
            );
            assert!(
                is_dangerous_executable(Path::new(&format!("NAME.{}", ext.to_uppercase()))),
                "{ext} upper"
            );
        }
    }

    #[test]
    fn dangerous_executable_matches_the_old_shells_list() {
        // Every extension from src-tauri/src/file_open_commands.rs::is_dangerous_executable.
        for ext in [
            "exe", "bat", "cmd", "com", "scr", "lnk", "url", "hta", "ps1", "vbs", "vbe", "js", "jse", "wsf", "wsh",
            "msi", "reg", "cpl", "pif", "msc", "jar",
        ] {
            assert!(
                is_dangerous_executable(Path::new(&format!("name.{ext}"))),
                "{ext} must be blocked"
            );
        }
        // Safe extensions.
        for ext in ["pdf", "jpg", "docx", "txt", "mp4", "zip"] {
            assert!(
                !is_dangerous_executable(Path::new(&format!("name.{ext}"))),
                "{ext} must not be blocked"
            );
        }
        // No extension.
        assert!(!is_dangerous_executable(Path::new("README")));
    }

    /// P2-1: case-folding and Windows name tricks. Each line goes red on the mutant "drop
    /// to_lowercase" or "drop trailing-dot/space stripping".
    #[test]
    fn denylist_catches_case_variants_and_windows_trailing_tricks() {
        // Case variants: red when to_lowercase is dropped.
        assert!(
            is_dangerous_executable(Path::new("report.EXE")),
            "uppercase EXE must be blocked"
        );
        assert!(
            is_dangerous_executable(Path::new("a.Bat")),
            "mixed-case Bat must be blocked"
        );
        // Trailing dot: Windows strips it, so x.exe. runs as x.exe.
        // Red when the trailing-dot stripping is dropped.
        assert!(
            is_dangerous_executable(Path::new("x.exe.")),
            "x.exe. (trailing dot) must be blocked: Windows strips the dot"
        );
        // Trailing space: Windows strips it, so x.exe<space> runs as x.exe.
        assert!(
            is_dangerous_executable(Path::new("x.exe ")),
            "x.exe<space> (trailing space) must be blocked: Windows strips the space"
        );
        // Double extension: only the last matters.
        assert!(
            is_dangerous_executable(Path::new("a.txt.exe")),
            "a.txt.exe must be blocked (last extension is exe)"
        );
        // Multiple trailing dots.
        assert!(
            is_dangerous_executable(Path::new("payload.scr...")),
            "payload.scr... must be blocked"
        );
        // Trailing dots on a safe extension: safe.
        assert!(
            !is_dangerous_executable(Path::new("notes.txt.")),
            "notes.txt. is safe (txt after stripping)"
        );
    }

    #[test]
    fn names_with_shell_metacharacters_are_valid_file_names() {
        // These names contain characters dangerous in cmd.exe but are valid filesystem names.
        // The validate_name function accepts them (they're valid on all three OSes).
        assert!(validate_name("a&calc.exe").is_ok());
        assert!(validate_name("x^y%PATH%.txt").is_ok());
        assert!(validate_name("file with spaces.txt").is_ok());
        // A Mac takes them, as Finder does.
        assert_eq!(validate_name("file\"quotes.txt").is_ok(), cfg!(target_os = "macos"));
    }

    #[test]
    fn path_traversal_names_are_rejected() {
        // These names attempt path traversal and must be rejected.
        assert!(validate_name("..").is_err());
        assert!(validate_name("../../../etc/passwd").is_err(), "contains /");
        assert!(validate_name("..\\..\\evil.txt").is_err(), "contains \\");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn reserved_windows_names_are_rejected() {
        assert!(validate_name("CON").is_err());
        assert!(validate_name("CON.txt").is_err());
        assert!(validate_name("NUL").is_err());
        assert!(validate_name("LPT1").is_err());
    }

    #[test]
    fn full_path_refuses_escape_from_sync_root() {
        let root = sync_root();
        assert!(full_path(root.path(), "..").is_err(), ".. is refused");
        assert!(full_path(root.path(), "../../etc/passwd").is_err());
    }
}
