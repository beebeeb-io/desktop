//! The resize of a placeholder to its decrypted length: only ever with the dehydrate flag (win-32).

use super::*;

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
    crate::windows_cf::refuse_alias(path)?;
    // LD-0113 Amendment 7: the engine's own change of a read-only Backups file (the open needs write access; the
    // update writes FILE_ATTRIBUTE_NORMAL, so the attribute is set again after it).
    let _read_only = crate::windows_cf::read_only::Lifted::new(path);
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
        #[cfg(any(test, feature = "test-support"))]
        oplock_break::fire(oplock_break::When::AfterOpen, path);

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
            .and_then(crate::windows_cf::poison::standard_info)
            .map(|(pin, _)| pin)
            .filter(|pin| *pin != CF_PIN_STATE_UNSPECIFIED);
        if let (Some(win32), Some(_)) = (win32, pin) {
            let _ = crate::windows_cf::poison::set_pin(win32, CF_PIN_STATE_UNSPECIFIED);
        }
        #[cfg(any(test, feature = "test-support"))]
        let other_open = oplock_break::fire(oplock_break::When::AfterReference, path);
        // Out of sync: emptied only when it holds nothing (read through the handle; unreadable is not nothing).
        let holds_nothing = || {
            win32
                .and_then(crate::windows_cf::poison::standard_info)
                .is_some_and(|(_, held)| held == 0)
        };
        let result = if in_sync || holds_nothing() {
            // MARK_IN_SYNC: the corrected metadata IS the latest truth, so don't let Windows read the
            // resize as a local modification.
            update(EMPTIED_UPDATE_FLAGS).map_err(|e| {
                tracing::warn!(error = %e, reason = "dehydrate", "resize: the platform refused to empty the copy; its size is left as it was");
                ResizeRefused::Dehydrate(e)
            })
        } else {
            tracing::warn!(
                reason = "not_in_sync",
                "resize: the copy is not in sync and holds bytes; its size is left as it was"
            );
            Err(ResizeRefused::HoldsChange)
        };
        let pin_lost = match (win32, pin) {
            (Some(win32), Some(pin)) if !crate::windows_cf::poison::set_pin(win32, pin) => Some(pin),
            _ => None,
        };
        if win32.is_some() {
            CfReleaseProtectedHandle(handle);
        }

        CfCloseHandle(handle);
        #[cfg(any(test, feature = "test-support"))]
        if let Some(other_open) = other_open {
            let _ = other_open.join();
        }
        if let Some(pin) = pin_lost
            && !crate::windows_cf::poison::set_pin_by_path(path, pin)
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

/// Test seam: the other open that breaks the exclusive oplock (a scanner or the indexer opening the file; the
/// windows-latest runner of desktop PR 518, 2026-12-19: `0x80070006` from the update). Armed per thread, as the pin
/// seams of `poison` are: the resize runs on the test's own thread.
#[cfg(any(test, feature = "test-support"))]
pub mod oplock_break {
    use std::cell::Cell;
    use std::path::Path;
    use std::thread::JoinHandle;

    /// Where in the resize the other open comes.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum When {
        /// Right after the open: the oplock is broken before the handle is referenced, so it cannot be.
        AfterOpen,
        /// Right after the handle is referenced: the break is pending while the update runs.
        AfterReference,
    }

    thread_local! {
        static ARMED: Cell<Option<(When, u32)>> = const { Cell::new(None) };
    }

    /// The next `times` resizes on this thread get the other open at `when`.
    pub fn arm(when: When, times: u32) {
        ARMED.set(Some((when, times)));
    }

    /// How many of the armed breaks are still to come.
    pub fn left() -> u32 {
        ARMED.get().map_or(0, |(_, n)| n)
    }

    /// Make the other open if one is armed for `when`. `AfterOpen`: it is done when this returns. `AfterReference`:
    /// it is pending, and the thread is returned to be joined once the reference is released.
    pub(super) fn fire(when: When, path: &Path) -> Option<JoinHandle<()>> {
        let (armed, times) = ARMED.get()?;
        if armed != when || times == 0 {
            return None;
        }
        ARMED.set(Some((armed, times - 1)));
        let path = path.to_path_buf();
        let other = std::thread::spawn(move || {
            let _ = std::fs::File::open(&path);
        });
        match when {
            When::AfterOpen => {
                let _ = other.join();
                None
            }
            When::AfterReference => {
                // Long enough for the open to have reached the oplock.
                std::thread::sleep(std::time::Duration::from_millis(300));
                Some(other)
            }
        }
    }
}
