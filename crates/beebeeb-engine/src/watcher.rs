//! Sync-root upload driver — the UPLOAD trigger for Windows (task 0780).
//!
//! ## Why this exists
//!
//! Before this module, Windows sync was DOWNLOAD-ONLY. The encrypted upload
//! pipeline already existed — [`crate::engine_bridge::EngineBridge::queue_finder_create`]
//! enqueues a `create_file` operation that the transfer loop encrypts (via
//! `beebeeb-core`) and uploads — but on Windows NOTHING ever called it. On
//! macOS/Linux the OS extension fires `QueueFinderCreate` over the Unix socket
//! ([`crate::ipc_socket`]); the Windows Cloud Files root needs an in-process
//! trigger.
//!
//! ## Why a `notify`/ReadDirectoryChanges watcher does NOT work here — and why
//! the CF NOTIFY callbacks alone do NOT cover CREATE
//!
//! The first cut of this module watched the sync root with the cross-platform
//! `notify` crate (ReadDirectoryChanges on Windows). That watcher does **not
//! fire** on a folder that has been handed to the Cloud Files filter via
//! `CfConnectSyncRoot`: the CF filter sits between the filesystem and the
//! ReadDirectoryChanges machinery, so user writes into a connected sync root
//! never surface as `notify` events.
//!
//! The Cloud Files–native `CF_CALLBACK_TYPE_NOTIFY_*` callbacks (registered in
//! [`crate::windows_cf`]) DO fire on a connected root — but, as task 0780 E2E
//! proved, only for I/O on EXISTING CF placeholders. They do **not** fire for a
//! brand-new plain file a foreign process drops into the sync root: across six
//! native writes, zero `NOTIFY_FILE_CLOSE_COMPLETION` callbacks were observed
//! and nothing uploaded. The delete/rename NOTIFY callbacks DO fire (those act
//! on existing synced placeholders) — they stay and work; the gap is purely the
//! CREATE trigger for new local files.
//!
//! A OneDrive-class provider therefore has to run its OWN local change detector
//! for creates. This module provides two halves:
//!
//! 1. **Debounce + dispatch of CF NOTIFY events** — the CF callbacks push events
//!    into a channel; [`debounce_loop`] debounces close-completion bursts and
//!    dispatches deletes/renames immediately, classifying each through the one
//!    shared [`EngineBridge::classify_local_path`]. This half catches MODIFIES of
//!    existing placeholders and is the path delete/rename ride on. It does NOT
//!    catch new plain files (the callbacks never fire for them).
//! 2. **Periodic enumeration scan** ([`scan_loop`]) — the actual CREATE trigger.
//!    Every [`SCAN_INTERVAL`] it recursively walks the sync root (reading the
//!    disk directly always works — it does not depend on any filter callback),
//!    runs the SAME [`EngineBridge::classify_local_path`] on every regular file
//!    not found settled with the same listing and row before ([`ScanMemo`]; all of
//!    them every [`FULL_RECHECK_INTERVAL`]), and for each survivor (a genuinely-new plain file) converts it to an
//!    unsynced placeholder and queues the encrypted upload — the exact pipeline
//!    the (non-firing) NOTIFY create callback would have used.
//!
//! Both halves funnel through [`dispatch_local_create`], so the feedback filters
//! and the convert→queue sequence live in one place. The transfer loop then
//! encrypts + uploads; on success a new local file becomes an in-sync
//! placeholder (see
//! [`crate::engine_bridge::EngineBridge::defer_local_upload_finalization`]).
//!
//! ## Lifecycle
//!
//! [`spawn`] is called from [`crate::runner`]'s `run` right after the engine
//! bridge is built (and, on Windows, after the Cloud Files root is connected),
//! and returns a [`WatcherHandle`]. It registers an [`mpsc`] sender into the
//! [`crate::windows_cf`] callback layer (via [`crate::windows_cf`]'s `set_notify_sender`)
//! and spawns TWO background tasks: the debounce loop (CF NOTIFY dispatch) and
//! the enumeration scan loop (the CREATE trigger). Dropping the handle (on engine
//! shutdown / logout) signals BOTH tasks to exit; the callbacks then find no live
//! receiver and drop events harmlessly, and the scan loop stops walking the root.
//!
//! ## Feedback-loop avoidance (CRITICAL)
//!
//! The engine writes into the sync root constantly: it mints placeholders, it
//! hydrates bytes into them, it writes `.beebeeb/state.db` and the
//! `.beebeeb-sync.lock`. Every one of those can fire a NOTIFY callback AND every
//! one is seen by the periodic scan's `read_dir` walk. If we fed those back into
//! `queue_finder_create`, every download would immediately re-upload — an
//! infinite loop. ALL of that filtering lives in the one shared
//! [`EngineBridge::classify_local_path`] (engine-internal paths, Cloud Files
//! reparse-point placeholders, and the authoritative "already a known server
//! file" DB guard), so the CF-callback path AND the enumeration scan share ONE
//! correct, parent-aware gate. See that method's docs.
//!
//! The scan adds no new feedback risk precisely because it reuses that gate:
//!
//! - A **downloaded / hydrated** file is a reparse-point placeholder (filter 2)
//!   AND has a server DB row (filter 3) → filtered out → never re-uploaded.
//! - A file **mid-upload** has an `Uploading` DB row written synchronously by
//!   `queue_finder_create` BEFORE it returns (filter 3) → filtered out on the
//!   very next scan. It is also a placeholder by then (we convert it pre-queue)
//!   → filter 2 catches it too.
//! - The scan additionally tracks an in-flight set of paths it has dispatched
//!   this engine lifetime, so even within the single tick between dispatch and
//!   the DB row landing it is never queued twice.
//!
//! ## Layout
//!
//! `driver` owns the NOTIFY event intake and the task lifecycle ([`spawn`],
//! [`debounce_loop`]); `scan` the enumeration walk and its memo; `suppression`
//! the engine-delete set; `tuning` the knobs. This file keeps the shared
//! classify→convert→queue sequence ([`dispatch_local_create_verdict`]), its two
//! thin callers, and the delete/rename reconcile, and re-exports the surface
//! `watcher.rs` had before the split. Tests: `watcher/tests/`, split by area.
//!
//! ## Platform note
//!
//! This module is compiled on every platform (so the `mpsc` plumbing is
//! type-checked cross-platform), but [`crate::runner`]'s `run` only *spawns* it on
//! Windows — macOS (File Provider) and Linux (FUSE) already drive uploads
//! through `ipc_socket`. The `allow(dead_code)` below suppresses the
//! never-called warnings on those non-Windows builds.
#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::engine_bridge::{
    EngineBridge, FinderWriteOutcome, LocalPathVerdict, entry_place, item_id_of, moved_here_to, same_place,
};

mod driver;
#[cfg(target_os = "windows")]
pub use driver::{NotifyEvent, spawn};

mod scan;
use scan::*;
pub use scan::{DiskStamp, ScanMemo, scan_tick};
#[cfg(target_os = "windows")]
pub(crate) use scan::{BackupListed, change_time_of, list_for_backup};

pub(crate) mod change_feed;
pub use change_feed::{ChangeFeed, Changes, FolderChange, FolderChanges, Gathered, NoFeed, changes_pending};

mod local_folders;
#[cfg(target_os = "windows")]
pub(crate) use local_folders::{folder_gone_here, pending_delete_here, scan_runs, wait_for_the_journal};
#[cfg(all(test, target_os = "windows"))]
pub(crate) use local_folders::follow as follow_the_journal_for_test;
pub(crate) use local_folders::{PlainFolders, deleted_plain_folder, folder_made_here, in_a_folder_in_doubt, plain_folder_is_back};
pub use local_folders::{GoneFolder, forget_engine_removed_folder, note_engine_removed_folder};
/// What the driver does with a delete or a move into the Recycle Bin that Windows tells of.
#[cfg(all(test, target_os = "windows"))]
pub(crate) async fn take_delete_for_tests(bridge: &EngineBridge, sync_root: &std::path::Path, event: NotifyEvent) {
    driver::until_it_left(bridge, &event).await;
    if let Some(NotifyEvent::Delete { path, file_id, .. }) = local_folders::as_delete(bridge, sync_root, event) {
        handle_delete_with(bridge, sync_root, &path, file_id.as_deref(), ProtectionCheck::Check);
    }
}

mod renames;
use renames::*;
pub(crate) use renames::{goes_into_a_share, leaves_its_share};

mod suppression;
use suppression::*;
pub use suppression::{cancel_engine_delete_suppression, suppress_engine_delete};

mod tuning;
use tuning::*;

mod missing_files;
mod put_back;
mod shared_folder;
mod trash_hold;
pub(crate) use trash_hold::{TrashHold, is_there_unread};
pub(crate) use trash_hold::HELD_SECS as TRASH_HELD_SECS;
#[cfg(target_os = "windows")]
pub(crate) use trash_hold::{HELD_BY_A_PRESS_SECS, QUIET as TRASH_WAITS};

/// One pass of the enumeration scan: walk the tree under `sync_root` and
/// dispatch every genuinely-new file for upload, and every change of a tracked
/// one (task 1640). Synchronous — called inside [`tokio::task::spawn_blocking`]
/// from [`scan_loop`].
pub fn run_one_scan(bridge: &EngineBridge, sync_root: &std::path::Path) {
    run_one_scan_with(bridge, sync_root, &mut ScanMemo::default());
}

/// [`run_one_scan`] remembering, in `memo`, the files earlier passes found settled (task 2229).
pub fn run_one_scan_with(bridge: &EngineBridge, sync_root: &std::path::Path, memo: &mut ScanMemo) {
    run_scan(bridge, sync_root, memo, None);
}

