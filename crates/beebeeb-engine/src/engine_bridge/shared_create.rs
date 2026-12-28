//! A new file or folder in a folder somebody else shared with this account: it is sent under a foreign-class id, sealed
//! with this member's key, and its key is written into the share right before it is complete (a folder: after the folder
//! exists). What is in a new folder waits for that folder.
//!
//! Owns: whether the create of a new item is sent yet, the other id a new folder gets when it was moved in or out,
//! the member's key write, and whether what replaces a deleted or renamed item does. Must not: decide to retry (the queue
//! does). Where an item is, and what a move of it does to its create: `state_db/new_in_share.rs`; the change of a
//! folder's id in the local state: `state_db/new_folder_id.rs`. Tests: `app/viewer_shared_tests.rs`,
//! `engine_bridge/tests/shared_2.rs`.

use super::*;
use crate::api_client::FolderKeysError;
use crate::state_db::PlaceOfNew;
use crate::unknown_check::{EntryIdentity, entry_identity_at};
use upload_v2::item_key_not_here;

/// How long such a create waits until it is looked at again: a move of the item makes it due, waiting alone does not.
pub(super) const NEW_IN_SHARE_WAIT_SECS: i64 = 24 * 60 * 60;

/// A rename that is not sent now: new bytes are where it took the file from ([`EngineBridge::a_save_is_no_rename`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StepOfASave;

impl std::fmt::Display for StepOfASave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::state_db::WAITS_FOR_ITEM_KEY)
    }
}

impl std::error::Error for StepOfASave {}

/// A delete that is not sent: a program saved the file by delete and write, under other capitals
/// ([`EngineBridge::is_saved_under_other_capitals`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SavedUnderOtherCapitals;

impl std::fmt::Display for SavedUnderOtherCapitals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a new file is at the item's place, under other capitals")
    }
}

impl std::error::Error for SavedUnderOtherCapitals {}

/// The server's answer to a key write: another sharing change of this folder runs. Asking again helps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct KeyWriteBusy;

impl std::fmt::Display for KeyWriteBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("another sharing change of this folder runs")
    }
}

impl std::error::Error for KeyWriteBusy {}

/// Whether the entry at `place` in the sync folder is that of another item than `file_id`, a new one whose create is in
/// the queue ([`StateDb::new_item_waits_at`]). Windows reads names whatever their case, so the new item can be there
/// under other capitals than `place` has. One with the path of the row whose entry is at `place` has its own elsewhere.
pub(crate) fn new_item_waits_on_disk_at(
    db: &StateDb,
    sync_root: &Path,
    place: &str,
    file_id: &str,
) -> rusqlite::Result<bool> {
    let place = place.trim_matches('/');
    let waits_at = |place: &str| -> rusqlite::Result<bool> {
        let row_side = db.row_path_at_disk(place)?;
        Ok(db.disk_path_at(&row_side)?.trim_matches('/') == place && db.new_item_waits_at(&row_side, file_id)?)
    };
    if waits_at(place)? {
        return Ok(true);
    }
    let on_disk = crate::stored_path::path_under(sync_root, place).and_then(|path| path.canonicalize().ok());
    let Some(name) = on_disk.as_deref().and_then(Path::file_name).and_then(|name| name.to_str()) else {
        return Ok(false);
    };
    let spelled = match place.rsplit_once('/') {
        Some((folder, _)) => format!("{folder}/{name}"),
        None => name.to_string(),
    };
    Ok(spelled != place && same_place(&spelled, place) && waits_at(&spelled)?)
}

/// How long before the delete of a file a place it left still counts as part of a save: a program can keep the old file
/// under another name for as long as the document is open. What came to a place it left earlier is another file.
const SAVED_WITHIN_SECS: i64 = 86_400;

/// Whether an ordinary file is at `place` in the sync folder, for certain.
fn an_ordinary_file_is_at(sync_root: &Path, place: &str) -> bool {
    crate::stored_path::path_under(sync_root, place).is_some_and(|path| {
        std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file())
            && entry_identity_at(&path) == EntryIdentity::NotPlaceholder
    })
}

