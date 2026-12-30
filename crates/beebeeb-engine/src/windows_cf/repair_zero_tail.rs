//! Win-27, Windows: a one-time repair at start of the copies the released app (0.9.0, 0.9.1) left with a zero tail.
//!
//! When another device made a file smaller (`stale_copy::refresh`) or a freed file was corrected to a smaller size
//! (`placeholders::resize_placeholder`), those builds gave the placeholder its new size WITHOUT the dehydrate flag,
//! and Cloud Files then stored the last partial 4 KiB page of the next fetch as zeros and reported the copy in sync.
//! The server copy is good; the copy on the PC is broken (a .docx that no longer opens), and an edit of it would send
//! the broken bytes. This build sets the size together with `CF_UPDATE_FLAG_DEHYDRATE` (win-04), so no new copy
//! breaks; this pass empties the ones already broken, at their present size, so the next read fetches them whole.
//!
//! Which rows were shrunk by those paths is not recorded, so every downloaded file is looked at once; one is emptied
//! only when ALL of this holds, under ONE exclusive handle (share 0: nobody writes between a check and the empty):
//! - its row has agreed content (`local_hash`: a fetch recorded the server's bytes) and is `local`;
//! - its size is not a multiple of 4096 and every byte of its last partial page is zero (the cheap test: most files
//!   end here, after one small read);
//! - the placeholder is this row's (its FileIdentity), wholly on disk and in sync;
//! - its bytes are not the agreed content (a file that really ends in zeros is equal to it, and stays).
//!
//! The placeholder is not marked in sync here: a copy that holds a write is not in sync, and the platform refuses to
//! empty it (`0x80070179`), so a change is never emptied. The one exception is [`repair_sent`], for a file that still
//! has the time and size its sent version was read with. A kept file is unpinned for the empty and its pin put
//! back; the row then names it online only, and the kept-file step fetches it again (`kept_refetch`, S6).
//!
//! A file not decided now (open in another program, a fetch in flight, a step that failed) leaves the repair owed:
//! it runs again at the next start, until a pass leaves nothing for later.

use std::io::{Read, Seek, SeekFrom};
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::CloudFilters::*;

use super::poison::{keep_lost_pin, key_of_handle, set_pin, set_pin_by_path, standard_info};
use crate::state_db::{PinState, StateDb, ZeroTailCandidate};

/// The page the platform stores a fetch in.
const PAGE: u64 = 4096;

/// What the repair did with one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZeroTail {
    /// A broken copy, emptied at its present size; the row names it online only. `kept`: it was pinned (its pin is
    /// back), so the kept-file step fetches it again.
    Emptied { kept: bool },
    /// Not a broken copy: the word says why (`aligned`, `tail_has_data`, `agreed`, `not_in_sync`, `not_wholly_on_disk`,
    /// `missing`, `size_differs`).
    Fine(&'static str),
    /// Not decided now; the word says why. The repair stays owed.
    Later(&'static str),
}

/// What one pass did, in counts.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ZeroTailPass {
    pub looked_at: usize,
    pub emptied: usize,
    pub kept: usize,
    pub fine: usize,
    pub later: usize,
    /// The pass stopped before its last file (the engine stopped).
    pub stopped: bool,
}

/// The pass at start: once per state database, until a pass leaves nothing for later. Runs beside the engine, off
/// its async workers (`runner::lifecycle::spawn_startup_guard`); stops between files when the engine stops.
pub fn repair_once(sync_root: &Path) {
    let Some(bridge) = super::bridge() else {
        return;
    };
    let db = bridge.db();
    match db.zero_tail_repair_owed() {
        Ok(true) => {}
        Ok(false) => return,
        Err(e) => {
            tracing::warn!(error = %e, "zero tail repair: could not read whether it is owed");
            return;
        }
    }
    let stop = || bridge.is_revoked() || bridge.is_stopping();
    let pass = match repair_all(db, sync_root, &stop) {
        Ok(pass) => pass,
        Err(e) => {
            tracing::warn!(error = %e, "zero tail repair: could not list the downloaded files");
            return;
        }
    };
    tracing::info!(
        looked_at = pass.looked_at,
        emptied = pass.emptied,
        kept = pass.kept,
        fine = pass.fine,
        later = pass.later,
        stopped = pass.stopped,
        "zero tail repair: pass done"
    );
    if pass.later == 0
        && !pass.stopped
        && let Err(e) = db.set_zero_tail_repair_done()
    {
        tracing::warn!(error = %e, "zero tail repair: done, but that could not be recorded");
    }
}

