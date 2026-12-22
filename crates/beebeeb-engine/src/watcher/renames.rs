//! 0.9.4: renames and moves made on this PC, of files and folders, from the live event and from a walk alike: one
//! function sends them ([`send_rename`]).
//!
//! It looks at state only, under one lock, so an event and a walk that find the same rename send it once, and what the
//! engine renamed itself is never sent back. What a stop leaves: before the transaction the entry is at another place
//! than its row's with no line, which the next walk finds (R6); after it, the op, the row and the entry agree.

use super::*;
use crate::engine_bridge::{EntryFound, FinderWriteItemKind, FinderWriteTarget, ParentFolder, entry_found, entry_is_at};
use crate::state_db::{FileEntry, FileStatus, StateDb};
use crate::unknown_check::{EntryIdentity, entry_identity_at};

/// How many renames one pass sends; a whole tree moved item by item takes more passes. A moved folder is one. High
/// enough that tens of thousands are through before the placeholder pass stops waiting for the first walk.
pub(super) const MAX_RENAMES_PER_SCAN: usize = 2_000;

/// How many folders above a place are followed.
const MAX_ABOVE: usize = 64;

/// What became of an entry that is at another place than its item's row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rename {
    Sent,
    /// Nothing to send: the account has it there, or this PC put it there, or it is put back.
    Known,
    /// The entry is not there (any more), or it is another item's by now.
    Stale,
    /// Its new folder has no name yet, or something could not be read: asked again later.
    Later,
}

fn live(db: &StateDb, file_id: &str) -> Result<Option<FileEntry>, rusqlite::Error> {
    Ok(db.get_file(file_id)?.filter(|row| row.status != FileStatus::Trashing))
}

/// Whether the entry at `path` is `row`'s now. `identity`: the id its placeholder named when it was found to be the
/// item's (`None`: an ordinary file or folder). `None`: it could not be read.
fn is_there(db: &StateDb, path: &Path, row: &FileEntry, identity: Option<&str>) -> Option<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(false),
        Err(_) => return None,
    }
    match entry_identity_at(path) {
        EntryIdentity::Names(named) => {
            let id = item_id_of(db, &named).ok()?;
            // An id nothing live has (a folder with a trashed one's identity, an old throwaway id) was already found to
            // be this item's.
            Some(id == row.file_id || (identity == Some(named.as_str()) && live(db, &id).ok()?.is_none()))
        }
        EntryIdentity::NotPlaceholder | EntryIdentity::Nameless => Some(identity.is_none()),
        EntryIdentity::Unreadable => None,
    }
}

/// Whether `folder` is `file_id` or in it, as the rows have it.
fn is_in(db: &StateDb, folder: Option<&str>, file_id: &str) -> bool {
    let mut above = folder.map(str::to_string);
    for _ in 0..MAX_ABOVE {
        match above {
            Some(id) if id == file_id => return true,
            Some(id) => above = db.get_file(&id).ok().flatten().and_then(|row| row.parent_id),
            None => return false,
        }
    }
    true
}

fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(above, _)| above)
}