impl EngineBridge {
    /// The id of a new item at `parent_id`: a foreign-class id when it is in a folder somebody else shared (its wrap
    /// under the folder's key derives from it there, and the owner's clients derive nothing of it), an owner-class id
    /// everywhere else, as before.
    pub(super) fn new_item_id_in(&self, parent_id: Option<&str>) -> Result<String, EngineError> {
        let master = beebeeb_core::kdf::MasterKey::from_bytes(*self.api().master_key());
        let id = match self.db.place_of_new(parent_id)? {
            PlaceOfNew::Share(_) => beebeeb_core::item_id::NewItemId::foreign(&master)?,
            PlaceOfNew::OwnDrive | PlaceOfNew::Unknown => beebeeb_core::item_id::NewItemId::owner(&master)?,
        };
        Ok(id.as_str().to_string())
    }

    /// The share `parent_id` is in, when it is a folder somebody else shared or one inside it.
    pub(super) fn share_around(&self, parent_id: Option<&str>) -> Result<Option<FileContractState>, EngineError> {
        Ok(match self.db.place_of_new(parent_id)? {
            PlaceOfNew::Share(folder) => self.db.get_file_contract_state(&folder)?,
            PlaceOfNew::OwnDrive | PlaceOfNew::Unknown => None,
        })
    }

