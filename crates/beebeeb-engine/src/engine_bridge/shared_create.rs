//! A new file or folder in a folder somebody else shared with this account: which share it goes into.
//!
//! Owns: the place of a new item (this account's own drive or a share). Must not: send anything or decide to retry (the
//! queue does). Tests: `app/viewer_shared_tests.rs`.

use super::*;
use upload_v2::item_key_not_here;

/// More folders above one another than an account can have: a walk up the rows always ends.
const MOST_FOLDERS_UP: usize = 256;

/// Where a new item goes, by the folders above it.
enum NewItemPlace {
    OwnDrive,
    /// A folder somebody else shared, with the row state of the nearest folder that is known as part of the share.
    Share(Box<FileContractState>),
    /// One of the folders above it has no row here.
    Unknown,
}

impl EngineBridge {
    /// A folder made here reads as an own one until the share's list names it, so the folders above it are asked too. By
    /// the key of each row: no request, and as many reads as there are folders above it.
    fn place_of_new_item(&self, parent_id: Option<&str>) -> Result<NewItemPlace, EngineError> {
        let mut above = parent_id.map(str::to_string);
        for _ in 0..MOST_FOLDERS_UP {
            let Some(id) = above.filter(|id| !id.is_empty()) else {
                return Ok(NewItemPlace::OwnDrive);
            };
            let Some(contract) = self.db.get_file_contract_state(&id)? else {
                return Ok(NewItemPlace::Unknown);
            };
            if contract.is_shared() {
                return Ok(NewItemPlace::Share(Box::new(contract)));
            }
            above = contract.parent_id;
        }
        Ok(NewItemPlace::Unknown)
    }

    /// The share `parent_id` is in, when it is a folder somebody else shared or one inside it.
    pub(super) fn share_around(&self, parent_id: Option<&str>) -> Result<Option<FileContractState>, EngineError> {
        Ok(match self.place_of_new_item(parent_id)? {
            NewItemPlace::Share(share) => Some(*share),
            NewItemPlace::OwnDrive | NewItemPlace::Unknown => None,
        })
    }

    /// The share the new item of `op` goes into, `None` for this account's own drive. One queued for a share whose
    /// folders are not here (any more) is not an own item: it waits.
    pub(super) fn share_of_new_item(&self, op: &PendingOperation) -> Result<Option<FileContractState>, EngineError> {
        match self.place_of_new_item(op.parent_id.as_deref())? {
            NewItemPlace::Share(share) => Ok(Some(*share)),
            NewItemPlace::Unknown if super::parent_trashed::is_shared(op) => Err(item_key_not_here()),
            NewItemPlace::OwnDrive | NewItemPlace::Unknown => Ok(None),
        }
    }
}