/// The entry of `file_id` is at `target` now: the account gets its new name and folder (R5). One transaction queues the
/// change, moves the row (a folder with everything in it) and ends its line. `check`: whether the Backups rule still
/// has to be asked (a walk); a refused change gets a line, and the entry is moved back to its row's place.
///
/// Another live item that has the new path keeps its row: it is never trashed on a guess. Both are in the account then,
/// under one name, and the placeholders say which is which.
pub(super) fn send_rename(
    bridge: &EngineBridge,
    sync_root: &Path,
    target: &Path,
    file_id: &str,
    identity: Option<&str>,
    check: ProtectionCheck,
) -> Rename {
    let db = bridge.db();
    let Some(name) = target.file_name().and_then(|name| name.to_str()) else {
        return Rename::Known;
    };
    if crate::engine_bridge::is_ignored_finder_name(name) || crate::follow_places::is_temporary_name(name) {
        return Rename::Known;
    }
    let there = || match live(db, file_id) {
        Ok(Some(row)) => match is_there(db, target, &row, identity) {
            Some(true) => Ok(row),
            Some(false) => Err(Rename::Stale),
            None => Err(Rename::Later),
        },
        Ok(None) => Err(Rename::Known),
        Err(_) => Err(Rename::Later),
    };
    if let Err(not) = there() {
        return not;
    }
    // Moved into a folder made a moment ago, or into one that only a trashed one has the name of: that folder first.
    // Not under the lock below, which the making takes itself.
    if matches!(bridge.parent_folder_of(sync_root, target), ParentFolder::Unknown | ParentFolder::Trashed) {
        bridge.make_folders_above(sync_root, target, &|dir| may_make_folder(bridge, sync_root, dir));
    }
    let _landing = crate::engine_bridge::trash_landing();
    let row = match there() {
        Ok(row) => row,
        Err(not) => return not,
    };
    let parent_id = match bridge.parent_folder_of(sync_root, target) {
        ParentFolder::Root => None,
        ParentFolder::Live(id) => Some(id),
        // Never the top level and never the old folder instead (R11).
        ParentFolder::Unknown | ParentFolder::Trashed => return Rename::Later,
    };
    if is_in(db, parent_id.as_deref(), file_id) {
        return Rename::Later;
    }
    let (Some(new_path), Some(target_rel)) = (
        bridge.row_path_of_new(parent_id.as_deref(), name),
        crate::engine_bridge::relative_db_path(sync_root, target),
    ) else {
        return Rename::Later;
    };
    let old_path = row.path.trim_matches('/');
    let same_folder = same_place(folder_of(old_path), folder_of(&new_path));
    // A row whose folder has no row here (a shared item) stays in it while its path says so: a rename, not a move.
    let folder_unknown = row.parent_id.as_deref().is_none_or(|id| matches!(db.get_file(id), Ok(None)));
    let parent_id = if same_folder && folder_unknown { row.parent_id.clone() } else { parent_id };
    if new_path == old_path && parent_id == row.parent_id {
        if let Err(e) = db.forget_moved_place(file_id) {
            tracing::debug!(error = %e, "upload driver: the line of an entry at its place could not be ended");
        }
        return Rename::Known;
    }
    // Where its line has it: the entry was only found there, or put there by this PC.
    match (db.moved_place(file_id), db.disk_path_of(file_id, &row.path)) {
        (Ok(None), _) => {}
        (Ok(Some(_)), Ok(at)) if at.trim_matches('/') != target_rel => {}
        (Ok(Some(_)), Ok(_)) => return Rename::Known,
        _ => return Rename::Later,
    }
    let refused = (check == ProtectionCheck::Check)
        .then(|| {
            let mutation = if same_folder {
                beebeeb_core::backup::Mutation::Rename
            } else {
                beebeeb_core::backup::Mutation::Move
            };
            let own = crate::backup_protect::own_backups();
            crate::backup_protect::move_refusal(db, &own, old_path, mutation, Some(&new_path))
        })
        .flatten();
    let read_only = matches!(db.get_file_contract_state(file_id),
        Ok(Some(contract)) if contract.is_shared() && !contract.can_write());
    if refused.is_some() || read_only {
        if let Err(e) = entry_is_at(db, sync_root, target, &target_rel, file_id) {
            tracing::warn!(error = %e, "upload driver: a change that is not allowed could not be put back");
            return Rename::Later;
        }
        #[cfg(target_os = "windows")]
        if let Some(words) = refused {
            crate::backup_protect::note_refusal(&words);
        }
        tracing::info!(read_only, "upload driver: a rename or move that is not allowed is not sent; it is put back");
        return Rename::Known;
    }
    let replaced: Vec<FileEntry> = db
        .file_rows_at_path(&new_path)
        .unwrap_or_default()
        .into_iter()
        .filter(|other| other.file_id != file_id && other.status != FileStatus::Trashing)
        .collect();
    let modify = FinderWriteTarget {
        file_id: Some(file_id.to_string()),
        parent_id,
        filename: name.to_string(),
        rel_path: None,
        kind: FinderWriteItemKind::File,
        // No new bytes: the name and the folder only.
        contents_path: None,
        content_type: None,
        base_version_identifier: None,
    };
    match bridge.queue_local_rename_decided(modify, &new_path) {
        Ok(FinderWriteOutcome::Queued { op_id, .. }) => {
            tracing::info!(op_id = %op_id, "upload driver: queued server rename/move for locally-renamed file");
            bridge.has_entry_again(file_id);
            for other in replaced {
                note_without_entry(bridge, sync_root, &other, None);
            }
            Rename::Sent
        }
        Ok(FinderWriteOutcome::Ignored { .. }) => Rename::Known,
        Err(e) => {
            tracing::warn!(error = %e, "upload driver: failed to queue server rename/move");
            Rename::Later
        }
    }
}