/// One pass: the whole tree (`only: None`), or (dc-166) only the paths a [`ChangeFeed`] named and the
/// files the last pass left to ask again ([`ScanMemo`]).
pub(crate) fn run_scan(
    bridge: &EngineBridge,
    sync_root: &std::path::Path,
    memo: &mut ScanMemo,
    only: Option<&std::collections::BTreeSet<PathBuf>>,
) {
    // Task 2240: the pass looks up every row by path. With SQLite's default page cache those lookups re-read the
    // state DB from disk on every pass; sized to the DB, the second pass reads nothing.
    if let Err(e) = bridge.db().fit_page_cache() {
        tracing::debug!(error = %e, "enumeration scan: could not size the page cache; scanning with the current one");
    }
    let now = Instant::now();
    if only.is_none()
        && memo
            .since
            .is_none_or(|since| now.duration_since(since) >= FULL_RECHECK_INTERVAL)
    {
        memo.settled.clear();
        memo.untracked.clear();
        memo.since = Some(now);
    }
    if only.is_none() {
        memo.owe_full = false;
        memo.owe_listed = false;
        memo.retry.clear();
    }
    // 0.9.4: whether the account's list was in as this pass began. Until then no entry on disk has a row to be judged by,
    // so a walk that began before it says nothing of where the entries are.
    let listed = matches!(bridge.db().get_sync_cursor(), Ok(Some(_)));
    // 0.9.7: the same for the list of shares. A database that knows the places had its rows.
    let shares_owed = !shares_are_in(bridge) && !bridge.db().places_known().unwrap_or(false);
    // Items with no entry at their place that were noted before this walk looks everywhere (R17).
    let without_entry = if only.is_none() { bridge.take_without_entry() } else { HashMap::new() };
    memo.unjudged.clear();
    memo.classified = 0;
    memo.skipped = 0;
    let visited = std::cell::Cell::new(0usize);
    let folders_seen = std::cell::Cell::new(0usize);
    let folders_opened = std::cell::Cell::new(0usize);
    // 0.9.4: which folder each placeholder folder is, asked once; renames sent and folders that could not be read.
    let folders = std::cell::RefCell::new(std::mem::take(&mut memo.asked_folders));
    let renames_sent = std::cell::Cell::new(0usize);
    let unread = std::cell::Cell::new(false);
    let owe_full = std::cell::Cell::new(false);
    // 0.9.7: a folder directly in "Shared with me".
    let share_seen = std::cell::Cell::new(false);
    let mut dispatched = 0usize;
    tracing::debug!(sync_root = %sync_root.display(), "enumeration scan: starting pass");

    // Live known-folder-backup gate (task 0811 review fix for the disable race).
    // The mirror copies files onto disk, but it can be racing a DISABLE: a file
    // mirrored while enabled is still on disk after the user disables that folder
    // and the disable purges the queue. Without a gate the very next scan would
    // re-classify those orphaned vault files as NEW (no DB row) and re-enqueue the
    // whole backlog — uploads outliving the disable. We resolve the live enabled
    // set ONCE per pass (cheap config read) and skip dispatch/scaffold for any
    // backup-originated path whose folder is no longer enabled. A `None` config
    // (read failure) is treated as "nothing disabled" — fail-open keeps a normal
    // user's uploads flowing; the purge already removed the in-flight backlog.
    let enabled_backup_keys: Option<std::collections::HashSet<String>> =
        crate::config::DesktopConfig::load_for(bridge.identity)
            .ok()
            .map(|cfg| cfg.backup_keys_of(bridge.db()).into_iter().collect());
    memo.backup_keys = enabled_backup_keys.clone();

    // `true` if `rel`-derived path belongs to a backup folder that is currently
    // DISABLED (so its mirrored-but-orphaned files must not be (re)enqueued).
    let backup_disabled =
        |path: &std::path::Path| -> bool { in_disabled_backup(enabled_backup_keys.as_ref(), sync_root, path) };
    // 0.9.3: folders left as they are while a trash of their name waits: asked again next pass, no change names them.
    let ask_again = std::cell::RefCell::new(Vec::<PathBuf>::new());

    // 0.9.4: what waited is asked again below; the renames that waited go first, so that it is at its item's place by then.
    if only.is_some() && bridge.any_renamed_here() {
        send_found_renames(bridge, sync_root, 0, &ask_again);
    }

    // S14: no file is queued either while the account's first list is owed; the full pass after it sends them.
    let list_owed = first_list_owed(bridge);

    // Which files need no look at the file itself.
    let by_listing = ByListing::before_walk(bridge.db(), only.is_none());

    // 0.9.4: what this walk sees, to find the synced files that are gone (`missing_files`).
    let seen_now = memo.missing.walk_begins(bridge, sync_root, only.is_none());

    let mut on_dir =
        // on_dir (PRE-ORDER, parents before children): scaffold a server vault
        // folder for every directory that has no row yet, so a nested file
        // dispatched just after resolves THIS folder as its parent and the server
        // vault mirrors the on-disk `Backup/<device>/<folder>/<sub>` hierarchy
        // (task 0811 — without this, nested files uploaded FLAT to the root).
        // Idempotent: `ensure_local_folder` returns the existing id on later scans.
        |dir_path: &std::path::Path, stamp: &DiskStamp| {
            visited.set(visited.get() + 1);
            folders_seen.set(folders_seen.get() + 1);
            if let Some(walk) = &seen_now {
                walk.saw_folder(sync_root, dir_path);
            }
            // The app's own folder for what others shared: never made in the account.
            share_seen.set(share_seen.get() || shared_folder::is_directly_in_it(sync_root, dir_path));
            if shared_folder::is_the_container(sync_root, dir_path) {
                shared_folder::found(bridge, sync_root, dir_path, stamp.entry_id(), &renames_sent, &unread, &ask_again);
                return;
            }
            memo.folders.saw(dir_path, stamp);
            // RE-e (11-24: 12 POST /files/folder on prod right after the first load): a Cloud Files placeholder
            // folder was minted by the engine from a server row, so it is never a new local folder, even while no
            // row is found at its path (the first pull still writing, a remote rename or a prune not reconciled
            // yet, a name that differs only in case). Only a plain folder, one made on this PC, is created.
            let rel = crate::engine_bridge::relative_db_path(sync_root, dir_path);
            // 0.9.4: the row whose entry is here; a row of this path whose entry is somewhere else is not it.
            let row = rel.as_deref().and_then(|rel| bridge.db().get_file_by_disk_path(rel).ok().flatten());
            // A placeholder is asked which folder it is once a start, and again when another folder is listed here or
            // another row has the place: its line is written, or it was renamed here and is sent before anything in it
            // is looked at (R6).
            let asked = row.as_ref().zip(stamp.entry_id()).is_some_and(|(row, id)| {
                folders.borrow().get(dir_path).is_some_and(|(seen, file_id)| *seen == id && *file_id == row.file_id)
            });
            let row = if asked {
                row
            } else {
                let placeholder = is_placeholder_dir(dir_path, stamp);
                folders_opened.set(folders_opened.get() + usize::from(placeholder));
                let settled = !placeholder || folder_found(bridge, sync_root, dir_path, &renames_sent, &unread, &ask_again);
                let row = if placeholder {
                    rel.as_deref().and_then(|rel| bridge.db().get_file_by_disk_path(rel).ok().flatten())
                } else {
                    row
                };
                if settled && let Some((row, id)) = row.as_ref().zip(stamp.entry_id()) {
                    folders.borrow_mut().insert(dir_path.to_path_buf(), (id, row.file_id.clone()));
                }
                if row.is_none() && placeholder {
                    tracing::debug!("enumeration scan: a folder from the server (placeholder); not created again");
                    return;
                }
                row
            };
            // Don't scaffold (enqueue CreateFolder for) a disabled backup folder's
            // subtree — same disable-race gate as files.
            if backup_disabled(dir_path) {
                tracing::debug!(
                    "enumeration scan: skipped disabled backup directory"
                );
                return;
            }
            // R3: no scaffold while the account's first file list is owed: the pull writes the folders'
            // rows, and 2,741 CreateFolder ops queued first held the first backup tick for minutes.
            if matches!(bridge.db().get_sync_cursor(), Ok(None)) {
                // dc-166: a pass the feed does not ask for must come back for it: the full one once the list is in
                // (`owe_listed`), which a full pass sets by itself.
                if only.is_some() {
                    owe_full.set(true);
                }
                return;
            }
            // 0.9.4: a folder made here and renamed or moved before it was a placeholder is still its item.
            if row.as_ref().is_none_or(|row| row.status == crate::state_db::FileStatus::Trashing)
                && let Some(again) = local_folders::follow_plain(bridge, sync_root, dir_path, stamp.entry_id())
            {
                ask_again.borrow_mut().extend(again);
                return;
            }
            // 0.9.3: only a trashed folder has this name: a new folder is made, a leftover of the trashed one is not.
            if row.is_some_and(|row| row.status == crate::state_db::FileStatus::Trashing) {
                // 0.9.4: or that folder itself, back before its trash was sent.
                if bridge.undo_delete_at(sync_root, dir_path) {
                    return;
                }
                if bridge.folder_over_trashed(sync_root, dir_path, false).is_none()
                    && (bridge.db().trash_list_owed().unwrap_or(false)
                        || rel.is_some_and(|rel| bridge.trash_waits_at(&rel)))
                {
                    ask_again.borrow_mut().push(dir_path.to_path_buf());
                }
                return;
            }
            if bridge.ensure_local_folder(sync_root, dir_path).is_none()
                && (in_a_folder_in_doubt(bridge, sync_root, dir_path)
                    || !matches!(bridge.shares_around(sync_root, dir_path), Ok(crate::engine_bridge::SharesIn::One)))
            {
                ask_again.borrow_mut().push(dir_path.to_path_buf());
            }
        };
    let mut on_file = |file_path: &std::path::Path, disk: &DiskStamp| {
        visited.set(visited.get() + 1);
        tracing::debug!("enumeration scan: found file");

        // Disable-race gate (task 0811 review fix): a file the mirror copied
        // while its folder was enabled is still on disk after a disable+purge.
        // Skip it so the purge is final — the persisted config flip means it
        // never re-enqueues, even across restarts. (When the user re-enables,
        // the key returns to the set and the next scan picks it back up.)
        if backup_disabled(file_path) {
            tracing::debug!("enumeration scan: skipped disabled backup file");
            return;
        }
        if list_owed {
            if only.is_some() {
                owe_full.set(true);
            }
            return;
        }

        // Task 2229: a file found settled whose listing and row are both unchanged needs
        // nothing, and skipping it opens no handle (RC-d: the listing carries the whole stamp,
        // ChangeTime and file id included). The row stamp is read before classifying, so a
        // write to the row during the pass makes the next pass ask again.
        let disk = *disk;
        let rel = crate::engine_bridge::relative_db_path(sync_root, file_path);
        let row_seen = rel.as_deref().and_then(|rel| row_seen_at(bridge.db(), rel));
        let row = row_seen.map(|seen| seen.stamp);
        if let Some(walk) = &seen_now {
            walk.saw_file(sync_root, file_path, disk.len, row.is_some());
        }
        let seen = match row {
            None => memo.untracked.get(file_path).copied(),
            Some(row) => memo.settled.get(&path_key(file_path)).filter(|(_, r)| *r == row).map(|(d, _)| *d),
        };
        if seen.is_some_and(|seen| disk.unchanged_since(&seen)) {
            memo.skipped += 1;
            memo.retry.remove(file_path);
            return;
        }

        // An online-only file whose row says the same is settled from the listing: none of its bytes can be sent. Which
        // item its entry names is asked after the walk, some at a time (`ask_entries`).
        if let (Some(rel), Some(seen)) = (rel.as_deref(), row_seen)
            && by_listing.or_waits(renames_sent.get() > 0).settles(
                bridge.db(),
                rel,
                disk.is_online_only(),
                disk.len,
                seen.online_only,
            )
        {
            memo.settled.insert(path_key(file_path), (disk, seen.stamp));
            memo.retry.remove(file_path);
            memo.skipped += 1;
            bridge.nothing_holds_back(sync_root, file_path);
            if !memo.entries.knows(&disk, seen.stamp)
                && let Some(folder) = file_path.parent()
                && !memo.to_ask.contains(folder)
            {
                memo.to_ask.insert(folder.to_path_buf());
            }
            return;
        }

        // Throttle (task 0811): cap NEW enqueues per pass so a first enable of
        // a huge folder ramps up gradually instead of flooding the queue. Keep
        // walking (so parent folders keep getting scaffolded) but stop
        // dispatching files — the next pass picks up the remainder.
        if dispatched >= MAX_NEW_UPLOADS_PER_SCAN {
            owe_full.set(true);
            tracing::debug!(
                max_new_uploads = MAX_NEW_UPLOADS_PER_SCAN,
                "enumeration scan: skipped file due to per-scan upload cap"
            );
            return;
        }

        // A file queued here is a tracked file from now on (its row is written before
        // the queue call returns): a later pass queues nothing while its upload is
        // queued, and sends a later change of it (task 1640).
        memo.classified += 1;
        let verdict = dispatch_local_create_verdict(bridge, sync_root, file_path, "scan");
        // Whether it is the deleted item of this place, put back, is not known: that delete waits (`trash_hold`).
        let unjudged = verdict == ScanDispatch::NotRead && trashing_at(bridge, sync_root, file_path);
        if unjudged {
            memo.unjudged.insert(suppression::key(file_path));
        }
        // For the rest it is a file that nothing was queued for.
        let verdict = if verdict == ScanDispatch::NotRead { ScanDispatch::NotQueued } else { verdict };
        match (verdict, row) {
            // Win-32: a file at the path of a row deleted here and waiting for the server's trash is settled only
            // while that row stands. Its end (the trash lands, the row is pruned) names no path in the change feed,
            // so the path is asked again every pass until then: a new file written there is sent once the row is
            // gone, not at the hourly walk.
            (ScanDispatch::Settled, Some(_)) if trashing_at(bridge, sync_root, file_path) => {
                memo.settled.remove(&path_key(file_path));
                memo.retry.insert(file_path.to_path_buf());
            }
            (ScanDispatch::Settled, Some(row)) => {
                memo.retry.remove(file_path);
                memo.settled.insert(path_key(file_path), (disk, row));
                memo.entries.saw(file_path, &disk, row);
            }
            (verdict, _) => {
                memo.settled.remove(&path_key(file_path));
                // R3: an untracked placeholder is recorded (once, by the classifier); remember its listing.
                if row.is_none()
                    && !unjudged
                    && verdict == ScanDispatch::NotQueued
                    && crate::engine_bridge::relative_db_path(sync_root, file_path)
                        .is_some_and(|rel| bridge.db().has_unknown_orphan(&rel).unwrap_or(false))
                {
                    memo.untracked.insert(file_path.to_path_buf(), disk);
                    memo.retry.remove(file_path);
                } else if verdict == ScanDispatch::NotQueued {
                    // dc-166: "ask again next pass" holds with a change feed too: asked by path.
                    memo.retry.insert(file_path.to_path_buf());
                } else {
                    memo.retry.remove(file_path);
                }
                if verdict == ScanDispatch::Queued {
                    dispatched += 1;
                } else {
                    tracing::debug!("enumeration scan: file was not queued");
                }
            }
        }
    };
    let mut unread_paths = Vec::<PathBuf>::new();
    let saw_everything = match only {
        None => walk_dir(sync_root, sync_root, 0, &mut on_dir, &mut on_file),
        Some(paths) => {
            visit_paths(sync_root, paths, &mut on_dir, &mut on_file, &mut |path| {
                unread_paths.push(path.to_path_buf());
            });
            false
        }
    };
    // Not even its size could be read: the same as a file that was not read, when it is at the place of a deleted one.
    for path in unread_paths {
        if trashing_at(bridge, sync_root, &path) {
            memo.unjudged.insert(suppression::key(&path));
            memo.retry.insert(path);
        }
    }
    memo.visited = visited.get();
    memo.folders_seen = folders_seen.get();
    memo.folders_opened = folders_opened.get();
    memo.asked_folders = folders.into_inner();
    memo.renames_left = send_found_renames(bridge, sync_root, renames_sent.get(), &ask_again);
    memo.retry.extend(ask_again.into_inner());
    // Renames left for a next pass: this walk is not over, or the placeholder pass would make their old entries again.
    memo.owe_full |= owe_full.get() || (only.is_none() && memo.renames_left);
    if let Some(walk) = seen_now.filter(|_| saw_everything && !unread.get() && !memo.owe_full) {
        memo.missing.walk_ended(bridge, &walk);
    }

    if dispatched > 0 {
        tracing::debug!(dispatched, "enumeration scan queued new local files");
    }
    // Task 2244: one line for the edits this pass held, never one per file; each is listed for review.
    // Counted by reason: an edit with no known base needs a look; a file synced before 1640 does not.
    let (content_unknown, base_unknown) = bridge.take_newly_held();
    if content_unknown + base_unknown > 0 {
        tracing::warn!(
            held = content_unknown + base_unknown,
            content_unknown,
            base_unknown,
            "sync folder: changes to synced files are kept on this PC, not sent; each is listed for review"
        );
    }
    tracing::debug!(
        classified = memo.classified,
        skipped = memo.skipped,
        "enumeration scan: pass done"
    );
    let walked = Walked { listed, read_all: saw_everything && !unread.get(), shares_owed: shares_owed && share_seen.get() };
    let complete = only.is_none() && walk_is_complete(bridge, sync_root, memo, walked);
    if !without_entry.is_empty() {
        // Files this pass did not get to are looked at by the full one that follows. With a rename that was found and
        // cannot be sent yet, the entry of a noted item may be that one, or in that folder; the other items need not wait.
        let waiting = bridge.renames_waiting();
        let (later, now): (Vec<_>, Vec<_>) =
            without_entry.into_iter().partition(|(id, _)| !complete || waiting.holds(id));
        later.iter().for_each(|(id, seen)| bridge.note_without_entry(id, seen.as_deref()));
        settle_without_entry(bridge, sync_root, now.into_iter().map(|(id, _)| id).collect());
    }
    if complete && let Err(e) = bridge.db().full_walk_ended(!memo.owe_shares) {
        tracing::debug!(error = %e, "enumeration scan: its end could not be recorded");
    }
    // A rename in a folder that was in doubt until this walk ended can be sent now, and no change names it again.
    memo.renames_left |= complete && bridge.any_renamed_here();
}

