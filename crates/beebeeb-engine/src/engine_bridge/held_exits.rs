//! 0.9.4: the ways out of an edit or a file that this device keeps and does not send (This PC's Sync history ›
//! Problems): its bytes go up as a new file beside it. Nothing is overwritten and nothing of the person's is deleted.
//! 0.9.5: Download again, for a file that is only partly here, gives that part up for the file in Beebeeb.
//!
//! - Keep both, a held edit whose base is not known (`held:<file id>`): the copy first; then those bytes are on record
//!   as older than the account's version (`StateDb::held_edit_kept_beside`), and the stale-copy pass
//!   (`stale_copies.rs`) brings the entry to that version, under its own guards.
//! - Upload as a new file, a left-behind copy of an item or a file of no item (`held:here:<number>`): the copy first;
//!   then the entry is recorded as an original whose copy is kept, and `retry_kept_originals` removes it, and only while
//!   it still holds exactly the copied bytes.
//!
//! The copy is an ordinary file in the sync folder, whole and flushed before it has its name, so the scan sends it like
//! any new file, now or once this device is online. A stop between the copy and the record leaves both: nothing is lost,
//! and a second press makes a second copy.
//!
//! BLOCKS on the disk and the state database. Must not: log a name, a path or an id.

use super::local_classify::entry_state;
use super::*;
use crate::unknown_check::EntryIdentity;

/// What a press did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldSettled {
    /// The bytes are in a new file beside the original.
    Copied,
    /// The part on this device is given up, and the file is downloaded again.
    DownloadsAgain,
    /// It is not what the person saw any more: nothing was done.
    Moved,
    /// No copy could be made (it is open in another program, not wholly on this device, or no folder takes a new
    /// file): nothing changed.
    NotCopied,
}

/// Every byte of `path` is on this device: reading it fetches nothing.
fn whole(path: &Path) -> bool {
    #[cfg(target_os = "windows")]
    {
        crate::windows_cf::placeholders::fully_on_disk(path)
    }
    #[cfg(not(target_os = "windows"))]
    {
        path.is_file()
    }
}

/// `path`, open so that on Windows no program can write to it meanwhile; `None` while one has it open to write, or while
/// a byte of it is not on this device (asked first: the open alone would fetch it).
fn open_unchanging(path: &Path) -> Option<std::fs::File> {
    if !whole(path) {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(windows::Win32::Storage::FileSystem::FILE_SHARE_READ.0);
    }
    options.open(path).ok()
}

impl EngineBridge {
    /// Keep both on the held edit of `file_id`, chosen while its file was at `shown`.
    pub fn keep_held_edit_beside(
        &self,
        sync_root: &Path,
        file_id: &str,
        shown: i64,
        device: &str,
        hhmm: &str,
    ) -> Result<HeldSettled, EngineError> {
        let Some(row) = self.db.get_file(file_id)? else {
            return Ok(HeldSettled::Moved);
        };
        if !self.db.held_edit_can_be_kept_beside(file_id, shown)? {
            return Ok(HeldSettled::Moved);
        }
        let place = try_entry_place(&self.db, sync_root, file_id, &row.path)?;
        if !matches!(crate::name_alias::conflict_below(sync_root, &place), Ok(None))
            || std::fs::symlink_metadata(&place).is_err()
            || !is_items_own(&self.db, &place, file_id)
        {
            return Ok(HeldSettled::Moved);
        }
        let Some(open) = open_unchanging(&place) else {
            return Ok(HeldSettled::NotCopied);
        };
        let (_, in_sync) = entry_state(&place);
        let changed = sync_folder_content(&self.db, file_id, &place, in_sync)?;
        if !matches!(changed, SyncFolderContent::Changed { base: None }) {
            return Ok(HeldSettled::Moved);
        }
        let before = ContentFingerprint::of(&place).map_err(|e| anyhow::anyhow!(e))?;
        let Some((_, hash)) = self.copy_held_beside(sync_root, &place, device, hhmm) else {
            return Ok(HeldSettled::NotCopied);
        };
        // Changed while it was copied (never on Windows, where the open file holds it): the edit there now stays held.
        if ContentFingerprint::of(&place).is_ok_and(|after| after == before) {
            self.db.held_edit_kept_beside(file_id, shown, &hash)?;
        }
        drop(open);
        Ok(HeldSettled::Copied)
    }

