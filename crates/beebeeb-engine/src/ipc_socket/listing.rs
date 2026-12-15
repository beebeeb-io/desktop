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
    let backups = crate::backup_protect::BackupsTree::read(db);
    changes
        .into_iter()
        .map(|change| {
            // LD-0113 (core's `is_hidden_backup_item`): a device folder's manifest is never listed. Its
            // change goes out as a delete, so a Finder that listed one before this build drops it.
            // A row with no file name is left out the same way (`payloads::has_file_name`).
            let hidden = !matches!(change.kind, crate::state_db::FpChangeKind::Deleted)
                && db
                    .get_file(&change.file_id)
                    .ok()
                    .flatten()
                    .is_some_and(|entry| backups.is_hidden(&entry.path) || !super::payloads::has_file_name(&entry.path));
            (change, hidden)
        })
        .map(|(change, hidden)| FileProviderChangePayload {
            item: match change.kind {
                _ if hidden => None,
                crate::state_db::FpChangeKind::Deleted => None,
                _ => db
                    .get_file(&change.file_id)
                    .ok()
                    .flatten()
                    .filter(|entry| {
                        // Task 1701 + Codex P1 (PR #99 review): shared content
                        // is webapp-only by ruling
                        // (.claude/tasks/decisions/finder-sidebar-single-root.md).
                        // A live `SharedWithMe` row has a nil contract parent,
                        // so its ride-along payload would fall back to
                        // FP_ROOT_APPLE; the Swift materialized filter treats a
                        // root parent as always materialized (and fails open
                        // while the set is unknown), which would surface shared
                        // files directly beneath "Beebeeb". Report the change
                        // row with NO item — the Swift enumerator skips
                        // payload-less rows, identical to a row that vanished.
                        db.get_file_contract_state(&entry.file_id)
                            .ok()
                            .flatten()
                            .map(|contract| contract.namespace != crate::state_db::Namespace::SharedWithMe)
                            .unwrap_or(true)
                    })
                    .map(|entry| file_entry_payload_for_db(db, &entry, FP_ROOT_APPLE)),
            },
            file_id: change.file_id,
            kind: if hidden {
                crate::state_db::FpChangeKind::Deleted.as_str()
            } else {
                change.kind.as_str()
            }
            .to_string(),
            old_parent_id: change.old_parent_id,
            new_parent_id: change.new_parent_id,
        })
        .collect()
}

pub fn list_file_provider_items(db: &crate::state_db::StateDb, container_id: &str) -> Vec<FileProviderItemPayload> {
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
    let rows = db.fp_container_rows(kind).unwrap_or_default();
    rows.into_iter()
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
        .collect()
}

/// mac-258: the child of `container_id` named `filename` of `kind` ("folder" | "file"), the item
/// [`list_file_provider_items`] lists under that name and kind, found through the parent index
/// (`StateDb::children_of`) instead of a scan of every row. The extension's `.mayAlreadyExist`
/// check asks this once per replayed create; a reimport replays thousands (mac-255).
///
/// The same rules as the listing: the root lists the rows with no contract parent in My files, a
/// folder the rows whose contract parent it is, a device folder's manifest is never one, and the
/// trash container has no child to match (a create there is refused). A trashed folder's children
/// are not looked up: `children_of` leaves `Trashing` rows out, and nothing is created there.
pub fn find_file_provider_child(
    db: &crate::state_db::StateDb,
    container_id: &str,
    filename: &str,
    kind: &str,
) -> Option<FileProviderItemPayload> {
    if filename.is_empty() || is_trash_container(container_id) {
        return None;
    }
    let root = is_file_provider_root(container_id);
    let parent = if root { None } else { Some(container_id) };
    let named: Vec<_> = db
        .children_of(parent)
        .ok()?
        .into_iter()
        .map(|(entry, _pinned)| entry)
        .filter(|entry| super::payloads::filename_from_path(&entry.path) == filename)
        .collect();
    if named.is_empty() {
        return None;
    }
    let backups = crate::backup_protect::BackupsTree::read(db);
    named
        .into_iter()
        .filter(|entry| entry.status != crate::state_db::FileStatus::Trashing)
        .filter(|entry| {
            let contract = db.get_file_contract_state(&entry.file_id).ok().flatten();
            if root {
                // As the root arm of the listing: no contract parent, a name, My files.
                let parent = match &contract {
                    Some(contract) => contract.parent_id.clone(),
                    None => entry.parent_id.clone(),
                };
                parent.is_none()
                    && !entry.path.trim_matches('/').is_empty()
                    && contract
                        .map(|contract| contract.namespace == crate::state_db::Namespace::MyFiles)
                        .unwrap_or(true)
            } else {
                // As the folder arm: the contract's parent is this container, and no manifest.
                contract.and_then(|contract| contract.parent_id).as_deref() == Some(container_id)
                    && !backups.is_hidden(&entry.path)
            }
        })
        .map(|entry| file_entry_payload_for_db(db, &entry, if root { FP_ROOT_APPLE } else { container_id }))
        .find(|payload| payload.kind == kind)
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