/// What a full walk that ended says of itself. `listed`: the account's list was in as it began. `read_all`: it read every
/// folder. `shares_owed`: it saw a folder directly in "Shared with me" and began before a row said whose that is.
#[derive(Clone, Copy)]
struct Walked {
    listed: bool,
    read_all: bool,
    shares_owed: bool,
}

/// 0.9.4: whether a full walk that ended says where every entry is: it left nothing for a next one, so what it did not
/// find is not there. When the account's list was not in as it began, the walk is made again once it is.
///
/// One it could not read may hold an entry, so the walk is made again, [`UNREAD_WALKS_AGAIN`] times at most. After that
/// it counts, or one folder this user may not open would keep new items out of Explorer for a quarter of an hour at
/// every start, and renames made while the app was closed would never be sent. The risk: an item whose only entry is in
/// that folder, but not at its row's place, gets a second one there, and once the folder can be read the first is a copy
/// that was left behind (listed when it holds changes, never deleted). And when an item in it was renamed elsewhere
/// under an older version, and its row's place has no entry then, it is taken for renamed here: its old name is sent.
///
/// 0.9.7: nor does one that saw the folder of a share before the list of shares was taken in once in this database: no row
/// says whose that folder is. It is made again as many times. After that new items wait no longer, but no entry is taken
/// for renamed here (`places_known`) before one more walk, once the list is in ([`ScanMemo::owe_shares`]). An account
/// without shares has no such folder, and a database that knew the places before this version goes on as it did.
fn walk_is_complete(bridge: &EngineBridge, sync_root: &std::path::Path, memo: &mut ScanMemo, walked: Walked) -> bool {
    let Walked { listed, read_all, shares_owed } = walked;
    memo.owe_listed = !listed;
    if memo.owe_shares && !shares_owed {
        // The walks that waited for the list say nothing of the folders this one could not read.
        memo.unread_walks = 0;
    }
    memo.owe_shares = shares_owed;
    if !listed || memo.owe_full || bridge.is_stopping() || !sync_root.is_dir() {
        return false;
    }
    if read_all && !memo.owe_shares {
        memo.unread_walks = 0;
        return true;
    }
    memo.unread_walks = memo.unread_walks.saturating_add(1);
    if memo.unread_walks <= UNREAD_WALKS_AGAIN {
        memo.owe_full = true;
        return false;
    }
    if !read_all {
        tracing::info!(attempts = memo.unread_walks, "enumeration scan: a folder could not be read; the walk ended without it");
    }
    if memo.owe_shares {
        tracing::info!(attempts = memo.unread_walks, "enumeration scan: the list of shares is not in; the walk ended without it");
    }
    true
}

