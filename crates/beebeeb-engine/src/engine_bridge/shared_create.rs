//! A new file or folder in a folder somebody else shared with this account: nothing of it is sent. Its create waits, listed
//! as not sent, with its bytes; what is in a new folder waits for that folder.
//!
//! Owns: whether the create of a new item waits. Must not: send anything or decide to retry (the queue does). Where an item
//! is, and what a move of it does to its create: `state_db/new_in_share.rs`. Tests: `app/viewer_shared_tests.rs`.

use super::*;
use crate::state_db::PlaceOfNew;
use upload_v2::item_key_not_here;

/// How long such a create waits until it is looked at again: a move of the item makes it due, waiting alone does not.
pub(super) const NEW_IN_SHARE_WAIT_SECS: i64 = 24 * 60 * 60;

impl EngineBridge {
    /// The share `parent_id` is in, when it is a folder somebody else shared or one inside it.
    pub(super) fn share_around(&self, parent_id: Option<&str>) -> Result<Option<FileContractState>, EngineError> {
        Ok(match self.db.place_of_new(parent_id)? {
            PlaceOfNew::Share(folder) => self.db.get_file_contract_state(&folder)?,
            PlaceOfNew::OwnDrive | PlaceOfNew::Unknown => None,
        })
    }

    /// Ends the attempt of `op`, the create of a new item, when the item is in somebody else's folder: by the folder the
    /// create names, and by the one the item was moved to since. Read from the rows here alone, no request. One queued for
    /// a share whose folders are not here (any more) is not an own item: it waits as well.
    pub(super) fn wait_for_new_in_share(&self, op: &PendingOperation) -> Result<(), EngineError> {
        let queued_for_a_share = match self.db.place_of_new(op.parent_id.as_deref())? {
            PlaceOfNew::Share(_) => true,
            PlaceOfNew::Unknown => super::parent_trashed::is_shared(op),
            PlaceOfNew::OwnDrive => false,
        };
        let row = op.file_id.as_deref().map(|id| self.db.get_file(id)).transpose()?.flatten();
        let is_in = row.map(|row| self.db.place_of_new(row.parent_id.as_deref())).transpose()?;
        if !queued_for_a_share && !matches!(is_in, Some(PlaceOfNew::Share(_))) {
            return Ok(());
        }
        if is_in == Some(PlaceOfNew::OwnDrive)
            && let Some(file_id) = op.file_id.as_deref()
            && self.db.new_item_follows_its_row(file_id, now_secs())?
        {
            // Due again, for its new folder.
            return Err(anyhow::Error::new(QueueStateMoved).into());
        }
        Err(item_key_not_here())
    }
}
