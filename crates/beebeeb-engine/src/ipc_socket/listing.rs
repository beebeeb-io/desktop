//! `listing` items split out of `ipc_socket.rs`.

use super::*;

/// The change-feed item assembly, extracted from the `ListChanges` arm so
/// tests can drive it without a live socket. `Deleted` rows are gone; the
/// replica only needs the identifier. For every other kind the FULL item
/// payload rides along so `didUpdateItems` needs no second round-trip. A row
/// that vanished since the change was recorded yields no item (the Swift
/// enumerator skips it; its later `deleted` row reports the exit).
pub fn file_provider_change_payloads(
    db: &crate::state_db::StateDb,
    changes: Vec<crate::state_db::FileChange>,
) -> Vec<FileProviderChangePayload> {
    read_change_payloads(db, changes).unwrap_or_default()
}

/// [`file_provider_change_payloads`], and whether its reads worked: the system goes on after the changes it is given, so a
/// change whose item could not be read now would never reach Finder.
pub(super) fn read_change_payloads(
    db: &crate::state_db::StateDb,
    changes: Vec<crate::state_db::FileChange>,
) -> rusqlite::Result<Vec<FileProviderChangePayload>> {
    use crate::state_db::{FpChangeKind, Namespace};
    let backups = crate::backup_protect::BackupsTree::read(db);
    changes
        .into_iter()
        .map(|change| {
            let entry = match change.kind {
                FpChangeKind::Deleted => None,
                _ => read_now(db.get_file(&change.file_id))?,
            };
            // LD-0113 (core's `is_hidden_backup_item`): a device folder's manifest is never listed. Its
            // change goes out as a delete, so a Finder that listed one before this build drops it.
            // A row with no file name is left out the same way (`payloads::has_file_name`).
            let hidden = entry
                .as_ref()
                .is_some_and(|entry| backups.is_hidden(&entry.path) || !super::payloads::has_file_name(&entry.path));
            let item = match entry.filter(|_| !hidden) {
                // Task 1701 + Codex P1 (PR #99 review): shared content is webapp-only by ruling
                // (.claude/tasks/decisions/finder-sidebar-single-root.md). A live `SharedWithMe` row has a nil
                // contract parent, so its ride-along payload would fall back to FP_ROOT_APPLE; the Swift
                // materialized filter treats a root parent as always materialized (and fails open while the set
                // is unknown), which would surface shared files directly beneath "Beebeeb". Report the change
                // row with NO item: the Swift enumerator skips payload-less rows, identical to a row that vanished.
                Some(entry)
                    if read_now(db.get_file_contract_state(&entry.file_id))?
                        .is_none_or(|contract| contract.namespace != Namespace::SharedWithMe) =>
                {
                    Some(file_entry_payload_for_db(db, &entry, FP_ROOT_APPLE))
                }
                _ => None,
            };
            Ok(FileProviderChangePayload {
                item,
                file_id: change.file_id,
                kind: if hidden { FpChangeKind::Deleted } else { change.kind }.as_str().to_string(),
                old_parent_id: change.old_parent_id,
                new_parent_id: change.new_parent_id,
            })
        })
        .collect()
}

/// A read the database could not do now fails. A row that cannot be made sense of is passed over: it would hold back every
/// change after it for good.
fn read_now<T>(read: rusqlite::Result<Option<T>>) -> rusqlite::Result<Option<T>> {
    match read {
        Err(error @ rusqlite::Error::SqliteFailure(..)) => Err(error),
        read => Ok(read.ok().flatten()),
    }
}

pub fn list_file_provider_items(db: &crate::state_db::StateDb, container_id: &str) -> Vec<FileProviderItemPayload> {
    read_container_items(db, container_id).unwrap_or_default()
}