/// Every candidate row once (see the module doc). `stop` is asked before each file.
pub fn repair_all(db: &StateDb, sync_root: &Path, stop: &dyn Fn() -> bool) -> rusqlite::Result<ZeroTailPass> {
    let mut pass = ZeroTailPass::default();
    for row in db.zero_tail_candidates()? {
        if stop() {
            pass.stopped = true;
            break;
        }
        pass.looked_at += 1;
        let Some(place) = crate::engine_bridge::entry_place(db, sync_root, &row.file_id, &row.path) else {
            pass.fine += 1;
            continue;
        };
        match repair(db, &row, &place) {
            ZeroTail::Emptied { kept } => {
                pass.emptied += 1;
                pass.kept += usize::from(kept);
                tracing::info!(file_id = %row.file_id, kept, "zero tail repair: a broken copy was emptied");
            }
            ZeroTail::Fine(_) => pass.fine += 1,
            ZeroTail::Later(why) => {
                pass.later += 1;
                tracing::info!(file_id = %row.file_id, reason = why, "zero tail repair: not now");
            }
        }
    }
    Ok(pass)
}

/// One file (see the module doc).
pub fn repair(db: &StateDb, row: &ZeroTailCandidate, path: &Path) -> ZeroTail {
    repair_tail(db, row, path, false)
}

/// [`repair`]; `full_page`: a last page that is full is looked at too (`after_a_stop`).
pub(super) fn repair_tail(db: &StateDb, row: &ZeroTailCandidate, path: &Path, full_page: bool) -> ZeroTail {
    repair_copy(db, row, path, full_page, None)
}

/// [`repair_tail`] for a file whose upload landed while a program had it open (`after_a_stop`). `sent`: its write time
/// and size when it was staged ([`key_of_handle`]). Such a file is a placeholder that is not marked in sync, or the
/// ordinary file a program left by replacing the placeholder. Only while it still has that time and size is it marked in
/// sync (an ordinary file: made the row's placeholder), for the empty alone and through the handle of the checks. When
/// it is not emptied it is what it was.
pub(super) fn repair_sent(db: &StateDb, row: &ZeroTailCandidate, path: &Path, sent: (i64, i64)) -> ZeroTail {
    repair_copy(db, row, path, true, Some(sent))
}

/// How [`repair_under`] looks at one file.
struct Look {
    full_page: bool,
    /// See [`repair_sent`].
    sent: Option<(i64, i64)>,
    /// Whether it was marked in sync before its handle was opened.
    in_sync: bool,
    seq_before: i64,
}

fn repair_copy(
    db: &StateDb,
    row: &ZeroTailCandidate,
    path: &Path,
    full_page: bool,
    sent: Option<(i64, i64)>,
) -> ZeroTail {
    // This process's own fetch of the file is refused while the pass holds it, and the read below is never a fetch:
    // a placeholder not wholly on disk is not a broken copy (its tail is fetched whole by this build).
    let _scope = crate::no_fetch_scope::enter(&[row.file_id.as_str()]);
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return ZeroTail::Fine("missing");
    };
    if meta.len() % PAGE == 0 && !full_page {
        return ZeroTail::Fine("aligned");
    }
    if i64::try_from(meta.len()).ok() != Some(row.size_bytes) {
        return ZeroTail::Fine("size_differs");
    }
    if !super::placeholders::fully_on_disk(path) {
        return ZeroTail::Fine("not_wholly_on_disk");
    }
    let in_sync = super::placeholders::placeholder_in_sync(path) == Some(true);
    if !in_sync && sent.is_none() {
        return ZeroTail::Fine("not_in_sync");
    }
    let Some(seq_before) = crate::engine_bridge::content_seq_for_wipe(db, &row.file_id) else {
        return ZeroTail::Later("fetch_in_flight");
    };
    let look = Look {
        full_page,
        sent,
        in_sync,
        seq_before,
    };
    // LD-0113 Amendment 7: a read-only Backups file is changed by the engine too; the attribute is set again after.
    let _read_only = super::read_only::Lifted::new(path);
    const SHARING_VIOLATION: i32 = 32;
    let mut pin_lost = None;
    let outcome = match super::placeholders::open_exclusive_without_write_data(path) {
        // SAFETY: the handle belongs to `file`, open for the whole call; `file` is closed when this arm ends, before
        // anything below opens the path again.
        Ok(mut file) => unsafe {
            let handle = HANDLE(file.as_raw_handle());
            repair_under(db, row, handle, &mut file, &look, &mut pin_lost)
        },
        Err(e) if e.raw_os_error() == Some(SHARING_VIOLATION) => return ZeroTail::Later("in_use"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ZeroTail::Fine("missing"),
        Err(_) => return ZeroTail::Later("open"),
    };
    // A pin the handle could not put back: by path, else recorded for the sweep to retry (`cf_pin_restore`).
    keep_lost_pin(db, &row.file_id, pin_lost.filter(|pin| !set_pin_by_path(path, *pin)));
    outcome
}

