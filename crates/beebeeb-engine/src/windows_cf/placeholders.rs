//! Placeholder creation — drops 0-byte cloud-only stubs into the sync
//! root so files appear in Explorer before any bytes have been
//! downloaded.
//!
//! Spec: `docs/superpowers/plans/2026-05-07-desktop-sync-client.md`
//! Phase 2 Task 6.
//!
//! ## When this is called
//!
//! `engine_bridge::sync_tick` walks the server's file list each tick.
//! For each remote file the local DB has marked `CloudOnly`, the bridge
//! calls [`create_placeholder`] with the parent directory and the
//! file's plaintext name. Subsequent ticks are no-ops because Windows
//! returns ERROR_ALREADY_EXISTS, which we map to `Ok(())`.
//!
//! ## File identity
//!
//! The `FileIdentity` blob is the file's UUID stored as UTF-8 bytes.
//! On the way back in (when Windows fires the fetch callback), we
//! decode the same bytes back into a UUID string and pass it to
//! `EngineBridge::hydrate_file`.
//!
//! ## What gets stored on disk
//!
//! - A reparse point at `<parent>/<name>` — looks like a normal file in
//!   Explorer, has the right size + modified-at metadata, but contains
//!   no real bytes until the first hydration.
//! - The reparse point carries our `FileIdentity` blob, which Windows
//!   passes back to our fetch callback verbatim.

#![cfg(target_os = "windows")]

use windows::Win32::Storage::CloudFilters::*;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_PINNED, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_UNPINNED, FILE_BASIC_INFO,
    GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
};
use windows::core::PCWSTR;

// The single-placeholder create (LD-0113: read-only under Backups), in its own file under the size ratchet.
#[path = "placeholder_create.rs"]
mod create;
pub(super) use create::{MintSpec, mint, mint_batch};
pub use create::{create_placeholder, create_placeholder_with, entry_name_at};

/// Remove the on-disk Cloud Files placeholder at `path` as part of reconciling a
/// REMOTE deletion (a file/folder trashed or hard-deleted on another client) back
/// into this client — task 0806. This is the missing half of remote-deletion
/// reconciliation: both reconcile paths (`apply_sync_op` for `file_trash`/
/// `file_delete` ops and `apply_snapshot`/`prune_absent` for snapshot-absence)
/// previously deleted only the `state.db` row, leaving the placeholder visible in
/// Explorer forever (the "ghost file" the founder reported).
///
/// ## NOT the local-delete path (0802)
///
/// This is REMOTE→local. The LOCAL→server delete (task 0802) is the opposite
/// direction: the user deletes the on-disk placeholder in Explorer, the watcher's
/// `handle_delete` queues a server `TrashFile` op, and the row is marked
/// `Trashing` (the placeholder is ALREADY gone — the user removed it). Callers on
/// this path MUST skip a `Trashing` row so we never double-handle a local delete.
///
/// ## Why remove FIRST, and only revert on a remove failure
///
/// A placeholder is a reparse point under Cloud Files control. The naive order
/// — `CfRevertPlaceholder` (strip the reparse identity → plain file) THEN
/// `std::fs::remove_*` — opens a resurrection window (task 0806 review,
/// high-severity): between the revert and the remove, the entry is a PLAIN file
/// with real (hydrated) content and NO `state.db` row. The independent scan
/// loop (`watcher::scan_loop`, every `SCAN_INTERVAL`, no shared lock with the
/// sync tick) would classify it as genuinely-new — filter-2
/// (`is_cloud_placeholder`) is FALSE now that the reparse bit is gone, filter-3
/// (`get_file_by_path`) is None because the caller already deleted the row — and
/// re-upload it to the server, resurrecting a file the user deleted on another
/// device. Worse, if the `remove_*` then FAILS (the file is open/locked, common
/// on Windows under AV or an editor), the reverted plain orphan persists and the
/// very next scan re-uploads it deterministically — a permanent re-upload trap.
///
/// So we `remove_*` FIRST. A placeholder removes cleanly as a plain filesystem
/// delete (the reparse point is unlinked); on success the entry is simply gone —
/// no window where a plain, row-less file exists on disk. We deliberately do NOT
/// `CfRevertPlaceholder` on the success path: there is nothing left to revert.
///
/// On a `remove_*` failure we DO NOT revert either — reverting would strip the
/// reparse bit and create exactly the row-less plain orphan the scan re-uploads.
/// Instead we leave the entry AS A PLACEHOLDER (its reparse bit intact) and
/// return `Err`. Filter-2 (`is_cloud_placeholder`) keeps excluding it from
/// upload for as long as it sits there, so a transient lock can never resurrect
/// the file — the worst case is a still-visible placeholder the user (or a later
/// reconcile) evicts, never an unwanted re-upload.
///
/// ## Directories: children-first
///
/// For a directory we `remove_dir_all`, which recursively deletes children then
/// the directory. The server has NO recursive trash (task 0807), so a trashed
/// FOLDER leaves its children present in the snapshot; the *DB-side* orphan prune
/// (`prune_absent` / `apply_sync_op`) removes the descendant rows, and the
/// descendant placeholders inside this directory are swept here in one
/// `remove_dir_all`. (The DB layer still removes each descendant ROW so its
/// status/cursor bookkeeping is correct; the on-disk subtree is gone in one call.)
///
/// ## Tolerated outcomes (the end state already holds)
///
/// - `NotFound` — the entry is already gone (a prior tick removed it, or the
///   user beat us to it). Desired end state → `Ok(())`.
///
/// ## Failure leaves a managed placeholder, never a plain orphan
///
/// On any other `remove_*` error the entry remains a Cloud Files placeholder
/// (reparse bit intact). We return `Err` WITHOUT reverting, so filter-2 keeps it
/// excluded from upload and a transient lock cannot resurrect the file.
///
/// ## Zero-knowledge
///
/// NEVER logs `path` (it can carry decrypted folder/file names) — not even at
/// debug. Callers pass a `file_id` to log instead.
pub fn delete_placeholder(path: &std::path::Path, is_dir: bool) -> anyhow::Result<()> {
    // Remove the on-disk entry FIRST. A placeholder is a reparse point and
    // removes as an ordinary filesystem delete (children-first `remove_dir_all`
    // for a directory, a plain unlink for a file) — there is no need to
    // `CfRevertPlaceholder` it beforehand, and doing so would open a resurrection
    // window (see the doc comment: a reverted-but-not-yet-removed plain file with
    // no DB row is re-uploaded by the scan loop). A "not found" is the desired end
    // state (already removed), so map it to Ok.
    //
    // On any other error we return `Err` and DELIBERATELY leave the entry as a
    // placeholder: its reparse bit is still set, so filter-2 (`is_cloud_placeholder`)
    // keeps excluding it from upload. We never revert here — a revert would strip
    // the reparse bit and produce a row-less plain orphan the scan would resurrect.
    let removed = if is_dir {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    match removed {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(anyhow::anyhow!("remove placeholder (is_dir={is_dir}): {e}")),
    }

    // Zero-knowledge: never log the path (it carries decrypted names). The caller
    // logs the file_id.
    tracing::debug!(is_dir, "removed cloud placeholder (remote-deletion reconcile)");
    Ok(())
}

/// Convert a freshly-uploaded **plain local file** at `path` into an
/// in-sync Cloud Files placeholder, so Explorer shows it with the synced
/// (green check) overlay rather than as an ordinary always-local file.
///
/// Called by the upload watcher path right after a NEW
/// user-created file under the sync root has been encrypted + uploaded and
/// the server has assigned it a `file_id`. The point is two-fold:
///
/// 1. **Identity** — stamp the same `FileIdentity` blob (UTF-8 `file_id`)
///    the placeholder seeder uses, so a later `free_up_space` /
///    on-demand-hydrate round-trips through the same fetch callback. Without
///    this the file would be a local-only file with no CF identity and could
///    never be dehydrated or re-hydrated.
///
/// 2. **In-sync state** — `CF_CONVERT_FLAG_MARK_IN_SYNC` marks the new
///    placeholder as reflecting the latest server state, so Windows does NOT
///    immediately treat it as locally-modified-relative-to-cloud (which would
///    kick off a spurious re-upload — the very feedback loop we are avoiding).
///    We do NOT pass `CF_CONVERT_FLAG_DEHYDRATE`: the user just created this
///    file locally, so the happy path keeps the bytes on disk and merely
///    re-labels them as an in-sync placeholder. Dehydration (reclaiming the
///    bytes) is the separate `free_up_space` / smart-cache path.
///
/// Existing placeholders require CfUpdatePlaceholder: conversion is a no-op
/// for a placeholder and cannot replace its pre-upload temporary identity.
///
/// Tests only now. An upload's finalization goes through [`finalize_wholly_local`] (F7) or
/// [`restamp_cloud_only`] (F5), which judge the bytes before the in-sync mark; this marks without judging, as test
/// setup. Through [`open_exclusive_without_write_data`], so a read-only file converts too. Open it only on a file
/// wholly on disk: on a cloud-only placeholder that open fetches it.
#[cfg(any(test, feature = "test-support"))]
pub fn convert_to_in_sync_placeholder(path: &std::path::Path, file_id: &str) -> anyhow::Result<()> {
    super::refuse_alias(path)?;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    let file = open_exclusive_without_write_data(path)?;
    let handle = HANDLE(file.as_raw_handle());
    let existing = read_identity(handle)?;
    stamp_identity(handle, existing.is_some(), file_id, true)
}

/// Tasks 2270 / 2280 (spec §3): the handle finalization, the stamp pass and the promote pass open a user's file
/// with. It has no write-data access, so a read-only file opens: `FILE_ATTRIBUTE_READONLY` refuses only opens that
/// write data, append or delete (0.8.19 opened these files for writing and failed on every tick with access
/// denied: probe A2, task 2270). It carries `WRITE_DAC` because `CfConvertToPlaceholder`, `CfUpdatePlaceholder`
/// and `CfSetInSyncState` require write-data or `WRITE_DAC` access (precedent:
/// `mark_not_in_sync_without_data_access`); nothing sets a security descriptor through it (lead note, 2026-10-29:
/// the finalization tests assert the DACL is unchanged). Exclusive (share 0): while it is open no other handle can
/// be opened, so no write lands between a hash and a stamp.
///
/// It has read-data access: open it ONLY on a plain file or a placeholder wholly on disk. On a cloud-only
/// placeholder the open alone asks the provider for the file (probe K0: one fetch for an open with no read).
pub fn open_exclusive_without_write_data(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_READ_DATA, SYNCHRONIZE, WRITE_DAC,
    };
    std::fs::OpenOptions::new()
        .access_mode(FILE_READ_DATA.0 | FILE_READ_ATTRIBUTES.0 | WRITE_DAC.0 | SYNCHRONIZE.0)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
}