/// Whether the list of shares was taken in once in this database.
fn shares_are_in(bridge: &EngineBridge) -> bool {
    bridge.db().shares_were_listed().unwrap_or(false)
}

/// Whether `path` is in a backup folder that is not enabled now (`enabled`: the enabled ones; `None`: the settings
/// could not be read, and nothing is taken as disabled).
fn in_disabled_backup(
    enabled: Option<&std::collections::HashSet<String>>,
    sync_root: &std::path::Path,
    path: &std::path::Path,
) -> bool {
    let Some(enabled) = enabled else {
        return false; // config unreadable → fail-open
    };
    crate::engine_bridge::relative_db_path(sync_root, path)
        .as_deref()
        .and_then(crate::known_folder::backup_source_key_for_this_device)
        // Not a backup path: never gated.
        .is_some_and(|key| !enabled.contains(&key))
}

/// 0.9.3: whether a folder may be made at `path` for something new in it, outside a scan pass (which has read the
/// enabled backup folders already). 0.9.4: not for one that is an item already, renamed here: the scan sends that first.
pub(crate) fn may_make_folder(bridge: &EngineBridge, sync_root: &std::path::Path, path: &std::path::Path) -> bool {
    let enabled = crate::config::DesktopConfig::load_for(bridge.identity)
        .ok()
        .map(|cfg| cfg.backup_keys_of(bridge.db()).into_iter().collect());
    !in_disabled_backup(enabled.as_ref(), sync_root, path) && !local_folders::is_renamed_plain(bridge, sync_root, path)
}

/// Classify a settled create/modify path through the one shared, parent-aware
/// [`EngineBridge::classify_local_path`] and, if it is a genuinely-new user
/// file, enqueue its encrypted upload. Thin wrapper over [`dispatch_local_create`]
/// — the CF NOTIFY close-completion path and the enumeration scan share the same
/// convert→queue sequence.
fn handle_settled_path(bridge: &EngineBridge, sync_root: &std::path::Path, path: &std::path::Path) {
    #[cfg(target_os = "windows")]
    crate::windows_cf::upload_finalization::retry(bridge.db(), sync_root);
    // S14: while the first list is owed the scan owes a full pass, which sends this file once the list is in.
    if first_list_owed(bridge) {
        return;
    }
    let _ = dispatch_local_create(bridge, sync_root, path, "notify");
}

/// Whether the account's first file list has not landed yet: what is already on the server is not known.
fn first_list_owed(bridge: &EngineBridge) -> bool {
    matches!(bridge.db().get_sync_cursor(), Ok(None))
}

/// [`dispatch_local_create_verdict`]: `true` iff an upload was queued.
pub fn dispatch_local_create(
    bridge: &EngineBridge,
    sync_root: &std::path::Path,
    path: &std::path::Path,
    source: &'static str,
) -> bool {
    matches!(
        dispatch_local_create_verdict(bridge, sync_root, path, source),
        ScanDispatch::Queued
    )
}

/// Task 2229: what [`dispatch_local_create_verdict`] did with a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanDispatch {
    /// An upload was queued.
    Queued,
    /// A tracked file that needs nothing while its row and its bytes stay as they are.
    Settled,
    /// Nothing queued; ask again next pass.
    NotQueued,
    /// Nothing queued, because the file is there and could not be read now; ask again next pass.
    NotRead,
}

/// Task 2229's stamp of the rows whose entry is at `rel` on disk; `None` without one.
fn row_stamp_at(db: &crate::state_db::StateDb, rel: &str) -> Option<u64> {
    row_seen_at(db, rel).map(|seen| seen.stamp)
}

/// [`row_stamp_at`], and whether an online-only file alone is there. While entries wait at other places, only for one at
/// its own row's place.
fn row_seen_at(db: &crate::state_db::StateDb, rel: &str) -> Option<crate::state_db::RowSeen> {
    if !db.any_moved_place().ok()? {
        return db.file_row_seen_by_path(rel).ok().flatten();
    }
    let row = db.get_file_by_disk_path(rel).ok().flatten()?;
    let seen = db.file_row_seen_by_path(&row.path).ok().flatten()?;
    Some(crate::state_db::RowSeen {
        stamp: seen.stamp,
        online_only: seen.online_only.filter(|_| is_at_its_rows_place(db, &row, rel)),
    })
}

/// Whether the entry at `rel` on disk is where its `row` says, while entries of other items wait at other places. Every
/// doubt is a no: a line that is not judged, or whose entry is not found, can be about any entry.
fn is_at_its_rows_place(db: &crate::state_db::StateDb, row: &crate::state_db::FileEntry, rel: &str) -> bool {
    let rel = rel.trim_matches('/');
    row.path.trim_matches('/') == rel
        && matches!(db.any_entry_to_find(), Ok(false))
        && matches!(db.disk_path_of(&row.file_id, &row.path), Ok(place) if place.trim_matches('/') == rel)
}

/// Win-32: whether only rows of trashed items are at `file_path`.
fn trashing_at(bridge: &EngineBridge, sync_root: &std::path::Path, file_path: &std::path::Path) -> bool {
    crate::engine_bridge::relative_db_path(sync_root, file_path)
        .and_then(|rel| bridge.db().file_rows_at_disk(&rel).ok())
        .is_some_and(|rows| {
            !rows.is_empty()
                && rows
                    .iter()
                    .all(|row| row.status == crate::state_db::FileStatus::Trashing)
        })
}

