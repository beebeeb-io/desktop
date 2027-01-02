//! Task dc-103c (design 1640 "Not done" (b)), Windows: a placeholder holding ranges of a version the server moved past
//! is emptied, given the current version's size and time, and its row written so the next open fetches the current
//! version (`StateDb::list_stale_ranges`, the rule).
//!
//! The order, under ONE handle opened with share 0 (`placeholders::open_exclusive_without_data`: with read access the
//! open itself would ask for the whole file): while it is open nobody else can open the file, so no fetch starts and
//! nothing writes.
//! 1. `content_seq` read with no fetch of the file in flight in this process (`content_seq_for_wipe`), before the
//!    handle, and again once it is open: a fetch that started in between moved it on, and the copy waits.
//! 2. The placeholder holds some bytes but not all (nothing: populate refreshes its identity; all: see `wipe`),
//!    carries this row's file id. A kept file is unpinned for the dehydrate (Windows refuses a pinned one), pinned
//!    again after it, and fetched again by the pass: a fetch never fills it over the older bytes.
//! 3. `CfDehydratePlaceholder` WITHOUT marking it in sync first: a placeholder that is not in sync holds a write
//!    (a change) and the dehydrate refuses it (`0x80070179`), so a change is never emptied. The one exception is a
//!    file that only the engine marked (`fill_guard::marked_by_the_engine`, asked under this handle, so nobody writes
//!    after the answer): it is marked in sync first, and not in sync again when it was not emptied.
//! 4. Nothing on disk, checked through the handle; the current size and time, marked in sync.
//! 5. The row, a compare-and-set on the sequence of step 1 (`StateDb::record_stale_ranges_wiped`).

use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::CloudFilters::*;

use super::poison::{identity_of_handle, keep_lost_pin, set_pin, set_pin_by_path, standard_info};
use crate::engine_bridge::{KeptPlace, entry_place};
use crate::state_db::{StaleRanges, StateDb};

/// What the wipe did with one placeholder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wiped {
    /// Emptied at the current version's size; the row names the current version. The next open fetches it. `kept`: it
    /// is pinned, so the pass fetches it again.
    Emptied { kept: bool },
    /// Not now; the word says why. The next tick tries again.
    Later(&'static str),
}

/// At most this many marked placeholders are looked at by one [`sweep_marked_now`].
const MARKED_PER_PASS: usize = 1024;

/// Every tick, paused or offline too: the placeholders a fetch marked (`STALE_RANGES`) are emptied, since no open of
/// one succeeds before that. It needs no pull: the mark came from the server's own answer. Returns the kept files among
/// them, to fetch again.
pub fn sweep_marked_now(sync_root: &Path) -> Vec<KeptPlace> {
    let mut refetch = Vec::new();
    let Some(bridge) = super::bridge() else {
        return refetch;
    };
    let marked = match bridge.db().list_marked_stale_ranges(MARKED_PER_PASS) {
        Ok(marked) => marked,
        Err(e) => {
            tracing::warn!(error = %e, "stale ranges: the marked files could not be read; next tick retries");
            return refetch;
        }
    };
    let mut emptied = 0usize;
    for stale in marked {
        if bridge.is_revoked() || bridge.is_stopping() {
            break;
        }
        let Some(place) = entry_place(bridge.db(), sync_root, &stale.file_id, &stale.path) else {
            continue;
        };
        if let Wiped::Emptied { kept } = wipe(bridge.db(), &stale, &place) {
            emptied += 1;
            if kept {
                refetch.push(KeptPlace {
                    file_id: stale.file_id,
                    place,
                });
            }
        }
    }
    if emptied > 0 {
        tracing::info!(emptied, "stale ranges: marked placeholders emptied");
    }
    refetch
}

/// The person asked for `file_id` again ([`super::fill_guard::ask_for_it_again`]): its placeholder is emptied now and the
/// whole file fetched. When it cannot be now (a program has it open, or the start-up guard is not done), the pass of the
/// next ticks empties it, and the next open fetches it.
pub fn empty_and_fetch(sync_root: &Path, file_id: &str) {
    let (Some(bridge), Some(runtime)) = (super::bridge(), super::runtime()) else {
        return;
    };
    if bridge.is_revoked() || bridge.is_stopping() || !crate::unknown_check::STARTUP_GUARD.allows_freeing() {
        return;
    }
    let marked = bridge.db().list_marked_stale_ranges(usize::MAX).unwrap_or_default();
    let Some(stale) = marked.into_iter().find(|stale| stale.file_id == file_id) else {
        return;
    };
    let Some(place) = entry_place(bridge.db(), sync_root, &stale.file_id, &stale.path) else {
        return;
    };
    if matches!(wipe(bridge.db(), &stale, &place), Wiped::Emptied { .. }) {
        runtime.spawn_blocking(move || {
            if let Err(e) = super::placeholders::hydrate_placeholder(&place) {
                tracing::warn!(error = %e, "discard and download again: the new download failed");
            }
        });
    }
}

