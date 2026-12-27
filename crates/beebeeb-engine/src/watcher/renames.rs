//! 0.9.4: renames and moves made on this PC, of files and folders, from the live event and from a walk alike: one
//! function sends them ([`send_rename`]).
//!
//! It looks at state only, under one lock, so an event and a walk that find the same rename send it once, and what the
//! engine renamed itself is never sent back. What a stop leaves: before the transaction the entry is at another place
//! than its row's with no line, which the next walk finds (R6); after it, the op, the row and the entry agree.

use super::*;
use crate::engine_bridge::{EntryFound, FinderWriteItemKind, FinderWriteTarget, ParentFolder, SharesIn, entry_found, entry_is_at, place_as_line};
use crate::state_db::{FileEntry, FileStatus, PlaceOfNew, StateDb};
use crate::unknown_check::{EntryIdentity, entry_identity_at};

/// How many renames one pass sends; a whole tree moved item by item takes more passes. A moved folder is one. High
/// enough that tens of thousands are through before the placeholder pass stops waiting for the first walk.
pub(super) const MAX_RENAMES_PER_SCAN: usize = 2_000;

/// How many folders above a place are followed.
const MAX_ABOVE: usize = 64;

/// The places the next pass asks again.
type AskAgain = std::cell::RefCell<Vec<PathBuf>>;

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

fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn in_folder(folder: &str, name: &str) -> String {
    if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") }
}

/// What Windows reported about a rename; a walk has nothing of the kind.
#[derive(Clone, Copy)]
pub(super) struct RenameEvent<'a> {
    /// Where the entry was.
    pub source: &'a Path,
    /// The mover, or the app's own window.
    pub by_this_process: bool,
}

/// Where an entry was on disk before a rename took it to its target.
enum Was {
    /// No line: at its row's place.
    AtItsRow,
    /// Somewhere else than its row: the path in the sync folder, and the same as a line has it.
    At(String, (Option<String>, String)),
    /// At the target already, by its line: found there by a walk, or put there by this PC.
    There,
}

/// Where the entry of `row`, which is at `target_rel` now, was before. The line knows; when a walk was here before the
/// event and the line says the target already, the event does, unless it is our own or a program put its document back
/// from a temporary name.
fn was_at(
    db: &StateDb,
    sync_root: &Path,
    row: &FileEntry,
    target_rel: &str,
    event: Option<RenameEvent<'_>>,
) -> Result<Was, rusqlite::Error> {
    let Some(line) = db.moved_place(&row.file_id)? else {
        return Ok(Was::AtItsRow);
    };
    let at = db.disk_path_of(&row.file_id, &row.path)?.trim_matches('/').to_string();
    if at != target_rel {
        return Ok(Was::At(at, (line.parent_id, line.name)));
    }
    let source = event.filter(|event| !event.by_this_process).and_then(|event| {
        let rel = crate::engine_bridge::relative_db_path(sync_root, event.source)?;
        let leaf = name_of(&rel);
        (rel != target_rel && (!crate::engine_bridge::is_ignored_finder_name(leaf) || crate::engine_bridge::is_left_out_only_when_new(leaf)))
            .then_some((event.source, rel))
    });
    Ok(match source {
        Some((path, rel)) => {
            let line = place_as_line(db, sync_root, path, &rel, &row.file_id)?;
            Was::At(rel, line)
        }
        None => Was::There,
    })
}

/// Whether the entry of a row at `path` in `parent_id` belongs at `target_rel` on disk now.
fn is_its_place(db: &StateDb, parent_id: Option<&str>, path: &str, target_rel: &str) -> Result<bool, rusqlite::Error> {
    let folder = folder_of(path);
    let on_disk = match parent_id.map(|id| db.get_file(id)).transpose()?.flatten() {
        _ if folder.is_empty() => String::new(),
        Some(parent) if parent.path.trim_matches('/') == folder => db.disk_path_of(&parent.file_id, &parent.path)?,
        _ => db.disk_path_at(folder)?,
    };
    Ok(in_folder(on_disk.trim_matches('/'), name_of(path)) == target_rel)
}

