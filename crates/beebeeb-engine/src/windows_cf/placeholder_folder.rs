//! 0.9.4: a folder made on this PC becomes a Cloud Files placeholder once the account has it, so Windows reports its
//! rename, move and delete as it does for a folder that came from the server. Which folder, and when, is decided in
//! `watcher/local_folders.rs`; here are the two questions put to Windows.

#![cfg(target_os = "windows")]

use super::*;
use crate::unknown_check::EntryIdentity;

const SHARE_ALL: u32 = 0x7;

/// Open the folder at `path` itself (never what a link points to), sharing every access.
fn open_folder(path: &std::path::Path, access: u32) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT};
    std::fs::OpenOptions::new()
        .access_mode(access)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)
}

/// The file id of the folder behind `folder` and what it is; `None` for a file or a link.
fn read_folder(folder: &std::fs::File) -> Option<(u64, EntryIdentity)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    let handle = HANDLE(folder.as_raw_handle());
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `handle` is open for the call and `info` is the struct it fills.
    unsafe { GetFileInformationByHandle(handle, &mut info) }.ok()?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
        return None;
    }
    let identity = match read_identity(handle) {
        // Another kind of reparse point (a junction): not a folder of ours.
        Ok(None) if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 => return None,
        Ok(None) => EntryIdentity::NotPlaceholder,
        Ok(Some(id)) => match String::from_utf8(id) {
            Ok(id) if !id.is_empty() => EntryIdentity::Names(id),
            _ => EntryIdentity::Nameless,
        },
        Err(_) => EntryIdentity::Unreadable,
    };
    let id = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Some((id, identity))
}

/// The file id of the folder at `path` (the one its parent's listing and the change journal give) and what it is, from
/// one attribute-only open. `None`: gone, not a folder, or it could not be opened.
pub fn folder_at(path: &std::path::Path) -> Option<(u64, EntryIdentity)> {
    use windows::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
    read_folder(&open_folder(path, FILE_READ_ATTRIBUTES.0).ok()?)
}

/// Make the plain folder at `path` a placeholder of the item `file_id`: in sync, and without on-demand population (the
/// flag that asks for it is not given), as `create_placeholder` mints one. `false`: what is at `path` now is not the
/// plain folder `folder`, and nothing was changed. What is in the folder is not touched.
pub fn convert_folder(path: &std::path::Path, folder: u64, file_id: &str) -> anyhow::Result<bool> {
    crate::windows_cf::refuse_alias(path)?;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, FILE_WRITE_DATA, SYNCHRONIZE, WRITE_DAC};
    let base = FILE_READ_ATTRIBUTES.0 | SYNCHRONIZE.0;
    // Cloud Files takes either right; the first is refused on a folder another account of this PC made.
    let open = match open_folder(path, base | WRITE_DAC.0) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => open_folder(path, base | FILE_WRITE_DATA.0),
        open => open,
    }?;
    if read_folder(&open) != Some((folder, EntryIdentity::NotPlaceholder)) {
        return Ok(false);
    }
    stamp_identity(HANDLE(open.as_raw_handle()), false, file_id, true)?;
    Ok(true)
}