/// Tasks 2270 / 2280 (spec §3): [`open_exclusive_without_write_data`] without read-data access either, for a
/// cloud-only placeholder: its open fetches nothing (probe K0), and `CfUpdatePlaceholder` accepts it (probe K1).
pub(super) fn open_exclusive_without_data(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, SYNCHRONIZE, WRITE_DAC,
    };
    std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0 | WRITE_DAC.0 | SYNCHRONIZE.0)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
}

// Task 2284 (tests only): run once, right before the data open of `finalize_wholly_local`, `stamp_if_agreed` or
// `promote_fetched_content`, so a native test can dehydrate the file between the state check and that open.
#[cfg(any(test, feature = "test-support"))]
type BeforeDataOpenHook = Box<dyn FnMut(&std::path::Path)>;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static BEFORE_DATA_OPEN: std::cell::RefCell<Option<BeforeDataOpenHook>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
fn before_data_open(path: &std::path::Path) {
    BEFORE_DATA_OPEN.with(|hook| {
        if let Some(mut fire) = hook.borrow_mut().take() {
            fire(path);
        }
    });
}

#[cfg(not(any(test, feature = "test-support")))]
#[inline]
fn before_data_open(_: &std::path::Path) {}

/// The placeholder identity read through `handle`: `None` for a file that is not a placeholder.
fn read_identity(handle: windows::Win32::Foundation::HANDLE) -> anyhow::Result<Option<Vec<u8>>> {
    Ok(read_standard_info(handle)?.map(|(identity, _)| identity))
}

/// The identity and the on-disk byte count (on disk + modified) read through `handle`, or `None` for a file that is
/// not a placeholder.
pub(super) fn read_standard_info(handle: windows::Win32::Foundation::HANDLE) -> anyhow::Result<Option<(Vec<u8>, i64)>> {
    use windows::Win32::Foundation::ERROR_NOT_A_CLOUD_FILE;
    let mut buffer = vec![0u64; 1024];
    // SAFETY: `handle` is open for the call (the caller's `File` outlives it); the buffer is 8-byte aligned and its
    // length is passed, so the call writes only inside it.
    let read = unsafe {
        CfGetPlaceholderInfo(
            handle,
            CF_PLACEHOLDER_INFO_STANDARD,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            None,
        )
    };
    match read {
        Ok(()) => {}
        Err(e) if e.code() == windows::core::HRESULT::from_win32(ERROR_NOT_A_CLOUD_FILE.0) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    // SAFETY: a successful CF_PLACEHOLDER_INFO_STANDARD call wrote that struct at the start, and its identity (at
    // most 4 KiB, inside the buffer) right after it.
    let info = unsafe { &*buffer.as_ptr().cast::<CF_PLACEHOLDER_STANDARD_INFO>() };
    let identity = unsafe { std::slice::from_raw_parts(info.FileIdentity.as_ptr(), info.FileIdentityLength as usize) };
    Ok(Some((
        identity.to_vec(),
        info.OnDiskDataSize.saturating_add(info.ModifiedDataSize),
    )))
}

/// Give the file behind `handle` the identity `file_id`: `CfUpdatePlaceholder` on a placeholder,
/// `CfConvertToPlaceholder` on a plain file. In sync only when `in_sync`; otherwise NOT in sync: a placeholder's
/// in-sync mark is cleared (one marked earlier would otherwise keep claiming the
/// server holds bytes it may not), and a converted plain file is not marked.
fn stamp_identity(
    handle: windows::Win32::Foundation::HANDLE,
    placeholder: bool,
    file_id: &str,
    in_sync: bool,
) -> anyhow::Result<()> {
    // SAFETY: `handle` is open for the call; `file_id` outlives it.
    unsafe {
        if placeholder {
            let flags = if in_sync {
                CF_UPDATE_FLAG_MARK_IN_SYNC
            } else {
                CF_UPDATE_FLAG_CLEAR_IN_SYNC
            };
            CfUpdatePlaceholder(
                handle,
                None,
                Some(file_id.as_ptr().cast()),
                file_id.len() as u32,
                None,
                flags,
                None,
                None,
            )?;
        } else {
            let flags = if in_sync {
                CF_CONVERT_FLAG_MARK_IN_SYNC
            } else {
                CF_CONVERT_FLAG_NONE
            };
            CfConvertToPlaceholder(
                handle,
                Some(file_id.as_ptr().cast()),
                file_id.len() as u32,
                flags,
                None,
                None,
            )?;
        }
    }
    Ok(())
}

/// Whether a placeholder identity names this upload: its throwaway local id, its server id, or nothing.
fn names_this_upload(identity: &[u8], local_id: &str, server_id: &str) -> bool {
    identity.is_empty() || identity == local_id.as_bytes() || identity == server_id.as_bytes()
}
/// The outcome of restamping a cloud-only placeholder of an upload.
/// The outcome of [`stamp_identity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restamped {
    /// The server identity, marked in sync.
    Done,
    /// Bytes arrived since the view was read: the next tick judges it as a file on disk.
    NoLongerCloudOnly,
    /// Its identity names another file (read again through the handle).
    OtherFile,
}

/// Give a cloud-only placeholder of this upload the server identity, marked in sync,
/// through [`open_exclusive_without_data`]: nothing is read, nothing is fetched (probe K1), and its attributes and
/// times are kept. The placeholder's state is read again through that handle, so bytes that arrived since the
/// caller's view are never marked.
pub fn restamp_cloud_only(path: &std::path::Path, local_id: &str, server_id: &str) -> anyhow::Result<Restamped> {
    super::refuse_alias(path)?;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    let file = open_exclusive_without_data(path)?;
    let handle = HANDLE(file.as_raw_handle());
    let Some((identity, on_disk)) = read_standard_info(handle)? else {
        return Ok(Restamped::NoLongerCloudOnly);
    };
    if !names_this_upload(&identity, local_id, server_id) {
        return Ok(Restamped::OtherFile);
    }
    if on_disk != 0 {
        return Ok(Restamped::NoLongerCloudOnly);
    }
    stamp_identity(handle, true, server_id, true)?;
    Ok(Restamped::Done)
}

/// The outcome of finalizing a wholly local file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Local {
    /// The server identity, in sync or not as judged.
    Finalized(crate::upload_finalization_plan::Judged),
    /// Not every byte is on disk: nothing was read. Also when it changed since the view (dehydrated, its
    /// fetch refused inside the no-fetch scope): pending.
    NotWhollyLocal,
    /// A placeholder whose identity names another file: nothing was changed.
    OtherFile,
}

/// A plain file, or a placeholder of this upload wholly on disk. Under ONE
/// [`open_exclusive_without_write_data`] handle: the bytes are checked to be wholly on disk again, the identity is
/// checked again, the bytes are hashed and `judge`d, and the server identity is stamped, in sync or not
/// (`CfConvertToPlaceholder` on a plain file, `CfUpdatePlaceholder` on a placeholder). The file's attributes, times
/// and security descriptor are not changed.
pub fn finalize_wholly_local(
    path: &std::path::Path,
    local_id: &str,
    server_id: &str,
    judge: &mut dyn FnMut(&str) -> anyhow::Result<crate::upload_finalization_plan::Judged>,
) -> anyhow::Result<Local> {
    super::refuse_alias(path)?;
    use crate::upload_finalization_plan::Judged;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    // Task 2284 A1.2: this process's own fetch of either identity is refused until the pass returns, so a
    // dehydration that lands between the checks and the data open cannot make the open fetch.
    let _scope = crate::no_fetch_scope::enter(&[local_id, server_id]);
    // Before the data open, from the attributes alone: that open fetches a file that is not wholly on disk.
    if !fully_on_disk(path) {
        return Ok(Local::NotWhollyLocal);
    }
    before_data_open(path);
    let mut file = match open_exclusive_without_write_data(path) {
        Ok(file) => file,
        Err(error) => {
            let error = anyhow::Error::from(error);
            // Task 2284 A1.2: dehydrated since the pre-check; the scope refused this open's fetch (os 389).
            if win32_code(&error) == Some(windows::Win32::Foundation::ERROR_CLOUD_FILE_UNSUCCESSFUL.0) {
                return Ok(Local::NotWhollyLocal);
            }
            return Err(error);
        }
    };
    // Review F9 of 1640: read through the handle too, so it describes the file the hash then reads.
    if !handle_fully_on_disk(&file) {
        return Ok(Local::NotWhollyLocal);
    }
    let handle = HANDLE(file.as_raw_handle());
    let existing = read_identity(handle)?;
    if existing
        .as_deref()
        .is_some_and(|identity| !names_this_upload(identity, local_id, server_id))
    {
        return Ok(Local::OtherFile);
    }
    // Stream the bytes; never load a large upload into memory.
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    let judged = judge(&format!("{:x}", hasher.finalize()))?;
    stamp_identity(handle, existing.is_some(), server_id, judged == Judged::MarkInSync)?;
    Ok(Local::Finalized(judged))
}

/// An error that passes by itself (the file is open elsewhere, locked, or busy with a Cloud Files
/// operation): the row stays pending and the next tick tries again.
pub fn is_transient(error: &anyhow::Error) -> bool {
    use windows::Win32::Foundation::{ERROR_CLOUD_FILE_IN_USE, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION};
    let codes = [
        ERROR_SHARING_VIOLATION.0,
        ERROR_LOCK_VIOLATION.0,
        ERROR_CLOUD_FILE_IN_USE.0,
    ];
    win32_code(error).is_some_and(|code| codes.contains(&code))
}

/// The file, or its folder, is gone (os 2, os 3), since the caller's view of it was read.
pub fn is_gone(error: &anyhow::Error) -> bool {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
    win32_code(error).is_some_and(|code| code == ERROR_FILE_NOT_FOUND.0 || code == ERROR_PATH_NOT_FOUND.0)
}