/// Classify `path` and, if it survives the feedback filters (a genuinely-new
/// user file), convert it to an unsynced placeholder and enqueue its encrypted
/// upload. The ONE place the convert→queue sequence lives, shared by both the
/// CF NOTIFY close-completion path ([`handle_settled_path`]) and the periodic
/// enumeration scan ([`scan_loop`]).
///
/// All feedback-loop filtering + `parent_id` resolution lives in
/// [`EngineBridge::classify_local_path`] — this function only does the
/// placeholder convert + the queue, never re-implements a filter.
///
/// Returns [`ScanDispatch::Queued`] iff an upload was actually queued (a survivor), and
/// [`ScanDispatch::Settled`] for a tracked file that needs nothing while its row and its bytes
/// stay as they are (task 2229: the scan skips it until either changes). `source` is a static
/// tag (`"notify"` / `"scan"`) used only for log attribution.
pub fn dispatch_local_create_verdict(
    bridge: &EngineBridge,
    sync_root: &std::path::Path,
    path: &std::path::Path,
    source: &'static str,
) -> ScanDispatch {
    let mut verdict = bridge.classify_local_path_verdict(sync_root, path);
    // 0.9.3: a new file in a folder that only a trashed one has the name of: its folder first.
    if matches!(verdict, LocalPathVerdict::Skip | LocalPathVerdict::NotRead)
        && bridge.make_folders_for_new_file(sync_root, path, &|dir| may_make_folder(bridge, sync_root, dir))
    {
        verdict = bridge.classify_local_path_verdict(sync_root, path);
    }
    let target = match verdict {
        LocalPathVerdict::Write(target) => target,
        LocalPathVerdict::Settled => return ScanDispatch::Settled,
        LocalPathVerdict::Skip => return ScanDispatch::NotQueued,
        LocalPathVerdict::NotRead => return ScanDispatch::NotRead,
    };

    // Capture size for the log before `target` is moved into the queue call.
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let nested = target.parent_id.is_some();
    // Task 1640: a target with a file id is an edit of a synced file (`classify_tracked_edit`):
    // a content modify of that file, sent with its base. Only a new file is created (and, on
    // Windows, converted to an unsynced placeholder below).
    if target.file_id.is_some() {
        if let Some(file_id) = target.file_id.as_deref().filter(|id| bridge.is_request_row(id))
            && let Some(base) = target.base_version_identifier.as_deref().and_then(|base| base.parse::<i64>().ok())
        {
            match bridge.keep_request_edit_beside(sync_root, file_id, path, base) {
                Ok(true) => {
                    tracing::info!(source, "upload driver: an edit of a received file is kept as a new file beside it")
                }
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(error = %e, source, "upload driver: could not keep an edit of a received file beside it")
                }
            }
            // Nothing is queued for the received file itself; the next look finds it agreed and the copy as a new file.
            return ScanDispatch::NotQueued;
        }
        // What a stop of the computer cut short is not the person's change.
        if target.file_id.as_deref().is_some_and(|id| held_before_sending(bridge, sync_root, id)) {
            return ScanDispatch::NotQueued;
        }
        return match bridge.queue_finder_modify(target) {
            Ok(FinderWriteOutcome::Queued { op_id, .. }) => {
                tracing::info!(op_id = %op_id, size, nested, source, "upload driver: queued an edit of a synced file for encrypted upload");
                ScanDispatch::Queued
            }
            Ok(FinderWriteOutcome::Ignored { .. }) => ScanDispatch::NotQueued,
            Err(e) => {
                tracing::warn!(error = %e, source, "upload driver: failed to queue an edit of a synced file");
                ScanDispatch::NotQueued
            }
        };
    }

    // `queue_finder_create` stages a copy of the bytes, derives the per-file key
    // inside the transfer loop via beebeeb-core, and encrypts on upload — we
    // reuse it wholesale and never touch crypto here. It also upserts an
    // `Uploading` DB row synchronously before returning, so the very next
    // `classify_local_path` (filter 3) rejects this path → no double upload.
    match bridge.queue_finder_create(target) {
        Ok(FinderWriteOutcome::Queued {
            op_id,
            file_id: local_id,
            ..
        }) => {
            // Windows: queue/stage FIRST, then hand the local file to Cloud Files
            // as an UNSYNCED placeholder. If staging ever fails, the file stays a
            // plain local file and a later scan can retry. Converting before the
            // row exists can poison that retry path: the next scan sees a
            // placeholder with no DB row and `classify_local_path` correctly
            // rejects it as engine-owned.
            #[cfg(not(target_os = "windows"))]
            let _ = &local_id;
            #[cfg(target_os = "windows")]
            if let Some(local_id) = local_id
                && let Err(e) = crate::windows_cf::placeholders::convert_to_unsynced_placeholder(path, &local_id)
            {
                tracing::warn!(
                    error = %e,
                    op_id = %op_id,
                    source,
                    "upload driver: could not post-queue convert new file to unsynced placeholder"
                );
            }
            // Zero-knowledge: log the op id, never the decrypted filename.
            tracing::info!(op_id = %op_id, size, nested, source, "upload driver: queued new local file for encrypted upload");
            ScanDispatch::Queued
        }
        Ok(FinderWriteOutcome::Ignored { .. }) => ScanDispatch::NotQueued, // temp/ignored name — fine
        Err(e) => {
            tracing::warn!(error = %e, source, "upload driver: failed to queue local file upload");
            ScanDispatch::NotQueued
        }
    }
}

/// A local delete fired. If the path maps to a known server file, enqueue the
/// existing trash op so the server deletes it too. If there is no DB row, the
/// delete was of an untracked local file (or an engine-internal file) — nothing
/// to propagate.
#[cfg(test)]
pub(crate) async fn handle_delete(bridge: &EngineBridge, sync_root: &std::path::Path, path: &std::path::Path) {
    handle_delete_with(bridge, sync_root, path, None, ProtectionCheck::Check);
}

/// LD-0113: whether a delete or rename that already happened is checked against the protection rule.
/// The engine's own changes (this process) never are, as the pre-operation callbacks never refuse them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtectionCheck {
    Check,
    Skip,
}

impl ProtectionCheck {
    pub fn unless(by_this_process: bool) -> Self {
        if by_this_process { Self::Skip } else { Self::Check }
    }
}

/// [`handle_delete`], with the LD-0113 check as told.
pub(crate) fn handle_delete_with(
    bridge: &EngineBridge,
    sync_root: &std::path::Path,
    path: &std::path::Path,
    identity: Option<&str>,
    check: ProtectionCheck,
) {
    // Engine-internal deletes (state.db churn, lock file) must never propagate.
    if crate::engine_bridge::path_is_engine_internal(sync_root, path) {
        return;
    }
    let Some(rel) = crate::engine_bridge::relative_db_path(sync_root, path) else {
        return;
    };
    // LD-0113 §6.3 (refused after the fact): the delete of a protected item got through (the app was
    // not running, or the callback could not answer). Nothing is sent; its placeholder comes back.
    let row_side = bridge.db().row_path_at_disk(&rel).unwrap_or_else(|_| rel.clone());
    if check == ProtectionCheck::Check
        && let Some(words) = protected(bridge, &row_side, beebeeb_core::backup::Mutation::Trash)
    {
        restore_protected(bridge, sync_root, &row_side, &words);
        return;
    }
    // Before anything else is asked: its placeholder can be there again by now.
    let share = identity.and_then(|id| item_id_of(bridge.db(), id).ok()).filter(|id| is_a_share(bridge.db(), id));
    if let Some(share) = &share {
        keep_a_share(bridge, sync_root, share);
    }
    // 0.9.5: Ctrl+Z or a restore from the Recycle Bin was faster than this event.
    if identity.is_some_and(|id| put_back::is_put_back(bridge, sync_root, path, id)) {
        return;
    }
    let entry = match event_row(bridge, sync_root, &rel, identity, None, check) {
        Ok(Some(entry)) => entry,
        // An untracked local file removed, or a leftover of an item that is in the Trash or elsewhere already:
        // nothing to propagate. A live item that has no entry left by it (a program's temporary name, R17) comes back
        // online only once a full walk has not found one either.
        Ok(None) => {
            note_named_without_entry(bridge, sync_root, identity);
            return;
        }
        Err(e) => {
            tracing::warn!(error = %e, "upload driver: delete DB lookup failed; skipping");
            return;
        }
    };
    if fold_a_safe_save(bridge, sync_root, &entry, false) {
        return;
    }
    // W4, M6: the placeholder went because a file was put in its place: that is a change of the item, never its delete.
    // Nothing is queued here (the file may still be written): its close or the next scan sends it.
    if identity.is_some() && same_place(&entry.path, &rel) && bridge.is_replaced_by_plain_file(path, &entry) {
        tracing::info!("upload driver: a file took the place of a synced one; not a delete");
        return;
    }
    if original_of_a_save(bridge, path, &entry) {
        tracing::info!("upload driver: a safe save kept the file (its rename is not sent)");
        return;
    }
    if a_save_took_its_place(bridge, sync_root, &entry) {
        return;
    }
    if is_a_share(bridge.db(), &entry.file_id) {
        if share.as_ref() != Some(&entry.file_id) {
            keep_a_share(bridge, sync_root, &entry.file_id);
        }
        left_the_folder(bridge, sync_root, &entry);
        crate::engine_bridge::tell_refused(true);
        return;
    }
    // Somebody else's, to be looked at only: nothing is queued, and it comes back at its place.
    if matches!(crate::file_ops::is_shared_read_only(bridge.db(), &entry.file_id), Ok(true)) {
        left_the_folder(bridge, sync_root, &entry);
        crate::engine_bridge::tell_refused(false);
        return;
    }
    if entry.is_dir() && keep_for_what_is_outside(bridge, sync_root, path, &entry) {
        return;
    }
    // The drive rule was applied above (or skipped on purpose for the engine's own change).
    match bridge.queue_finder_delete_decided(&entry.file_id) {
        Ok(FinderWriteOutcome::Queued { op_id, .. }) => {
            // CRITICAL (task 0802): the row is marked `Trashing`, in the
            // transaction that queued the op, so the Windows
            // placeholder seeder (`populate_placeholders`, which only mints
            // for `CloudOnly`) does NOT re-create the on-disk placeholder
            // the user just deleted before the queued TrashFile op
            // round-trips. The row stays `Trashing` while the item is in the
            // Trash; a delete that ends unsent brings it back.
            // 0.9.3: with everything in it, as the server's trash takes it: a
            // child left live here would answer for a file of a new folder of
            // this name.
            tracing::info!(op_id = %op_id, "upload driver: queued server delete for locally-removed file");
        }
        Ok(FinderWriteOutcome::Ignored { .. }) => {}
        Err(e) => {
            tracing::warn!(error = %e, "upload driver: failed to queue server delete");
        }
    }
}

/// The folder `entry` was deleted at `path` while something the account has in it is at another place here, and goes back
/// into it (`send_rename` writes such a line). In the Trash with the folder it would be gone for no reason, so nothing is
/// sent: the folder is only online, with what went with it, the placeholder pass makes them, and the mover brings back what
/// belongs in it. A delete that Windows reported of something in it is one of its own. `true` also when it is not known.
fn keep_for_what_is_outside(
    bridge: &EngineBridge,
    sync_root: &std::path::Path,
    path: &std::path::Path,
    entry: &crate::state_db::FileEntry,
) -> bool {
    use crate::state_db::FileStatus;
    let db = bridge.db();
    match db.has_an_entry_outside(&entry.file_id) {
        Ok(false) => return false,
        Ok(true) => {}
        Err(e) => tracing::warn!(error = %e, "upload driver: what is in a deleted folder could not be read"),
    }
    // None: its create still waits, say. Then only the folder itself.
    if missing_files::folder_comes_back(bridge, sync_root, &entry.file_id) == 0
        && let Err(e) = db.set_status_if(&entry.file_id, FileStatus::Local, FileStatus::CloudOnly)
    {
        tracing::warn!(error = %e, "upload driver: a folder that stays could not be made online only");
    }
    // The change journal tells of the same delete later.
    note_engine_removed_folder(path);
    crate::state_db::note_places_freed();
    crate::engine_bridge::tell_refused(false);
    tracing::info!("upload driver: a deleted folder is not in the Trash; something in it is at another place here");
    true
}