/// The entry a walk found at `path`, asked again (R6): sent when it is still a rename made here.
fn send_found(bridge: &EngineBridge, sync_root: &Path, path: &Path) -> Rename {
    let identity = entry_identity_at(path);
    match (entry_found(bridge.db(), sync_root, path, &identity), &identity) {
        (Ok(EntryFound::RenamedHere(row)), EntryIdentity::Names(named)) => {
            send_rename(bridge, sync_root, path, &row.file_id, Some(named), ProtectionCheck::Check)
        }
        (Ok(EntryFound::Later) | Err(_), _) => Rename::Later,
        _ => Rename::Known,
    }
}

/// The placeholder folder a walk is about to go into. Renamed here: it is sent now, so what is in it is looked at in
/// the right folder. `true`: which folder it is, is settled, and it need not be asked again while it stays as it is.
/// `unread`: it could not be read. `sent` counts towards [`MAX_RENAMES_PER_SCAN`].
pub(super) fn folder_found(
    bridge: &EngineBridge,
    sync_root: &Path,
    path: &Path,
    sent: &std::cell::Cell<usize>,
    unread: &std::cell::Cell<bool>,
) -> bool {
    let identity = entry_identity_at(path);
    if identity == EntryIdentity::Unreadable {
        unread.set(true);
        return false;
    }
    match entry_found(bridge.db(), sync_root, path, &identity) {
        Ok(EntryFound::RenamedHere(row)) => {
            if sent.get() < MAX_RENAMES_PER_SCAN {
                match send_found(bridge, sync_root, path) {
                    Rename::Sent => {
                        sent.set(sent.get() + 1);
                        return true;
                    }
                    Rename::Known => return true,
                    Rename::Stale => return false,
                    Rename::Later => {}
                }
            }
            bridge.note_renamed_here(path, &row.file_id);
            false
        }
        Ok(EntryFound::Later) => false,
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(error = %e, "enumeration scan: which folder an entry is could not be read");
            false
        }
    }
}

/// The end of a pass: what it found renamed on this PC is sent, folders before what is in them. `true`: more is left
/// than one pass sends. What cannot be sent yet stays noted for the next pass that has something to do; a restart
/// finds it again.
pub(super) fn send_found_renames(bridge: &EngineBridge, sync_root: &Path, mut sent: usize) -> bool {
    let mut left = false;
    let mut waiting = 0usize;
    let before = sent;
    for (path, file_id) in bridge.take_renamed_here() {
        if sent >= MAX_RENAMES_PER_SCAN || bridge.is_stopping() {
            left = true;
            bridge.note_renamed_here(&path, &file_id);
            continue;
        }
        match send_found(bridge, sync_root, &path) {
            Rename::Sent => sent += 1,
            Rename::Known | Rename::Stale => {}
            Rename::Later => {
                waiting += 1;
                bridge.note_renamed_here(&path, &file_id);
            }
        }
    }
    if sent > before || waiting > 0 {
        tracing::info!(sent = sent - before, waiting, left, "enumeration scan: renames made on this PC");
    }
    left
}

/// Whether an entry of `row` is at its own place, or may be (not read, an ordinary file).
fn has_own_entry(db: &StateDb, sync_root: &Path, row: &FileEntry) -> bool {
    let Some(place) = entry_place(db, sync_root, &row.file_id, &row.path) else {
        return true;
    };
    match std::fs::symlink_metadata(&place) {
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        Ok(_) => match entry_identity_at(&place) {
            EntryIdentity::Names(named) => item_id_of(db, &named).map_or(true, |id| {
                id == row.file_id || (row.is_dir() && !matches!(live(db, &id), Ok(Some(_))))
            }),
            _ => true,
        },
    }
}

