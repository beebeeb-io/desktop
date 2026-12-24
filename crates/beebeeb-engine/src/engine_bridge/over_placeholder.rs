//! W4: a plain file put over a file of this PC that is online only. Windows then has no placeholder at the path, and the
//! row still says `cloud_only` until the next tick reads it as `local`; either way nothing was ever agreed for it, so
//! it was held for good. Where the version it was put over is known, it is an edit of the item, sent on that version.

use super::*;
use crate::unknown_check::{EntryIdentity, entry_identity_at};

impl EngineBridge {
    /// The file at `path` is a plain one, over `row` which is online only: judged as an edit of a synced file is. The
    /// attributes come first: every online-only file of a full walk is asked, and a placeholder's end it there.
    pub(super) fn is_plain_over_online_only(&self, path: &Path, row: &FileEntry) -> bool {
        #[cfg(target_os = "windows")]
        if row.status != FileStatus::CloudOnly || !crate::windows_cf::placeholders::fully_on_disk(path) {
            return false;
        }
        // No other system has placeholders here: only a row that names one's version is looked at.
        row.status == FileStatus::CloudOnly
            && entry_identity_at(path) == EntryIdentity::NotPlaceholder
            && (cfg!(target_os = "windows") || matches!(self.db.base_under_plain_file(&row.file_id), Ok(Some(_))))
    }

    /// The version a plain file at `row`'s place is a change of, where no byte of the server's was ever on this PC
    /// ([`crate::state_db::StateDb::base_under_plain_file`]). `None`: held, as before. While a rebuilt `state.db` still
    /// owes its check of the files on disk ([`Self::check_after_rebuild`]) no file is taken for one.
    pub(super) fn base_of_plain_file(&self, path: &Path, row: &FileEntry) -> Option<i64> {
        let base = self.db.base_under_plain_file(&row.file_id).ok().flatten()?;
        if entry_identity_at(path) != EntryIdentity::NotPlaceholder {
            return None;
        }
        let state_dir = crate::state_paths::beebeeb_state_dir_for(self.identity).ok()?;
        matches!(crate::local_state::RebuiltCheck::read(&state_dir), Ok(None)).then_some(base)
    }

    /// [`Self::base_of_plain_file`] knows the version and only the rebuilt list's check is in the way: asked again, as the
    /// end of that check names no path.
    pub(super) fn waits_for_the_rebuilt_check(&self, path: &Path, row: &FileEntry) -> bool {
        matches!(self.db.base_under_plain_file(&row.file_id), Ok(Some(_)))
            && entry_identity_at(path) == EntryIdentity::NotPlaceholder
    }

    /// The placeholder of `row` was deleted, and a plain file is at its place already: whether that file goes up as an
    /// edit of the item (its base is known). Else the delete is a delete, and the file a new one once that is sent.
    /// Decided without reading the file: a program may still be writing it.
    pub(crate) fn is_replaced_by_plain_file(&self, path: &Path, row: &FileEntry) -> bool {
        let plain = !row.is_dir()
            && std::fs::symlink_metadata(path).is_ok_and(|entry| entry.is_file())
            && entry_identity_at(path) == EntryIdentity::NotPlaceholder;
        if !plain {
            return false;
        }
        let agreed = row.status == FileStatus::Local
            && self
                .db
                .get_file_contract_state(&row.file_id)
                .ok()
                .flatten()
                .is_some_and(|contract| contract.local_hash.is_some() && contract.local_base_version > 0);
        agreed
            || (matches!(row.status, FileStatus::Local | FileStatus::CloudOnly | FileStatus::Error)
                && self.base_of_plain_file(path, row).is_some())
    }
}