/// [`list_file_provider_items`], and whether its read worked: the system takes an empty list for an empty folder, so a
/// read that failed is never answered as one.
pub(super) fn read_container_items(
    db: &crate::state_db::StateDb,
    container_id: &str,
) -> rusqlite::Result<Vec<FileProviderItemPayload>> {
    use crate::state_db::fp_listing::FpContainer;
    // LD-0113 (core's `is_hidden_backup_item`): a device folder's manifest is never listed, in a folder
    // or in the trash.
    let backups = crate::backup_protect::BackupsTree::read(db);
    // mac-261: one read of the state for the container, through the parent index (the rows, their
    // presentation, child counts and parent status together), never a scan of every row.
    //
    // Task 1698: the SYSTEM trash container lists the trash view: the Trashing rows that are TOP of trash
    // (their parent row is not itself Trashing; the children of a trashed folder enumerate INSIDE that
    // folder, mirroring the server trash's shape).
    //
    // Task 1701 (ruling: `.claude/tasks/decisions/finder-sidebar-single-root.md`): Finder shows ONE root
    // folder, "Beebeeb", the user's own files. The root lists the rows with no parent (the contract's parent
    // is the `files.parent_id` column), with a name, in My files, not trashing (a trashed item left "Beebeeb").
    // A row naming a parent this Mac has no row for stays in that parent's container (spec 2026-10-09 §7.2).
    // Empty folders count; shared items are not a Finder surface.
    //
    // A real folder: its children; Task 1698: Trashing children are listed only when the CONTAINER itself is
    // trashed (the read tells).
    let (kind, parent_identifier) = if is_trash_container(container_id) {
        (FpContainer::Trash, FP_TRASH_APPLE)
    } else if is_file_provider_root(container_id) {
        (FpContainer::Root, FP_ROOT_APPLE)
    } else {
        (FpContainer::Folder(container_id), container_id)
    };
    let rows = db.fp_container_rows(kind)?;
    Ok(rows
        .into_iter()
        .filter(|row| match kind {
            FpContainer::Trash => row.entry.status == crate::state_db::FileStatus::Trashing && !row.parent_trashing,
            FpContainer::Root => {
                !row.entry.path.trim_matches('/').is_empty()
                    && row.presentation.contract.namespace == crate::state_db::Namespace::MyFiles
            }
            FpContainer::Folder(_) => true,
        })
        .filter(|row| !backups.is_hidden(&row.entry.path))
        // In every container, not only the root: a row with no file name is never a Finder item.
        .filter(|row| super::payloads::has_file_name(&row.entry.path))
        .map(|row| super::payloads::file_entry_payload_from_listed(db, &row, parent_identifier, &backups))
        .collect())
}

/// mac-258: the child of `container_id` named `filename` of `kind` ("folder" | "file"), the item
/// [`list_file_provider_items`] lists under that name and kind, found by its path, else through the
/// parent index (`StateDb::children_of`), never by a scan of every row. The extension's `.mayAlreadyExist`
/// check asks this once per replayed create; a reimport replays thousands (mac-255).
///
/// The same rules as the listing: the root lists the rows with no contract parent in My files, a
/// folder the rows whose contract parent it is, a device folder's manifest is never one, and the
/// trash container has no child to match (a create there is refused). A trashed folder's children
/// are not looked up: `children_of` leaves `Trashing` rows out, and nothing is created there. An error: the read failed.
/// It is never "no such child", which makes the system's create a second item.
pub fn find_file_provider_child(
    db: &crate::state_db::StateDb,
    container_id: &str,
    filename: &str,
    kind: &str,
) -> rusqlite::Result<Option<FileProviderItemPayload>> {
    if filename.is_empty() || is_trash_container(container_id) {
        return Ok(None);
    }
    let parent = (!is_file_provider_root(container_id)).then_some(container_id);
    // The row at the folder's path and this name is one read. All children of the folder are read only when that is not
    // the one asked for: a reimport asks this for every item of a folder, tens of thousands in a large one.
    let path = match parent {
        None => Some(filename.to_string()),
        Some(folder) => db
            .get_file(folder)?
            .map(|folder| format!("{}/{filename}", folder.path.trim_end_matches('/'))),
    };
    if let Some(path) = path
        && let Some(entry) = db.get_file_by_path(&path)?
        && let Some(item) = listed_child(db, &entry, parent, filename, kind)?
    {
        return Ok(Some(item));
    }
    for (entry, _pinned) in db.children_of(parent)? {
        if let Some(item) = listed_child(db, &entry, parent, filename, kind)? {
            return Ok(Some(item));
        }
    }
    Ok(None)
}

