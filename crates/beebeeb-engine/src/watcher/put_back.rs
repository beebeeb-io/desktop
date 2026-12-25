//! 0.9.5: a file deleted in the sync folder and put back from the Recycle Bin before its delete was looked at. Windows
//! gives it back as an ordinary file, which names no item: the event still says which item's entry had been there.

use super::*;
use crate::engine_bridge::{SyncFolderContent, relative_db_path, sync_folder_content};
use crate::state_db::FileStatus;
use crate::unknown_check::{EntryIdentity, entry_identity_at};

/// Whether the entry of the item `identity` names was deleted at `path` while an ordinary file with the very bytes the
/// account has is there already: then it is no delete, and it is settled here, also while the first walk of this run is
/// still owed (the event says where the item's entry was, so nothing has to be found first).
///
/// - The item is at this place in the account: the file is its placeholder again. A rename made elsewhere that comes in
///   next takes it along.
/// - The item was renamed or moved elsewhere: it gets its entry at its new place at the next tick, and the file is a new
///   one, sent beside it under the old name.
///
/// Other bytes are a program's save (`a_save_is_at`), and an entry whose own rename here still waits is part of one
/// (`fold_a_safe_save`): `false`, as for everything that is not certain.
pub(super) fn is_put_back(bridge: &EngineBridge, sync_root: &Path, path: &Path, identity: &str) -> bool {
    let is_plain = std::fs::symlink_metadata(path).is_ok_and(|entry| entry.is_file())
        && entry_identity_at(path) == EntryIdentity::NotPlaceholder;
    if !is_plain {
        return false;
    }
    settle(bridge, sync_root, path, identity).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "upload driver: whether a deleted file was put back could not be read");
        false
    })
}

fn settle(bridge: &EngineBridge, sync_root: &Path, path: &Path, identity: &str) -> anyhow::Result<bool> {
    let db = bridge.db();
    let Some(rel) = relative_db_path(sync_root, path) else {
        return Ok(false);
    };
    let Some(row) = db.get_file(&item_id_of(db, identity)?)? else {
        return Ok(false);
    };
    if row.is_dir()
        || !matches!(row.status, FileStatus::Local | FileStatus::CloudOnly)
        || !same_place(&db.disk_path_of(&row.file_id, &row.path)?, &rel)
        || db.has_queued_local_rename(&row.file_id)?
        || !matches!(sync_folder_content(db, &row.file_id, path, None)?, SyncFolderContent::Agreed)
    {
        return Ok(false);
    }
    // Without a line of its own the item is where the account has it, or goes there with the folder it is in.
    if same_place(&row.path, &rel) || db.moved_place(&row.file_id)?.is_none() {
        #[cfg(target_os = "windows")]
        match crate::windows_cf::placeholders::stamp_if_agreed_put_back(db, &row.file_id, path) {
            Ok(true) => drop(db.try_moved_place_now(&row.file_id)?),
            // In use for now: the tick's own pass marks it later.
            Ok(false) => {}
            Err(e) => tracing::warn!(file_id = %row.file_id, error = %e, "a file put back could not be made the row's placeholder again"),
        }
        tracing::info!("upload driver: a deleted file is back at its place; not a delete");
        return Ok(true);
    }
    came_from_an_old_place(bridge, sync_root, &row)?;
    crate::state_db::note_entry_gone(&row.file_id);
    tracing::info!("upload driver: a file was put back at a place its item left; it is a new file");
    handle_settled_path(bridge, sync_root, path);
    Ok(true)
}
