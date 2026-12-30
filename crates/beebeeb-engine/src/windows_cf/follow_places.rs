//! 0.9.4, the Windows half of `crate::follow_places`: what is at a place in the sync folder, and the one rename through
//! the handle that was checked. No entry is opened for its data, so nothing is fetched, and nothing is replaced.

#![cfg(target_os = "windows")]

use crate::follow_places::{Disk, Renamed, Seen};
use crate::runner::Freed;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_WRITE_THROUGH,
    FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileRenameInfo,
    SetFileInformationByHandle,
};

/// The entries of items renamed or moved elsewhere go to their rows' places: the lines that are due, at most a bounded
/// number. Returns the places that were left and filled: rows there may need an entry now. Under the tick's pull lock, off
/// the async workers; the placeholder passes wait (`placed_memo`), so no entry is made for an item halfway.
pub fn follow_moved_places(sync_root: &Path) -> Freed {
    super::bridge().map_or(Freed::Nothing, |bridge| follow_for(&bridge, sync_root))
}

/// [`follow_moved_places`] for `bridge`.
pub(super) fn follow_for(bridge: &crate::engine_bridge::EngineBridge, sync_root: &Path) -> Freed {
    let _no_placeholder_pass = super::placed_memo();
    let disk = SyncFolder {
        root: sync_root,
        renames_waiting: bridge.renames_waiting(),
        db: bridge.db(),
        backups: crate::backup_protect::BackupsTree::read(bridge.db()),
    };
    // The sync folder is not there (a drive that is not connected): nothing in it is concluded to be gone.
    if !sync_root.is_dir() {
        return Freed::Nothing;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64);
    match crate::follow_places::follow(bridge.db(), &disk, now, &|| bridge.is_stopping()) {
        Ok(done) => {
            tracing::debug!(
                moved = done.moved,
                ended = done.ended,
                waiting = done.waiting,
                "items renamed elsewhere: pass done"
            );
            if done.unsure {
                return Freed::Unknown;
            }
            Freed::at(done.left.iter().chain(&done.filled).map(|rel| disk.path(rel)))
        }
        Err(error) => {
            tracing::warn!(%error, "items renamed elsewhere: the pass did not complete; next tick retries");
            // Some entries may have been moved before it stopped.
            Freed::Unknown
        }
    }
}

struct SyncFolder<'a> {
    root: &'a Path,
    /// Items with an entry that was renamed here and cannot be sent yet: that entry is somewhere else, not gone.
    renames_waiting: crate::follow_places::RenamesWaiting<'a>,
    db: &'a crate::state_db::StateDb,
    backups: crate::backup_protect::BackupsTree,
}

impl SyncFolder<'_> {
    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR))
    }

    /// The entry at `path` itself (never what it points at, never a recall), sharing every access. Write-through: a rename
    /// through it is on the disk when it returns, so the line that is removed after it never outlives it in a power cut
    /// (the old name would then be read as the person's, and sent).
    fn open(path: &Path, access: u32) -> std::io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .access_mode(access)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_WRITE_THROUGH.0)
            .open(path)
    }

    /// What `file`, opened at `path`, is. A plain folder or file counts only under its own name (an 8.3 short name
    /// reaches a different one); a placeholder says itself which item it is.
    fn what_is(&self, file: &std::fs::File, path: &Path) -> Seen {
        match super::placeholders::read_standard_info(HANDLE(file.as_raw_handle())) {
            Ok(Some((identity, _))) => match String::from_utf8(identity) {
                Ok(id) if !id.is_empty() => Seen::Names(id),
                _ => Seen::Other,
            },
            Ok(None) => {
                let Ok(meta) = file.metadata() else {
                    return Seen::Unreadable;
                };
                if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                    return Seen::Other;
                }
                match crate::name_alias::conflict_below(self.root, path) {
                    Ok(None) if meta.is_dir() => Seen::PlainFolder,
                    Ok(None) => Seen::PlainFile,
                    Ok(Some(_)) => Seen::Other,
                    Err(_) => Seen::Unreadable,
                }
            }
            Err(_) => Seen::Unreadable,
        }
    }

    /// A file that came into, or left, the Backups tree takes or loses its read-only attribute (LD-0113). A rename
    /// leaves it as it was. What a folder brings into the tree gets it at the next start (`reconcile_backups_tree_soon`).
    fn keep_read_only(&self, from: &str, to: &str, target: &Path) {
        let inside = self.backups.below_root(to).is_some();
        if inside == self.backups.below_root(from).is_some() {
            return;
        }
        if target.is_dir() {
            if !inside {
                // By the rows, whose place this is now.
                crate::backup_protect::apply_tree_read_only(self.db, self.root, to, false);
            }
        } else if let Err(error) = super::read_only::set_read_only(target, inside) {
            tracing::debug!(%error, "backup protection: a file's read-only state could not be changed");
        }
    }
}