/// `entry` as the child of `parent` (`None`: the root) with this name and kind, if the listing shows it there as that.
fn listed_child(
    db: &crate::state_db::StateDb,
    entry: &crate::state_db::FileEntry,
    parent: Option<&str>,
    filename: &str,
    kind: &str,
) -> rusqlite::Result<Option<FileProviderItemPayload>> {
    if super::payloads::filename_from_path(&entry.path) != filename
        || entry.status == crate::state_db::FileStatus::Trashing
    {
        return Ok(None);
    }
    let contract = db.get_file_contract_state(&entry.file_id)?;
    let listed = match parent {
        // As the root arm of the listing: no contract parent, a name, My files.
        None => {
            let parent = match &contract {
                Some(contract) => contract.parent_id.clone(),
                None => entry.parent_id.clone(),
            };
            parent.is_none()
                && !entry.path.trim_matches('/').is_empty()
                && contract
                    .map(|contract| contract.namespace == crate::state_db::Namespace::MyFiles)
                    .unwrap_or(true)
        }
        // As the folder arm: the contract's parent is this container, and no manifest.
        Some(container_id) => {
            contract.and_then(|contract| contract.parent_id).as_deref() == Some(container_id)
                && !crate::backup_protect::BackupsTree::read(db).is_hidden(&entry.path)
        }
    };
    if !listed {
        return Ok(None);
    }
    let item = file_entry_payload_for_db(db, entry, parent.unwrap_or(FP_ROOT_APPLE));
    Ok((item.kind == kind).then_some(item))
}

/// Task 1698: is `entry`'s PARENT row itself in `Trashing`? A child inside a
/// trashed folder stays parented to the folder (trash-view content); a row
/// whose parent row is NOT trashed is TOP of trash — presented directly under
/// the trash container.
pub(super) fn parent_row_is_trashing(db: &crate::state_db::StateDb, entry: &crate::state_db::FileEntry) -> bool {
    entry
        .parent_id
        .as_deref()
        .and_then(|parent_id| db.get_file(parent_id).ok().flatten())
        .map(|parent| parent.status == crate::state_db::FileStatus::Trashing)
        .unwrap_or(false)
}

pub(super) fn is_trash_container(container_id: &str) -> bool {
    // FP_TRASH_APPLE or its short form; one definition, which the write accept reads too.
    crate::state_db::is_file_provider_trash(container_id)
}

/// Task 1694 rule (lead decision, 2026-10-01): every LIVE folder accepts
/// adding sub-items. Finder refuses a drop into any item whose
/// `.allowsAddingSubItems` is unset, which is why drops onto Beebeeb folders
/// showed the blocked icon everywhere. The grant is gated ONLY on kind +
/// status — deliberately NOT on `permission_bits`: a read-only shared root
/// is still a live folder, and the daemon rejects unauthorized writes at the
/// write path anyway. `Trashing` is the read-only terminal state (the item
/// is on its way out) and keeps the bit unset. Files never get the bit.
/// `capabilities_for_status` stays status-only; the folder grant is applied
/// at the payload construction sites where the kind is known.
pub(super) fn with_folder_add_subitems(kind: &str, status: &crate::state_db::FileStatus, capabilities: u32) -> u32 {
    if kind == "folder" && !matches!(status, crate::state_db::FileStatus::Trashing) {
        capabilities | CAP_ADD_SUBITEMS
    } else {
        capabilities
    }
}

pub(super) fn is_file_provider_root(container_id: &str) -> bool {
    container_id == FP_ROOT
        || container_id == FP_ROOT_APPLE
        || container_id == "rootContainer"
        || container_id.is_empty()
        || container_id.to_ascii_lowercase().contains("root")
}