/// Access denied (a file this account may not open as these handles do).
pub fn is_access_denied(error: &anyhow::Error) -> bool {
    win32_code(error) == Some(windows::Win32::Foundation::ERROR_ACCESS_DENIED.0)
}

/// The Win32 error code behind `error`, from an `io::Error` or a Win32-facility `HRESULT`.
fn win32_code(error: &anyhow::Error) -> Option<u32> {
    if let Some(io) = error.downcast_ref::<std::io::Error>() {
        return io.raw_os_error().map(|code| code as u32);
    }
    let code = error.downcast_ref::<windows::core::Error>()?.code().0 as u32;
    (code & 0xFFFF_0000 == 0x8007_0000).then_some(code & 0xFFFF)
}

/// Open `path` for a CF call with the least access it needs. A placeholder that is not wholly on disk is
/// opened with no oplock and no write access (an EXCLUSIVE+WRITE open of a cloud-only file asks the provider for
/// the whole file first); a file on disk is opened EXCLUSIVE and only gets write access when that is refused
/// (a read-only file).
unsafe fn open_cf_least_access(
    path: &std::path::Path,
    path_wide: &[u16],
) -> windows::core::Result<windows::Win32::Foundation::HANDLE> {
    // SAFETY: `path_wide` is the NUL-terminated wide form of `path`, alive for every call below.
    unsafe {
        if is_cloud_placeholder(path) && !fully_on_disk(path) {
            return CfOpenFileWithOplock(PCWSTR(path_wide.as_ptr()), CF_OPEN_FILE_FLAG_NONE);
        }
        match CfOpenFileWithOplock(PCWSTR(path_wide.as_ptr()), CF_OPEN_FILE_FLAG_EXCLUSIVE) {
            Err(e) if e.code() == windows::Win32::Foundation::ERROR_ACCESS_DENIED.to_hresult() => CfOpenFileWithOplock(
                PCWSTR(path_wide.as_ptr()),
                CF_OPEN_FILE_FLAG_EXCLUSIVE | CF_OPEN_FILE_FLAG_WRITE_ACCESS,
            ),
            other => other,
        }
    }
}

/// Convert a brand-new plain local file at `path` into a Cloud Files
/// placeholder WITHOUT marking it in-sync, called the moment we decide to upload
/// it and BEFORE the upload completes.
///
/// Why convert pre-upload at all: a plain file the user just dropped into a
/// CF-connected root is NOT a placeholder, so it has no Cloud Files identity and
/// the CF filter has no reason to leave it alone while we read its bytes for the
/// encrypted upload. Converting it to a placeholder hands it to the filter under
/// our control, so it is not reclaimed/dehydrated mid-upload.
///
/// Why NOT `MARK_IN_SYNC` here (unlike [`convert_to_in_sync_placeholder`]): the
/// file is NOT yet on the server — the upload is only just being queued. Marking
/// it in-sync now would be a lie (and could let "Free up space" dehydrate bytes
/// that were never uploaded). We pass `CF_CONVERT_FLAG_NONE`: the file becomes a
/// placeholder that keeps its bytes on disk and is understood to be locally
/// ahead of the cloud. Once the real `file_id` lands, the upload finalization
/// journal (`upload_finalization::retry` → [`finalize_wholly_local`], tasks 2270 /
/// 2280) re-stamps it with the server id, in sync when its bytes are the
/// uploaded or the agreed content.
///
/// We use a throwaway identity here (the local op uuid would do, but we have no
/// server id yet) — pass `local_id`, which `finalize` overwrites with the real
/// server `file_id` on the in-sync re-stamp. The identity is opaque to Windows.
///
/// Best-effort + idempotent: a file that is already a placeholder returns the
/// "already a cloud file" HRESULT, which we map to `Ok(())`. A failure here
/// leaves a working plain file that still uploads — the convert is an
/// anti-reclaim guard, not a correctness requirement — so the caller only logs.
///
/// SAFETY: opens an exclusive, write CF handle via `CfOpenFileWithOplock`
/// (conversion rewrites reparse data) and always closes it before returning.
pub fn convert_to_unsynced_placeholder(path: &std::path::Path, local_id: &str) -> anyhow::Result<()> {
    super::refuse_alias(path)?;
    let path_wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let identity: Vec<u8> = local_id.as_bytes().to_vec();

    // SAFETY: `path_wide` / `identity` live for the whole call; the handle is
    // closed on every exit path.
    unsafe {
        let handle = open_cf_least_access(path, &path_wide)
            .map_err(|e| anyhow::anyhow!("CfOpenFileWithOplock (convert-unsynced): {e}"))?;

        // NONE: become a placeholder, keep bytes on disk, do NOT claim in-sync.
        let result = CfConvertToPlaceholder(
            handle,
            Some(identity.as_ptr() as *const core::ffi::c_void),
            identity.len() as u32,
            CF_CONVERT_FLAG_NONE,
            None,
            None,
        );

        CfCloseHandle(handle);

        if let Err(e) = result {
            // Already a placeholder / already a cloud file → desired end state.
            const ALREADY_A_PLACEHOLDER: windows::core::HRESULT = windows::core::HRESULT(0x8007017Cu32 as i32);
            const NOT_A_CLOUD_FILE: windows::core::HRESULT = windows::core::HRESULT(0x80070178u32 as i32);
            if e.code() == ALREADY_A_PLACEHOLDER || e.code() == NOT_A_CLOUD_FILE {
                return Ok(());
            }
            return Err(anyhow::anyhow!("CfConvertToPlaceholder (unsynced): {e}"));
        }
    }

    // Zero-knowledge: log the local id only, never the decrypted path/filename.
    tracing::debug!(local_id = %local_id, "converted new local file to unsynced placeholder (pre-upload)");
    Ok(())
}

/// Dehydrate a Cloud Files placeholder at `path`, freeing the on-disk bytes
/// that live INSIDE the placeholder while keeping it visible in Explorer as a
/// cloud-only file. Returns the number of bytes actually reclaimed from disk.
///
/// This is the Windows-correct replacement for the Unix `remove_file` in
/// `free_up_space` (task 0781): on Windows CF the hydrated bytes are stored in
/// the placeholder's primary data stream, NOT in a separate cache copy — so a
/// `remove_file` would delete the user's file outright (and the old code's
/// `remove_file` on a still-present placeholder simply failed/no-op'd, leaving
/// the file fully hydrated while the DB lied that it was cloud-only).
///
/// We dehydrate the WHOLE file (`startingoffset = 0`, `length = -1` meaning
/// "to EOF" per the Cloud Files contract). `bytes_freed` is computed from the
/// real on-disk allocation BEFORE dehydration (the logical file size, which
/// for a fully-hydrated placeholder equals the bytes on disk) and only
/// returned on a SUCCESSFUL dehydrate — a failed dehydrate reclaims nothing,
/// so the caller must not flip the DB row to cloud_only for it.
///
/// `Ok(0)` (no error) is returned when the file is already dehydrated /
/// partial — there is nothing to reclaim and the end state already holds.
///
/// SAFETY: opens a CF handle via `CfOpenFileWithOplock` and always closes it
/// via `CfCloseHandle` before returning.
pub fn dehydrate_placeholder(path: &std::path::Path) -> anyhow::Result<u64> {
    super::refuse_alias(path)?;
    // A placeholder not wholly on disk has nothing to free; open nothing (no fetch, no write access).
    if is_cloud_placeholder(path) && !fully_on_disk(path) {
        return Ok(0);
    }
    // LD-0113 Amendment 7: the engine's own change of a read-only Backups file (the open needs write access).
    let _read_only = super::read_only::Lifted::new(path);
    // Logical size = bytes currently materialised on disk for a fully-hydrated
    // placeholder. Read it before we dehydrate so we can report what we freed.
    let size_before = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);

    let path_wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `path_wide` is alive for the whole call; the handle is closed on
    // every exit path.
    unsafe {
        // The platform's error stays inside (`dehydrate_refused_in_use` reads its code).
        let handle = open_cf_least_access(path, &path_wide).map_err(|e| {
            let words = format!("CfOpenFileWithOplock (dehydrate): {e}");
            anyhow::Error::new(e).context(words)
        })?;

        // length = -1 → dehydrate from `startingoffset` to EOF. NONE flags =
        // synchronous foreground dehydration (we want the bytes gone now so
        // the freed figure is accurate when we return).
        let result = CfDehydratePlaceholder(handle, 0, -1, CF_DEHYDRATE_FLAG_NONE, None);

        CfCloseHandle(handle);

        if let Err(e) = result {
            // 0x80070179 = HRESULT_FROM_WIN32(ERROR_CLOUD_FILE_NOT_IN_SYNC):
            // the placeholder isn't in-sync (e.g. locally-modified) so it can't
            // be safely dehydrated — skip it, reclaim nothing, don't error the
            // whole sweep. Anything else is a real failure for THIS file.
            const NOT_IN_SYNC: windows::core::HRESULT = windows::core::HRESULT(0x80070179u32 as i32);
            // 0x80070178 = ERROR_NOT_A_CLOUD_FILE — already a plain file or
            // already dehydrated; nothing to reclaim.
            const NOT_A_CLOUD_FILE: windows::core::HRESULT = windows::core::HRESULT(0x80070178u32 as i32);
            if e.code() == NOT_IN_SYNC || e.code() == NOT_A_CLOUD_FILE {
                return Ok(0);
            }
            let words = format!("CfDehydratePlaceholder: {e}");
            return Err(anyhow::Error::new(e).context(words));
        }
    }

    Ok(size_before)
}