/// Task 2204 S0.4: a safe save renamed the original away, put the new bytes at its name and
/// now deletes the renamed file (`entry`). While that rename is unsent, it folds back: the row returns
/// to the vacated path and the new bytes there are an edit of the original. A file that was
/// only renamed then deleted (nothing at the vacated path), or a vacated path another tracked
/// file holds (a manual swap), is a delete as before.
///
/// 0.9.4: the new bytes are where the entry was on disk. `at_old_place`: the deleted entry was not where the account has
/// the item. Its delete trashes nothing, so the save folds back whatever is known of its content: what cannot be sent is
/// held and listed. The same goes for an item somebody else shared: its delete would go to the owner while the new bytes
/// wait here. And for one that got a name programs put a file aside under: the item keeps its versions, its share and its
/// link, whatever is known of its content.
fn fold_a_safe_save(
    bridge: &EngineBridge,
    sync_root: &std::path::Path,
    entry: &crate::state_db::FileEntry,
    at_old_place: bool,
) -> bool {
    use crate::state_db::FileStatus;
    let db = bridge.db();
    if entry.is_dir() {
        return false;
    }
    let Ok(Some(vacated)) = db.pending_local_rename_vacated(&entry.file_id) else {
        return false;
    };
    let Ok(new_bytes) = crate::engine_bridge::local_file_path_under_sync_root(sync_root, &vacated.on_disk) else {
        return false;
    };
    if !new_bytes.is_file() {
        return false;
    }
    let set_aside = crate::engine_bridge::is_set_aside(&vacated.on_disk, &entry.path);
    // The file there is a new item of this PC (under other capitals): its bytes are not this item's.
    if set_aside || is_somebody_elses(db, &entry.file_id) {
        match crate::engine_bridge::new_item_waits_on_disk_at(db, sync_root, &vacated.on_disk, &entry.file_id) {
            Ok(false) => {}
            Ok(true) => return fold_beside_a_new_item(db, &entry.file_id, &vacated.path),
            Err(_) => return false,
        }
    }
    // Another row may have the item's path in the account, but not its entry's place here. One that is only online and
    // has no line has nothing on this PC (a new file made elsewhere under the old name): these bytes are not its.
    if vacated.had_line
        && (crate::unknown_check::entry_identity_at(&new_bytes) != crate::unknown_check::EntryIdentity::NotPlaceholder
            || !db.file_rows_at_disk(&vacated.on_disk).is_ok_and(|rows| {
                rows.iter().all(|row| {
                    row.file_id == entry.file_id
                        || row.status == FileStatus::Trashing
                        || (row.status == FileStatus::CloudOnly && matches!(db.moved_place(&row.file_id), Ok(None)))
                })
            }))
    {
        return false;
    }
    // Review-155 P1-B: only onto a row that can take the new bytes as an edit (a synced file
    // with a known base); a file synced before task 1640 (unknown content) or not on this PC
    // keeps the delete, and its new bytes upload as a new file once the rename is sent.
    // 0.9.3: or one whose upload is still queued (a second save, offline): its landing gives the
    // base, and the new bytes are looked at again then.
    let takes_the_bytes = match entry.status {
        FileStatus::Trashing => false,
        // Not when another item's entry was put there: that is a swap of two names.
        _ if set_aside
            && !matches!(
                crate::unknown_check::entry_identity_at(&new_bytes),
                crate::unknown_check::EntryIdentity::Names(_) | crate::unknown_check::EntryIdentity::Nameless
            ) =>
        {
            true
        }
        // Online only: a program wrote over it without opening it.
        FileStatus::CloudOnly => {
            (at_old_place && vacated.had_line)
                || (is_somebody_elses(db, &entry.file_id)
                    && crate::unknown_check::entry_identity_at(&new_bytes)
                        == crate::unknown_check::EntryIdentity::NotPlaceholder)
        }
        _ if at_old_place || is_somebody_elses(db, &entry.file_id) => true,
        FileStatus::Local => matches!(
            crate::engine_bridge::sync_folder_content(db, &entry.file_id, &new_bytes, None),
            Ok(crate::engine_bridge::SyncFolderContent::Agreed
                | crate::engine_bridge::SyncFolderContent::Changed { base: Some(_) })
        ),
        // `Error`: an attempt failed and the upload waits for the next one, or for what it is paused for.
        FileStatus::Uploading | FileStatus::Error => db.has_waiting_upload(&entry.file_id).unwrap_or(false),
        _ => false,
    };
    if !takes_the_bytes || !db.fold_local_rename(&entry.file_id, &vacated.path).unwrap_or(false) {
        return false;
    }
    // The new bytes were put over the placeholder of an online-only file: its version is what they are a change of.
    if ((set_aside && !vacated.had_line)
        || (entry.status == FileStatus::CloudOnly && is_somebody_elses(db, &entry.file_id)))
        && let Err(e) = db.placeholder_came_along(&entry.file_id)
    {
        tracing::warn!(error = %e, "upload driver: the version under a safe save could not be recorded");
    }
    tracing::info!("upload driver: a safe save kept the file (rename folded back)");
    handle_settled_path(bridge, sync_root, &new_bytes);
    true
}

/// The rename of `file_id`, a step of a save, is not sent and its delete is none: the new file at `vacated` is an
/// item of its own. This one has no entry then: it is online only, and gets one once the place is free. `false`: the rename
/// was not taken back, and the delete is one as before.
fn fold_beside_a_new_item(db: &crate::state_db::StateDb, file_id: &str, vacated: &str) -> bool {
    use crate::state_db::FileStatus;
    if !db.fold_local_rename(file_id, vacated).unwrap_or(false) {
        return false;
    }
    let online_only = db
        .set_status_if(file_id, FileStatus::Local, FileStatus::CloudOnly)
        .and_then(|_| db.placeholder_is_gone(file_id))
        .and_then(|()| db.forget_moved_place(file_id));
    if let Err(e) = online_only {
        tracing::warn!(error = %e, "upload driver: a row beside a new file could not be made online only");
    }
    crate::state_db::note_places_freed();
    tracing::info!("upload driver: a safe save kept the file (its rename is not sent)");
    true
}

/// Whether somebody else shared `file_id` with this account, by its row.
fn is_somebody_elses(db: &crate::state_db::StateDb, file_id: &str) -> bool {
    matches!(db.get_file_contract_state(file_id), Ok(Some(item)) if item.is_shared())
}

/// 0.9.4: a program saved by delete and write (or by delete and rename), and the new bytes are at `entry`'s own place
/// already: they are its newest save, and nothing goes to the Trash. Only when they can be sent as its edit (what cannot,
/// for an item somebody else shared, is held and listed), and no other item of this PC is there. A program that writes later is met by `saved_over_a_delete`, while the trash waits.
fn a_save_took_its_place(bridge: &EngineBridge, sync_root: &std::path::Path, entry: &crate::state_db::FileEntry) -> bool {
    use crate::state_db::FileStatus;
    let db = bridge.db();
    let has_a_say = match entry.status {
        FileStatus::Local | FileStatus::Uploading | FileStatus::Error => true,
        FileStatus::CloudOnly => is_somebody_elses(db, &entry.file_id),
        _ => false,
    };
    if entry.is_dir() || !has_a_say {
        return false;
    }
    let Some(place) = entry_place(db, sync_root, &entry.file_id, &entry.path).filter(|place| place.is_file()) else {
        return false;
    };
    let its_alone = crate::unknown_check::entry_identity_at(&place) == crate::unknown_check::EntryIdentity::NotPlaceholder
        && crate::engine_bridge::relative_db_path(sync_root, &place)
            .and_then(|rel| db.file_rows_at_disk(&rel).ok())
            .is_some_and(|rows| {
                rows.iter().all(|row| {
                    row.file_id == entry.file_id || matches!(row.status, FileStatus::Trashing | FileStatus::CloudOnly)
                })
            });
    if !its_alone
        || !(is_somebody_elses(db, &entry.file_id) || bridge.can_be_its_edit(&entry.file_id, &place).unwrap_or(false))
    {
        return false;
    }
    tracing::info!("upload driver: a deleted file has new bytes at its place; they are its edit, nothing is trashed");
    handle_settled_path(bridge, sync_root, &place);
    true
}

/// 0.9.3: the same save in a folder renamed here and not pulled yet. The rows still had the folder's old path, so the
/// rename moved no row and nothing folds back (only for renames an older version queued: from 0.9.4 a folder's rows
/// move at once): whether `entry`, deleted at `path`, is an original that a program renamed
/// away, with a file that is new here under the name it had. The original is kept then, and that rename is not sent.
fn original_of_a_save(bridge: &EngineBridge, path: &std::path::Path, entry: &crate::state_db::FileEntry) -> bool {
    use crate::unknown_check::EntryIdentity;
    let db = bridge.db();
    let (Some(dir), Some(gone), Ok(renames)) = (
        path.parent(),
        path.file_name().and_then(|name| name.to_str()),
        db.queued_plain_renames(&entry.file_id),
    ) else {
        return false;
    };
    let Some(((op_id, _), earlier)) = renames.split_last().filter(|((_, name), _)| name == gone) else {
        return false;
    };
    let before = match earlier.last() {
        Some((_, name)) => name.as_str(),
        None => entry.path.trim_matches('/').rsplit('/').next().unwrap_or_default(),
    };
    let new_bytes = dir.join(before);
    if entry.is_dir() || !new_bytes.is_file() {
        return false;
    }
    let is_new = match crate::unknown_check::entry_identity_at(&new_bytes) {
        EntryIdentity::NotPlaceholder => true,
        // Queued as a new file already. Another item of the account there is a swap of two names: a delete.
        EntryIdentity::Names(id) => matches!(db.get_file(&id), Ok(Some(row)) if row.remote_updated_at <= 0),
        EntryIdentity::Nameless | EntryIdentity::Unreadable => false,
    };
    is_new && db.drop_unsent_rename(op_id).is_ok()
}

