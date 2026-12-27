//! 0.9.4: the app's own folder "Shared with me" ([`crate::shared_container`]) as the scan and a rename meet it.

use super::*;
use crate::engine_bridge::{ParentFolder, folder_at, is_left_on_the_container, item_id_of};
use crate::shared_container::{is_container, is_directly_in, shared_item_of};
use crate::state_db::{FileEntry, StateDb};
use crate::unknown_check::{EntryIdentity, entry_identity_at};

/// Whether the folder at `path` is the container.
pub(super) fn is_the_container(sync_root: &Path, path: &Path) -> bool {
    crate::engine_bridge::relative_db_path(sync_root, path).is_some_and(|rel| is_container(&rel))
}

/// Whether the folder at `path` is directly in the container.
pub(super) fn is_directly_in_it(sync_root: &Path, path: &Path) -> bool {
    crate::engine_bridge::relative_db_path(sync_root, path).is_some_and(|rel| is_directly_in(&rel))
}

/// The scan met the container at `path`: nothing is made for it. An identity an earlier version left on it goes, and an
/// item of the person that was given its name goes back to its place.
pub(super) fn found(
    bridge: &EngineBridge,
    sync_root: &Path,
    path: &Path,
    listed: Option<u64>,
    sent: &std::cell::Cell<usize>,
    unread: &std::cell::Cell<bool>,
    again: &std::cell::RefCell<Vec<PathBuf>>,
) {
    let db = bridge.db();
    match entry_identity_at(path) {
        EntryIdentity::Names(named) => {
            let left = item_id_of(db, &named).and_then(|id| is_left_on_the_container(db, &id));
            if !matches!(left, Ok(true)) {
                folder_found(bridge, sync_root, path, sent, unread, again);
            } else if let Err(error) = make_plain(path) {
                // Open in another program, most likely.
                tracing::debug!(%error, "enumeration scan: a folder could not be made plain; tried again");
                again.borrow_mut().push(path.to_path_buf());
            } else if let Err(error) = db.container_is_plain() {
                tracing::debug!(%error, "enumeration scan: a folder made plain could not be written down");
            }
        }
        EntryIdentity::NotPlaceholder | EntryIdentity::Nameless => {
            if let Some(more) = local_folders::follow_plain(bridge, sync_root, path, listed) {
                again.borrow_mut().extend(more);
            } else if db.left_on_the_container().is_ok_and(|left| !left.is_empty())
                && let Err(error) = db.container_is_plain()
            {
                tracing::debug!(%error, "enumeration scan: a folder made plain could not be written down");
            }
        }
        EntryIdentity::Unreadable => unread.set(true),
    }
}

#[cfg(target_os = "windows")]
fn make_plain(path: &Path) -> std::io::Result<()> {
    crate::windows_cf::registration_teardown::revert(path).map(drop)
}

#[cfg(not(target_os = "windows"))]
fn make_plain(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Whether an item renamed from `row_path` to `target` stays in the container: it is a shared item under another name.
pub(super) fn stays_in_it(row_path: &str, target: &str) -> bool {
    is_directly_in(row_path) && is_directly_in(target)
}

/// Whether nothing the account has can be moved to `target`: it is directly in the container, or in a folder in it that
/// nobody shared.
pub(super) fn has_no_place_for(db: &StateDb, sync_root: &Path, row: &FileEntry, target: &str) -> bool {
    let Some(shared) = shared_item_of(target) else {
        return false;
    };
    if is_directly_in(target) {
        return !stays_in_it(&row.path, target);
    }
    let folder = sync_root.join(shared.replace('/', std::path::MAIN_SEPARATOR_STR));
    entry_identity_at(&folder) != EntryIdentity::Unreadable && !matches!(folder_at(db, sync_root, &folder), ParentFolder::Live(_))
}