/// Proactively **hydrate** the Cloud Files placeholder at `path`: force Windows
/// to materialise a cloud-only placeholder's bytes on disk now, instead of
/// waiting for the user to open it. This is the missing half of "available
/// offline": [`set_pin_state`] tells Windows a file is PINNED (kept resident,
/// exempt from auto-dehydration) but does NOT itself download a not-yet-opened
/// file — a pinned-but-unopened placeholder stays `RECALL_ON_DATA_ACCESS`
/// (cloud-only) until something reads it. `CfHydratePlaceholder` is the API that
/// performs that download eagerly.
///
/// It works by triggering our existing `FETCH_DATA` callback
/// (`super::callbacks::fetch_data_callback` → `EngineBridge::hydrate_file` →
/// decrypt + transfer), i.e. the exact working hydration path an open would take
/// — so a successful call leaves a fully-resident, openable file.
///
/// We hydrate the WHOLE file (`startingoffset = 0`, `length = -1` meaning "to
/// EOF" per the Cloud Files contract, identical to [`dehydrate_placeholder`]'s
/// range) with `CF_HYDRATE_FLAG_NONE` (synchronous foreground hydration). The
/// call BLOCKS until the bytes are on disk, so callers must run it OFF any IPC /
/// latency-sensitive thread.
///
/// In windows-0.58 `CfHydratePlaceholder(filehandle, startingoffset: i64,
/// length: i64, hydrateflags: CF_HYDRATE_FLAGS, overlapped)` takes the range as
/// two bare `i64`s (NOT a `CF_FILE_RANGE` struct) — the same shape as
/// `CfDehydratePlaceholder` — verified at
/// `windows-0.58.0/src/Windows/Win32/Storage/CloudFilters/mod.rs`.
///
/// Map the "nothing to do" outcomes to `Ok(())`: `ERROR_NOT_A_CLOUD_FILE`
/// (0x80070178 — already a plain/fully-resident file) and
/// `ERROR_CLOUD_FILE_NOT_IN_SYNC` (0x80070179 — the placeholder can't be
/// hydrated right now, e.g. locally-modified); both mean the per-file proactive
/// hydrate has no work to do and must not abort a folder-wide sweep.
///
/// SAFETY: opens an exclusive, write CF handle via `CfOpenFileWithOplock`
/// (matching [`dehydrate_placeholder`]) and always closes it via `CfCloseHandle`
/// before returning — on every exit path, no leak.
pub fn hydrate_placeholder(path: &std::path::Path) -> anyhow::Result<()> {
    // LD-0113 Amendment 7: the engine's own change of a read-only Backups file (the open needs write access).
    let _read_only = super::read_only::Lifted::new(path);
    let path_wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `path_wide` is alive for the whole call; the handle is closed on
    // every exit path.
    unsafe {
        let handle = CfOpenFileWithOplock(
            PCWSTR(path_wide.as_ptr()),
            CF_OPEN_FILE_FLAG_EXCLUSIVE | CF_OPEN_FILE_FLAG_WRITE_ACCESS,
        )
        .map_err(|e| anyhow::anyhow!("CfOpenFileWithOplock (hydrate): {e}"))?;

        // length = -1 → hydrate from `startingoffset` to EOF (whole file). NONE
        // flags = synchronous foreground hydration: the call returns only once
        // the bytes are on disk. This drives our FETCH_DATA callback, the same
        // path a user open would take.
        let result = CfHydratePlaceholder(handle, 0, -1, CF_HYDRATE_FLAG_NONE, None);

        CfCloseHandle(handle);

        if let Err(e) = result {
            // 0x80070178 = ERROR_NOT_A_CLOUD_FILE — already a plain file or
            // already fully hydrated; nothing to fetch.
            const NOT_A_CLOUD_FILE: windows::core::HRESULT = windows::core::HRESULT(0x80070178u32 as i32);
            // 0x80070179 = HRESULT_FROM_WIN32(ERROR_CLOUD_FILE_NOT_IN_SYNC):
            // the placeholder isn't in-sync (e.g. locally-modified) so it can't
            // be hydrated right now — skip it, don't error the whole sweep.
            const NOT_IN_SYNC: windows::core::HRESULT = windows::core::HRESULT(0x80070179u32 as i32);
            if e.code() == NOT_A_CLOUD_FILE || e.code() == NOT_IN_SYNC {
                return Ok(());
            }
            return Err(anyhow::anyhow!("CfHydratePlaceholder: {e}"));
        }
    }

    // Zero-knowledge: no parameters carry the decrypted path; log a bare marker.
    tracing::debug!("hydrated cloud placeholder (proactive pin)");
    Ok(())
}

/// Set the **pin state** of the Cloud Files placeholder at `path` — the
/// OS-level "available offline" flag that drives Explorer's "Always keep on
/// this device" green-check (pinned) vs the cloud-only overlay (unpinned).
///
/// ## Why this exists (the missing half of the pin model)
///
/// Before this, `set_recursive_pin` only flipped the DB `pin_state` column and
/// enqueued an out-of-band hydrate — Windows itself was never told, so it kept
/// auto-dehydrating "pinned" files (the DB said pinned, the OS had no idea).
/// `CfSetPinState(CF_PIN_STATE_PINNED)` is the correct OS contract: a pinned
/// placeholder is hydrated by Windows via the normal FETCH_DATA path and is NOT
/// auto-dehydrated, so it stays resident ("available offline"). Unpinning
/// (`CF_PIN_STATE_UNPINNED`) makes the file eligible for reclaim again but does
/// NOT itself dehydrate it (that is `dehydrate_placeholder` / "Free up space").
///
/// - `pinned`: `true` → `CF_PIN_STATE_PINNED`; `false` → `CF_PIN_STATE_UNPINNED`.
/// - `recurse`: `true` → `CF_SET_PIN_FLAG_RECURSE`, applying the pin to the whole
///   subtree (used for directory pins so every descendant inherits the state);
///   `false` → `CF_SET_PIN_FLAG_NONE` (single placeholder only).
///
/// Map `ERROR_NOT_A_CLOUD_FILE` (0x80070178) to `Ok(())`: the path is a plain
/// (non-placeholder) file — there is no pin state to set, which for our purposes
/// is the desired end state (a fully-local file is already "available offline").
///
/// SAFETY: opens an exclusive, write CF handle via `CfOpenFileWithOplock`
/// (setting pin state mutates the placeholder's reparse data) and always closes
/// it via `CfCloseHandle` before returning — on every exit path, no leak.
pub fn set_pin_state(path: &std::path::Path, pinned: bool, recurse: bool) -> anyhow::Result<()> {
    super::refuse_alias(path)?;
    // LD-0113 Amendment 7: the engine's own change of a read-only Backups file (the open needs write access).
    let _read_only = super::read_only::Lifted::new(path);
    let path_wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let pin_state = if pinned {
        CF_PIN_STATE_PINNED
    } else {
        CF_PIN_STATE_UNPINNED
    };
    let pin_flags = if recurse {
        CF_SET_PIN_FLAG_RECURSE
    } else {
        CF_SET_PIN_FLAG_NONE
    };

    // SAFETY: `path_wide` is alive for the whole call; the handle is closed on
    // every exit path.
    unsafe {
        let handle = open_cf_least_access(path, &path_wide)
            .map_err(|e| anyhow::anyhow!("CfOpenFileWithOplock (set_pin_state): {e}"))?;

        let result = CfSetPinState(handle, pin_state, pin_flags, None);

        CfCloseHandle(handle);

        if let Err(e) = result {
            // 0x80070178 = ERROR_NOT_A_CLOUD_FILE — the path is not a placeholder
            // (already a plain local file). There is no pin state to set; treat as
            // the desired end state rather than erroring the caller.
            const NOT_A_CLOUD_FILE: windows::core::HRESULT = windows::core::HRESULT(0x80070178u32 as i32);
            if e.code() == NOT_A_CLOUD_FILE {
                return Ok(());
            }
            return Err(anyhow::anyhow!("CfSetPinState: {e}"));
        }
    }

    // Zero-knowledge: log the pin parameters only, NEVER the decrypted path.
    tracing::debug!(pinned, recurse, "set cloud placeholder pin state");
    Ok(())
}

/// True if `path` is a reparse point — i.e. a Cloud Files placeholder this
/// provider created. We never create any other kind of reparse point under
/// the sync root, so a reparse-point attribute is a reliable, cheap signal
/// that the engine (not the user) owns this on-disk entry.
///
/// Used as a SECONDARY feedback-loop guard by the upload watcher: the PRIMARY
/// guard is the state DB (a path already tracked as a server file is never
/// re-uploaded), but a placeholder that the seeder just minted may race ahead
/// of its DB row in some orderings, so the attribute check catches it too.
///
/// Returns `false` (treat as a normal file → eligible for upload) on any
/// attribute-query error: failing open here only risks a redundant upload
/// attempt that the DB guard will already have suppressed, never data loss.
pub fn is_cloud_placeholder(path: &std::path::Path) -> bool {
    let path_wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `path_wide` is a valid NUL-terminated wide string alive for the
    // duration of the call. `GetFileAttributesW` does not retain the pointer.
    let attrs = unsafe { GetFileAttributesW(PCWSTR(path_wide.as_ptr())) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return false;
    }
    (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
}

/// Raw `GetFileAttributesW` result for the on-disk entry at `path`, or `None`
/// if the query fails (path gone, access denied → `INVALID_FILE_ATTRIBUTES`).
///
/// This is the thin Windows-only reader feeding the per-tick reconcile pass
/// ([`super::reconcile_placeholder_state`]): the returned `u32` carries the
/// Cloud Files placeholder bits (`RECALL_ON_DATA_ACCESS`, `PINNED`, `UNPINNED`)
/// that [`crate::state_db::sql`]'s `decode_os_state` turns into a status/pin delta. The
/// decode itself is platform-agnostic and unit-tested on Linux; this fn just
/// fetches the mask the same way [`is_cloud_placeholder`] does.
///
/// `decode_os_state` (in `state_db`, cross-platform) hardcodes the same three
/// bit values as plain `u32`s because it must compile on Linux where the
/// `windows` crate doesn't resolve. The compile-time asserts below pin those
/// literals to the real `windows`-crate constants so the two can never drift:
/// if Microsoft ever changed a value, THIS file would fail to compile on
/// Windows rather than silently mis-decoding placeholders.
const _: () = {
    assert!(FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0 == 0x0040_0000);
    assert!(FILE_ATTRIBUTE_PINNED.0 == 0x0008_0000);
    assert!(FILE_ATTRIBUTE_UNPINNED.0 == 0x0010_0000);
};

/// Whether every byte of the placeholder at `path` is on disk (no
/// `RECALL_ON_DATA_ACCESS`). Reading one that is not would fetch the rest of it.
pub fn fully_on_disk(path: &std::path::Path) -> bool {
    read_os_placeholder_state(path).is_some_and(|attrs| attrs & FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0 == 0)
}

/// Task 1640 (review F9): [`fully_on_disk`], read through an open handle.
fn handle_fully_on_disk(file: &std::fs::File) -> bool {
    use std::os::windows::fs::MetadataExt;
    file.metadata()
        .is_ok_and(|metadata| metadata.file_attributes() & FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0 == 0)
}

/// Desktop 0.8.15 (the hydration storm): open `path` to read its placeholder state, as the reparse
/// point and with attribute access only (`FILE_READ_ATTRIBUTES`, no `FILE_READ_DATA`). 0.8.14
/// opened these with read access, and on Windows that open of a cloud-only placeholder asks this
/// provider for the WHOLE file: the native probe
/// `desktop_0815_probe_the_guard_reads_a_cloud_only_file_without_fetching_it` counts one
/// FETCH_DATA for all 8 MiB of its file, requested by the test's own process, after one such
/// open, and none after these reads. On the Windows test machine the 0.8.14 start-up guard's opens fetched
/// 5,294 cloud-only files whole, one after another in the guard's own row order, ~42 GB in two
/// hours, until C: was full. `CfGetPlaceholderInfo` needs no more than this handle.
pub fn open_for_state(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
}

/// What a file's modification time cannot show. Windows moves `ChangeTime` on every write
/// and on every change of the file's times, and an ordinary tool cannot set it back; a file renamed
/// over the path has another file index.
pub struct ChangeStamp {
    pub change_time: std::time::SystemTime,
    pub volume_serial: u32,
    pub file_index: u64,
}

/// [`ChangeStamp`] of the file at `path`, read through [`open_for_state`], so nothing is fetched.
pub fn change_stamp(path: &std::path::Path) -> std::io::Result<ChangeStamp> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FileBasicInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
    };
    let file = open_for_state(path)?;
    let handle = HANDLE(file.as_raw_handle());
    let mut basic = FILE_BASIC_INFO::default();
    let mut by_handle = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `handle` is open for both calls (`file` outlives them), and each writes only into the
    // struct whose size it is given.
    unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
        .map_err(|e| std::io::Error::other(e.to_string()))?;
        GetFileInformationByHandle(handle, &mut by_handle).map_err(|e| std::io::Error::other(e.to_string()))?;
    }
    Ok(ChangeStamp {
        change_time: filetime_ticks_to_system_time(basic.ChangeTime),
        volume_serial: by_handle.dwVolumeSerialNumber,
        file_index: (u64::from(by_handle.nFileIndexHigh) << 32) | u64::from(by_handle.nFileIndexLow),
    })
}