/// 0.9.3: the row a delete or a rename of the entry that was at `rel` is about. `identity` is the file id the entry's
/// placeholder names, as the event carried it; `renamed_to` where a rename put it (`None`: a delete). `None`: no item of
/// the account, or it is not certain which one; nothing is sent then.
///
/// Without an identity (a plain file or folder) it is the live row at `rel`. With one it is that item, and never
/// another one at the same path: an item in the Trash is not trashed or renamed again. An entry that was not where its
/// item's row says is the item only when this PC moved it there and the server does not know yet ([`moved_here_to`]);
/// else it was left behind when the item was moved elsewhere, and is nobody's.
///
/// 0.9.4: an entry can also be where its item's line has it: the item (or a folder it is in) was renamed elsewhere and
/// that is not done here yet. A rename of it is the person's newest wish, unless it only takes it to its row's place. A
/// delete there threw away a place, not the item: nothing is sent, and the item comes back at its new place, online
/// only ([`came_from_an_old_place`]); unless a program's save put its newest bytes there. A name that is never sent (Word's
/// `~WRL0001.tmp`) is where a program puts the original while it saves: see [`left_a_name_never_sent`].
///
/// 0.9.7: in the folder of a share the live row at `rel` counts only while the place says whose an entry is
/// ([`place_decides`](crate::engine_bridge::place_decides)). Else the entry was a file that only had the name of an item.
fn event_row(
    bridge: &EngineBridge,
    sync_root: &std::path::Path,
    rel: &str,
    identity: Option<&str>,
    renamed_to: Option<&std::path::Path>,
    check: ProtectionCheck,
) -> Result<Option<crate::state_db::FileEntry>, rusqlite::Error> {
    use crate::state_db::FileStatus;
    use crate::unknown_check::EntryIdentity;
    let db = bridge.db();
    let live = |row: &crate::state_db::FileEntry| row.status != FileStatus::Trashing;
    let live_at_rel = || -> Result<Vec<_>, rusqlite::Error> {
        Ok(db.file_rows_at_disk(rel)?.into_iter().filter(live).collect::<Vec<_>>())
    };
    // The row's entry was at `rel`, where the account has it or where its line does.
    let from_its_place = |row: crate::state_db::FileEntry| -> Result<Option<crate::state_db::FileEntry>, rusqlite::Error> {
        if same_place(&row.path, rel) {
            return Ok(Some(row));
        }
        Ok(match renamed_to {
            Some(to) => Some(row).filter(|row| {
                !crate::engine_bridge::relative_db_path(sync_root, to).is_some_and(|to| same_place(&row.path, &to))
            }),
            None => {
                if !fold_a_safe_save(bridge, sync_root, &row, true) && !a_save_is_at(sync_root, rel, &row) {
                    came_from_an_old_place(bridge, sync_root, &row)?;
                    // 0.9.5: the entry named the item, so it is certain that it has none now.
                    if !row.is_dir() && identity.is_some_and(|id| item_id_of(db, id).is_ok_and(|id| id == row.file_id)) {
                        crate::state_db::note_entry_gone(&row.file_id);
                    }
                }
                None
            }
        })
    };
    // A share's folder itself, deleted or taken out, comes back whatever it was. Under another name here it counts as the
    // share's only when it was an ordinary one, and that share's alone.
    let by_place = || -> Result<bool, rusqlite::Error> {
        if !crate::shared_container::is_directly_in(rel) {
            return crate::engine_bridge::place_decides(db, sync_root, rel);
        }
        let renamed = renamed_to.and_then(|to| crate::engine_bridge::relative_db_path(sync_root, to)).is_some();
        Ok(!renamed
            || !crate::state_db::FOLLOWS_PLACES
            || (identity.is_none()
                && crate::engine_bridge::shares_in(db, sync_root, rel)? == crate::engine_bridge::SharesIn::One))
    };
    let Some(identity) = identity else {
        if !by_place()? {
            return Ok(None);
        }
        let mut rows = live_at_rel()?;
        if rows.len() > 1 {
            // The entry of an item that is only online is a placeholder that names it.
            rows.retain(|row| row.status != FileStatus::CloudOnly);
        }
        return match rows.pop().filter(|_| rows.is_empty()) {
            Some(row) => from_its_place(row),
            None => Ok(None),
        };
    };
    let id = item_id_of(db, identity)?;
    // The app put this file in the Recycle Bin as its upload was cancelled: it never was an item of the account.
    if crate::state_db::was_cancelled(&id) {
        return Ok(None);
    }
    let named = db.get_file(&id)?;
    // An id that nothing here knows: up to 0.8.20 a file sent from this PC could keep a throwaway id. The one live file at
    // its path is the item then, as up to 0.9.2, also when only its placeholder is left here. An item in the Trash has its row, and one known under another
    // id has that id; neither gets here. Nor does the original of a kept copy: its item is gone.
    if named.is_none() && id == identity && !db.is_kept_original(rel)? && by_place()? {
        let mut files = live_at_rel()?;
        if let Some(file) = files.pop().filter(|_| files.is_empty())
            && !file.is_dir()
        {
            return from_its_place(file);
        }
    }
    let Some(row) = named.filter(live) else {
        if !by_place()? {
            return Ok(None);
        }
        // A folder can keep a trashed folder's identity while a live one has its place (populate.rs finds the name
        // taken; a failed revert). Once something of the live folder was put in it on this PC, or the app renames it,
        // it is the live one. Never for a file: its bytes are the trashed item's.
        let mut folders = live_at_rel()?;
        folders.retain(|row| row.is_dir());
        if let Some(folder) = folders.pop().filter(|_| folders.is_empty())
            && ((renamed_to.is_some() && check == ProtectionCheck::Skip) || db.has_items_put_in(&folder.file_id)?)
        {
            return Ok(Some(folder));
        }
        tracing::debug!("upload driver: a change of a leftover entry; its item is in the Trash or gone");
        return Ok(None);
    };
    let names_it = |place: Option<PathBuf>| {
        place.is_some_and(|place| {
            matches!(crate::unknown_check::entry_identity_at(&place),
                EntryIdentity::Names(id) if item_id_of(db, &id).is_ok_and(|id| id == row.file_id))
        })
    };
    let own_place = db.disk_path_of(&row.file_id, &row.path)?;
    // A delete of one entry of an item that still has its own (or has one there again) takes nothing away.
    if renamed_to.is_none()
        && (names_it(EngineBridge::placeholder_path_under(sync_root, rel))
            || names_it(EngineBridge::placeholder_path_under(sync_root, &own_place)))
    {
        tracing::debug!("upload driver: an entry of an item was removed, and the item still has one; nothing is sent");
        return Ok(None);
    }
    if renamed_to.is_none()
        && same_place(&row.path, rel)
        && same_place(&own_place, rel)
        && bridge.left_behind_takes_over(sync_root, &row)?
    {
        tracing::info!("upload driver: an entry of an item was removed, and the item has another one here; nothing is sent");
        return Ok(None);
    }
    if same_place(&row.path, rel) || same_place(&own_place, rel) {
        return from_its_place(row);
    }
    let name = rel.rsplit('/').next().unwrap_or(rel);
    // A walk was here first, and the line says already where this rename took the entry. Not by this process, so it is
    // the person's all the same; a program that puts its document back from a temporary name changed nothing.
    if check == ProtectionCheck::Check
        && (!crate::engine_bridge::is_ignored_finder_name(name) || crate::engine_bridge::is_left_out_only_when_new(name))
        && let Some(to) = renamed_to.and_then(|to| crate::engine_bridge::relative_db_path(sync_root, to))
        && same_place(&own_place, &to)
        && !same_place(&row.path, &to)
        && db.moved_place(&row.file_id)?.is_some()
    {
        return Ok(Some(row));
    }
    let is_the_item = if crate::engine_bridge::is_ignored_finder_name(name) && !crate::engine_bridge::is_left_out_only_when_new(name) {
        renamed_to.is_some_and(|to| left_a_name_never_sent(bridge, sync_root, &row, to))
    } else {
        // Or where the last event about it took it: renamed, and changed again before that was handled.
        (moved_here_to(db, &row, rel)? || bridge.last_seen_at(&row.file_id, rel))
            && !names_it(entry_place(db, sync_root, &row.file_id, &row.path))
            // The file a program put aside is deleted, and what it saved is at the item's own place.
            && !(renamed_to.is_none()
                && crate::engine_bridge::is_left_out_only_when_new(name)
                && a_save_is_at(sync_root, &own_place, &row))
    };
    if !is_the_item {
        tracing::debug!("upload driver: a change of a leftover entry; its item is at another place already");
        return Ok(None);
    }
    Ok(Some(row))
}

/// Whether an ordinary file is at `rel` on disk, where the entry of `row` was deleted: a program saved by delete and
/// write, and that is the item's newest save. Its line stays, and the file is looked at as an edit of it. One that cannot
/// be read now may be that too.
fn a_save_is_at(sync_root: &std::path::Path, rel: &str, row: &crate::state_db::FileEntry) -> bool {
    use crate::unknown_check::{EntryIdentity, entry_identity_at};
    !row.is_dir()
        && EngineBridge::placeholder_path_under(sync_root, rel).is_some_and(|place| match std::fs::symlink_metadata(&place) {
            Ok(meta) => match entry_identity_at(&place) {
                EntryIdentity::NotPlaceholder => meta.is_file(),
                EntryIdentity::Unreadable => true,
                EntryIdentity::Names(_) | EntryIdentity::Nameless => false,
            },
            Err(error) => error.kind() != std::io::ErrorKind::NotFound,
        })
}

