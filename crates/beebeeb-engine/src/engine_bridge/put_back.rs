//! 0.9.5: a move out of the system's Trash. The item is live here at once, the account is asked to restore it, and the
//! move or rename that comes with it is queued behind that (`StateDb::claim_operation` holds it until the restore is
//! done). Without a connection both wait in the queue.
//!
//! Owns: whether an item may leave the Trash, and what of a restored folder stays there.
//! Must not: queue the move itself (`finder_move.rs`), or touch anything on disk.
//! Tests: engine_bridge/tests/put_back.rs

use super::*;
use crate::state_db::PutBack;

/// What a move out of the Trash came to.
pub(super) enum OutOfTrash {
    /// The item is live again, at the place it had.
    Back,
    /// The folder it goes to takes no items, or it is in a folder that is in the Trash: nothing was written, it is still in
    /// the Trash.
    Stays,
}

impl EngineBridge {
    /// `row` is in the Trash and `target` moves it out. Everything the move needs is looked at first, so a refused one
    /// leaves the item in the Trash. [`ItemInTrash`]: it is in somebody else's Trash.
    pub(super) fn take_out_of_trash(&self, target: &FinderWriteTarget, row: &FileEntry) -> anyhow::Result<OutOfTrash> {
        let file_id = row.file_id.as_str();
        // It comes back with its folder. Finder can still show it by itself, deleted before the folder was: the answer says
        // where it is, so it goes back there. A refusal would leave it in the new folder, on this Mac only.
        if self.is_in_trash(row.parent_id.as_deref())? {
            return Ok(OutOfTrash::Stays);
        }
        let contract = self.ensure_item_allows_shared_write(file_id, "move")?;
        self.refuse_protected_drive_change(file_id, target, contract.as_ref())?;
        if target.parent_id != row.parent_id && self.folder_to_move_into(file_id, target.parent_id.as_deref())?.is_none() {
            return Ok(OutOfTrash::Stays);
        }
        // Its delete was not sent yet: there is nothing to restore. A Mac's rows never say that the bytes are here.
        if !self.db.undo_unsent_trash(file_id, &HashSet::new())? {
            // Only its owner can restore a shared item.
            if contract.is_some() || self.is_in_a_share(file_id)? {
                return Err(anyhow::Error::new(ItemInTrash));
            }
            let restore = self.finder_operation(
                OperationKind::RestoreFile,
                Some(file_id.to_string()),
                None,
                None,
                serde_json::json!({ "operation": "restore_file" }),
                None,
                None,
                None,
            )?;
            match self.db.put_back_from_trash(file_id, restore)? {
                PutBack::Asked => {
                    tracing::info!("a deleted item was put back; the account is asked to restore it");
                }
                // It came back by itself meanwhile (a restore on another device).
                PutBack::NotInTrash => {}
                PutBack::AcceptsClosed => return Err(anyhow::Error::new(AcceptsClosed)),
            }
        }
        // Finder reads what is in the folder again now, not at the next tick, which may wait for a connection.
        #[cfg(any(target_os = "macos", test))]
        if row.is_dir() {
            tell_finder_of_the_trash(vec![file_id.to_string()]);
        }
        Ok(OutOfTrash::Back)
    }

    /// The account restored the folder of `op` (`answer`). When it was not known here what in it had been deleted on its
    /// own, the account's Trash is asked, and what it still has there goes back to the Trash here. The restore itself is
    /// done whatever comes of this: the list it asks for takes such an item out of the folder all the same. Not while the
    /// account is still restoring a large folder: its Trash lists what is yet to come back.
    #[cfg(target_os = "macos")]
    pub(super) async fn leave_what_stays_in_trash(&self, op: &PendingOperation, answer: &serde_json::Value) {
        let asks = operation_metadata(op)
            .is_ok_and(|metadata| metadata[crate::state_db::ASK_WHAT_STAYS_KEY].as_bool() == Some(true));
        let Some(folder_id) = op.file_id.as_deref().filter(|_| asks && answer["complete"].as_bool() != Some(false)) else {
            return;
        };
        let marked = match self.api.list_trashed_files_all().await {
            Ok(listed) => self
                .db
                .mark_still_trashed(folder_id, &crate::state_db::ids_of_listed(&listed))
                .map_err(anyhow::Error::from),
            Err(error) => Err(error),
        };
        match marked {
            Ok(marked) if marked.is_empty() => {}
            Ok(marked) => tell_finder_of_the_trash(marked),
            Err(error) => {
                tracing::warn!(error = %error, "what stays in the Trash of a restored folder could not be read");
            }
        }
    }
}

/// Finder reads the working set and the Trash again: `ids` left it or went there.
#[cfg(any(target_os = "macos", test))]
fn tell_finder_of_the_trash(ids: Vec<String>) {
    crate::file_provider_port::tell_finder(crate::file_provider_port::FinderTell {
        working_set: true,
        ids,
        containers: vec![crate::file_provider_port::Container::Trash],
    });
}