/// A rename that only takes back the one before it, which is not sent yet and began at a place the item's line had: that
/// one is dropped, with its row and line as they were, and nothing is sent. `None`: it is no such rename.
fn taken_back(
    bridge: &EngineBridge,
    row: &FileEntry,
    target_rel: &str,
    from: &str,
) -> Result<Option<Rename>, rusqlite::Error> {
    // In its folder, or under its name: one that changes both is a new wish.
    if (folder_of(from) == folder_of(target_rel)) == (name_of(from) == name_of(target_rel)) {
        return Ok(None);
    }
    let db = bridge.db();
    let Some(vacated) = db.pending_local_rename_vacated(&row.file_id)? else {
        return Ok(None);
    };
    if !vacated.had_line
        || vacated.on_disk.trim_matches('/') != target_rel
        || !db.fold_local_rename(&row.file_id, &vacated.path)?
    {
        return Ok(None);
    }
    bridge.has_entry_again(&row.file_id);
    tracing::info!("upload driver: a rename was taken back before it was sent");
    Ok(Some(Rename::Known))
}

/// Whether a move into `folder` takes an item someone shared with this person out of its share. The server always refuses
/// that, so it is never queued: a waiting move would hold the item at the wrong place here for hours.
pub(crate) fn leaves_its_share(db: &StateDb, file_id: &str, folder: Option<&str>) -> bool {
    let Ok(Some(item)) = db.get_file_contract_state(file_id) else {
        return false;
    };
    if !item.is_shared() {
        return false;
    }
    let mut above = folder.map(str::to_string);
    for _ in 0..MAX_ABOVE {
        let Some(id) = above else { return true };
        match db.get_file_contract_state(&id) {
            Ok(Some(to)) if to.is_shared() => return to.shared_root_id != item.shared_root_id,
            // An own folder, or one made here in the share and not listed yet: the folder it is in says.
            Ok(Some(to)) => above = to.parent_id,
            // Not known: the server says.
            Ok(None) | Err(_) => return false,
        }
    }
    false
}

/// Whether a move into `folder` takes an own item the account has into a folder somebody else shared. The server always
/// refuses that too. Not an item that is not sent yet (its create follows the row), nor one that is in a share already.
pub(crate) fn goes_into_a_share(db: &StateDb, row: &FileEntry, folder: Option<&str>) -> Result<bool, rusqlite::Error> {
    let in_a_share = |folder: Option<&str>| Ok::<_, rusqlite::Error>(matches!(db.place_of_new(folder)?, PlaceOfNew::Share(_)));
    Ok(in_a_share(folder)?
        && !db.get_file_contract_state(&row.file_id)?.is_some_and(|item| item.is_shared())
        && !in_a_share(row.parent_id.as_deref())?
        && !db.create_is_queued(&row.file_id)?)
}

/// Whether the entry of `row`, at `target_rel` under the other name `name`, is in a new folder at its own old place.
fn below_its_old_place(db: &StateDb, sync_root: &Path, row: &FileEntry, target_rel: &str, name: &str) -> bool {
    let (old_path, target) = (row.path.trim_matches('/').to_lowercase(), target_rel.to_lowercase());
    target.strip_prefix(&old_path).is_some_and(|below| below.starts_with('/'))
        && !same_place(name, name_of(&old_path))
        && entry_place(db, sync_root, &row.file_id, &row.path)
            .is_some_and(|old| old.is_dir() && entry_identity_at(&old) == EntryIdentity::NotPlaceholder)
}