/// A `FILETIME` tick count (100 ns since 1601) as a `SystemTime`; one before 1970 as the Unix epoch.
fn filetime_ticks_to_system_time(ticks: i64) -> std::time::SystemTime {
    const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
    ticks
        .checked_sub(UNIX_EPOCH_TICKS)
        .and_then(|since_epoch| u64::try_from(since_epoch).ok())
        .and_then(|since_epoch| {
            std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_nanos(since_epoch.saturating_mul(100)))
        })
        .unwrap_or(std::time::UNIX_EPOCH)
}

/// The Cloud Files in-sync state of the placeholder at `path`, or `None` when it is
/// not a placeholder (a plain file an atomic save left) or cannot be read. The platform clears
/// it when the file's bytes change; this engine sets it only on content it agrees with the
/// server on. Opened as the reparse point with attribute access only ([`open_for_state`]), so
/// nothing is fetched.
pub fn placeholder_in_sync(path: &std::path::Path) -> Option<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    let file = open_for_state(path).ok()?;
    let handle = HANDLE(file.as_raw_handle());
    let mut buffer = vec![0u64; 1024];
    // SAFETY: `handle` is open for the whole call (`file` outlives it); the buffer is
    // 8-byte aligned and its length is passed, so the call writes only inside it.
    unsafe {
        CfGetPlaceholderInfo(
            handle,
            CF_PLACEHOLDER_INFO_STANDARD,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            None,
        )
    }
    .ok()?;
    // SAFETY: a successful CF_PLACEHOLDER_INFO_STANDARD call wrote that struct at the start.
    let info = unsafe { &*buffer.as_ptr().cast::<CF_PLACEHOLDER_STANDARD_INFO>() };
    Some(info.InSyncState == CF_IN_SYNC_STATE_IN_SYNC)
}

/// Why [`local_bytes_agreed`] keeps the bytes of a file (win-16: Free up space says it per file).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NotAgreed {
    /// Not in sync and only part of the file is on disk: its bytes cannot be compared.
    Partly,
    /// An upload of the file's content is queued: the bytes are not sent yet.
    Queued,
    /// The bytes differ from the agreed content and nothing is queued: a change that is not sent.
    Changed,
    /// No agreed content is recorded (a file of unknown content).
    Unknown,
    /// The engine's own placement that failed (`SyncFolderContent::OwnPlacement`).
    OwnPlacement,
    /// The state database could not answer.
    CheckFailed,
}

/// Whether the engine may mark the placeholder at `path` in sync or free its bytes:
/// they are the content this device last agreed with the server on. A placeholder in sync is;
/// one that is not is agreed only when it is wholly on disk and its hash is the agreed one.
/// Anything not known to be agreed (an unsent edit, a queued upload, no agreed content
/// recorded) is not: its bytes stay, and the answer says why.
pub fn local_bytes_agreed(
    db: &crate::state_db::StateDb,
    file_id: &str,
    path: &std::path::Path,
) -> Result<(), NotAgreed> {
    use crate::engine_bridge::SyncFolderContent;
    let in_sync = placeholder_in_sync(path);
    if in_sync != Some(true) && !fully_on_disk(path) {
        return Err(NotAgreed::Partly);
    }
    match crate::engine_bridge::sync_folder_content(db, file_id, path, in_sync) {
        Ok(SyncFolderContent::Agreed) => Ok(()),
        Ok(SyncFolderContent::Queued) => Err(NotAgreed::Queued),
        Ok(SyncFolderContent::Changed { .. }) => Err(NotAgreed::Changed),
        Ok(SyncFolderContent::Unknown) => Err(NotAgreed::Unknown),
        Ok(SyncFolderContent::OwnPlacement) => Err(NotAgreed::OwnPlacement),
        Err(_) => Err(NotAgreed::CheckFailed),
    }
}

/// Win-16: whether [`dehydrate_placeholder`] failed because another program has the file open (the exclusive
/// open was refused, or the platform says the file is in use), not for another reason.
pub fn dehydrate_refused_in_use(error: &anyhow::Error) -> bool {
    use windows::Win32::Foundation::{
        ERROR_CLOUD_FILE_IN_USE, ERROR_LOCK_VIOLATION, ERROR_OPLOCK_NOT_GRANTED, ERROR_SHARING_VIOLATION,
    };
    error.downcast_ref::<windows::core::Error>().is_some_and(|e| {
        [
            ERROR_SHARING_VIOLATION,
            ERROR_LOCK_VIOLATION,
            ERROR_OPLOCK_NOT_GRANTED,
            ERROR_CLOUD_FILE_IN_USE,
        ]
        .iter()
        .any(|code| e.code() == code.to_hresult())
    })
}

/// Task 1640 (review N2, N6): what the entry at `path` holds, as the platform reports it: in sync
/// with no modified data, no data on disk, every byte on disk (also a plain file, which is what an
/// atomic save leaves), or only some. Opened as the reparse point, so nothing is fetched. Anything
/// that cannot be read reports "unreadable", which keeps the entry and retries it.
pub fn placeholder_local_entry(path: &std::path::Path) -> crate::engine_bridge::LocalEntry {
    placeholder_local_entry_trusting(path, true)
}

/// Task 2191 (G-engine, review-114 F-P1-4): [`placeholder_local_entry`], trusting the platform's
/// in-sync state only when `trust_in_sync` (the file has agreed content recorded). 0.8.12 marked
/// edits in sync, so a file of unknown content is read by its size on disk alone.
pub fn placeholder_local_entry_trusting(
    path: &std::path::Path,
    trust_in_sync: bool,
) -> crate::engine_bridge::LocalEntry {
    use crate::engine_bridge::LocalEntry;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{ERROR_NOT_A_CLOUD_FILE, HANDLE};
    let Ok(file) = open_for_state(path) else {
        return LocalEntry::Unreadable;
    };
    let mut buffer = vec![0u64; 1024];
    // SAFETY: `file` is open for the whole call; the buffer is 8-byte aligned and its length is
    // passed, so the call writes only inside it.
    let read = unsafe {
        CfGetPlaceholderInfo(
            HANDLE(file.as_raw_handle()),
            CF_PLACEHOLDER_INFO_STANDARD,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            None,
        )
    };
    match read {
        Ok(()) => {}
        Err(e) if e.code() == windows::core::HRESULT::from_win32(ERROR_NOT_A_CLOUD_FILE.0) => {
            return LocalEntry::WhollyLocal;
        }
        Err(_) => return LocalEntry::Unreadable,
    }
    // SAFETY: a successful CF_PLACEHOLDER_INFO_STANDARD call wrote that struct at the start.
    let info = unsafe { &*buffer.as_ptr().cast::<CF_PLACEHOLDER_STANDARD_INFO>() };
    if trust_in_sync && info.InSyncState == CF_IN_SYNC_STATE_IN_SYNC && info.ModifiedDataSize == 0 {
        LocalEntry::InSync
    } else if info.OnDiskDataSize == 0 && info.ModifiedDataSize == 0 {
        LocalEntry::NothingLocal
    } else if fully_on_disk(path) {
        LocalEntry::WhollyLocal
    } else {
        LocalEntry::PartlyLocal
    }
}