    /// An edit of a file received through a file request, whose content is the sender's and is never written: the edited
    /// bytes become a new file beside it, which the scan sends as any new file. The bytes in the place are then on record
    /// as agreed, so the same edit makes no second copy. `false`: no copy could be made now (open in a program); asked
    /// again next pass.
    pub(crate) fn keep_request_edit_beside(
        &self,
        sync_root: &Path,
        file_id: &str,
        place: &Path,
        base: i64,
    ) -> Result<bool, EngineError> {
        if !matches!(crate::name_alias::conflict_below(sync_root, place), Ok(None))
            || !is_items_own(&self.db, place, file_id)
        {
            return Ok(false);
        }
        // The scan and the close of the file can both ask: one at a time, and the second finds the bytes on record.
        static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(open) = open_unchanging(place) else {
            return Ok(false);
        };
        let (_, in_sync) = entry_state(place);
        // Unknown content goes on: the look before this found the version it stands on.
        if !matches!(
            sync_folder_content(&self.db, file_id, place, in_sync)?,
            SyncFolderContent::Changed { .. } | SyncFolderContent::Unknown
        ) {
            return Ok(false);
        }
        let before = ContentFingerprint::of(place).map_err(|e| anyhow::anyhow!(e))?;
        let bytes = sha256_file_hex(place)?;
        if self.request_edit_has_its_copy(sync_root, file_id, &bytes)? {
            if ContentFingerprint::of(place).is_ok_and(|after| after == before) {
                self.db.record_local_baseline(file_id, base, &bytes)?;
            }
            return Ok(true);
        }
        let hhmm = chrono::Local::now().format("%H.%M").to_string();
        let device = device_in_name();
        let Some((_, hash)) = self.copy_held_beside(sync_root, place, &device, &hhmm) else {
            return Ok(false);
        };
        // Changed while it was copied (never on Windows, where the open file holds it): the next pass looks again.
        if ContentFingerprint::of(place).is_ok_and(|after| after == before) {
            self.db.record_local_baseline(file_id, base, &hash)?;
        }
        drop(open);
        Ok(true)
    }

    /// Whether the edit `bytes` of the received file `file_id` is in an "(edited)" copy beside it already, as the upload
    /// queue makes one (`replan_request_edit_as_new_item`). The names are tried in its order, up to the first free one.
    fn request_edit_has_its_copy(&self, sync_root: &Path, file_id: &str, bytes: &str) -> Result<bool, EngineError> {
        let Some(row) = self.db.get_file(file_id)? else {
            return Ok(false);
        };
        let leaf = row.path.rsplit('/').next().unwrap_or(&row.path);
        for n in 1..100 {
            let rel = super::upload::sibling_path(&row.path, &super::upload::edited_sibling_name(leaf, n));
            let copy = local_file_path_under_sync_root(sync_root, &self.db.disk_path_at(&rel)?)?;
            match std::fs::symlink_metadata(&copy) {
                Ok(meta) if meta.is_file() && self.is_a_copy_of(&rel, &copy, bytes) => return Ok(true),
                Ok(_) => {}
                Err(_) if self.db.get_file_by_path(&rel)?.is_none() => return Ok(false),
                Err(_) => {}
            }
        }
        Ok(false)
    }

    /// Download again, on the partly downloaded file `file_id` (`state_db::DOWNLOAD_AGAIN`; Windows). Its other bytes were
    /// never here, so it can be neither sent nor copied, and no byte of it reads as changed.
    pub fn download_held_again(&self, sync_root: &Path, file_id: &str) -> Result<HeldSettled, EngineError> {
        #[cfg(target_os = "windows")]
        if let Some(row) = self.db.get_file(file_id)? {
            let place = try_entry_place(&self.db, sync_root, file_id, &row.path)?;
            if matches!(crate::name_alias::conflict_below(sync_root, &place), Ok(None))
                && crate::windows_cf::fill_guard::ask_for_it_again(&self.db, &place, file_id)?
            {
                crate::windows_cf::stale_ranges::empty_and_fetch(sync_root, file_id);
                return Ok(HeldSettled::DownloadsAgain);
            }
        }
        let _ = (sync_root, file_id);
        Ok(HeldSettled::Moved)
    }