/// The person deleted the entry of `row` at a place the account does not have it any more. Its line goes and it is only
/// online, a folder with everything in it, so the placeholder pass makes it at its row's place. An upload of it that
/// still waits keeps its own copy.
fn came_from_an_old_place(
    bridge: &EngineBridge,
    sync_root: &std::path::Path,
    row: &crate::state_db::FileEntry,
) -> Result<(), rusqlite::Error> {
    use crate::state_db::FileStatus;
    let db = bridge.db();
    note_gone_from_old_place(bridge, row);
    // The rows first, while the line still says where the entries were: a stop in between leaves the line, whose entry
    // the mover then finds missing.
    if row.is_dir() {
        crate::backup_protect::mark_missing_cloud_only(db, sync_root, &row.path);
    }
    db.set_status_if(&row.file_id, FileStatus::Local, FileStatus::CloudOnly)?;
    db.placeholder_is_gone(&row.file_id)?;
    db.forget_moved_place(&row.file_id)?;
    crate::state_db::note_places_freed();
    tracing::info!("upload driver: an entry was deleted at a place its item left; the item is not in the Trash");
    Ok(())
}

/// `row`'s entry had a name that is never sent, and is renamed to `to`: whether the item takes that name. Not when it
/// goes back to its own name, and not while something else is at its place: that is a program's save, and those bytes
/// are an edit of the item. Another item's placeholder there is a swap of two names.
fn left_a_name_never_sent(
    bridge: &EngineBridge,
    sync_root: &std::path::Path,
    row: &crate::state_db::FileEntry,
    to: &std::path::Path,
) -> bool {
    use crate::unknown_check::EntryIdentity;
    if crate::engine_bridge::relative_db_path(sync_root, to).is_some_and(|to| same_place(&row.path, &to)) {
        return false;
    }
    let Some(place) = entry_place(bridge.db(), sync_root, &row.file_id, &row.path) else {
        return false;
    };
    match std::fs::symlink_metadata(&place) {
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        Ok(_) => match crate::unknown_check::entry_identity_at(&place) {
            EntryIdentity::Names(other) => item_id_of(bridge.db(), &other).is_ok_and(|other| other != row.file_id),
            _ => false,
        },
    }
}

/// A local rename/move of a file or folder fired: which item it is about is [`event_row`]'s answer, and its new name
/// and folder are sent by [`send_rename`], as for one that a walk finds.
pub async fn handle_rename(
    bridge: &EngineBridge,
    sync_root: &std::path::Path,
    source: &std::path::Path,
    target: &std::path::Path,
) {
    handle_rename_with(bridge, sync_root, source, target, None, ProtectionCheck::Check).await;
}

/// [`handle_rename`], with the LD-0113 check as told.
pub async fn handle_rename_with(
    bridge: &EngineBridge,
    sync_root: &std::path::Path,
    source: &std::path::Path,
    target: &std::path::Path,
    identity: Option<&str>,
    check: ProtectionCheck,
) {
    // A rename whose target is engine-internal (or whose source was) is not a
    // user action we propagate.
    if crate::engine_bridge::path_is_engine_internal(sync_root, source)
        || crate::engine_bridge::path_is_engine_internal(sync_root, target)
    {
        return;
    }

    let Some(source_rel) = crate::engine_bridge::relative_db_path(sync_root, source) else {
        if crate::engine_bridge::relative_db_path(sync_root, target).is_some() {
            came_from_outside(bridge, sync_root, target, check == ProtectionCheck::Check);
        }
        return;
    };
    let target_rel = crate::engine_bridge::relative_db_path(sync_root, target);
    // LD-0113 §6.3, Amendment 6 (refused after the fact): a rename or move of an item in the Backups
    // tree, or a move of an item into it, that got through is not sent; the item goes back. The rule is about the
    // paths the account has.
    let row_side = |rel: &str| bridge.db().row_path_at_disk(rel).unwrap_or_else(|_| rel.to_string());
    let source_row_side = row_side(&source_rel);
    let above = |path: &str| path.rsplit_once('/').map_or("", |(above, _)| above).to_string();
    let target_row_side = target_rel.as_deref().map(|rel| {
        // Another name in the folder it is in: the item stays in the folder the account has it in.
        let folder = match above(rel) {
            folder if folder == above(&source_rel) => above(source_row_side.trim_matches('/')),
            folder if folder.is_empty() => folder,
            folder => row_side(&folder),
        };
        let name = rel.rsplit('/').next().unwrap_or(rel);
        if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") }
    });
    let mutation = crate::backup_protect::rename_mutation(source, target);
    if check == ProtectionCheck::Check
        && let Some(words) = crate::backup_protect::move_refusal(
            bridge.db(),
            &crate::backup_protect::own_backups(),
            &source_row_side,
            mutation,
            target_row_side.as_deref(),
        )
    {
        let moved_back = !source.exists()
            && target.exists()
            && std::fs::rename(target, source)
                .inspect_err(|error| {
                    // Zero-knowledge: the error kind only, never a path.
                    tracing::warn!(kind = ?error.kind(), "protected item: could not move it back");
                })
                .is_ok();
        if moved_back || !target.exists() {
            restore_protected(bridge, sync_root, &source_row_side, &words);
            return;
        }
        // The item, bytes and all, stays where it was put and cannot go back: it is sent as made, so the
        // drive and the server agree. Minting it again at its old place would leave this copy untracked,
        // to be uploaded as a new item (self-review, 2026-11-06).
        tracing::warn!("protected item: it could not be put back; the change is sent as made");
    }
    // Explorer's delete is a move into the Recycle Bin. Windows reports it as a delete too: the second one finds the
    // item in the Trash already.
    if target_rel.is_none() && mutation == beebeeb_core::backup::Mutation::Trash {
        handle_delete_with(bridge, sync_root, source, identity, ProtectionCheck::Skip);
        return;
    }
    let existing = match event_row(bridge, sync_root, &source_rel, identity, Some(target), check) {
        Ok(Some(entry)) => entry,
        // Source not tracked. The rename may have brought an untracked local
        // file to a new name — classify the TARGET as a possible new upload
        // instead (it will no-op if it is engine-owned / already tracked).
        Ok(None) => {
            if target_rel.is_some() {
                handle_settled_path(bridge, sync_root, target);
            }
            // Not a program's temporary name: what it does with the item is seen by the events that follow.
            if target.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
                !crate::engine_bridge::is_ignored_finder_name(name)
            }) {
                note_named_without_entry(bridge, sync_root, identity);
            }
            return;
        }
        Err(e) => {
            tracing::warn!(error = %e, "upload driver: rename source DB lookup failed; skipping");
            return;
        }
    };
    let Some(target_rel) = target_rel else {
        if check == ProtectionCheck::Check && is_a_share(bridge.db(), &existing.file_id) {
            crate::engine_bridge::tell_refused(true);
        }
        left_the_folder(bridge, sync_root, &existing);
        return;
    };
    // The drive rule was applied above (skipped for the engine's own change, or sent as made).
    let event = RenameEvent { source, by_this_process: check == ProtectionCheck::Skip };
    match send_rename(bridge, sync_root, target, &existing.file_id, identity, Some(event), ProtectionCheck::Skip) {
        Rename::Sent | Rename::Known => {}
        // Renamed again or deleted since: the next event tells, and this is where it will say the entry was.
        Rename::Stale => note_without_entry(bridge, sync_root, &existing, Some(&target_rel)),
        Rename::Later => bridge.note_renamed_here(target, &existing.file_id),
    }
}

/// LD-0113: the words `rel` is refused `mutation` with, from the state DB and what this device backs
/// up now (`crate::backup_protect`); `None` when it is not protected.
fn protected(bridge: &EngineBridge, rel: &str, mutation: beebeeb_core::backup::Mutation) -> Option<String> {
    crate::backup_protect::protected_reason(bridge.db(), &crate::backup_protect::own_backups(), rel, mutation)
}

/// LD-0113 §6.3, Amendment 6: a protected item a local change took away comes back from the state DB,
/// with everything under it. Its rows stay; each one whose bytes went with it (a downloaded file, a
/// folder) is cloud-only again, so its placeholder is minted again where it is missing, and nothing is
/// queued for the server. The person sees the words.
fn restore_protected(bridge: &EngineBridge, sync_root: &std::path::Path, rel: &str, words: &str) {
    let flipped = crate::backup_protect::mark_missing_cloud_only(bridge.db(), sync_root, rel);
    #[cfg(target_os = "windows")]
    {
        // One placeholder pass per burst: a folder's events arrive one per item, and each pass walks
        // every cloud-only row. What a skipped event needs, the next pass (or the tick's refresh) mints.
        static LAST_RESTORE: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
        let due = LAST_RESTORE.lock().is_ok_and(|mut last| {
            let due = last.is_none_or(|at| at.elapsed() >= Duration::from_secs(2));
            if due {
                *last = Some(Instant::now());
            }
            due
        });
        if due {
            crate::backup_protect::restore_placeholders_soon(bridge.db_arc(), sync_root);
        }
        crate::backup_protect::note_refusal(words);
        // Zero-knowledge: counts, never the item or the words (they carry a path).
        tracing::info!(
            flipped,
            pass = due,
            "protected item: a local change was not sent; its placeholder comes back"
        );
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (words, flipped);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_client::ApiClient;
    use crate::state_db::{FileStatus, OperationKind, StateDb};
    use std::collections::HashSet;
    use std::fs;
    use std::sync::Arc;

    mod scan;
    mod suppression;
    mod trashed_names;
    mod walk;
}
