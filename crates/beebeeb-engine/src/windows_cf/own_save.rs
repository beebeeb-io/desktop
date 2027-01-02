//! Drive-complete win-04, Windows: the copy in the sync folder follows a save made in the app.
//!
//! A save made in the app's editor is durable the moment it is accepted: its bytes are in a staged copy on this PC
//! and its upload is queued. On Windows the engine is the provider of the copy in the sync folder, and nothing made
//! that copy follow the provider's own save: it kept the older bytes until a pass built for another device's change
//! emptied it, half a minute or more later, never while offline, and reading it then cost a download of what this PC
//! had just uploaded.
//!
//! Here the place takes the save at once, by the provider's own means. The engine never writes file content into the
//! sync folder and never renames there, so no step can leave a torn file or a missing name:
//!
//! 1. [`bind`], right after the accept. Under ONE exclusive handle, in the order the stale-copy refresh measured
//!    (`stale_copy.rs`): the placeholder is this row's; its bytes, read through that handle, are the agreed content
//!    (the server holds them) or this PC's previous unsent save (its own staged copy or the server holds them); the
//!    save is still queued; then the placeholder is emptied, given the save's size and time, and the row records the
//!    save (`place_writes`). Bytes that are anything else are a change: nothing is touched.
//! 2. While the record stands, a fetch of the file is served the save's staged copy ([`serve`], called first by the
//!    FETCH_DATA callback): no request, so it works offline. A place that held bytes, or is kept on this PC, is
//!    fetched at once, so the path holds the saved bytes again within the same second. Bytes served this way are
//!    marked NOT in sync: the server does not hold them yet.
//! 3. The landing of that save takes the record in its own transaction: the bytes are the agreed content of the
//!    version that landed, and [`after_landing`] marks them in sync.
//! 4. A save that left the queue without landing (refused as stale and settled by the person or the editor) leaves a
//!    record no upload carries: [`sweep`], every tick, puts the place back to the row's version by the same step.
//!    The save's bytes are the editor's (or were kept by the decision that dropped it); bytes changed on top of them
//!    are a change and stay. While the row still has that save's size and time and the file list is asked for again,
//!    the place waits for it.
//!
//! 5. What the engine placed it reads back ([`verify`]): right after its own fetch, after the landing, and every tick
//!    until it could. With the save's record the engine keeps the size and write time it left on the placeholder
//!    (`own_placements`, `state_db/place_writes.rs`). While the file still has them nobody else has written to it,
//!    so bytes there that are not the save's are the engine's own failed placement: never the person's change
//!    (`engine_bridge::sync_folder_content` answers `OwnPlacement`, so the watcher never sends them), and handed to
//!    the poison step, which empties the copy under the same key (`poison.rs`) so its next open fetches it afresh.
//!    The record stays until a read-back finds the copy whole or someone else's (the landing sets the row back to
//!    `Local` before the poison step may have emptied it).
//!    (The data loss of 2026-12-17: a save smaller than the copy before it left the last page of the placed bytes
//!    as zeros, see `placeholders::set_emptied_metadata`; the landing took those bytes for the save's, and the
//!    watcher then sent them as the person's edit.)
//!
//! A place that cannot be taken (open in another program, a change, a plain file) is left exactly as it is; the save
//! goes through the queue all the same, and [`after_landing`] runs the stale-copy refresh for that one file right
//! after its landing instead of at a later tick.
//!
//! Must not: log a name, a path or a byte.

use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::CloudFilters::*;

use super::poison::{keep_lost_pin, set_pin, set_pin_by_path, standard_info};
use crate::callback_gate::CallbackLease;
use crate::engine_bridge::EngineBridge;
use crate::state_db::{DeadPlaceWrite, PlaceRecorded, PlaceWrite, StateDb};

/// A save larger than this does not take its place: a fetch of the place reads the staged copy whole. (The editors
/// that save in the app hold documents; anything larger follows after its landing, as before.)
pub const MAX_BYTES: i64 = 256 * 1024 * 1024;

const SHARING_VIOLATION: i32 = 32;

/// How often, and how far apart, [`follow`] tries a place that is open elsewhere.
const IN_USE_TRIES: u32 = 5;
const IN_USE_WAIT: std::time::Duration = std::time::Duration::from_millis(300);

/// What [`take`] is asked of one placeholder.
struct Take<'a> {
    file_id: &'a str,
    /// The SHA-256 of bytes the place may lose: each is held elsewhere (the server, a staged copy on this PC) or was
    /// given up by the person.
    gives_up: &'a [&'a str],
    /// The size and time the emptied placeholder carries.
    size_bytes: i64,
    modified_at: i64,
}

/// What [`take`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Took {
    /// The placeholder holds nothing and carries the new size and time; the caller's record step ran. `had_bytes`:
    /// it held bytes before; `kept`: it is pinned, as its handle read it.
    Emptied { had_bytes: bool, kept: bool },
    /// Its bytes are none of `gives_up`: a change, left exactly as it is.
    Changed,
    /// Not this row's placeholder (a plain file, another file's): nothing here is the engine's to change.
    NotOurs,
    /// Not now; the word says why. Nothing the person has was changed.
    Later(&'static str),
}