/// `row`'s entry is not at its own place and nothing says for certain where it is: one full walk looks for it first
/// ([`settle_without_entry`]). `last_seen`: where a rename event took it.
pub(super) fn note_without_entry(bridge: &EngineBridge, sync_root: &Path, row: &FileEntry, last_seen: Option<&str>) {
    if (row.status == FileStatus::Local || last_seen.is_some()) && !has_own_entry(bridge.db(), sync_root, row) {
        bridge.note_without_entry(&row.file_id, last_seen);
    }
}

/// [`note_without_entry`] for the item a placeholder's `identity` names.
pub(super) fn note_named_without_entry(bridge: &EngineBridge, sync_root: &Path, identity: Option<&str>) {
    let db = bridge.db();
    // An entry the mover renames now gets its line ended before this looks.
    drop(crate::engine_bridge::trash_landing());
    let row = identity.and_then(|id| item_id_of(db, id).ok()).and_then(|id| live(db, &id).ok().flatten());
    if let Some(row) = row {
        note_without_entry(bridge, sync_root, &row, None);
    }
}

/// R17: a full walk went by since `noted` was noted. An item that still has no entry is only online from now on, and
/// the placeholder pass makes it one. It is never trashed: what took the entry away is not known for certain.
pub(super) fn settle_without_entry(bridge: &EngineBridge, sync_root: &Path, noted: Vec<String>) {
    // A rename that was found and cannot be sent yet: the entry of a noted item may be that one, or in that folder.
    // Nothing is done with these then; their rows stay as they are.
    if bridge.any_renamed_here() {
        return;
    }
    let db = bridge.db();
    let mut online_only = 0usize;
    for file_id in noted {
        let Ok(Some(row)) = live(db, &file_id) else { continue };
        if row.status != FileStatus::Local || has_own_entry(db, sync_root, &row) {
            continue;
        }
        if row.is_dir() {
            online_only += crate::backup_protect::mark_missing_cloud_only(db, sync_root, &row.path);
        }
        match db.set_status_if(&file_id, FileStatus::Local, FileStatus::CloudOnly) {
            Ok(true) => online_only += 1,
            Ok(false) => {}
            Err(e) => tracing::warn!(error = %e, "an item with no entry could not be made online only"),
        }
    }
    if online_only > 0 {
        crate::state_db::note_places_freed();
        tracing::info!(online_only, "items whose entry is gone, and not by a delete of theirs, come back online only");
    }
}

/// The person moved `row`'s entry out of the sync folder: nothing is sent, and the item, with everything in it, comes
/// back at its place, online only.
pub(super) fn left_the_folder(bridge: &EngineBridge, sync_root: &Path, row: &FileEntry) {
    let db = bridge.db();
    // The rows first: a stop in between leaves a line whose entry is found missing.
    let online_only = crate::backup_protect::mark_missing_cloud_only(db, sync_root, &row.path);
    if let Err(e) = db.forget_moved_place(&row.file_id) {
        tracing::debug!(error = %e, "upload driver: the line of an entry that left could not be ended");
    }
    crate::state_db::note_places_freed();
    tracing::info!(online_only, "upload driver: an item was moved out of the sync folder; it stays in the account");
}

/// An entry was moved into the sync folder from outside (Ctrl+Z of a move out): what it is, a walk's rule says (R6).
pub(super) fn came_from_outside(bridge: &EngineBridge, sync_root: &Path, target: &Path) {
    #[cfg(target_os = "windows")]
    if let Ok(EntryFound::InPlace(row) | EntryFound::RenamedHere(row)) =
        entry_found(bridge.db(), sync_root, target, &entry_identity_at(target))
        && !row.is_dir()
        && crate::windows_cf::placeholders::fully_on_disk(target)
        // Its bytes are here again: they are looked at as any file's, so an edit made outside is sent.
        && let Err(e) = bridge.db().set_status_if(&row.file_id, FileStatus::CloudOnly, FileStatus::Local)
    {
        tracing::debug!(error = %e, "upload driver: a file that came back could not be marked");
    }
    handle_settled_path(bridge, sync_root, target);
}