    /// Upload as a new file, on the file listed as `seq` (`not_sent_here.rs`).
    pub fn upload_not_sent_as_new(
        &self,
        sync_root: &Path,
        seq: u64,
        device: &str,
        hhmm: &str,
    ) -> Result<HeldSettled, EngineError> {
        let Some(place) = not_sent_here::listed_place(seq) else {
            return Ok(HeldSettled::Moved);
        };
        if !matches!(crate::name_alias::conflict_below(sync_root, &place), Ok(None)) {
            return Ok(HeldSettled::Moved);
        }
        // The one judge of what a file is looks again, and lists it again only while it is still not sent for this. One
        // whose copy was made already is not on the list any more.
        let _ = self.classify_local_path_verdict(sync_root, &place);
        if !matches!(
            not_sent_here::listed_why(&place),
            Some(NotSentHere::LeftBehind | NotSentHere::NoItem | NotSentHere::UnfinishedName)
        ) {
            return Ok(HeldSettled::Moved);
        }
        let Some(open) = open_unchanging(&place) else {
            return Ok(HeldSettled::NotCopied);
        };
        let (EntryIdentity::Names(named), _) = entry_state(&place) else {
            return Ok(HeldSettled::Moved);
        };
        let item = item_id_of(&self.db, &named)?;
        let Some((copy, hash)) = self.copy_held_beside(sync_root, &place, device, hhmm) else {
            return Ok(HeldSettled::NotCopied);
        };
        // It is not listed or sent again; its removal waits for a tick and is tried until it is free.
        record_kept_copy(
            &self.db,
            sync_root,
            &item,
            &place,
            Some(&copy),
            &hash,
            OriginalRemoval::InPlace,
            KeptReason::Copy,
            None,
        );
        not_sent_here::looked_at(&place, "", None, now_secs());
        drop(open);
        Ok(HeldSettled::Copied)
    }

    /// Copy `place` under a free name in its folder (or the nearest one above it that takes a new file), named as every
    /// other copy that is kept beside an original. In a share's folder that is not certain to be its item's, the copy goes to
    /// the top of the sync folder instead, as that of a deleted one does (`deleted_copy_dir`). The copy and the SHA-256 of its bytes; `None`: there is none.
    pub(super) fn copy_held_beside(&self, sync_root: &Path, place: &Path, device: &str, hhmm: &str) -> Option<(PathBuf, String)> {
        let mut dir = kept_copy_dir(&self.db, sync_root, place, &removed_folder_paths(&self.db, sync_root));
        if !share_places::takes_a_copy_of(&self.db, sync_root, &dir, place).ok()? {
            dir = sync_root.to_path_buf();
        }
        let parent = match folder_at(&self.db, sync_root, &dir) {
            ParentFolder::Root => None,
            ParentFolder::Live(folder) => Some(folder),
            ParentFolder::Unknown | ParentFolder::Trashed => return None,
        };
        let leaf = place.file_name()?.to_str()?;
        // Nothing of ours goes into the Backups folder.
        let rel = relative_db_path(sync_root, &dir.join(leaf))?;
        if crate::backup_protect::protected_destination(&self.db, &rel).is_some() {
            return None;
        }
        let mut taken = self.db.child_names_lowercase(parent.as_deref()).ok()?;
        let (temp, hash) = copy_to_temp(place, &dir, "copy").ok()?;
        for _ in 0..99 {
            let name = keep_both_name(leaf, device, hhmm, &taken);
            let copy = dir.join(&name);
            match move_no_replace(&temp, &copy) {
                Ok(()) => return Some((copy, hash)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    taken.insert(name.to_lowercase());
                }
                Err(_) => break,
            }
        }
        let _ = std::fs::remove_file(&temp);
        None
    }
}

/// This computer's name in the name of a copy; a name that no file may have, or none, is "this PC".
pub(super) fn device_in_name() -> String {
    crate::runner::device_name()
        .map(|name| name.trim().to_string())
        .filter(|name| {
            !name.is_empty() && !name.contains(|c: char| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        })
        .unwrap_or_else(|| device_word!().to_string())
}