/// The entry of `file_id` is at `target` now: the account gets its new name and folder (R5). One transaction queues the
/// change, moves the row (a folder with everything in it) and ends its line. `check`: whether the Backups rule still
/// has to be asked (a walk); a refused change gets a line, and the entry is moved back to its row's place.
///
/// Another live item that has the new path keeps its row: it is never trashed on a guess. Both are in the account then,
/// under one name, and the placeholders say which is which.
///
/// An item with a line was renamed or moved elsewhere, and that is not done here yet. Only what the person changed is
/// sent then: another name in the same folder is a rename of the item in the folder the account has it in, and another
/// folder under the same name keeps the account's name. The entry is where neither has it, so the line says where, and
/// the mover does the other half.
///
/// An item that is now below its own old place, where a new folder has its old name ([`below_its_old_place`]), is sent
/// in two steps: its new name in its old folder, which frees the old place in the account, and then the move into the new
/// folder, which can be made only then. A stop in between leaves an entry at another place than its row's, as above.
pub(super) fn send_rename(
    bridge: &EngineBridge,
    sync_root: &Path,
    target: &Path,
    file_id: &str,
    identity: Option<&str>,
    event: Option<RenameEvent<'_>>,
    check: ProtectionCheck,
) -> Rename {
    let db = bridge.db();
    let Some(name) = target.file_name().and_then(|name| name.to_str()) else {
        return Rename::Known;
    };
    if crate::follow_places::is_temporary_name(name)
        || (crate::engine_bridge::is_ignored_finder_name(name) && !crate::engine_bridge::is_left_out_only_when_new(name))
    {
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
    let Some(target_rel) = crate::engine_bridge::relative_db_path(sync_root, target) else {
        return Rename::Later;
    };
    let folder_stays = |was: &Was| match was {
        Was::At(from, _) => same_place(folder_of(from), folder_of(&target_rel)),
        _ => false,
    };
    let stays = match there() {
        Ok(row) => was_at(db, sync_root, &row, &target_rel, event).is_ok_and(|was| folder_stays(&was)),
        Err(not) => return not,
    };
    // Moved into a folder made a moment ago, or into one that only a trashed one has the name of: that folder first.
    // Not under the lock below, which the making takes itself.
    if !stays && matches!(bridge.parent_folder_of(sync_root, target), ParentFolder::Unknown | ParentFolder::Trashed) {
        bridge.make_folders_above(sync_root, target, &|dir| may_make_folder(bridge, sync_root, dir));
    }
    let _landing = crate::engine_bridge::trash_landing();
    let row = match there() {
        Ok(row) => row,
        Err(not) => return not,
    };
    let old_path = row.path.trim_matches('/');
    // A name this PC could not read yet: the name on disk is not sent over it.
    if old_path.is_empty() {
        return Rename::Later;
    }
    let was = match was_at(db, sync_root, &row, &target_rel, event) {
        Ok(was) => was,
        Err(_) => return Rename::Later,
    };
    let from = event
        .and_then(|event| crate::engine_bridge::relative_db_path(sync_root, event.source))
        .map_or_else(|| db.disk_path_of(file_id, &row.path), Ok);
    match from.and_then(|from| taken_back(bridge, &row, &target_rel, from.trim_matches('/'))) {
        Ok(Some(done)) => return done,
        Ok(None) => {}
        Err(_) => return Rename::Later,
    }
    // The app's own folder for what others shared has no place for it: it goes back, and nothing is sent.
    if crate::shared_container::is_container(&target_rel)
        || (!folder_stays(&was) && shared_folder::has_no_place_for(db, sync_root, &row, &target_rel))
    {
        if matches!(was, Was::There) {
            return Rename::Known;
        }
        if let Err(e) = entry_is_at(db, sync_root, target, &target_rel, file_id) {
            tracing::warn!(error = %e, "upload driver: a change that is not allowed could not be put back");
            return Rename::Later;
        }
        if !folder_stays(&was) && is_a_share(db, file_id) {
            crate::engine_bridge::tell_refused(true);
        }
        tracing::info!("upload driver: a rename or move that is not allowed is not sent; it is put back");
        return Rename::Known;
    }
    let name = match &was {
        Was::At(from, _) if name_of(from) == name => name_of(old_path),
        _ => name,
    };
    let frees_its_place = matches!(was, Was::AtItsRow) && below_its_old_place(db, sync_root, &row, &target_rel, name);
    let folder_stays = frees_its_place || folder_stays(&was) || shared_folder::stays_in_it(old_path, &target_rel);
    let parent_id = if folder_stays {
        row.parent_id.clone()
    } else {
        match bridge.parent_folder_of(sync_root, target) {
            ParentFolder::Root => None,
            ParentFolder::Live(id) => Some(id),
            // Never the top level and never the old folder instead (R11).
            ParentFolder::Unknown | ParentFolder::Trashed => return Rename::Later,
        }
    };
    if is_in(db, parent_id.as_deref(), file_id) {
        return Rename::Later;
    }
    let new_path = if folder_stays {
        Some(in_folder(folder_of(old_path), name))
    } else {
        bridge.row_path_of_new(parent_id.as_deref(), name)
    };
    let Some(new_path) = new_path else {
        return Rename::Later;
    };
    let same_folder = same_place(folder_of(old_path), folder_of(&new_path));
    // A row whose folder has no row here (a shared item) stays in it while its path says so: a rename, not a move.
    let folder_unknown = row.parent_id.as_deref().is_none_or(|id| matches!(db.get_file(id), Ok(None)));
    let parent_id = if same_folder && folder_unknown { row.parent_id.clone() } else { parent_id };
    // Where the entry is, when half of what moved it is still to be done here.
    let entry_at = match &was {
        Was::At(..) => match is_its_place(db, parent_id.as_deref(), &new_path, &target_rel) {
            Ok(true) => None,
            Ok(false) => match place_as_line(db, sync_root, target, &target_rel, file_id) {
                Ok(place) => Some(place),
                Err(_) => return Rename::Later,
            },
            Err(_) => return Rename::Later,
        },
        _ => None,
    };
    if new_path == old_path && parent_id == row.parent_id {
        let ended = match &entry_at {
            Some((folder, name)) => db.set_moved_place(file_id, folder.as_deref(), name),
            None => db.placeholder_came_along(file_id).and_then(|()| db.forget_moved_place(file_id)),
        };
        if let Err(e) = ended {
            tracing::debug!(error = %e, "upload driver: the line of an entry at its place could not be ended");
        }
        return Rename::Known;
    }
    let vacated = match &was {
        // Where its line has it: the entry was only found there, or put there by this PC.
        Was::There => return Rename::Known,
        Was::At(_, line) => Some(line),
        Was::AtItsRow => None,
    };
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
    let leaves_its_share = !same_folder && leaves_its_share(db, file_id, parent_id.as_deref());
    let into_a_share = !same_folder
        && match goes_into_a_share(db, &row, parent_id.as_deref()) {
            Ok(false) => match bridge.shares_around(sync_root, target) {
                Ok(SharesIn::One) => false,
                // An item made here that the account does not have yet: the folder is the place of two shares.
                Ok(shares) => {
                    let new = !db.get_file_contract_state(file_id).is_ok_and(|item| item.is_some_and(|item| item.is_shared()));
                    if new && shares == SharesIn::NotKnown {
                        return Rename::Later;
                    }
                    new
                }
                Err(_) => return Rename::Later,
            },
            Ok(true) => true,
            Err(_) => return Rename::Later,
        };
    // Another item whose entry this one was dropped on: it comes back at its place, also when the move is not sent.
    let replaced: Vec<FileEntry> = db
        .file_rows_at_path(&new_path)
        .unwrap_or_default()
        .into_iter()
        .filter(|other| other.file_id != file_id && other.status != FileStatus::Trashing)
        .collect();
    let refused_as_shared = refused.is_none();
    if refused.is_some() || read_only || leaves_its_share || into_a_share {
        if let Err(e) = entry_is_at(db, sync_root, target, &target_rel, file_id) {
            tracing::warn!(error = %e, "upload driver: a change that is not allowed could not be put back");
            return Rename::Later;
        }
        #[cfg(target_os = "windows")]
        if let Some(words) = refused {
            crate::backup_protect::note_refusal(&words);
        }
        if refused_as_shared && !same_folder && is_a_share(db, file_id) {
            crate::engine_bridge::tell_refused(true);
        }
        tracing::info!(read_only, leaves_its_share, "upload driver: a rename or move that is not allowed is not sent; it is put back");
        for other in replaced {
            note_without_entry(bridge, sync_root, &other, None);
        }
        return Rename::Known;
    }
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
    match bridge.queue_local_rename_decided(modify, &new_path, vacated, entry_at.as_ref()) {
        Ok(FinderWriteOutcome::Queued { op_id, .. }) => {
            tracing::info!(op_id = %op_id, "upload driver: queued server rename/move for locally-renamed file");
            bridge.has_entry_again(file_id);
            bridge.gone_from_old_place.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(file_id);
            for other in replaced {
                note_without_entry(bridge, sync_root, &other, None);
            }
            if frees_its_place {
                drop(_landing);
                return send_rename(bridge, sync_root, target, file_id, identity, None, check);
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

/// The entry a walk found at `path`, asked again (R6): sent when it is still a rename made here. `again`: a folder that is
/// at its old place now was taken for it until then; it is asked again.
fn send_found(bridge: &EngineBridge, sync_root: &Path, path: &Path, again: &AskAgain) -> Rename {
    // A delete taken back a moment ago, before its event is handled.
    if back_at_old_place(bridge, sync_root, path).is_err() {
        return Rename::Later;
    }
    let identity = entry_identity_at(path);
    match (entry_found(bridge.db(), sync_root, path, &identity), &identity) {
        (Ok(EntryFound::RenamedHere(row)), EntryIdentity::Names(named)) => {
            let was = entry_place(bridge.db(), sync_root, &row.file_id, &row.path);
            let sent = send_rename(bridge, sync_root, path, &row.file_id, Some(named), None, ProtectionCheck::Check);
            if sent == Rename::Sent {
                again.borrow_mut().extend(was.filter(|was| was.is_dir()));
            }
            sent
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
    again: &AskAgain,
) -> bool {
    let identity = entry_identity_at(path);
    if identity == EntryIdentity::Unreadable {
        unread.set(true);
        return false;
    }
    match entry_found(bridge.db(), sync_root, path, &identity) {
        Ok(EntryFound::RenamedHere(row)) => {
            if sent.get() < MAX_RENAMES_PER_SCAN {
                match send_found(bridge, sync_root, path, again) {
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
        Ok(EntryFound::LeftBehind(row)) => {
            bridge.note_left_behind(&row.file_id, path);
            true
        }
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
pub(super) fn send_found_renames(bridge: &EngineBridge, sync_root: &Path, mut sent: usize, again: &AskAgain) -> bool {
    let mut left = false;
    let mut waiting = 0usize;
    let before = sent;
    for (path, file_id) in bridge.noted_renamed_here() {
        if sent >= MAX_RENAMES_PER_SCAN || bridge.is_stopping() {
            left = true;
            break;
        }
        match send_found(bridge, sync_root, &path, again) {
            Rename::Sent => sent += 1,
            Rename::Known | Rename::Stale => {}
            // Stays noted.
            Rename::Later => {
                waiting += 1;
                continue;
            }
        }
        bridge.forget_renamed_here(&path, &file_id);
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
/// the placeholder pass makes it one. It is never trashed: what took the entry away is not known for certain. Only after
/// a walk that counts as complete, and not while a rename found here and not sent yet can have taken the entry along
/// ([`run_scan`]).
pub(super) fn settle_without_entry(bridge: &EngineBridge, sync_root: &Path, noted: Vec<String>) {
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
    note_gone_from_old_place(bridge, row);
    // The rows first: a stop in between leaves a line whose entry is found missing.
    let online_only = crate::backup_protect::mark_missing_cloud_only(db, sync_root, &row.path);
    if let Err(e) = db.placeholder_is_gone(&row.file_id).and_then(|()| db.forget_moved_place(&row.file_id)) {
        tracing::debug!(error = %e, "upload driver: the line of an entry that left could not be ended");
    }
    crate::state_db::note_places_freed();
    tracing::info!(online_only, "upload driver: an item was moved out of the sync folder; it stays in the account");
}

/// Whether `file_id` is what someone shared with this person, the folder or file itself and nothing in it.
pub(super) fn is_a_share(db: &StateDb, file_id: &str) -> bool {
    matches!(db.get_file_contract_state(file_id),
        Ok(Some(item)) if item.is_shared() && item.shared_root_id.as_deref() == Some(file_id))
}

/// The entry of `share` ([`is_a_share`]) was deleted here. Nothing of it goes to its owner's Trash: a person who wants the
/// folder off this PC deletes it as any other. Windows reports what was in it first, so those trashes wait still
/// (`trash_hold`) and are taken back. The folders in it went by the same delete, so what the change journal says of them
/// is no delete of their own.
pub(super) fn keep_a_share(bridge: &EngineBridge, sync_root: &Path, share: &str) {
    let db = bridge.db();
    match db.keep_what_a_share_holds(share) {
        Ok(0) => {}
        Ok(kept) => tracing::info!(kept, "upload driver: a shared folder was deleted here; the deletes of what is in it are not sent"),
        Err(e) => tracing::warn!(error = %e, "upload driver: the deletes of what is in a shared folder could not be taken back"),
    }
    let mut folders = db.live_folders_inside(share).unwrap_or_default();
    folders.push(share.to_string());
    for row in folders.iter().filter_map(|id| db.get_file(id).ok().flatten()).filter(FileEntry::is_dir) {
        if let Some(place) = entry_place(db, sync_root, &row.file_id, &row.path).filter(|place| is_gone(place)) {
            note_engine_removed_folder(&place);
        }
    }
}

/// The waiting trashes are about to be sent. A share whose own entry is not here was deleted as a whole, and its own
/// delete did not arrive, or the app ended before it did ([`keep_a_share`]). A trash of the share itself is taken back
/// as well.
pub(super) fn keep_shares_that_are_gone(bridge: &EngineBridge, sync_root: &Path) {
    let db = bridge.db();
    let shares = db.shares_with_waiting_trashes().unwrap_or_else(|e| {
        tracing::warn!(error = %e, "upload driver: the waiting deletes of shared items could not be read");
        Vec::new()
    });
    for row in shares.iter().filter_map(|share| db.get_file(share).ok().flatten()) {
        let gone = || entry_place(db, sync_root, &row.file_id, &row.path).is_some_and(|place| is_gone(&place));
        if row.status == FileStatus::Trashing || (gone() && sync_root.is_dir()) {
            keep_a_share(bridge, sync_root, &row.file_id);
            crate::state_db::note_places_freed();
            crate::engine_bridge::tell_refused(true);
        }
    }
}

/// Nothing is at `place`: not found, and not merely unreadable.
fn is_gone(place: &Path) -> bool {
    std::fs::symlink_metadata(place).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// The entry of `row` is thrown away, or moved out of the sync folder, where its line has it: that place is kept for
/// [`came_from_outside`] before the line goes.
pub(super) fn note_gone_from_old_place(bridge: &EngineBridge, row: &FileEntry) {
    let db = bridge.db();
    if let (Ok(Some(_)), Ok(at)) = (db.moved_place(&row.file_id), db.disk_path_of(&row.file_id, &row.path)) {
        bridge
            .gone_from_old_place
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(row.file_id.clone(), at);
    }
}

/// Whether the entry at `target` is back at the place it was thrown away from, where the account did not have it any
/// more: its line says so again, and the mover brings it to its row's place. Nothing is sent.
fn back_at_old_place(bridge: &EngineBridge, sync_root: &Path, target: &Path) -> Result<(), rusqlite::Error> {
    let db = bridge.db();
    let identity = entry_identity_at(target);
    let (EntryIdentity::Names(named), Some(rel)) =
        (&identity, crate::engine_bridge::relative_db_path(sync_root, target))
    else {
        return Ok(());
    };
    let id = item_id_of(db, named)?;
    let gone_from = bridge
        .gone_from_old_place
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&id);
    if gone_from.is_some_and(|at| same_place(&at, &rel))
        && let EntryFound::RenamedHere(row) = entry_found(db, sync_root, target, &identity)?
    {
        entry_is_at(db, sync_root, target, &rel, &row.file_id)?;
    }
    Ok(())
}

/// An entry was moved into the sync folder from outside (Ctrl+Z of a move out): what it is, a walk's rule says (R6),
/// unless it is back where it was thrown away. `by_the_person`: not by this process.
pub(super) fn came_from_outside(bridge: &EngineBridge, sync_root: &Path, target: &Path, by_the_person: bool) {
    if let Err(e) = back_at_old_place(bridge, sync_root, target) {
        tracing::debug!(error = %e, "upload driver: whether an entry is back at its old place could not be read");
    }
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
    // A delete that still waits is taken back; one the account has is asked back.
    if by_the_person && !bridge.undo_delete_at(sync_root, target) {
        bridge.restore_put_back(sync_root, target);
    }
}