/// Task 1640 (review N1, condition 2): make the file's range-fetch candidate its agreed content,
/// under ONE exclusive handle: the platform's state is read through it (in sync, no modified
/// data), the file must be wholly on disk, and its bytes are hashed through it, so no write lands
/// between the check and the hash. The decision and the re-read of the row are
/// [`crate::engine_bridge::meta`]'s `promote_fetched_content`. `Ok(false)`: not promoted (also when the
/// file is open elsewhere: the next pass tries again).
pub fn promote_fetched_content(
    db: &crate::state_db::StateDb,
    file_id: &str,
    path: &std::path::Path,
) -> anyhow::Result<bool> {
    super::refuse_alias(path)?;
    use crate::engine_bridge::LocalEntry;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    // Task 2284 A1.2: this process's own fetch of the file is refused until the pass returns (S2).
    let _scope = crate::no_fetch_scope::enter(&[file_id]);
    // Desktop 0.8.15: a read-access open of a placeholder that is not wholly on disk asks for the
    // whole file (the probe in `callbacks.rs`), and this pass offers every in-sync file with no
    // agreed content, a cloud-only one included. Such a file is never promoted, so it is not
    // opened. Read from the path's attributes; the handle below checks again.
    if !fully_on_disk(path) {
        return Ok(false);
    }
    // Task 2270: without write-data access, so a read-only file is promoted too. Exclusive: while this
    // handle is open no other handle can be opened to write.
    before_data_open(path);
    let Ok(mut file) = open_exclusive_without_write_data(path) else {
        return Ok(false);
    };
    // Review F9: read through the handle too, so it describes the file the hash then reads.
    let wholly = handle_fully_on_disk(&file);
    let mut buffer = vec![0u64; 1024];
    // SAFETY: `file` is open for the whole call; the buffer is 8-byte aligned and its length is
    // passed, so the call writes only inside it.
    let read = unsafe {
        CfGetPlaceholderInfo(
            HANDLE(file.as_raw_handle()),
            CF_PLACEHOLDER_INFO_STANDARD,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            None,
        )
    };
    if read.is_err() {
        return Ok(false);
    }
    // SAFETY: a successful CF_PLACEHOLDER_INFO_STANDARD call wrote that struct at the start.
    let info = unsafe { &*buffer.as_ptr().cast::<CF_PLACEHOLDER_STANDARD_INFO>() };
    let local = if info.InSyncState == CF_IN_SYNC_STATE_IN_SYNC && info.ModifiedDataSize == 0 {
        LocalEntry::InSync
    } else {
        LocalEntry::PartlyLocal
    };
    Ok(crate::engine_bridge::promote_fetched_content(
        db,
        file_id,
        local,
        wholly,
        &mut || {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            std::io::copy(&mut file, &mut hasher)?;
            Ok(format!("{:x}", hasher.finalize()))
        },
    )?)
}

/// Task 1640 (review P2-4): mark the placeholder at `path` in sync when its bytes are the agreed
/// content, holding ONE exclusive handle across the hash and the mark (as
/// [`finalize_wholly_local`] does), so no write can land between them. `Ok(false)`: not
/// marked (already in sync, not wholly on disk, an upload queued, no agreed content, other bytes,
/// an identity other than `file_id`, or the file is open elsewhere: the next pass tries again).
///
/// Drive-complete win-04: a PLAIN file at the row's path whose bytes are the row's agreed content is the row's file
/// too. A program that saves by replacing the file (Word, LibreOffice: a new file moved over the name) takes the
/// placeholder away with the old file; this PC then sent the new file's bytes as the row's next version, and nothing
/// gave the new file the row's identity again: no status icon, never in sync, never freed, and no later version
/// ever reached that path. Under the same handle and the same checks it becomes the row's placeholder, in sync, and
/// kept on this PC when the row says so (the pin went with the old file).
pub fn stamp_if_agreed(db: &crate::state_db::StateDb, file_id: &str, path: &std::path::Path) -> anyhow::Result<bool> {
    super::refuse_alias(path)?;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    // Task 2284 A1.2: this process's own fetch of the file is refused until the pass returns (S1).
    let _scope = crate::no_fetch_scope::enter(&[file_id]);
    // `None`: not a placeholder (or not readable; the handle below tells the two apart).
    let state = placeholder_in_sync(path);
    if state == Some(true) || !fully_on_disk(path) {
        return Ok(false);
    }
    if db.sync_folder_upload_queued(file_id)? {
        return Ok(false);
    }
    let Some(contract) = db.get_file_contract_state(file_id)? else {
        return Ok(false);
    };
    let Some(agreed) = contract.local_hash.as_deref() else {
        return Ok(false);
    };
    // Task 2199 N4: hash through a SHARED read handle first, so a user's open during the hash is not refused; only
    // a file whose bytes are the agreed content is then opened exclusively, and its size and mtime are re-checked
    // there so no write landed after the hash.
    before_data_open(path);
    let Some(before) = hash_shared(path) else {
        return Ok(false);
    };
    if before.0 != agreed {
        return Ok(false);
    }
    // Task 2270: without write-data access, so a read-only file is marked too. Exclusive: while this
    // handle is open no other handle can be opened to write.
    let Ok(file) = open_exclusive_without_write_data(path) else {
        return Ok(false);
    };
    // Review F9: re-read through the handle: reading a file not wholly on disk would fetch the rest.
    if !handle_fully_on_disk(&file) {
        return Ok(false);
    }
    let handle = HANDLE(file.as_raw_handle());
    // Spec S1: only a placeholder that carries this file's server id is marked; one naming another file never is.
    // A file that is no placeholder at all (read through this handle) is adopted, as the doc above says.
    let plain = match read_identity(handle)? {
        Some(identity) if identity == file_id.as_bytes() => false,
        Some(_) => return Ok(false),
        None => true,
    };
    let Ok(meta) = file.metadata() else {
        return Ok(false);
    };
    if (meta.len(), meta.modified().ok()) != before.1 {
        return Ok(false);
    }
    if plain {
        stamp_identity(handle, false, file_id, true)?;
        if matches!(contract.effective_pin_state(), crate::state_db::PinState::Pinned)
            // SAFETY: the handle belongs to `file`, open for the whole call.
            && unsafe { CfSetPinState(handle, CF_PIN_STATE_PINNED, CF_SET_PIN_FLAG_NONE, None) }.is_err()
        {
            tracing::warn!(file_id = %file_id, "a replaced file is the row's placeholder again, but its pin was not set");
        }
        tracing::info!(file_id = %file_id, "a file a program replaced is the row's placeholder again");
        return Ok(true);
    }
    // SAFETY: the handle belongs to `file`, open for the whole call.
    unsafe { CfSetInSyncState(handle, CF_IN_SYNC_STATE_IN_SYNC, CF_SET_IN_SYNC_FLAG_NONE, None) }?;
    Ok(true)
}

/// Task 2199 N4: the SHA-256 of `path`'s bytes read through a shared handle, with the size and mtime the file had
/// after the read. `None` when it cannot be opened or read.
#[allow(clippy::type_complexity)]
fn hash_shared(path: &std::path::Path) -> Option<(String, (u64, Option<std::time::SystemTime>))> {
    use sha2::{Digest, Sha256};
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(7)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .ok()?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).ok()?;
    let meta = file.metadata().ok()?;
    Some((format!("{:x}", hasher.finalize()), (meta.len(), meta.modified().ok())))
}

pub fn read_os_placeholder_state(path: &std::path::Path) -> Option<u32> {
    let path_wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `path_wide` is a valid NUL-terminated wide string alive for the
    // duration of the call. `GetFileAttributesW` does not retain the pointer.
    let attrs = unsafe { GetFileAttributesW(PCWSTR(path_wide.as_ptr())) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return None;
    }
    Some(attrs)
}

/// Every entry of `dir` by its exact name, with the attribute word the folder listing
/// carries (`FindFirstFile`/`FindNextFile` data: no file is opened). An entry whose name is not valid
/// Unicode or whose metadata cannot be read is left out, so its row falls back to
/// [`read_os_placeholder_state`]. An error listing `dir` itself is returned.
pub fn list_dir_attributes(dir: &std::path::Path) -> std::io::Result<std::collections::HashMap<String, u32>> {
    use std::os::windows::fs::MetadataExt;
    let mut entries = std::collections::HashMap::new();
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let (Ok(name), Ok(meta)) = (entry.file_name().into_string(), entry.metadata()) else {
            continue;
        };
        entries.insert(name, meta.file_attributes());
    }
    Ok(entries)
}