/// What a failed change step put back through the handle.
#[derive(Default)]
struct Undo {
    failed: bool,
    not_in_sync: bool,
    pin_lost: Option<CF_PIN_STATE>,
}

/// Empty the placeholder at `path` and give it `ask`'s size and time, under ONE exclusive handle (see the module
/// doc). `still_wanted` is asked after every check and before any change (`Some(word)`: not any more); `record` runs
/// once the placeholder is empty and resized, before its pin goes back (a fetch the pin starts then finds the record).
/// It is given the content key the placeholder has then, read through the handle (`None`: it could not be read).
fn take(
    db: &StateDb,
    ask: &Take<'_>,
    path: &Path,
    still_wanted: &mut dyn FnMut() -> Option<&'static str>,
    record: &mut dyn FnMut(Option<(i64, i64)>),
) -> Took {
    if super::refuse_alias(path).is_err() {
        return Took::Later("alias");
    }
    // This process's own fetch of the file is refused while the handle is held (task 2284 A1.2), and the open below
    // is never a fetch: a placeholder not wholly on disk is opened without data access.
    let _scope = crate::no_fetch_scope::enter(&[ask.file_id]);
    // LD-0113 Amendment 7: a read-only Backups file is changed by the engine too; the attribute is set again after.
    let _read_only = super::read_only::Lifted::new(path);
    let wholly = super::placeholders::fully_on_disk(path);
    let opened = if wholly {
        super::placeholders::open_exclusive_without_write_data(path)
    } else {
        super::placeholders::open_exclusive_without_data(path)
    };
    let mut file = match opened {
        Ok(file) => file,
        Err(e) if e.raw_os_error() == Some(SHARING_VIOLATION) => return Took::Later("in_use"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Took::Later("missing"),
        Err(_) => return Took::Later("open"),
    };
    let mut undo = Undo::default();
    // SAFETY: the handle belongs to `file`, open for the whole call; `file` is closed right after, before anything
    // below opens the path again.
    let outcome = unsafe {
        let handle = HANDLE(file.as_raw_handle());
        take_under(ask, handle, &mut file, wholly, still_wanted, record, &mut undo)
    };
    drop(file);
    if undo.failed && !undo.not_in_sync {
        // A change step failed and NOT_IN_SYNC could not be put back through the handle: by path, so what is left on
        // disk is never left marked in sync (LD-0105 I6). Agreed bytes are marked in sync again by the stamp pass.
        let _ = super::placeholders::mark_not_in_sync_path(path);
    }
    // A pin the handle could not put back: by path, else recorded for the sweep to retry (`cf_pin_restore`).
    keep_lost_pin(
        db,
        ask.file_id,
        undo.pin_lost.filter(|pin| !set_pin_by_path(path, *pin)),
    );
    outcome
}

/// A change step failed while the placeholder held bytes: NOT_IN_SYNC, then the pin, through the handle, before it
/// is released (LD-0105 step 6).
///
/// SAFETY: `handle` is open.
unsafe fn fail(handle: HANDLE, step: &'static str, pin: CF_PIN_STATE, held_bytes: bool, undo: &mut Undo) -> Took {
    undo.failed = held_bytes;
    // SAFETY: the caller's contract; both calls only set state on the handle.
    unsafe {
        if held_bytes {
            undo.not_in_sync =
                CfSetInSyncState(handle, CF_IN_SYNC_STATE_NOT_IN_SYNC, CF_SET_IN_SYNC_FLAG_NONE, None).is_ok();
        }
        if pin != CF_PIN_STATE_UNSPECIFIED && !set_pin(handle, pin) {
            undo.pin_lost = Some(pin);
        }
    }
    Took::Later(step)
}

/// The steps under `handle`, in the stale-copy refresh's order (`engine_bridge::REFRESH_ORDER`): identity, bytes,
/// the row, the pin read, unpin, in sync, dehydrate, verify empty, the new size and time, the row's record, the pin.
///
/// SAFETY: `handle` must be `file`'s, open (exclusively) for the whole call; every step goes through it.
unsafe fn take_under(
    ask: &Take<'_>,
    handle: HANDLE,
    file: &mut std::fs::File,
    wholly: bool,
    still_wanted: &mut dyn FnMut() -> Option<&'static str>,
    record: &mut dyn FnMut(Option<(i64, i64)>),
    undo: &mut Undo,
) -> Took {
    // Whose placeholder this is, and how much of it is on this PC.
    let on_disk = match super::placeholders::read_standard_info(handle) {
        Ok(Some((identity, on_disk))) if identity == ask.file_id.as_bytes() => on_disk,
        Ok(_) => return Took::NotOurs,
        Err(_) => return Took::Later("info"),
    };
    if wholly {
        // Review F9 (as `stamp_if_agreed`): wholly on disk, read through the handle that then reads the bytes.
        if !super::placeholders::held_fully_on_disk(file) {
            return Took::Later("not_wholly_on_disk");
        }
        match super::stale_copy::hash_through(file) {
            Some(hash) if ask.gives_up.iter().any(|given| *given == hash) => {}
            Some(_) => return Took::Changed,
            None => return Took::Later("read"),
        }
    } else if on_disk != 0 {
        // Some of it is on disk: its bytes cannot be checked without fetching the rest.
        return Took::Later("partly_on_disk");
    }
    if let Some(word) = still_wanted() {
        return Took::Later(word);
    }
    let Some((pin, _)) = standard_info(handle) else {
        return Took::Later("info");
    };
    let had_bytes = wholly && on_disk != 0;
    // SAFETY (every call below): `handle` is open.
    // A pinned placeholder refuses to dehydrate (`0x80070188`); the pin goes back last, as it was.
    if pin != CF_PIN_STATE_UNSPECIFIED && !unsafe { set_pin(handle, CF_PIN_STATE_UNSPECIFIED) } {
        return unsafe { fail(handle, "unpin", pin, had_bytes, undo) };
    }
    if had_bytes {
        // A placeholder not in sync refuses to dehydrate (`0x80070179`). Only the connected provider may set it.
        if unsafe { CfSetInSyncState(handle, CF_IN_SYNC_STATE_IN_SYNC, CF_SET_IN_SYNC_FLAG_NONE, None) }.is_err() {
            return unsafe { fail(handle, "in_sync", pin, true, undo) };
        }
        // Offset 0, length -1 is the whole file.
        if unsafe { CfDehydratePlaceholder(handle, 0, -1, CF_DEHYDRATE_FLAG_NONE, None) }.is_err() {
            return unsafe { fail(handle, "dehydrate", pin, true, undo) };
        }
        match standard_info(handle) {
            Some((_, 0)) => {}
            Some(_) => return unsafe { fail(handle, "still_on_disk", pin, true, undo) },
            None => return unsafe { fail(handle, "verify", pin, true, undo) },
        }
    }
    // The placeholder holds nothing now. Without its new size nothing may be recorded for it: a fetch would be
    // answered against the older length. It stays an empty placeholder of the version it was (the next fetch of it
    // corrects the length, `callbacks.rs`), with its pin. The size goes in with the dehydrate flag, whether the
    // placeholder held bytes a moment ago or was freed long before (`placeholders::set_emptied_metadata`: without it
    // the next fetch of a smaller save lost its last page).
    if let Err(e) = unsafe { super::placeholders::set_emptied_metadata(handle, ask.size_bytes, ask.modified_at) } {
        tracing::warn!(file_id = %ask.file_id, error = %e, reason = "metadata", "own save: the place is empty, but its new size was not set");
        if pin != CF_PIN_STATE_UNSPECIFIED && !unsafe { set_pin(handle, pin) } {
            undo.pin_lost = Some(pin);
        }
        return Took::Later("metadata");
    }
    // The size and write time the placeholder has now: nobody else can have written (the handle is exclusive).
    record(super::poison::key_of_handle(handle));
    if pin != CF_PIN_STATE_UNSPECIFIED && !unsafe { set_pin(handle, pin) } {
        undo.pin_lost = Some(pin);
    }
    Took::Emptied {
        had_bytes,
        kept: pin == CF_PIN_STATE_PINNED,
    }
}

/// What [`bind`] did with the place of one save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    /// The place carries the save: it holds nothing, has the save's size and time, and a fetch of it is served the
    /// save. `fetch`: it held bytes or is kept on this PC, so the caller fetches it now.
    Taken { fetch: bool },
    /// The save landed while the place was taken: the place is an empty copy of the version it became. `fetch`: as
    /// for `Taken` (the server serves it).
    Landed { fetch: bool },
    /// The place holds bytes that are neither the agreed content nor this PC's previous unsent save: a change. It
    /// is left exactly as it is.
    Changed,
    /// Nothing of this row's is at the path (a plain file another program left by replacing the file).
    NotOurs,
    /// Not taken; the word says why (`in_use`, `partly_on_disk`, `not_queued`, a failed step whose state was put
    /// back). The place follows after the landing.
    Later(&'static str),
}

/// The place at `path` takes `write` (the save queued as `op_id`): see the module doc, step 1.
pub fn bind(db: &StateDb, write: &PlaceWrite, op_id: &str, path: &Path) -> Bound {
    // What the place may hold and lose: the agreed content (the server holds it), and the bytes of this PC's
    // previous save in this place (its own staged copy holds them until it lands, the server after). The agreed content
    // of a copy that is behind its row and noted as the only one (`only_here`) is not the server's: it stays.
    let agreed = db
        .get_file_contract_state(&write.file_id)
        .ok()
        .flatten()
        .filter(|contract| {
            contract.local_base_version == contract.current_version
                || !db.stays_without_a_list(&write.file_id).unwrap_or(true)
        })
        .and_then(|contract| contract.local_hash);
    let previous = db.place_write(&write.file_id).ok().flatten().map(|place| place.hash);
    let gives_up: Vec<&str> = agreed.iter().chain(previous.iter()).map(String::as_str).collect();
    let mut recorded = None;
    let took = take(
        db,
        &Take {
            file_id: &write.file_id,
            gives_up: &gives_up,
            size_bytes: write.size_bytes,
            modified_at: write.modified_at,
        },
        path,
        // Only a save that is still queued takes the place: one that landed or was dropped meanwhile has no staged
        // copy to serve.
        &mut || match db.get_operation(op_id) {
            Ok(Some(_)) => None,
            Ok(None) => Some("not_queued"),
            Err(_) => Some("row"),
        },
        // Without the key the placement could never be told from a change: nothing is recorded, and the emptied
        // place is the server's to fill.
        &mut |placed| recorded = placed.and_then(|placed| db.record_place_write(write, placed).ok()),
    );
    match (took, recorded) {
        (Took::Emptied { had_bytes, kept }, Some(PlaceRecorded::Bound)) => Bound::Taken {
            fetch: had_bytes || kept,
        },
        (Took::Emptied { had_bytes, kept }, Some(PlaceRecorded::Landed)) => Bound::Landed {
            fetch: had_bytes || kept,
        },
        // Emptied, resized, and the row could not be written: an empty placeholder with no record. Its next fetch
        // is the server's, which corrects the length.
        (Took::Emptied { .. }, None) => Bound::Later("record"),
        (Took::Changed, _) => Bound::Changed,
        (Took::NotOurs, _) => Bound::NotOurs,
        (Took::Later(word), _) => Bound::Later(word),
    }
}

/// A save made in the app was accepted: its staged copy is durable and its upload `op_id` (write `write_id`) is
/// queued. Its place takes it now ([`bind`]), and is fetched at once when it held bytes or is kept. Blocking (a hash
/// of the place, a fetch): off the save's thread and off the async workers.
pub fn follow(db: &StateDb, sync_root: &Path, file_id: &str, op_id: &str, write_id: &str, hash: &str, size_bytes: i64) {
    // Freeing work waits for the start-up guard's pass, as the stale-copy pass does (spec U4).
    // (A word reaches the app's log file only when a log call holds it, `log_file/vocabulary.txt`: the words of
    // these lines are written out at the call.)
    if size_bytes > MAX_BYTES {
        tracing::info!(file_id = %file_id, place = "too_large", "own save: the copy in the sync folder follows after the landing");
        return;
    }
    if !crate::unknown_check::STARTUP_GUARD.allows_freeing() {
        tracing::info!(file_id = %file_id, place = "start_up_pass", "own save: the copy in the sync folder follows after the landing");
        return;
    }
    let Ok(Some(row)) = db.get_file(file_id) else {
        return;
    };
    let Ok(place) = crate::engine_bridge::try_entry_place(db, sync_root, file_id, &row.path) else {
        return;
    };
    let bound = match db.get_operation(op_id) {
        Ok(Some(op)) => {
            let Some(payload_path) = op.payload_path else {
                return;
            };
            let write = PlaceWrite {
                file_id: file_id.to_string(),
                write_id: write_id.to_string(),
                hash: hash.to_string(),
                payload_path,
                size_bytes,
                // The row's time is the save's (the accept wrote it).
                modified_at: row.modified_at,
            };
            // Open elsewhere for a moment (the indexer, a virus scan, Explorer reading its columns): tried again,
            // briefly. A program that holds the file (Word, LibreOffice) still holds it after that, and its place
            // follows after the landing.
            let mut bound = bind(db, &write, op_id, &place);
            for _ in 1..IN_USE_TRIES {
                if bound != Bound::Later("in_use") {
                    break;
                }
                std::thread::sleep(IN_USE_WAIT);
                bound = bind(db, &write, op_id, &place);
            }
            bound
        }
        Ok(None) => Bound::Later("not_queued"),
        Err(_) => return,
    };
    match bound {
        // A step failed (what it changed was put back): the place follows after the landing, and the log says
        // which step.
        Bound::Later(word) if !matches!(word, "in_use" | "not_queued" | "missing" | "partly_on_disk") => {
            tracing::warn!(
                file_id = %file_id,
                reason = match word {
                    "unpin" => "unpin",
                    "in_sync" => "in_sync",
                    "dehydrate" => "dehydrate",
                    "still_on_disk" => "still_on_disk",
                    "verify" => "verify",
                    "metadata" => "metadata",
                    "record" => "record",
                    "not_wholly_on_disk" => "not_wholly_on_disk",
                    "open" => "open",
                    "info" => "info",
                    "read" => "read",
                    "row" => "row",
                    "alias" => "alias",
                    _ => "step",
                },
                "own save: the copy in the sync folder was not taken; it follows after the landing"
            )
        }
        _ => tracing::info!(
            file_id = %file_id,
            place = match bound {
                Bound::Taken { fetch: true } => "taken_fetch",
                Bound::Taken { fetch: false } => "taken",
                Bound::Landed { .. } => "landed",
                Bound::Changed => "changed",
                Bound::NotOurs => "not_a_placeholder",
                Bound::Later("in_use") => "in_use",
                Bound::Later("not_queued") => "not_queued",
                Bound::Later("missing") => "missing",
                Bound::Later("partly_on_disk") => "partly_on_disk",
                Bound::Later(_) => "later",
            },
            "own save: the copy in the sync folder"
        ),
    }
    match bound {
        Bound::Taken { fetch: true } | Bound::Landed { fetch: true } => fetch(db, &place, file_id),
        // Already landed (a small file on a fast line): the place follows the landing's own way, now.
        Bound::Later("not_queued") if matches!(db.landed_write_version(write_id), Ok(Some(_))) => {
            after_landing(db, sync_root, file_id, false, None)
        }
        _ => {}
    }
}

/// Fetch the placeholder at `place` now (it holds nothing): the FETCH_DATA callback serves it, from the save's
/// staged copy while its record stands. What that put there is read back at once ([`verify`]).
fn fetch(db: &StateDb, place: &Path, file_id: &str) {
    if let Err(e) = super::placeholders::hydrate_placeholder(place) {
        tracing::warn!(
            file_id = %file_id,
            reason = crate::engine_bridge::error_category(e.as_ref()),
            "own save: the copy in the sync folder was not fetched; its next open fetches it"
        );
        return;
    }
    verify(db, file_id, place);
}

/// What [`verify`] found at a place the engine gave a save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verified {
    /// No placement of the engine's own waits to be read back.
    NoRecord,
    /// The place holds the save whole (or content the engine has agreed with the server on since): its record is
    /// gone, and from here on other bytes are a change.
    Whole,
    /// Someone else wrote to the file since the engine placed it (its size or write time moved), or the path holds
    /// a file that is not this row's placeholder: theirs, judged as any change. The record is gone.
    Theirs,
    /// The engine's own bytes, and not the save's: handed to the poison step, which empties the copy while it
    /// still has that size and write time. The record STAYS until a later read-back finds the copy whole (emptied
    /// and fetched again) or someone else's: the landing sets the row back to `Local` meanwhile, and only the record
    /// keeps those bytes from being judged a change (`sync_folder_content`).
    Failed,
    /// Not now; the word says why. The record stands.
    Later(&'static str),
}

/// Read back what the engine placed at `path` for `file_id` (the module doc, step 5), under ONE exclusive handle:
/// while it is open nobody else has the file open, and every handle that wrote and closed moved the write time.
/// Blocking (a hash of the place).
pub(super) fn verify(db: &StateDb, file_id: &str, path: &Path) -> Verified {
    let own = match db.own_placement(file_id) {
        Ok(Some(own)) => own,
        Ok(None) => return Verified::NoRecord,
        Err(_) => return Verified::Later("row"),
    };
    // A failed placement handed to the poison step: the copy is the poison step's until it has emptied it.
    match db.poison(file_id) {
        Ok(None) => {}
        Ok(Some(_)) => return Verified::Later("poisoned"),
        Err(_) => return Verified::Later("row"),
    }
    if super::refuse_alias(path).is_err() {
        return Verified::Later("alias");
    }
    // This process's own fetch of the file is refused while the handle is held (task 2284 A1.2).
    let _scope = crate::no_fetch_scope::enter(&[file_id]);
    // Nothing to read back before the place is wholly on disk; the open below would fetch the rest of it.
    if !super::placeholders::fully_on_disk(path) {
        return Verified::Later("not_wholly_on_disk");
    }
    let mut file = match super::placeholders::open_exclusive_without_write_data(path) {
        Ok(file) => file,
        Err(e) if e.raw_os_error() == Some(SHARING_VIOLATION) => return Verified::Later("in_use"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Verified::Later("missing"),
        Err(_) => return Verified::Later("open"),
    };
    let forget = |verified: Verified| match db.forget_own_placement(file_id, &own.hash) {
        Ok(_) => verified,
        Err(_) => Verified::Later("row"),
    };
    let handle = HANDLE(file.as_raw_handle());
    match super::placeholders::read_standard_info(handle) {
        Ok(Some((identity, _))) if identity == file_id.as_bytes() => {}
        // A plain file a program left by replacing the file, or another file's placeholder: nothing of the
        // engine's placement is at the path.
        Ok(_) => return forget(Verified::Theirs),
        Err(_) => return Verified::Later("info"),
    }
    if !super::placeholders::held_fully_on_disk(&file) {
        return Verified::Later("not_wholly_on_disk");
    }
    let placed = (own.write_ticks, own.size_bytes);
    match super::poison::key_of_handle(handle) {
        Some(key) if key == placed => {}
        Some(_) => return forget(Verified::Theirs),
        None => return Verified::Later("info"),
    }
    let Some(hash) = super::stale_copy::hash_through(&mut file) else {
        return Verified::Later("read");
    };
    drop(file);
    // The save; or content the server's own fetch put there since and read back (another version of this very
    // size, fetched into a place the save never reached).
    let agreed = || match db.get_file_contract_state(file_id) {
        Ok(Some(contract)) => contract
            .local_hash
            .or_else(|| db.fetched_content(file_id).ok().flatten().and_then(|(_, hash)| hash)),
        _ => None,
    };
    if hash == own.hash || agreed().as_deref() == Some(hash.as_str()) {
        return forget(Verified::Whole);
    }
    tracing::warn!(
        file_id = %file_id,
        reason = "bytes",
        "own save: the copy in the sync folder does not hold the save it was given; it is emptied, never sent"
    );
    // Not in sync and fetch-refused until the poison step has emptied it, which it does only while the file still
    // has the key the engine left on it. The record stays: the row reads Error now, but the save's landing sets it
    // back to Local, and the record is what keeps these bytes from ever being sent as a change.
    super::poison::poison_now(db, file_id, path, "own_save_bytes", Some(placed));
    Verified::Failed
}

/// An upload of `file_id` landed. `place_holds_it`: the bytes at its place are the version that landed (the place
/// held the save, or the upload was sent from the place): they are marked in sync now, and a plain file a program
/// left by replacing the file becomes the row's placeholder again (`stamp_if_agreed`); the stamp pass would do both
/// at a later tick. Otherwise (a save made in the app whose place could not be taken) the stale-copy refresh runs
/// for this one file now. `sent`: the modified time and size of the copy that was sent, when it was made from the file
/// at the place; a file that cannot be marked now, as a program has it open, is noted with them for the next start
/// (`after_a_stop`). Blocking: off the async workers.
pub fn after_landing(db: &StateDb, sync_root: &Path, file_id: &str, place_holds_it: bool, sent: Option<(i64, i64)>) {
    let Ok(Some(row)) = db.get_file(file_id) else {
        return;
    };
    // Deleted before the save landed: what is at its path now is not this item's.
    if row.status == crate::state_db::FileStatus::Trashing {
        return;
    }
    let Ok(place) = crate::engine_bridge::try_entry_place(db, sync_root, file_id, &row.path) else {
        return;
    };
    // Its entry was thrown away (at an old name, or with a folder) while the upload waited: once a full walk finds none
    // either, it is only online and gets one again.
    if row.status == crate::state_db::FileStatus::Local
        && matches!(super::placeholders::platform_view(&place), crate::unknown_check::PlatformView::Missing)
    {
        if let Some(bridge) = super::bridge() {
            bridge.note_missing_after_upload(file_id);
        }
        return;
    }
    if place_holds_it {
        // What the engine placed is read back before it is taken for the version that landed.
        if matches!(
            verify(db, file_id, &place),
            Verified::Failed | Verified::Later("poisoned")
        ) {
            return;
        }
        let stamped = super::placeholders::stamp_if_agreed(db, file_id, &place);
        let marked =
            matches!(stamped, Ok(true)) || super::placeholders::placeholder_in_sync(&place) == Some(true);
        if !marked && let Some(sent) = sent {
            super::upload_finalization::note_sent_with(db, file_id, sent);
        }
        match stamped {
            Ok(true) => {}
            // Not marked: it may hold a save made while this upload waited or was sent. No change names the file again,
            // so it is judged now, as after a close.
            Ok(false) if !marked => {
                if let Some(events) = super::notify_sender() {
                    let _ = events.send(crate::watcher::NotifyEvent::CloseCompletion(place));
                }
            }
            Ok(false) => {}
            Err(e) => tracing::warn!(
                file_id = %file_id,
                reason = crate::engine_bridge::error_category(e.as_ref()),
                "own save: after its landing the copy in the sync folder was not marked in sync; a later pass marks it"
            ),
        }
        return;
    }
    if !crate::unknown_check::STARTUP_GUARD.allows_freeing() {
        return;
    }
    let Ok(Some(copy)) = db.stale_agreed_copy(file_id) else {
        return;
    };
    let refreshed = super::stale_copy::refresh(db, &copy, &place);
    tracing::info!(file_id = %file_id, outcome = ?refreshed, "own save: the copy in the sync folder after its landing");
    if let super::stale_copy::Refreshed::Emptied { kept } = refreshed
        && (kept || copy.pinned)
    {
        fetch(db, &place, file_id);
    }
}

/// What [`revert`] did with the place of a save that is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reverted {
    /// The place holds nothing and carries the row's size and time; the record is gone. `kept`: fetch it again.
    Emptied { kept: bool },
    /// The record is gone and the place was left as it is (a change on top of the save, a plain file, a partly
    /// fetched copy handed to the poison step).
    Forgotten(&'static str),
    /// Not now.
    Later(&'static str),
}

/// The place of `dead` goes back to the row's version (the module doc, step 4).
pub(super) fn revert(db: &StateDb, dead: &DeadPlaceWrite, path: &Path) -> Reverted {
    let file_id = dead.write.file_id.as_str();
    let gives_up = [dead.write.hash.as_str()];
    let mut done = false;
    let took = take(
        db,
        &Take {
            file_id,
            gives_up: &gives_up,
            size_bytes: dead.current_size_bytes,
            modified_at: dead.current_modified_at,
        },
        path,
        // Still the record of a save nothing carries, with nothing else queued for the file.
        &mut || match db.list_dead_place_writes() {
            Ok(now) if now.iter().any(|other| other.write == dead.write) => None,
            Ok(_) => Some("moved"),
            Err(_) => Some("row"),
        },
        &mut |_| {
            done = db
                .record_place_write_reverted(&dead.write, dead.current_size_bytes)
                .unwrap_or(false)
        },
    );
    let forget = |why: &'static str| match db.forget_place_write(file_id, &dead.write.write_id) {
        Ok(_) => Reverted::Forgotten(why),
        Err(_) => Reverted::Later("row"),
    };
    match took {
        Took::Emptied { kept, .. } if done => Reverted::Emptied { kept },
        Took::Emptied { .. } => Reverted::Later("record"),
        // The engine's own failed placement of that save, being emptied by the poison step: the place goes back
        // once it holds nothing.
        Took::Changed if !matches!(db.poison(file_id), Ok(None)) => Reverted::Later("poisoned"),
        // Bytes that are not the save's: a change made on top of it. The scan judges them as any change (and never
        // as one while they are the engine's own placement, `sync_folder_content`).
        Took::Changed => forget("changed"),
        Took::NotOurs => forget("not_a_placeholder"),
        // A fetch of the save was cut off and its staged copy is gone: bytes of an attempt that did not finish. The
        // poison step empties them (LD-0105 S6), as after any failed fetch.
        Took::Later("partly_on_disk") => {
            super::poison::poison_now(db, file_id, path, "own_save_gone", super::poison::content_key(path));
            forget("partly_on_disk")
        }
        Took::Later(word) => Reverted::Later(word),
    }
}

/// Every tick: the places whose recorded save left the queue without landing go back to their row's version.
/// Returns the kept files among them (`(file id, place)`), for the tick's kept fetch. Blocking.
pub fn sweep(db: &StateDb, sync_root: &Path) -> Vec<(String, PathBuf)> {
    let mut refetch = Vec::new();
    // Freeing work waits for the start-up guard's pass (spec U4).
    if !crate::unknown_check::STARTUP_GUARD.allows_freeing() {
        return refetch;
    }
    // First what the engine placed and has not read back yet (the place was open elsewhere, or not fetched yet).
    match db.list_own_placements() {
        Ok(placements) => {
            for (own, path) in placements {
                if let Ok(place) = crate::engine_bridge::try_entry_place(db, sync_root, &own.file_id, &path) {
                    verify(db, &own.file_id, &place);
                }
            }
        }
        Err(e) => tracing::warn!(error = %e, "own save: the records could not be read"),
    }
    let dead = match db.list_dead_place_writes() {
        Ok(dead) => dead,
        Err(e) => {
            tracing::warn!(error = %e, "own save: the records could not be read");
            return refetch;
        }
    };
    // An unreadable answer counts as asked: the place waits.
    let list_asked = !matches!(db.peek_resnapshot_request(), Ok(None));
    for dead in dead {
        // The row still has the dropped save's size and time and the list that corrects them is asked for: an emptied
        // place would get the wrong size, and its first open would fail. It waits for that list.
        if list_asked
            && dead.current_size_bytes == dead.write.size_bytes
            && dead.current_modified_at == dead.write.modified_at
        {
            continue;
        }
        let Ok(place) = crate::engine_bridge::try_entry_place(db, sync_root, &dead.write.file_id, &dead.path)
        else {
            continue;
        };
        let reverted = revert(db, &dead, &place);
        tracing::info!(
            file_id = %dead.write.file_id,
            outcome = match reverted {
                Reverted::Emptied { kept: true } => "emptied_kept",
                Reverted::Emptied { kept: false } => "emptied",
                Reverted::Forgotten("changed") => "changed",
                Reverted::Forgotten(_) => "forgotten",
                Reverted::Later("in_use") => "in_use",
                Reverted::Later(_) => "later",
            },
            "own save: a save that was not sent left its place"
        );
        if let Reverted::Emptied { kept } = reverted
            && (kept || dead.pinned)
        {
            refetch.push((dead.write.file_id.clone(), place));
        }
    }
    refetch
}

/// The save's staged copy, whole, checked against its record: the size the placeholder carries and the hash taken
/// when the save was made. `Err`: a word.
fn staged_bytes(place: &PlaceWrite, file_size: i64) -> Result<zeroize::Zeroizing<Vec<u8>>, &'static str> {
    use sha2::{Digest, Sha256};
    if file_size != place.size_bytes {
        return Err("size");
    }
    let bytes = zeroize::Zeroizing::new(std::fs::read(&place.payload_path).map_err(|_| "staged_copy")?);
    if bytes.len() as i64 != place.size_bytes {
        return Err("staged_size");
    }
    if format!("{:x}", Sha256::digest(bytes.as_slice())) != place.hash {
        return Err("staged_hash");
    }
    Ok(bytes)
}

/// One FETCH_DATA request, as its callback read it.
#[derive(Clone, Copy)]
pub(super) struct Fetch {
    pub connection_key: CF_CONNECTION_KEY,
    pub transfer_key: i64,
    pub request_key: i64,
    pub required_offset: i64,
    pub required_length: i64,
    pub file_size: i64,
}

/// What [`serve_record`] did with one fetch.
pub(super) enum Served {
    /// The placeholder carries no save of this PC's own: the fetch is the server's.
    NoRecord,
    /// It carries one and the fetch was failed (the record or the staged copy could not be read, the transfer
    /// failed): never the server's bytes into a placeholder that has a save's size.
    Failed,
    /// The save's staged copy was sent: the required range, and (`whole`) the rest of the file too.
    Sent { whole: bool, place: PlaceWrite },
}

/// The FETCH_DATA callback's first question: does the placeholder of `file_id` carry a save of this PC's own? Then
/// the fetch is answered here, from the save's staged copy: the whole file (the required range first), with no
/// request. `false`: no record; the callback goes on to the server as always.
///
/// SAFETY: the keys come from a live `CF_CALLBACK_INFO`.
pub(super) unsafe fn serve(
    bridge: &CallbackLease<EngineBridge>,
    file_id: &str,
    fetch: Fetch,
    guard: &super::fill_guard::Guard<'_>,
) -> bool {
    let cancelled = || bridge.is_revoked() || bridge.is_stopping();
    // SAFETY: the caller's contract.
    match unsafe { serve_record(bridge.db(), file_id, fetch, cancelled, Some(guard)) } {
        Served::NoRecord => false,
        Served::Failed | Served::Sent { whole: false, .. } => true,
        Served::Sent { whole: true, place } => {
            if let Some(path) = super::callbacks::db_placeholder_path(bridge, file_id) {
                settle_served(bridge.db(), file_id, &place, &path);
            }
            true
        }
    }
}

/// [`serve`] without the bridge: the record, the staged copy checked against it, the transfer. `guard` keeps every
/// byte that is on disk already (`fill_guard`: a program can write to a part that was served while the rest comes).
///
/// SAFETY: the keys come from a live `CF_CALLBACK_INFO`.
pub(super) unsafe fn serve_record(
    db: &StateDb,
    file_id: &str,
    fetch: Fetch,
    cancelled: impl Fn() -> bool + Copy,
    guard: Option<&super::fill_guard::Guard<'_>>,
) -> Served {
    use super::callbacks::fail_transfer;
    let Fetch {
        connection_key,
        transfer_key,
        request_key,
        required_offset,
        required_length,
        file_size,
    } = fetch;
    // SAFETY (both uses): the caller's contract.
    let fail = || unsafe { fail_transfer(connection_key, transfer_key, request_key, required_offset, required_length) };
    let place = match db.place_write(file_id) {
        Ok(Some(place)) => place,
        Ok(None) => return Served::NoRecord,
        // Fails closed: a placeholder that may carry a save's size is never given the server's bytes.
        Err(e) => {
            tracing::warn!(file_id = %file_id, error = %e, "own save: the record could not be read; the fetch fails");
            fail();
            return Served::Failed;
        }
    };
    let bytes = match staged_bytes(&place, file_size) {
        Ok(bytes) => bytes,
        Err(why) => {
            // The landing took the record and released the staged copy between the two reads: the server holds the
            // save now, and the callback serves it.
            if matches!(db.place_write(file_id), Ok(None)) {
                return Served::NoRecord;
            }
            tracing::warn!(file_id = %file_id, why, "own save: its staged copy cannot be served; the fetch fails");
            fail();
            return Served::Failed;
        }
    };
    let fill = super::fill_guard::Fill {
        guard,
        connection_key,
        transfer_key,
        request_key,
        required: (required_offset, required_length),
        cancelled: &cancelled,
        left_out: std::cell::Cell::new(false),
    };
    // SAFETY: the caller's contract; `bytes` outlives every call.
    if let Err(e) = unsafe { fill.send_required(&bytes) } {
        tracing::warn!(file_id = %file_id, error = %e, "own save: the transfer of its staged copy failed");
        fail();
        return Served::Failed;
    }
    // The reader is unblocked; the rest of the file goes in too (LD-0110), so the place holds the whole save.
    // SAFETY: the caller's contract; `bytes` outlives every call.
    let whole = unsafe { fill.send_rest(&bytes) }.is_ok();
    if fill.left_out.get() {
        fail();
    }
    tracing::info!(file_id = %file_id, whole, "own save: the copy in the sync folder was served from this PC");
    Served::Sent { whole, place }
}

/// The place holds `place`'s bytes whole. They are in sync only when the server holds them: the save landed
/// meanwhile and they are the agreed content. Otherwise NOT in sync (the placeholder was in sync while it held
/// nothing): Explorer shows them as waiting to be sent, and nothing may free them.
pub(super) fn settle_served(db: &StateDb, file_id: &str, place: &PlaceWrite, path: &Path) {
    let landed_as_agreed = matches!(db.place_write(file_id), Ok(None))
        && db
            .get_file_contract_state(file_id)
            .ok()
            .flatten()
            .and_then(|contract| contract.local_hash)
            .as_deref()
            == Some(place.hash.as_str());
    if !landed_as_agreed && let Err(e) = super::placeholders::mark_not_in_sync_path(path) {
        tracing::warn!(file_id = %file_id, error = %e, "own save: its bytes could not be marked as waiting to be sent");
    }
}