/// The checks and the empty under `handle`.
///
/// SAFETY: `handle` must be `file`'s, open (exclusively) for the whole call; every step goes through it.
unsafe fn repair_under(
    db: &StateDb,
    row: &ZeroTailCandidate,
    handle: HANDLE,
    file: &mut std::fs::File,
    look: &Look,
    pin_lost: &mut Option<CF_PIN_STATE>,
) -> ZeroTail {
    let plain = match super::placeholders::read_standard_info(handle) {
        Ok(Some((identity, _))) if identity == row.file_id.as_bytes() => false,
        Ok(None) if look.sent.is_some() => true,
        _ => return ZeroTail::Later("identity"),
    };
    if look.sent.is_some_and(|sent| key_of_handle(handle) != Some(sent)) {
        return ZeroTail::Fine("other_time");
    }
    if !super::placeholders::held_fully_on_disk(file) {
        return ZeroTail::Fine("not_wholly_on_disk");
    }
    match tail_is_zero(file, look.full_page) {
        Some(true) => {}
        Some(false) => return ZeroTail::Fine("tail_has_data"),
        None => return ZeroTail::Later("read"),
    }
    match super::stale_copy::hash_through(file) {
        Some(hash) if hash == row.local_hash => return ZeroTail::Fine("agreed"),
        Some(_) => {}
        None => return ZeroTail::Later("read"),
    }
    // SAFETY: `handle` is open.
    let set_in_sync = |state| unsafe { CfSetInSyncState(handle, state, CF_SET_IN_SYNC_FLAG_NONE, None) };
    // Only the file of [`repair_sent`]: its time and size were compared above, under this handle.
    let marks = look.sent.is_some() && !look.in_sync && !plain;
    let not_emptied = |why: &'static str| {
        let back = if plain {
            // SAFETY: `handle` is open. The bytes are all here, so nothing is fetched.
            unsafe { CfRevertPlaceholder(handle, CF_REVERT_FLAG_NONE, None) }
                .or_else(|_| set_in_sync(CF_IN_SYNC_STATE_NOT_IN_SYNC))
        } else if marks {
            set_in_sync(CF_IN_SYNC_STATE_NOT_IN_SYNC)
        } else {
            Ok(())
        };
        if back.is_err() {
            tracing::warn!(file_id = %row.file_id, "zero tail repair: not emptied, and the mark could not be put back");
        }
        ZeroTail::Later(why)
    };
    if plain && super::placeholders::stamp_identity(handle, false, &row.file_id, true).is_err() {
        return ZeroTail::Later("convert");
    }
    let Some((had_pin, _)) = standard_info(handle) else {
        return not_emptied("info");
    };
    // A pin went with the file a program replaced: the row says whether it is kept.
    let kept_by_row = plain
        && db
            .get_file_contract_state(&row.file_id)
            .ok()
            .flatten()
            .is_some_and(|contract| matches!(contract.effective_pin_state(), PinState::Pinned));
    // SAFETY: `handle` is open; every call below only changes the placeholder's state through it.
    let (emptied, pin) = unsafe {
        if had_pin != CF_PIN_STATE_UNSPECIFIED && !set_pin(handle, CF_PIN_STATE_UNSPECIFIED) {
            return not_emptied("unpin");
        }
        // A copy that holds a write is refused here, and kept.
        let emptied = (!marks || set_in_sync(CF_IN_SYNC_STATE_IN_SYNC).is_ok())
            && CfDehydratePlaceholder(handle, 0, -1, CF_DEHYDRATE_FLAG_NONE, None).is_ok()
            && matches!(standard_info(handle), Some((_, 0)));
        let pin = if emptied && kept_by_row {
            CF_PIN_STATE_PINNED
        } else {
            had_pin
        };
        if pin != CF_PIN_STATE_UNSPECIFIED && !set_pin(handle, pin) {
            *pin_lost = Some(pin);
        }
        (emptied, pin)
    };
    if !emptied {
        return not_emptied("dehydrate");
    }
    // Nothing on disk now: the record of what was fetched goes (the next fetch names one version), and the row says
    // online only. A row that moved meanwhile is left to the next reconcile, which reads the placeholder as it is.
    match db.record_zero_tail_emptied(&row.file_id, look.seq_before) {
        Ok(true) => {}
        Ok(false) => tracing::warn!(file_id = %row.file_id, "zero tail repair: emptied, but the row had moved"),
        Err(e) => {
            tracing::warn!(file_id = %row.file_id, error = %e, "zero tail repair: emptied, but the row was not written")
        }
    }
    ZeroTail::Emptied {
        kept: pin == CF_PIN_STATE_PINNED,
    }
}

/// Whether every byte after the last full 4 KiB page of `file` is zero, read through its handle (the placeholder is
/// wholly on disk, so nothing is fetched). `full_page`: a file of whole pages is judged by its last one; without it such
/// a file has no tail. `None` when it cannot be read.
pub(super) fn tail_is_zero(file: &mut std::fs::File, full_page: bool) -> Option<bool> {
    let len = file.metadata().ok()?.len();
    let tail = match len % PAGE {
        0 if full_page => PAGE.min(len),
        tail => tail,
    };
    if tail == 0 {
        return Some(false);
    }
    file.seek(SeekFrom::Start(len - tail)).ok()?;
    let mut bytes = vec![0u8; usize::try_from(tail).ok()?];
    file.read_exact(&mut bytes).ok()?;
    Some(bytes.iter().all(|b| *b == 0))
}

#[cfg(test)]
#[path = "repair_zero_tail_tests.rs"]
mod tests;