/// Resize the Cloud Files placeholder at `path` so its `FileSize` matches
/// the AES-256-GCM-authenticated decrypted plaintext length, and re-stamp
/// it in-sync. This is **Tier-1 of the hydration resolve-or-error path**
/// (task 0783): when `hydrate_file` decrypts successfully but the decrypted
/// length disagrees with the placeholder's recorded size (the server stored
/// the *encrypted* size on some upload paths — see the 0783 decision file),
/// the decrypted length is ground truth, so we correct the placeholder to it.
///
/// ## Why this runs AFTER the fetch fails, not during it
///
/// `CfUpdatePlaceholder` cannot legally resize a placeholder that has an
/// in-flight hydration: the file is in-use by the active `FETCH_DATA`
/// transfer, and the call returns `ERROR_CLOUD_FILE_IN_USE`. The documented
/// way to abort a hydration mid-callback is `CfExecute(TRANSFER_DATA)` with a
/// non-success status (our `fail_transfer`). So the callback fails THIS fetch
/// cleanly first, THEN calls this to correct the size out-of-band. The file
/// stays openable: the very next open fires a fresh `FETCH_DATA` against the
/// now-aligned size and hydrates successfully. The end state — an openable
/// file whose size equals the decrypted length — is reached, just one open
/// later, which is the only point at which the resize is API-legal.
///
/// ## What we change
///
/// We pass a `CF_FS_METADATA` carrying ONLY the corrected `FileSize` plus
/// `FILE_ATTRIBUTE_NORMAL`; the `FILE_BASIC_INFO` timestamp fields are left at
/// 0, which Windows treats as "do not change" so the file keeps its real
/// Date Modified. `CF_UPDATE_FLAG_MARK_IN_SYNC` re-anchors the placeholder to
/// the corrected metadata so Windows does not treat the resize as a local
/// edit needing re-upload. We pass `None` for the file identity (keep the
/// existing UTF-8 `file_id` blob) and no dehydrate range. The failed fetch
/// delivered nothing, but ranges an earlier fetch put on disk may stay (task
/// 1640 review F1/F8), so the caller marks the file's local content mixed
/// first (`StateDb::poison_local_content`).
///
/// Best-effort: opens an exclusive, write CF handle via `CfOpenFileWithOplock`
/// and always closes it before returning. A failure here leaves the
/// placeholder at the stale size (the file is no worse off than before this
/// path existed — Tier-2 still surfaced a real error on the failed fetch), so
/// the caller only logs.
///
/// SAFETY: `path_wide` lives for the whole call; the handle is closed on every
/// exit path.
pub fn resize_placeholder(path: &std::path::Path, true_size_bytes: i64) -> anyhow::Result<()> {
    super::refuse_alias(path)?;
    // LD-0113 Amendment 7: the engine's own change of a read-only Backups file (the open needs write access; the
    // update writes FILE_ATTRIBUTE_NORMAL, so the attribute is set again after it).
    let _read_only = super::read_only::Lifted::new(path);
    // Marked in sync only when it already was. A placeholder out of sync may hold
    // local writes in ranges the failed fetch did not cover; marking it in sync would let the
    // platform free them.
    // The size only ever goes in with the dehydrate flag ([`set_emptied_metadata`]: a file that was fetched once and
    // freed, given a smaller size without it, got the last page of its next fetch as zeros; also right after a
    // `CfDehydratePlaceholder`, so emptying first is no way round it). In sync: what the placeholder holds is the
    // server's, of the version the failed fetch just found replaced (the caller marked it mixed), and the next fetch
    // brings the current version whole. Out of sync with nothing on disk: there is no write to lose, so it is the
    // same update. Out of sync with bytes on disk: they may be a change, which is never emptied; the size is left as
    // it is and the resize refused with its reason (win-32), as when the platform refuses the flag. The callers keep
    // the correction pending and retry it, then show the file as an error. A kept file is unpinned for the update.
    let in_sync = placeholder_in_sync(path) == Some(true);
    let path_wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `path_wide` is alive for the whole call; `metadata` lives on this
    // stack frame and `CfUpdatePlaceholder` copies what it needs before return.
    unsafe {
        let handle = CfOpenFileWithOplock(
            PCWSTR(path_wide.as_ptr()),
            CF_OPEN_FILE_FLAG_EXCLUSIVE | CF_OPEN_FILE_FLAG_WRITE_ACCESS,
        )
        .map_err(|e| anyhow::anyhow!("CfOpenFileWithOplock (resize): {e}"))?;

        let metadata = CF_FS_METADATA {
            BasicInfo: FILE_BASIC_INFO {
                // 0 timestamps = "leave unchanged" so the placeholder keeps its
                // real Date Modified; only the size is being corrected here.
                CreationTime: 0,
                LastAccessTime: 0,
                LastWriteTime: 0,
                ChangeTime: 0,
                // A non-zero attribute is required; NORMAL matches what
                // create_placeholder mints for a file.
                FileAttributes: FILE_ATTRIBUTE_NORMAL.0,
            },
            // The correction: the placeholder's logical size becomes the
            // decrypted plaintext length (clamped non-negative).
            FileSize: true_size_bytes.max(0),
        };

        let update = |flags: CF_UPDATE_FLAGS| {
            CfUpdatePlaceholder(
                handle,
                Some(&metadata as *const CF_FS_METADATA),
                // Keep the existing FileIdentity blob (the UTF-8 file_id) — passing
                // None means "do not touch the identity".
                None,
                0,
                // No dehydrate range. The failed fetch delivered nothing, but ranges an
                // earlier fetch put on disk may stay (task 1640 review F1/F8): the caller
                // marks the file's local content mixed before this resize.
                None,
                flags,
                None,
                None,
            )
        };
        // A file kept on this PC: the update writes FILE_ATTRIBUTE_NORMAL, which drops its pin (measured
        // 2026-12-18: a size correction left a kept file unpinned), and with the dehydrate flag the platform
        // refuses a pinned file (0x80070188). So the pin comes off for the update and goes back right after it,
        // as the stale-copy refresh does; a pin the handle cannot put back is set by path once it is closed.
        let win32 = CfReferenceProtectedHandle(handle)
            .as_bool()
            .then(|| CfGetWin32HandleFromProtectedHandle(handle));
        let pin = win32
            .and_then(super::poison::standard_info)
            .map(|(pin, _)| pin)
            .filter(|pin| *pin != CF_PIN_STATE_UNSPECIFIED);
        if let (Some(win32), Some(_)) = (win32, pin) {
            let _ = super::poison::set_pin(win32, CF_PIN_STATE_UNSPECIFIED);
        }
        // Out of sync: emptied only when it holds nothing (read through the handle; unreadable is not nothing).
        let holds_nothing = || win32.and_then(super::poison::standard_info).is_some_and(|(_, held)| held == 0);
        let result = if in_sync || holds_nothing() {
            // MARK_IN_SYNC: the corrected metadata IS the latest truth, so don't let Windows read the
            // resize as a local modification.
            update(EMPTIED_UPDATE_FLAGS).map_err(|e| {
                tracing::warn!(error = %e, reason = "dehydrate", "resize: the platform refused to empty the copy; its size is left as it was");
                ResizeRefused::Dehydrate(e)
            })
        } else {
            tracing::warn!(reason = "not_in_sync", "resize: the copy is not in sync and holds bytes; its size is left as it was");
            Err(ResizeRefused::HoldsChange)
        };
        let pin_lost = match (win32, pin) {
            (Some(win32), Some(pin)) if !super::poison::set_pin(win32, pin) => Some(pin),
            _ => None,
        };
        if win32.is_some() {
            CfReleaseProtectedHandle(handle);
        }

        CfCloseHandle(handle);
        if let Some(pin) = pin_lost
            && !super::poison::set_pin_by_path(path, pin)
        {
            tracing::warn!("resize: the pin could not be put back");
        }

        match result {
            Ok(()) => {}
            // ERROR_NOT_A_CLOUD_FILE (0x80070178) — the path isn't a placeholder
            // (e.g. it was hydrated to a plain file or removed). Nothing to
            // resize; treat as the end state rather than erroring the sweep.
            Err(ResizeRefused::Dehydrate(e)) if e.code() == windows::core::HRESULT(0x80070178u32 as i32) => {
                return Ok(());
            }
            Err(ResizeRefused::Dehydrate(e)) => {
                return Err(anyhow::anyhow!("CfUpdatePlaceholder (resize): {e}"));
            }
            Err(ResizeRefused::HoldsChange) => {
                return Err(anyhow::anyhow!(
                    "resize refused: the copy is not in sync and holds bytes, which are never emptied"
                ));
            }
        }
    }

    // Zero-knowledge: log the corrected size only, never the decrypted path.
    tracing::debug!(true_size_bytes, "resized cloud placeholder to decrypted length");
    Ok(())
}

/// Why [`resize_placeholder`] left the size as it was.
enum ResizeRefused {
    /// The platform refused the update with the dehydrate flag.
    Dehydrate(windows::core::Error),
    /// Out of sync with bytes on disk.
    HoldsChange,
}

/// `size_bytes` and `modified_at` on the EMPTY placeholder behind `handle`, marked in sync (it stands for content
/// this PC or the server holds whole). The FileIdentity is kept. The ONE way the engine gives an emptied placeholder
/// another size: the stale-copy and stale-ranges passes and the place of a save made in the app all call it.
///
/// The size goes in with `CF_UPDATE_FLAG_DEHYDRATE`, in the same call. Measured on Windows 11 (the data loss of
/// 2026-12-17, `board/evidence/drive-complete/win/a-docx/dataloss/`): a placeholder that held bytes once and is then
/// given a SMALLER size by an update without that flag stores the last, partial 4 KiB page of its next fetch as
/// zeros, while every transfer succeeds and the platform reports the file wholly on disk (every size that is not a
/// multiple of 4096: 17611 to 17525, 47 to 11, 9000000 to 17525; right after `CfDehydratePlaceholder` or long after
/// the file was freed). With the flag the next fetch is whole: after a `CfDehydratePlaceholder` or without one,
/// larger, smaller or the same size, and for a placeholder that never held bytes (26 of 26 size pairs each).
///
/// The flag asks what the callers have anyway: an exclusive handle (the platform does not check it), no pin, and
/// nothing on disk that the platform could lose (they checked that nothing is).
///
/// SAFETY: `handle` is open, exclusively.
pub(super) unsafe fn set_emptied_metadata(
    handle: windows::Win32::Foundation::HANDLE,
    size_bytes: i64,
    modified_at: i64,
) -> windows::core::Result<()> {
    let metadata = CF_FS_METADATA {
        BasicInfo: FILE_BASIC_INFO {
            CreationTime: 0,
            LastAccessTime: 0,
            LastWriteTime: unix_to_filetime(modified_at),
            ChangeTime: 0,
            FileAttributes: FILE_ATTRIBUTE_NORMAL.0,
        },
        FileSize: size_bytes.max(0),
    };
    // SAFETY: the caller's contract; `metadata` outlives the call, which copies what it needs.
    unsafe {
        CfUpdatePlaceholder(
            handle,
            Some(&metadata as *const CF_FS_METADATA),
            None,
            0,
            None,
            EMPTIED_UPDATE_FLAGS,
            None,
            None,
        )
    }
}

/// The flags of [`set_emptied_metadata`]: never without the dehydrate flag (see there).
pub(super) const EMPTIED_UPDATE_FLAGS: CF_UPDATE_FLAGS =
    CF_UPDATE_FLAGS(CF_UPDATE_FLAG_MARK_IN_SYNC.0 | CF_UPDATE_FLAG_DEHYDRATE.0);

/// Number of seconds between the Windows FILETIME epoch (1601-01-01) and
/// the Unix epoch (1970-01-01).
const FILETIME_UNIX_EPOCH_OFFSET_SECS: i64 = 11_644_473_600;

/// Convert a Unix timestamp into a Windows FILETIME tick count: the
/// number of 100-nanosecond intervals since 1601-01-01, as stored in
/// `FILE_BASIC_INFO`'s i64 timestamp fields.
///
/// The desktop DB stores `modified_at` in **seconds** (see
/// `engine_bridge::now_secs`). As a defensive measure we also accept
/// millisecond values: anything implausibly large to be seconds (beyond
/// ~year 5000) is treated as milliseconds. A non-positive or zero input
/// yields 0, which Windows renders as "no date".
pub(super) fn unix_to_filetime(modified_at: i64) -> i64 {
    if modified_at <= 0 {
        return 0;
    }

    // Year ~5000 in unix seconds. A value larger than this is almost
    // certainly milliseconds, not seconds.
    const SECONDS_SANITY_CEILING: i64 = 95_617_584_000;
    let unix_secs = if modified_at > SECONDS_SANITY_CEILING {
        modified_at / 1000
    } else {
        modified_at
    };

    // Shift to the 1601 epoch, then scale seconds → 100-ns ticks.
    // saturating_* keeps a pathological value from overflowing into a
    // negative (which Explorer would render as a bogus 1601 date).
    unix_secs
        .saturating_add(FILETIME_UNIX_EPOCH_OFFSET_SECS)
        .saturating_mul(10_000_000)
}

