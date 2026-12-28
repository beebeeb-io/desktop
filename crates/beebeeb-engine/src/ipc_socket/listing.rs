//! `listing` items split out of `ipc_socket.rs`.

use super::shared_items::{self, SharedView};
use super::*;
use crate::state_db::fp_listing::FpContainer;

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
    use crate::state_db::FpChangeKind;
    let backups = crate::backup_protect::BackupsTree::read(db);
    let view = SharedView::try_read(db)?;
    changes
        .into_iter()
        .map(|change| {
            if let Some((kind, item)) = shared_items::feed_change(db, view, &change)? {
                return Ok(FileProviderChangePayload {
                    item,
                    file_id: change.file_id,
                    kind: kind.to_string(),
                    old_parent_id: change.old_parent_id,
                    new_parent_id: change.new_parent_id,
                });
            }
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
            let item = entry
                .filter(|_| !hidden)
                .map(|entry| file_entry_payload_for_db(db, &entry, FP_ROOT_APPLE));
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
pub(super) fn read_now<T>(read: rusqlite::Result<Option<T>>) -> rusqlite::Result<Option<T>> {
    match read {
        Err(error @ rusqlite::Error::SqliteFailure(..)) => Err(error),
        read => Ok(read.ok().flatten()),
    }
}

pub fn list_file_provider_items(db: &crate::state_db::StateDb, container_id: &str) -> Vec<FileProviderItemPayload> {
    read_container_items(db, container_id, None, None)
        .map(|(items, _)| items)
        .unwrap_or_default()
}

/// [`list_file_provider_items`], and whether its read worked: the system takes an empty list for an empty folder, so a
/// read that failed is never answered as one.
///
/// With a `limit`: the part after the id `after`, and the id the next part goes on after (`None`: this was the last). The
/// limit counts the rows that are read, so a part can hold fewer items, or none, and still have a next.
pub(super) fn read_container_items(
    db: &crate::state_db::StateDb,
    container_id: &str,
    after: Option<&str>,
    limit: Option<u32>,
) -> rusqlite::Result<(Vec<FileProviderItemPayload>, Option<String>)> {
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
    // The root lists the person's own top level and, while something is shared with them, the folder "Shared with me"
    // (`shared_items.rs`). The top level is the rows with no parent (the contract's parent is the `files.parent_id`
    // column), with a name, in My files, not trashing (a trashed item left "Beebeeb"). A row naming a parent this Mac
    // has no row for stays in that parent's container (spec 2026-10-09 §7.2). Empty folders count.
    //
    // A real folder: its children; Task 1698: Trashing children are listed only when the CONTAINER itself is
    // trashed (the read tells).
    let (kind, parent_identifier) = if container_id == NAMESPACE_SHARED_WITH_ME {
        (FpContainer::Shared, NAMESPACE_SHARED_WITH_ME)
    } else if is_trash_container(container_id) {
        (FpContainer::Trash, FP_TRASH_APPLE)
    } else if is_file_provider_root(container_id) {
        (FpContainer::Root, FP_ROOT_APPLE)
    } else {
        (FpContainer::Folder(container_id), container_id)
    };
    let view = match kind {
        FpContainer::Folder(folder) => SharedView::of_folder(db, folder)?,
        FpContainer::Root | FpContainer::Trash | FpContainer::Shared => SharedView::try_read(db)?,
    };
    if matches!(kind, FpContainer::Shared) && !view.shown() {
        return Ok((Vec::new(), None));
    }
    let (rows, next) = db.fp_container_part(kind, after, limit)?;
    let mut items: Vec<FileProviderItemPayload> = rows
        .into_iter()
        .filter(|row| match kind {
            // What somebody shared goes to its owner's Trash, never to this one.
            FpContainer::Trash => {
                row.entry.status == crate::state_db::FileStatus::Trashing
                    && !row.parent_trashing
                    && !shared_items::not_in_finder(view, &row.entry, &row.presentation.contract)
            }
            FpContainer::Root => {
                !row.entry.path.trim_matches('/').is_empty()
                    && row.presentation.contract.namespace == crate::state_db::Namespace::MyFiles
            }
            FpContainer::Shared | FpContainer::Folder(_) => true,
        })
        .filter(|row| !backups.is_hidden(&row.entry.path))
        // In every container, not only the root: a row with no file name is never a Finder item.
        .filter(|row| super::payloads::has_file_name(&row.entry.path))
        .map(|row| super::payloads::file_entry_payload_from_listed(db, &row, parent_identifier, &backups, view))
        .collect();
    // Once: with the last part.
    if matches!(kind, FpContainer::Root) && next.is_none() && view.shown() {
        items.push(shared_items::container_payload(db));
    }
    Ok((items, next))
}

/// mac-258: the child of `container_id` named `filename` of `kind` ("folder" | "file"), the item
/// [`list_file_provider_items`] lists under that name and kind, found by its path, else through the
/// parent index (`StateDb::children_of`), never by a scan of every row. The extension's `.mayAlreadyExist`
/// check asks this once per replayed create; a reimport replays thousands (mac-255).
///
/// The same rules as the listing: the root lists the rows with no contract parent in My files and the
/// folder "Shared with me" while it is there, that folder the shared rows with no contract parent, a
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
    let view = SharedView::try_read(db)?;
    let container = if container_id == NAMESPACE_SHARED_WITH_ME {
        if !view.shown() {
            return Ok(None);
        }
        FpContainer::Shared
    } else if is_file_provider_root(container_id) {
        if kind == "folder" && view.shown() && filename.eq_ignore_ascii_case(crate::shared_container::NAME) {
            return Ok(Some(shared_items::container_payload(db)));
        }
        FpContainer::Root
    } else {
        FpContainer::Folder(container_id)
    };
    // The row at the folder's path and this name is one read. All children of the folder are read only when that is not
    // the one asked for: a reimport asks this for every item of a folder, tens of thousands in a large one.
    let (parent, path) = match container {
        FpContainer::Folder(folder) => (
            Some(folder),
            db.get_file(folder)?
                .map(|folder| format!("{}/{filename}", folder.path.trim_end_matches('/'))),
        ),
        FpContainer::Shared => (None, Some(format!("{}/{filename}", crate::shared_container::NAME))),
        FpContainer::Root | FpContainer::Trash => (None, Some(filename.to_string())),
    };
    if let Some(path) = path
        && let Some(entry) = db.get_file_by_path(&path)?
        && let Some(item) = listed_child(db, view, &entry, container, filename, kind)?
    {
        return Ok(Some(item));
    }
    for (entry, _pinned) in db.children_of(parent)? {
        if let Some(item) = listed_child(db, view, &entry, container, filename, kind)? {
            return Ok(Some(item));
        }
    }
    if matches!(container, FpContainer::Root) {
        // While what others share is shown, the loop above has found it already.
        return shared_items::by_its_marked_name(db, filename, kind);
    }
    Ok(None)
}

/// `entry` as the child of `container` with this name and kind, if the listing shows it there as that.
fn listed_child(
    db: &crate::state_db::StateDb,
    view: SharedView,
    entry: &crate::state_db::FileEntry,
    container: FpContainer<'_>,
    filename: &str,
    kind: &str,
) -> rusqlite::Result<Option<FileProviderItemPayload>> {
    use crate::state_db::Namespace;
    let own_name = super::payloads::filename_from_path(&entry.path);
    // Only an item called like the folder "Shared with me" can have another name in Finder than its own: for every other
    // one the contract is not read.
    if entry.status == crate::state_db::FileStatus::Trashing
        || (own_name != filename && !crate::shared_container::is_container(&entry.path))
    {
        return Ok(None);
    }
    let contract = db.get_file_contract_state(&entry.file_id)?;
    let name = match &contract {
        Some(contract) => shared_items::shown_name(view, entry, contract),
        None => own_name,
    };
    if name != filename {
        return Ok(None);
    }
    let (listed, parent_identifier) = match container {
        // As the root arm of the listing: no contract parent, a name, My files.
        FpContainer::Root => {
            let parent = match &contract {
                Some(contract) => contract.parent_id.clone(),
                None => entry.parent_id.clone(),
            };
            let listed = parent.is_none()
                && !entry.path.trim_matches('/').is_empty()
                && contract.is_none_or(|contract| contract.namespace == Namespace::MyFiles);
            (listed, FP_ROOT_APPLE)
        }
        // As the shared arm: somebody else's, with no contract parent.
        FpContainer::Shared => (
            contract.is_some_and(|contract| {
                contract.namespace == Namespace::SharedWithMe && contract.parent_id.is_none()
            }),
            NAMESPACE_SHARED_WITH_ME,
        ),
        // As the folder arm: the contract's parent is this container, and no manifest.
        FpContainer::Folder(container_id) => (
            contract.and_then(|contract| contract.parent_id).as_deref() == Some(container_id)
                && !crate::backup_protect::BackupsTree::read(db).is_hidden(&entry.path),
            container_id,
        ),
        // Nothing is looked up in the Trash.
        FpContainer::Trash => (false, FP_TRASH_APPLE),
    };
    if !listed {
        return Ok(None);
    }
    let item = file_entry_payload_for_db(db, entry, parent_identifier);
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
/// write path anyway. A shared folder loses it again in
/// `shared_items::present`. `Trashing` is the read-only terminal state (the item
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