/// Empty `stale`'s placeholder at `path` (see the module doc).
pub fn wipe(db: &StateDb, stale: &StaleRanges, path: &Path) -> Wiped {
    let Some(seq_before) = crate::engine_bridge::content_seq_for_wipe(db, &stale.file_id) else {
        return Wiped::Later("fetch_in_flight");
    };
    // LD-0113 Amendment 7: a read-only Backups file is changed by the engine too; the attribute is set again after.
    let _read_only = super::read_only::Lifted::new(path);
    const SHARING_VIOLATION: i32 = 32;
    let _scope = crate::no_fetch_scope::enter(&[stale.file_id.as_str()]);
    let file = match super::placeholders::open_exclusive_without_data(path) {
        Ok(file) => file,
        Err(e) if e.raw_os_error() == Some(SHARING_VIOLATION) => return Wiped::Later("in_use"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Wiped::Later("missing"),
        Err(_) => return Wiped::Later("open"),
    };
    // Only RANGES: a copy wholly on disk with no agreed content is not known to be the server's bytes, and the app
    // never empties such a copy (as Free up space refuses it, `local_bytes_agreed`).
    if super::placeholders::held_fully_on_disk(&file) {
        return Wiped::Later("whole");
    }
    let marked = super::fill_guard::marked_by_the_engine(db, &file, &stale.file_id);
    let handle = HANDLE(file.as_raw_handle());
    // SAFETY: `handle` is `file`'s, open for the whole call.
    let (outcome, pin_lost) = unsafe { wipe_under(db, stale, handle, seq_before, marked) };
    drop(file);
    // A pin the handle could not put back: by path, else recorded for the sweep to retry (`cf_pin_restore`).
    keep_lost_pin(db, &stale.file_id, pin_lost.filter(|pin| !set_pin_by_path(path, *pin)));
    outcome
}

/// Steps 1 (again) to 5 under `handle`, and the pin that could not be put back through it. `marked`: only the engine
/// marked the placeholder not in sync.
///
/// SAFETY: `handle` must be open (exclusively) for the whole call.
unsafe fn wipe_under(
    db: &StateDb,
    stale: &StaleRanges,
    handle: HANDLE,
    seq_before: i64,
    marked: bool,
) -> (Wiped, Option<CF_PIN_STATE>) {
    if crate::engine_bridge::content_seq_for_wipe(db, &stale.file_id) != Some(seq_before) {
        return (Wiped::Later("fetch_since"), None);
    }
    if identity_of_handle(handle).as_deref() != Some(stale.file_id.as_bytes()) {
        return (Wiped::Later("identity"), None);
    }
    let kept = match standard_info(handle) {
        None => return (Wiped::Later("info"), None),
        // Nothing on disk: populate gives it the current identity (no wipe needed).
        Some((_, 0)) => return (Wiped::Later("empty"), None),
        Some((pin, _)) => pin == CF_PIN_STATE_PINNED,
    };
    // SAFETY: `handle` is open for the call.
    if kept && !unsafe { set_pin(handle, CF_PIN_STATE_UNSPECIFIED) } {
        return (Wiped::Later("pinned"), None);
    }
    // SAFETY: `handle` is open.
    let emptied = unsafe { empty_under(db, stale, handle, seq_before, kept, marked) };
    // SAFETY: `handle` is open.
    let pin_lost = (kept && !unsafe { set_pin(handle, CF_PIN_STATE_PINNED) }).then_some(CF_PIN_STATE_PINNED);
    (emptied, pin_lost)
}

/// Steps 3 to 5, on a placeholder that is not pinned.
///
/// SAFETY: as [`wipe_under`].
unsafe fn empty_under(
    db: &StateDb,
    stale: &StaleRanges,
    handle: HANDLE,
    seq_before: i64,
    kept: bool,
    marked: bool,
) -> Wiped {
    // SAFETY: `handle` is open.
    let set_in_sync = |state| unsafe { CfSetInSyncState(handle, state, CF_SET_IN_SYNC_FLAG_NONE, None) };
    if marked && set_in_sync(CF_IN_SYNC_STATE_IN_SYNC).is_err() {
        return Wiped::Later("in_sync");
    }
    let not_emptied = |why| {
        if marked && set_in_sync(CF_IN_SYNC_STATE_NOT_IN_SYNC).is_err() {
            tracing::warn!(file_id = %stale.file_id, "stale ranges: not emptied, and the mark could not be put back; next tick retries");
        }
        Wiped::Later(why)
    };
    // SAFETY: `handle` is open; offset 0, length -1 is the whole file. Not in sync (a write): refused, kept.
    if unsafe { CfDehydratePlaceholder(handle, 0, -1, CF_DEHYDRATE_FLAG_NONE, None) }.is_err() {
        return not_emptied("dehydrate");
    }
    match standard_info(handle) {
        Some((_, 0)) => {}
        _ => return not_emptied("still_on_disk"),
    }
    // The bytes are gone: a failure here leaves the older length, which the first fetch corrects (a failed fetch,
    // then a resize), so it is logged, not undone.
    // SAFETY: `handle` is open.
    if let Err(e) = unsafe { super::placeholders::set_emptied_metadata(handle, stale.size_bytes, stale.modified_at) } {
        tracing::warn!(file_id = %stale.file_id, error = %e, "stale ranges: emptied, but the new size was not set");
    }
    match db.record_stale_ranges_wiped(stale, seq_before) {
        Ok(true) => Wiped::Emptied { kept },
        // The placeholder is empty whatever the row says: with nothing on disk the next session serves the current
        // version (`range_prep`), and populate records its identity.
        Ok(false) => {
            tracing::warn!(file_id = %stale.file_id, "stale ranges: emptied, but the row had moved");
            Wiped::Later("row_moved")
        }
        Err(e) => {
            tracing::warn!(file_id = %stale.file_id, error = %e, "stale ranges: emptied, but the row was not written");
            Wiped::Later("row")
        }
    }
}