/// Task 2191 (D2, D12): the platform's view of `path` for the unknown-content guard: how much
/// is on disk, whether it reads in sync (whatever its modified size), and the file id its
/// identity names. Opened as the reparse point with attribute access only ([`open_for_state`]),
/// so nothing is fetched.
pub fn platform_view(path: &std::path::Path) -> crate::unknown_check::PlatformView {
    use crate::unknown_check::{OnDisk, PlatformView};
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{ERROR_NOT_A_CLOUD_FILE, HANDLE};
    if let Err(error) = std::fs::symlink_metadata(path) {
        return crate::unknown_check::view_of_metadata_error(&error);
    }
    let Ok(file) = open_for_state(path) else {
        return PlatformView::Unreadable;
    };
    let mut buffer = vec![0u64; 1024];
    // SAFETY: `file` is open for the whole call; the buffer is 8-byte aligned and its length is
    // passed, so the call writes only inside it.
    let read = unsafe {
        CfGetPlaceholderInfo(
            HANDLE(file.as_raw_handle()),
            CF_PLACEHOLDER_INFO_STANDARD,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            None,
        )
    };
    match read {
        Ok(()) => {}
        Err(e) if e.code() == windows::core::HRESULT::from_win32(ERROR_NOT_A_CLOUD_FILE.0) => {
            return PlatformView::PlainFile;
        }
        Err(_) => return PlatformView::Unreadable,
    }
    // SAFETY: a successful CF_PLACEHOLDER_INFO_STANDARD call wrote that struct at the start, and
    // its identity (at most 4 KiB, inside the buffer) right after it.
    let info = unsafe { &*buffer.as_ptr().cast::<CF_PLACEHOLDER_STANDARD_INFO>() };
    let identity = unsafe { std::slice::from_raw_parts(info.FileIdentity.as_ptr(), info.FileIdentityLength as usize) };
    let identity = std::str::from_utf8(identity)
        .ok()
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let on_disk = if info.OnDiskDataSize == 0 && info.ModifiedDataSize == 0 {
        OnDisk::Nothing
    } else if fully_on_disk(path) {
        OnDisk::Wholly
    } else {
        OnDisk::Partly
    };
    PlatformView::Placeholder {
        on_disk,
        in_sync: info.InSyncState == CF_IN_SYNC_STATE_IN_SYNC,
        identity,
    }
}

/// Task 2191 (D2): mark `path` NOT in sync, so Explorer's "Free up space" and Storage Sense can't
/// free it; a failure is returned for the tick's retry.
///
/// Desktop 0.8.15: through a handle with no data access (`WRITE_DAC` and attributes, as the
/// reparse point) first. The guard marks files that hold bytes, a partly downloaded one
/// included, and the 0.8.14 handle (`CfOpenFileWithOplock`, which opens for reading) asks for
/// the whole file: the native probe in `callbacks.rs` counts one whole-file fetch after it on a
/// cloud-only placeholder, and none after this mark, which leaves the file reading not in sync.
/// Only when this handle can't be had (no `WRITE_DAC` on a file someone else owns) is the 0.8.14
/// handle used.
pub fn mark_not_in_sync_path(path: &std::path::Path) -> anyhow::Result<()> {
    super::refuse_alias(path)?;
    match mark_not_in_sync_without_data_access(path) {
        Ok(()) => return Ok(()),
        Err(e) => tracing::debug!(error = %e, "guard: no handle without data access; marking through an oplock handle"),
    }
    let path_wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `path_wide` is NUL-terminated and alive for the call; the handle is closed below.
    let handle = unsafe { CfOpenFileWithOplock(PCWSTR(path_wide.as_ptr()), CF_OPEN_FILE_FLAG_NONE) }?;
    // SAFETY: `handle` is the open CF handle from above.
    let result = unsafe { CfSetInSyncState(handle, CF_IN_SYNC_STATE_NOT_IN_SYNC, CF_SET_IN_SYNC_FLAG_NONE, None) };
    // SAFETY: closed exactly once.
    unsafe { CfCloseHandle(handle) };
    result?;
    Ok(())
}

/// Desktop 0.8.15: [`mark_not_in_sync_path`] through a handle that cannot read data.
fn mark_not_in_sync_without_data_access(path: &std::path::Path) -> anyhow::Result<()> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        WRITE_DAC,
    };
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0 | WRITE_DAC.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    // SAFETY: `file` is open for the whole call.
    unsafe {
        CfSetInSyncState(
            HANDLE(file.as_raw_handle()),
            CF_IN_SYNC_STATE_NOT_IN_SYNC,
            CF_SET_IN_SYNC_FLAG_NONE,
            None,
        )
    }?;
    Ok(())
}

/// Task 2191 (D11): the byte ranges of `file` that are on this PC, `(offset, length)`, for a
/// sign-out copy of a partly downloaded placeholder (nothing else can be read: the engine is
/// stopped, so nothing is fetched).
pub fn on_disk_ranges(file: &std::fs::File, size: u64) -> anyhow::Result<Vec<(u64, u64)>> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{ERROR_MORE_DATA, HANDLE};
    let mut out = Vec::new();
    let mut buffer = vec![CF_FILE_RANGE::default(); 4096];
    let end = i64::try_from(size).unwrap_or(i64::MAX);
    let mut from = 0i64;
    // A file can have more ranges than one buffer holds; read on from the last one.
    while from < end {
        let mut returned = 0u32;
        // SAFETY: `file` is open for the call; the buffer's byte length is passed.
        let result = unsafe {
            CfGetPlaceholderRangeInfo(
                HANDLE(file.as_raw_handle()),
                CF_PLACEHOLDER_RANGE_INFO_ONDISK,
                from,
                end - from,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * std::mem::size_of::<CF_FILE_RANGE>()) as u32,
                Some(&mut returned),
            )
        };
        let more = match result {
            Ok(()) => false,
            Err(e) if e.code() == windows::core::HRESULT::from_win32(ERROR_MORE_DATA.0) => true,
            Err(e) => return Err(e.into()),
        };
        let count = returned as usize / std::mem::size_of::<CF_FILE_RANGE>();
        out.extend(
            buffer[..count]
                .iter()
                .map(|range| (range.StartingOffset.max(0) as u64, range.Length.max(0) as u64)),
        );
        match (more, buffer[..count].last()) {
            (true, Some(last)) => from = last.StartingOffset + last.Length,
            _ => break,
        }
    }
    Ok(out)
}

/// Whether `file` is a placeholder, and the file id its identity
/// names, read through the handle sign-out holds.
pub fn handle_identity(file: &std::fs::File) -> (bool, Option<String>) {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    let mut buffer = vec![0u64; 1024];
    // SAFETY: `file` is open for the call; the buffer is 8-byte aligned and its length passed.
    let read = unsafe {
        CfGetPlaceholderInfo(
            HANDLE(file.as_raw_handle()),
            CF_PLACEHOLDER_INFO_STANDARD,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            None,
        )
    };
    if read.is_err() {
        return (false, None);
    }
    // SAFETY: a successful call wrote the struct, and its identity inside the buffer.
    let info = unsafe { &*buffer.as_ptr().cast::<CF_PLACEHOLDER_STANDARD_INFO>() };
    let identity = unsafe { std::slice::from_raw_parts(info.FileIdentity.as_ptr(), info.FileIdentityLength as usize) };
    (
        true,
        std::str::from_utf8(identity)
            .ok()
            .filter(|id| !id.is_empty())
            .map(str::to_string),
    )
}

/// What the entry at `path` is, by its placeholder's identity: a remote deletion removes an entry only when
/// that identity names the deleted file. Read through a handle opened for its attributes only, on the entry itself
/// (never a recall), sharing every access. The reparse bit does not decide: Windows can hide it on a placeholder
/// wholly on disk (seen in a process that had not connected a sync root yet), and such an entry, read as an ordinary
/// file, was removed on another file's behalf. The Cloud Files API is asked, and answers "not a cloud file" for an
/// ordinary file or folder; nothing there reads as not a placeholder too (the caller finds it gone).
pub fn entry_identity(path: &std::path::Path) -> crate::unknown_check::EntryIdentity {
    use crate::unknown_check::EntryIdentity;
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{ERROR_NOT_A_CLOUD_FILE, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return EntryIdentity::NotPlaceholder,
        Err(_) => return EntryIdentity::Unreadable,
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)
    else {
        return EntryIdentity::Unreadable;
    };
    let mut buffer = vec![0u64; 1024];
    // SAFETY: `file` is open for the call; the buffer is 8-byte aligned and its length passed.
    let read = unsafe {
        CfGetPlaceholderInfo(
            HANDLE(file.as_raw_handle()),
            CF_PLACEHOLDER_INFO_STANDARD,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            None,
        )
    };
    match read {
        Ok(()) => {}
        Err(e) if e.code() == windows::core::HRESULT::from_win32(ERROR_NOT_A_CLOUD_FILE.0) => {
            return EntryIdentity::NotPlaceholder;
        }
        Err(_) => return EntryIdentity::Unreadable,
    }
    // SAFETY: a successful call wrote the struct, and its identity inside the buffer.
    let info = unsafe { &*buffer.as_ptr().cast::<CF_PLACEHOLDER_STANDARD_INFO>() };
    let identity = unsafe { std::slice::from_raw_parts(info.FileIdentity.as_ptr(), info.FileIdentityLength as usize) };
    match std::str::from_utf8(identity) {
        Ok(id) if !id.is_empty() => EntryIdentity::Names(id.to_string()),
        _ => EntryIdentity::Nameless,
    }
}

/// Task 2191 (D11): [`handle_fully_on_disk`], for sign-out's held handle.
pub fn held_fully_on_disk(file: &std::fs::File) -> bool {
    handle_fully_on_disk(file)
}