    /// Whether what replaces `entry`, an item somebody else shared whose delete is about to be sent, is on this PC only: at
    /// its place, or at one it was renamed away from here in the day before the delete, asked for at `deleted_at`
    /// ([`StateDb::places_left`]). That is a new item whose create is
    /// in the queue, or (Windows) an ordinary file that is no item of the account yet. Where another item the server has
    /// is by now, two items changed places, and the delete is one.
    pub(super) fn its_replacement_waits(
        &self,
        sync_root: &Path,
        entry: &FileEntry,
        deleted_at: i64,
    ) -> Result<bool, EngineError> {
        if self.db.new_item_waits_at(&entry.path, &entry.file_id)? {
            return Ok(true);
        }
        if cfg!(target_os = "macos") {
            return Ok(false);
        }
        let mut places = self.db.places_left(&entry.file_id, deleted_at.saturating_sub(SAVED_WITHIN_SECS))?;
        places.push(self.db.disk_path_of(&entry.file_id, &entry.path)?);
        for place in places {
            if new_item_waits_on_disk_at(&self.db, sync_root, &place, &entry.file_id)?
                || (!entry.is_dir() && self.new_bytes_are_at(sync_root, &place, &entry.file_id)?)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether a new item of this PC is at the place of `entry`, a deleted file somebody else shared, under other capitals.
    /// Its owner's file is not to go once that one leaves the place: the delete ends, and the file is online only.
    pub(super) fn is_saved_under_other_capitals(&self, sync_root: &Path, entry: &FileEntry) -> Result<bool, EngineError> {
        if entry.is_dir() || self.db.new_item_waits_at(&entry.path, &entry.file_id)? {
            return Ok(false);
        }
        let place = self.db.disk_path_of(&entry.file_id, &entry.path)?;
        Ok(new_item_waits_on_disk_at(&self.db, sync_root, &place, &entry.file_id)?)
    }

    /// Ends the attempt of `op`, a rename or move of a file, when new bytes are where it took the file from: a program that
    /// saves renames the file away, writes the new one and deletes the old one, and the account would be left with the name
    /// in between. The rename is not sent then, and the new bytes are the item's edit. Asked for a file somebody else shared,
    /// and for any file that got a name a program puts a file aside under ([`is_set_aside`]).
    ///
    /// The old file still at its new place: under such a name it is the program's copy, which can stay for as long as the
    /// document is open or for good, so nothing is waited for. Under any other name the rename waits (its delete is to
    /// come, or the program keeps it).
    ///
    /// Nothing new at the old place when an own item's rename is sent for the first time: it is the person's rename, and
    /// stays so.
    pub(super) fn a_save_is_no_rename(&self, op: &PendingOperation, sync_root: &Path) -> Result<(), EngineError> {
        // Elsewhere the bytes of a file are not in the sync folder.
        if !cfg!(any(target_os = "windows", test)) {
            return Ok(());
        }
        let (Some(file_id), Some(name)) = (op.file_id.as_deref(), op.target_path.as_deref()) else {
            return Ok(());
        };
        let shared = is_shared_item(&self.db, file_id).unwrap_or(false);
        if !shared && (op.attempts != 0 || !is_left_out_only_when_new(&display_name_for_path(name))) {
            return Ok(());
        }
        // One that gives the old name and folder back: what is at the other place says nothing of it.
        if operation_metadata(op)?["takes_back"].is_string() {
            return Ok(());
        }
        let places = self.db.places_a_rename_left(&op.op_id)?;
        let set_aside = places.iter().any(|place| is_set_aside(place, name));
        if !shared && !set_aside {
            return Ok(());
        }
        // `seen`: not only a place that cannot be read now, or a sync folder that is not there.
        let (mut new_item, mut new_bytes, mut seen) = (false, false, false);
        for place in places {
            new_item = new_item || new_item_waits_on_disk_at(&self.db, sync_root, &place, file_id)?;
            if self.new_bytes_are_at(sync_root, &place, file_id)? {
                new_bytes = true;
                seen = seen || an_ordinary_file_is_at(sync_root, &place);
            }
        }
        if !new_item && !new_bytes {
            return Ok(());
        }
        let is_a_save = set_aside && (new_item || seen);
        let gone = |rel: &str| is_a_save || super::release_refused::nothing_is_at(sync_root, rel);
        if !self.db.take_back_a_save_rename(&op.op_id, op.attempts != 0, now_secs(), &gone)? {
            if is_a_save && !shared {
                // It went on from there under another name, or its new folder is gone: waiting changes nothing.
                return Ok(());
            }
            return Err(anyhow::Error::new(StepOfASave).into());
        }
        // A delete that waited behind it was the end of the save.
        if new_item {
            // The bytes at the old place are that item's, and this one has no entry: it is online only, and gets one once
            // the place is free.
            self.db.undo_unsent_trash(file_id, &HashSet::new())?;
            self.db.set_status_if(file_id, FileStatus::Local, FileStatus::CloudOnly)?;
            self.db.placeholder_is_gone(file_id)?;
            self.db.forget_moved_place(file_id)?;
        } else {
            self.db.undo_unsent_trash(file_id, &HashSet::from([file_id.to_string()]))?;
            self.db.placeholder_came_along(file_id)?;
        }
        crate::state_db::note_places_freed();
        Err(anyhow::Error::new(QueueStateMoved).into())
    }

    /// Whether an ordinary file is at `place` in the sync folder, and no item the server has, other than `file_id`, is
    /// there. One that cannot be read now may be that, also when the whole sync folder is not there.
    fn new_bytes_are_at(&self, sync_root: &Path, place: &str, file_id: &str) -> Result<bool, EngineError> {
        // Elsewhere the bytes of a file are not in the sync folder.
        if !cfg!(any(target_os = "windows", test)) {
            return Ok(false);
        }
        let Some(path) = crate::stored_path::path_under(sync_root, place) else {
            return Ok(false);
        };
        let new_bytes = match std::fs::symlink_metadata(&path) {
            Ok(meta) => match entry_identity_at(&path) {
                EntryIdentity::NotPlaceholder => meta.is_file(),
                EntryIdentity::Unreadable => true,
                EntryIdentity::Names(_) | EntryIdentity::Nameless => false,
            },
            Err(error) => error.kind() != std::io::ErrorKind::NotFound || !sync_root.is_dir(),
        };
        if !new_bytes {
            return Ok(false);
        }
        for row in self.db.file_rows_at_disk(place)? {
            if row.file_id != file_id
                && row.status != FileStatus::Trashing
                && (row.remote_updated_at > 0
                    || self.db.get_file_contract_state(&row.file_id)?.is_some_and(|item| item.current_version > 0))
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Checks the create of a new item before it is sent: follows its row when the row was moved since the create was
    /// queued (`QueueStateMoved`; the create goes where the row is now), and gives a folder in somebody else's folder
    /// that has an own-class id its id there ([`Self::new_folder_gets_its_id`]). A create queued for a share whose
    /// folders are not here (any more) is not an own item and waits for its item's key as before. Read from the rows here
    /// alone; only a folder that gets another id is asked for.
    pub(super) async fn wait_for_new_in_share(&self, op: &PendingOperation) -> Result<(), EngineError> {
        let queued_place = self.db.place_of_new(op.parent_id.as_deref())?;
        let queued_for_a_share = match &queued_place {
            PlaceOfNew::Share(_) => true,
            PlaceOfNew::Unknown => super::parent_trashed::is_shared(op),
            PlaceOfNew::OwnDrive => false,
        };
        let queued_in_own_drive = queued_place == PlaceOfNew::OwnDrive;
        let row = op.file_id.as_deref().map(|id| self.db.get_file(id)).transpose()?.flatten();
        let row_parent_id = row.as_ref().and_then(|row| row.parent_id.as_deref());
        let is_in = row.as_ref().map(|row| self.db.place_of_new(row.parent_id.as_deref())).transpose()?;
        let row_is_in_a_share = matches!(&is_in, Some(PlaceOfNew::Share(_)));
        let row_is_in_own_drive = matches!(&is_in, Some(PlaceOfNew::OwnDrive));
        if row_is_in_own_drive
            && let Some(file_id) = op.file_id.as_deref()
            && self.db.new_item_follows_its_row(file_id, now_secs())?
        {
            // Due again, for its new folder.
            return Err(anyhow::Error::new(QueueStateMoved).into());
        }
        if row_is_in_a_share
            && row_parent_id != op.parent_id.as_deref()
            && let Some(file_id) = op.file_id.as_deref()
        {
            if self.db.new_item_follows_its_row(file_id, now_secs())? {
                // Due again, for the folder its row is in now.
                return Err(anyhow::Error::new(QueueStateMoved).into());
            }
            if queued_in_own_drive {
                // The create goes to the own folder as an own item; its queued move gets the server's answer.
                return Ok(());
            }
        }
        if row_is_in_own_drive {
            // Its row is in a folder of this account now: the create goes there as an own item, and a foreign-class id
            // is re-issued as an owner-class one when it is sent.
            return Ok(());
        }
        if !queued_for_a_share && !row_is_in_a_share {
            return Ok(());
        }
        if queued_for_a_share && !row_is_in_a_share {
            // Queued for a share whose folders are not here (any more): not an own item.
            return Err(item_key_not_here());
        }
        if op.kind == OperationKind::CreateFolder
            && let Some(file_id) = op.file_id.as_deref()
            && !matches!(beebeeb_core::item_id::item_class(file_id), Ok(beebeeb_core::item_id::ItemClass::Foreign))
        {
            return self.new_folder_gets_its_id(op).await;
        }
        Ok(())
    }

    /// The new folder of the create `op` was moved into a folder somebody else shared, or out of one, before it was sent:
    /// it gets the kind of id an item has where its row is now, and its create is due again at once (`QueueStateMoved`).
    /// What is in it follows: a file gets its own id when it is sent, a folder comes past here at its turn.
    /// It waits as before when its place is not known here, or when it has the right kind of id already. One the service
    /// has under the id it has keeps it ([`Self::own_folder_landed`]).
    pub(super) async fn new_folder_gets_its_id(&self, op: &PendingOperation) -> Result<(), EngineError> {
        let old = op.file_id.as_deref().ok_or_else(item_key_not_here)?;
        let is_foreign =
            matches!(beebeeb_core::item_id::item_class(old), Ok(beebeeb_core::item_id::ItemClass::Foreign));
        // An own folder's create can have arrived right before the app stopped: another id would make a second folder.
        // (The caller asked for one with a foreign-class id.) Before the row is read, so nothing changes in between.
        if !is_foreign && is_canonical_item_id(old) {
            match self.api.get_file(old).await {
                Ok(served) => {
                    self.own_folder_landed(op, served["parent_id"].as_str())?;
                    return Err(item_key_not_here());
                }
                Err(error) if error_http_status(&error) == Some(404) => {}
                Err(error) => return Err(error.into()),
            }
        }
        loop {
            let row = self.db.get_file(old)?.ok_or_else(item_key_not_here)?;
            let into_a_share = match self.db.place_of_new(row.parent_id.as_deref())? {
                PlaceOfNew::Share(_) => true,
                PlaceOfNew::OwnDrive => false,
                PlaceOfNew::Unknown => return Err(item_key_not_here()),
            };
            if is_foreign == into_a_share {
                return Err(item_key_not_here());
            }
            let name = row
                .path
                .rsplit('/')
                .next()
                .filter(|name| !name.is_empty())
                .ok_or_else(item_key_not_here)?;
            let new = self.new_item_id_in(row.parent_id.as_deref())?;
            let sealed = self.new_item_init_name(&new, name, None)?;
            let parent = row.parent_id.as_deref();
            let own = !into_a_share;
            if self.db.give_new_folder_its_id(&op.op_id, old, &new, &sealed, parent, &row.path, own, now_secs())? {
                // The folder on disk is this item from now on, also when it is renamed before it is sent.
                #[cfg(target_os = "windows")]
                if let Some(path) =
                    crate::windows_cf::sync_root().and_then(|root| Self::placeholder_path_under(&root, &row.path))
                {
                    crate::watcher::folder_made_here(self, &path, &new);
                }
                break;
            }
            // Renamed or moved since it was read: it is read again now. For any other reason it waits.
            let changed =
                self.db.get_file(old)?.is_some_and(|now| now.path != row.path || now.parent_id != row.parent_id);
            if !changed {
                return Err(item_key_not_here());
            }
        }
        tracing::info!("a new folder that was moved is sent under another id");
        Err(anyhow::Error::new(QueueStateMoved).into())
    }

    /// The service has the folder of the create `op`, in `parent_id`. When that is an own folder and the create names a
    /// share by now, the create was sent before the folder was moved here: it ends where the folder is
    /// (`QueueStateMoved`, due again at once), and the folder is shown there with the next list. Else nothing is written.
    pub(super) fn own_folder_landed(&self, op: &PendingOperation, parent_id: Option<&str>) -> Result<(), EngineError> {
        let is_foreign = op.file_id.as_deref().is_some_and(|id| {
            matches!(beebeeb_core::item_id::item_class(id), Ok(beebeeb_core::item_id::ItemClass::Foreign))
        });
        if is_foreign
            || !matches!(self.db.place_of_new(op.parent_id.as_deref())?, PlaceOfNew::Share(_))
            || self.db.place_of_new(parent_id)? != PlaceOfNew::OwnDrive
        {
            return Ok(());
        }
        self.db.new_folder_landed_in(&op.op_id, parent_id, now_secs())?;
        tracing::info!("a new folder that was moved is online already; it stays where it is there");
        Err(anyhow::Error::new(QueueStateMoved).into())
    }

    /// Writes the key of a new item `item_id` (1 file, 2 folder) into the share `share_id`, wrapped under the shared
    /// folder's key as the member's L7 frame, or sealed as the legacy raw form when the folder is shared without custody.
    /// Repeated calls are fine: the server keeps the first wrap it holds. `Busy`: another sharing change of this folder
    /// runs, retried as every other busy answer. A folder upgraded since its key was kept (`UpgradeRequired` while it was
    /// legacy) is read again once; otherwise UpgradeRequired, NotInFolder and NoInvite hold the item as one whose key is
    /// not here.
    pub(super) async fn write_item_key_in_share(
        &self,
        share_id: &str,
        item_id: &str,
        kind: u8,
        item_key: &beebeeb_core::kdf::FileKey,
    ) -> Result<(), EngineError> {
        let mut share = self.key_of_share(share_id).await?;
        let mut retried = false;
        use base64::Engine as _;
        loop {
            let custody = share.custody;
            let folder_key = beebeeb_core::kdf::FileKey::from_bytes(*share.folder_key);
            let frame = if custody {
                beebeeb_sync::key_resolution::wrap_child_key(&folder_key, &share.root_id, item_id, kind, item_key)?
            } else {
                beebeeb_core::encrypt::encrypt_chunk_raw(&folder_key, item_key.as_bytes())?
            };
            let encrypted = base64::engine::general_purpose::STANDARD.encode(frame);
            match self
                .api
                .add_folder_keys(&share.invite_id, &[(item_id.to_string(), encrypted)], custody)
                .await
            {
                Ok(_) => return Ok(()),
                Err(FolderKeysError::Busy) => return Err(anyhow::Error::new(KeyWriteBusy).into()),
                Err(FolderKeysError::Other(cause)) => return Err(cause.into()),
                Err(FolderKeysError::UpgradeRequired) if !custody && !retried => {
                    // The owner upgraded the folder since its key was kept: read its custody row and build the frame again.
                    self.forget_share_folder_key(share_id);
                    share = self.key_of_share(share_id).await?;
                    retried = true;
                }
                Err(FolderKeysError::UpgradeRequired)
                | Err(FolderKeysError::NotInFolder)
                | Err(FolderKeysError::NoInvite) => return Err(item_key_not_here()),
            }
        }
    }

    /// Writes down the new item `item_id` as an item of the share `parent_id` is in, after it was made or landed: its
    /// row counts as shared before the op leaves the queue, so a delete or rename right after it is declared. Nothing is
    /// written in an own folder, or when the row is not here.
    pub(super) fn mark_new_in_share(&self, item_id: &str, parent_id: Option<&str>) -> Result<(), EngineError> {
        let Some(share) = self.share_around(parent_id)? else {
            return Ok(());
        };
        let Some(mut entry) = self.db.get_file(item_id)? else {
            return Ok(());
        };
        entry.remote_updated_at = now_secs();
        self.db.upsert_shared_file_row(&entry, |c| {
            c.namespace = Namespace::SharedWithMe;
            c.shared_root_id = share.shared_root_id.clone();
            c.share_id = share.share_id.clone();
            c.owner_email = share.owner_email.clone();
            c.permission_bits = share.permission_bits;
            c.last_sync_at = now_secs();
        })?;
        Ok(())
    }

    /// The key of the new folder `op` made in somebody else's folder, written into the share after the folder exists and
    /// before the op leaves the queue. In an own folder nothing is written. A folder queued for a share whose folders
    /// are not here waits as any item whose key is not here.
    pub(super) async fn write_new_folder_key(&self, op: &PendingOperation) -> Result<(), EngineError> {
        let Some(folder_id) = op.file_id.as_deref() else {
            return Ok(());
        };
        let contract = match self.share_around(op.parent_id.as_deref())? {
            Some(contract) => contract,
            None if super::parent_trashed::is_shared(op) => return Err(item_key_not_here()),
            None => return Ok(()),
        };
        let share_id = contract.share_id.as_deref().ok_or_else(item_key_not_here)?;
        let (key, _) = upload_v2::new_item_material_any(&self.db, self.api.master_key(), folder_id)?;
        self.write_item_key_in_share(share_id, folder_id, 2, &key).await
    }
}