impl Disk for SyncFolder<'_> {
    fn seen(&self, rel: &str) -> Seen {
        let path = self.path(rel);
        match Self::open(&path, FILE_READ_ATTRIBUTES.0) {
            Ok(file) => self.what_is(&file, &path),
            // The file, or a folder on its path, is not there.
            Err(error) if matches!(error.raw_os_error(), Some(2 | 3)) => Seen::Nothing,
            Err(_) => Seen::Unreadable,
        }
    }

    fn let_go(&self, row: &crate::state_db::FileEntry) -> bool {
        // The entry, a folder it is in, or one that was in this folder waits at another place for its rename to be sent.
        if self.renames_waiting.holds(&row.file_id) {
            return false;
        }
        if row.is_dir() {
            crate::backup_protect::mark_missing_cloud_only(self.db, self.root, &row.path);
        }
        // The drive went away under this pass: nothing on it is concluded to be gone.
        self.root.is_dir()
    }

    fn spelled(&self, rel: &str) -> bool {
        let (folder, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        super::placeholders::entry_name_at(&self.path(folder), name).is_some_and(|listed| listed == *name)
    }

    fn rename(&self, from: &str, to: &str, is_it: &dyn Fn(&Seen) -> bool) -> Renamed {
        let (source, target) = (self.path(from), self.path(to));
        // A name that reaches another entry (an 8.3 short name) is not free.
        match crate::name_alias::conflict_below(self.root, &target) {
            Ok(None) => {}
            Ok(Some(_)) => return Renamed::Taken,
            Err(_) => return Renamed::InUse,
        }
        if let Some(folder) = target.parent().filter(|folder| !folder.is_dir()) {
            // No row stands for the app's own folder for what others shared, so nothing else makes it for an entry that
            // goes back into it.
            if !crate::shared_container::is_directly_in(to) || crate::config::ensure_directory(folder).is_err() {
                return Renamed::NoFolder;
            }
        }
        let file = match Self::open(&source, DELETE.0 | FILE_READ_ATTRIBUTES.0) {
            Ok(file) => file,
            Err(error) if matches!(error.raw_os_error(), Some(2 | 3)) => return Renamed::Gone,
            Err(_) => return Renamed::InUse,
        };
        let identity = match self.what_is(&file, &source) {
            Seen::Unreadable => return Renamed::InUse,
            found if !is_it(&found) => return Renamed::Gone,
            Seen::Names(identity) => Some(identity),
            _ => None,
        };
        // Whether what is on this PC may be marked as the account's afterwards: nothing is, or it was marked so already. Any
        // other bytes can hold a change that was not sent yet, and the mark is what would end the only sign of it.
        let on_disk = |file: &std::fs::File| match super::placeholders::read_standard_info(HANDLE(file.as_raw_handle())) {
            Ok(Some((_, bytes))) => Some(bytes),
            _ => None,
        };
        let held = on_disk(&file)
            .filter(|bytes| *bytes == 0 || super::placeholders::placeholder_in_sync(&source) == Some(true));
        if let Err(error) = rename_handle(&file, &target) {
            // The Win32 code in the HRESULT: file or path not found; already there; a name the file system refuses
            // (its characters, its length, no such folder); anything else is someone holding it, or no access for now.
            return match error.code().0 as u32 & 0xffff {
                2 | 3 => Renamed::NoFolder,
                80 | 183 => Renamed::Taken,
                123 | 161 | 206 | 267 => Renamed::Refused,
                _ => Renamed::InUse,
            };
        }
        // Nor when a program wrote into it meanwhile.
        let may_be_marked = held.is_some() && on_disk(&file) == held;
        drop(file);
        self.keep_read_only(from, to, &target);
        // An online-only item that was moved stays online-only, and Explorer shows it in sync once the move is done:
        // unless something of it still waits to be sent, or a part of it on this PC may be changed.
        if may_be_marked
            && let Some(identity) = identity
            && let Ok(file_id) = crate::engine_bridge::item_id_of(self.db, &identity)
            && crate::follow_places::mark_in_sync_after_move(self.db, &file_id, &self.renames_waiting)
        {
            // Without a mark it only shows as waiting; the next change of it here sets it.
            if let Err(error) = super::placeholders::mark_in_sync_without_data_access(&target) {
                tracing::debug!(%error, "a moved file could not be marked in sync");
            }
        }
        Renamed::Done
    }
}

/// Rename what `file` is (opened with `DELETE`) to the absolute path `target`. Fails when something is there already.
fn rename_handle(file: &std::fs::File, target: &Path) -> windows::core::Result<()> {
    let mut wide: Vec<u16> = target.as_os_str().encode_wide().collect();
    // A long path needs the verbatim form, as the standard library gives it to an open. The sync folder is on a drive
    // letter, its names were checked, and `\` is its only separator.
    let on_a_drive = wide.get(1) == Some(&u16::from(b':'));
    if on_a_drive && wide.len() >= 240 {
        wide.splice(0..0, r"\\?\".encode_utf16());
    }
    let name_bytes = wide.len() * 2;
    let name_at = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    // Room for the closing zero, which the length leaves out.
    let size = (name_at + name_bytes + 2).max(std::mem::size_of::<FILE_RENAME_INFO>());
    let mut buffer = vec![0u64; size.div_ceil(8)];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: the buffer is zeroed (`ReplaceIfExists` false, no root folder), 8-byte aligned as the struct is, and holds
    // the struct with the whole name behind it; `file` is open for the call, which only reads the buffer.
    unsafe {
        (*info).FileNameLength = name_bytes as u32;
        std::ptr::copy_nonoverlapping(wide.as_ptr(), info.cast::<u8>().add(name_at).cast::<u16>(), wide.len());
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileRenameInfo,
            info.cast(),
            size as u32,
        )
    }
}
