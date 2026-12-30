//! Bridge between the Tauri runner, the SQLite state DB, and the
//! Beebeeb API client. Everything that "does sync work" goes through
//! this module:
//!
//! - **State machine** ([`FileSM`]) — explicit transition table for
//!   per-file lifecycle. The plan's value here is preventing nonsense
//!   transitions like Uploading → Downloading mid-flight.
//! - **`EngineBridge`** — owns the [`StateDb`] + [`ApiClient`] handles
//!   and exposes async operations: `hydrate_file` (cloud-only → local
//!   on demand) and the periodic `sync_tick` (metadata sweep, called
//!   from [`crate::runner`]).
//!
//! Spec: `docs/superpowers/plans/2026-05-07-desktop-sync-client.md`
//! Phase 1 Task 3.
//!
//! Content frames are opened only by core's pin-aware chunk_stream API. Transport
//! normalization accepts the existing raw and JSON envelopes without decrypting them.
//! ChunkDecryptor is the public facade over core StreamOpener; finish gates whole-file
//! publication. Indexed range reads authenticate frame zero before calling open_chunk.
// Platform-gated and integration-test helpers are not all reached by the test-support and unit-test builds.
// Test fixtures seal with the old sealers on purpose: they pin the on-disk format those still write.
#![cfg_attr(any(test, feature = "test-support"), allow(deprecated))]
#![cfg_attr(any(test, feature = "test-support"), allow(dead_code))]

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use zeroize::{Zeroize, Zeroizing};

use base64::Engine;
use beebeeb_types::EncryptedBlob;
use serde::{Deserialize, Serialize};

use crate::api_client::{ApiClient, DesktopUploadInitRequest};
use crate::conflict::is_text_file;
use crate::state_db::{
    ClaimOutcome, ClaimedOp, FileContractState, FileEntry, FileStatus, ItemKind, KeptReason, LocalActivityEventInput,
    LocalActivityKind, LocalFileId, Namespace, OperationKind, OperationPauseReason, PERMISSION_OWNER, PERMISSION_READ,
    PERMISSION_SHARE, PERMISSION_WRITE, ParkReason, PendingOperation, ServerFileId, StateDb, TookOver, UploadResume,
    VersionId,
};

pub struct EngineBridge {
    /// Which install this bridge works for: every config, state and staging path it resolves is this identity's.
    pub(crate) identity: &'static crate::identity::EngineIdentity,
    #[cfg(not(any(test, feature = "test-support")))]
    db: Arc<StateDb>,
    /// Tests of another crate read the database the bridge writes.
    #[cfg(any(test, feature = "test-support"))]
    pub db: Arc<StateDb>,
    api: Arc<ApiClient>,
    /// Wire-byte counters shared with the heartbeat producer. Both are
    /// drained (swapped to 0) once per beat; incremented by the chunk loops.
    pub wire: Arc<WireCounters>,
    /// Bytes done and total for every transfer in flight (task 1683 slice 2). The
    /// runner hands in the board the popover snapshot reads; a one-shot bridge
    /// keeps a private one nobody reads.
    transfers: Arc<crate::transfer_progress::TransferBoard>,
    /// Cooperative stop signal: `false` for the lifetime of a normal bridge. Flipped `true`
    /// by [`crate::runner::EngineRunner::abort`] BEFORE it even sends the
    /// tick-loop's cancel oneshot, so [`Self::process_due_operations`]
    /// (checked before every queued operation) and
    /// [`Self::queue_finder_create`]/[`Self::queue_finder_modify`]/
    /// [`Self::queue_finder_delete`] (checked before enqueuing) can refuse
    /// to start/queue further work immediately — instead of relying solely
    /// on `abort`'s tick-boundary cancel, which could otherwise let an
    /// entire in-progress due-operations batch, or a fresh watcher/File-
    /// Provider write landing mid-teardown, through unchecked.
    stopping: Arc<AtomicBool>,
    /// `stopping` is the engine's: what this bridge starts beside a call may outlive the call, and ends with the engine.
    /// A bridge made for one call holds copies of the token and the key that go when the call ends.
    is_the_engines: bool,
    /// Files whose landed Finder write still waits for its new thumbnails (spec §5.6). The
    /// landing takes the op off the queue before they are uploaded, and until they are, the
    /// server holds the previous version's (one per file): [`Self::finder_thumbnail`] refuses.
    thumbnails_pending: std::sync::Mutex<HashSet<String>>,
    /// Ids whose listing carries a 2236 request envelope (L12). A cache only:
    /// the authoritative fact is persisted on the record (P3-3).
    request_rows: std::sync::Mutex<std::collections::HashSet<String>>,
    /// The owner's request keys, loaded once per account pass instead of once
    /// per download (P2-2).
    pub(crate) request_keys: std::sync::Mutex<Option<crate::owner_keys::RequestKeys>>,
    /// 0.9.4: the shares whose items the queue pass that runs now changes, with their keys ([`shared_roots::KeysOfPass`]).
    keys_of_pass: std::sync::Mutex<shared_roots::KeysOfPass>,
    /// How the last look through each shared folder left it ([`shared_roots::LookedThrough`]).
    looked_through: std::sync::Mutex<HashMap<String, shared_roots::LookedThrough>>,
    /// Which own folders are shared, for the notes of new and moved items.
    pub(crate) member_keys: std::sync::Mutex<crate::owner_keys::publish::MemberKeyPasses>,
    /// Re-snapshots that failed in a row (spec §6.3.2, macOS): from
    /// [`FAILED_SNAPSHOTS_BEFORE_THE_QUEUE_RUNS`] on, a failed one no longer ends the tick.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    failed_snapshots: std::sync::atomic::AtomicU32,
    /// Task 2413: rows the last snapshot, or an op since, left out because their folder has no place here (its name
    /// cannot be read). Empty after a start: the first op on such a row then asks for one snapshot, which fills it.
    not_placed: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Task 2244: edits newly held since the scan last logged its count ([`Self::take_newly_held`]), by
    /// reason: content unknown, then base unknown. A hold made between passes (a file's close) is counted
    /// in the next pass's line.
    newly_held: [std::sync::atomic::AtomicUsize; 2],
    /// 0.9.4: entries a walk found renamed on this PC ([`Self::noted_renamed_here`]): where each is, and its item.
    renamed_here: std::sync::Mutex<std::collections::BTreeMap<PathBuf, String>>,
    /// 0.9.4: items an event left without an entry at their own place, each with where the event took it
    /// ([`Self::note_without_entry`]).
    without_entry: std::sync::Mutex<HashMap<String, Option<String>>>,
    /// 0.9.4: items the person deleted or moved out of the sync folder at a place the account does not have them any
    /// more, each with that place on disk: undone, the entry is back there, and that is no move (`watcher::renames`).
    pub(crate) gone_from_old_place: std::sync::Mutex<HashMap<String, String>>,
    /// 0.9.4: where a walk of this run found a second entry of an item, beside its own ([`Self::left_behind_takes_over`]).
    left_behind: std::sync::Mutex<HashMap<String, PathBuf>>,
    /// Spec D11 (task 1888, review P2): the account's resume and pass requests, shared with the runner. A one-shot
    /// bridge keeps a private one nobody moves. Off macOS, [`Self::process_due_operations`] sends nothing while a
    /// release waits for a pass ([`Self::a_pass_is_owed`]).
    resume: crate::runner::ResumeTicket,
    /// The sign-in this bridge's work belongs to: the engine's own moves to the own top level are remembered for it
    /// ([`share_home::went_home`]). `None`: not known, nothing is remembered.
    pub(crate) session: Option<crate::account::SessionGeneration>,
    /// The person's pause, shared with the runner: a step that runs starts nothing more while it is set. A one-shot
    /// bridge keeps a private one nobody sets.
    paused: Arc<AtomicBool>,
    /// LD-0113 (spec Amendment 8): `api` for the backup pass, built on first use; every request it makes carries
    /// `X-Beebeeb-Origin: backup` ([`ApiClient::for_backup_pass`]).
    backup_api: std::sync::OnceLock<Arc<ApiClient>>,
    /// Which queued write of a file a content modify may be queued after ([`Self::chained_after`]): any, unless the
    /// caller says otherwise (the viewer's save: its own opening's only).
    chain_after: crate::write_token::ChainAfter,
    /// The changes of the log applied past the cursor on disk (`beside_pull.rs`).
    applied_ahead: beside_pull::AppliedAhead,
    /// The window's own saves that the next content write replaces, as `(file id, op ids)`: retired in that write's
    /// accept ([`crate::state_db::Superseded`]). Empty for everything but a save made in the app.
    superseded: (String, Vec<String>),
    /// 0.9.4: the account refuses uploads: the others wait a moment ([`retry_rule`]).
    refusal_brake: retry_rule::RefusalBrake,
    /// 0.9.4: whether deletes are still arriving from the sync folder; the trashes queued meanwhile wait for the end.
    pub(crate) trash_hold: crate::watcher::TrashHold,
    /// 0.9.4: which item each folder made on this PC is, until it is a placeholder.
    pub(crate) plain_folders: crate::watcher::PlainFolders,
    #[cfg(any(test, feature = "test-support"))]
    pub seams: Seams,
}

/// One concern of the `EngineBridge` inherent impl; the type, its fields and the re-exports
/// stay in this facade, and inherent impls may span modules.
mod lifecycle;
mod upload;
// A small picture of a photo: sent, and once more after an answer that passes.
mod thumbnail_send;
pub(crate) use thumbnail_send::send_picture;
// Chunk format v2 on the upload path: the resume rule and the completion name.
mod upload_v2;
use upload_v2::SharedMaterial;
// A large upload that goes on where it was: its plan and its sealed pieces on disk.
mod upload_goes_on;
// A new file or folder in a folder somebody else shared with this account.
mod shared_create;
pub(crate) use shared_create::new_item_waits_on_disk_at;
// LD-0113: the backup uploader (a file read in place from a backed-up folder).
mod backup_tree;
pub(crate) mod backup_upload;
// LD-0113: the Backups root, the merge's moves and the device manifest.
mod backup_root;
mod chunk_frames;
#[cfg(unix)]
mod staged_plain; // A file written beside its place as it comes, put there whole.
mod chunk_lanes; // Up to four chunk PUTs of one upload at once, committed in order.
mod finder_create;
mod finder_edit;
mod finder_move;
mod put_back; // 0.9.5: a move out of the system's Trash.
// An open of the file asks whether a staged copy is a sealed blob (`state_db::StateDb::staged_save_source`).
pub(crate) use finder_edit::{is_sealed_office, sealed_office_metadata};
use finder_move::SaveMovePutBack;
mod hydrate;
// 0.9.4: which item an entry of the sync folder is, and where an item's entry is.
mod entry_found;
pub(crate) use entry_found::{
    ByPlace, EntryFound, entry_found, entry_is_at, folder_at, is_left_on_the_container, item_by_place, item_id_of,
    moved_here_to, names_another, place_as_line, rows_where_they_are, same_place,
};
pub use entry_found::{entry_place, is_items_own, try_entry_place};
mod not_sent_here;
pub use not_sent_here::{FileNotSent, NotSentHere, files_not_sent};
mod held_exits;
pub use held_exits::HeldSettled;
mod local_classify;
mod local_layout;
mod trashed_place;
// 0.9.4: a delete in the app that can still be taken back.
#[cfg(target_os = "windows")]
mod trash_waits;
#[cfg(target_os = "windows")]
pub(crate) use trash_waits::{take_back_waiting_trash, trashes_wait};
mod over_placeholder; // W4: a plain file put over an online-only one.
mod staged_damage; // M13: an upload whose staged copy is damaged.
pub(crate) use trashed_place::{ParentFolder, trash_in_place, trash_landing};
#[cfg(target_os = "windows")]
pub(crate) use trashed_place::restore_in_place;
#[cfg(target_os = "windows")]
use trashed_place::{put_back_unsent, remove_older_leftovers};
// 0.9.4: files that were never sent, before a delete for good takes them.
mod unsent_before_delete;
pub use unsent_before_delete::take_unsent_was_kept;
mod parent_trashed;
use parent_trashed::FolderInTrash;
pub use parent_trashed::StrandedOps;
mod operations;
pub(crate) use operations::new_change_is_due;
mod beside_pull; // The change log read while a long queue step sends.
pub use beside_pull::OpsPage;
mod send_lanes; // Several queued changes at once: which may start beside which.
// 0.9.4: which failures waiting cures, and the one release of what an older version stopped.
mod release_refused;
mod refused_deletes;
pub(crate) use refused_deletes::{SharedReadOnly, take_untold, tell_refused};
mod retry_rule;
mod line_waits; // What a gone connection made wait is due once it is back.
pub(crate) use line_waits::line_is_back;
// 0.9.7: whose a folder directly in "Shared with me" is, by what is on disk.
mod share_places;
pub(crate) use share_places::{SharesIn, is_another_items_folder, is_no_row_there, place_decides, shares_in};
#[cfg(all(target_os = "windows", test))]
pub(crate) use share_places::{folder_for_tests, share_folders};
mod shared_roots;
// 0.9.10: what the account changed in a share that ended goes to its own top level.
mod share_home;
mod home_told; // The person reads it: one notice, and a line in Sync history for each.
pub(crate) use home_told::{note_home, take_home_untold};
#[cfg(test)]
pub(crate) use share_home::set_shares_read_for_test;
pub(crate) use share_home::{CopyPlace, home_name, place_of_a_copy, remember_went, shares_read_since, went_home, went_home_by};
pub(crate) use shared_roots::{KnownFolderName, SharesBeside, known_shared_folder_name};
use shared_roots::own_key_of_shared_name;
// S6: a kept file this PC does not hold is fetched again.
mod kept_refetch;
#[cfg(all(target_os = "windows", test))]
pub(crate) use kept_refetch::fetch_kept_placeholder;
#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
pub(crate) use kept_refetch::queue_kept_step;
#[cfg(target_os = "windows")]
pub(crate) use kept_refetch::spawn_kept_batch;
#[cfg(target_os = "macos")]
pub(crate) use kept_refetch::{kept_changed_by_a_press, press_waits, spawn_finder_step};
pub use kept_refetch::{
    KEPT_REFETCH_PER_TICK, KEPT_REFETCH_READ_PER_TICK, KeptBatch, KeptFetch, KeptPlace, KeptRefetch, RunningGuard,
};
// A refused edit in the sync folder: kept both, before the pass below.
#[cfg(not(target_os = "macos"))]
mod keep_both_edit;
// Task 2523: another device's version reaches the copy on this PC.
mod stale_copies;
pub use stale_copies::{REFRESH_ORDER, RefreshStep, STALE_COPIES_PER_PASS, STALE_COPIES_READ_PER_PASS, StaleCopyPass};
// The days of the photos that were here before their column was, from the records on this computer.
mod photo_days;
// LD-0105 W2: a Windows range session's preparation and its "whole" record.
mod range_fetch;
// A file that is only partly on this PC (Windows): the version of its bytes, and a change made in it.
mod partly_edited;
#[cfg_attr(not(target_os = "windows"), allow(unused_imports))]
pub(crate) use partly_edited::hold;
pub use partly_edited::{BeforeFill, BytesOnDisk, FillRefused, ServedVersion, bytes_on_disk, gaps};
pub use backup_tree::{BackupChild, BackupFolderState, BackupSnapshot, tighter_clock};
#[cfg_attr(not(target_os = "windows"), allow(unused_imports))]
pub use range_fetch::{PrepEnd, RangePrep};
mod conflicts;
mod media_range; // The media player's range reader (slice M1): one pinned version, decrypted in memory only.

// ── Wire-byte counters (P1 — live throughput) ────────────────────────────────
//
// Two `AtomicU64` counters track bytes actually sent/received on the wire in
// the chunk loops (upload + download).  The heartbeat producer drains them with
// `swap(0)` each beat so it gets the delta over the beat interval — the true
// wire speed, not a file-completion delta.
//
// Both are incremented from async task context (no blocking), so `Relaxed`
// ordering is sufficient: each counter is touched only from the engine thread,
// and the heartbeat producer races on a separate task.  The only requirement is
// that the swap and the add are individually atomic — a consistent view across
// both counters simultaneously is NOT required (the heartbeat is a telemetry
// estimate, not an accounting figure).

// ── Per-file state machine ────────────────────────────────────────────────────

// ── EngineBridge ──────────────────────────────────────────────────────────────

// Files `cached_sha256_file_hex` read on this thread (tests count them).
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static HASH_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Task 2190: the op whose decision check fails, for the feed's per-item test.
    static FAIL_DECIDABLE_READ: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
thread_local! { pub static LEGACY_CHILD_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

// ── Periodic sync tick ────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    /// The production text of `src/<module>.rs` and every `src/<module>/` child, so a source guard
    /// scans every file the code lives in after a split. Test-only files are skipped and each
    /// file's `#[cfg(test)]` items are dropped.
    fn production_tree(module: &str) -> String {
        production_tree_parts(module)
            .into_iter()
            .map(|text| crate::source_pin::without_items(&text, &crate::source_census::TEST_ITEM_GATES))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The same files as [`production_tree`], with each file's `#[cfg(test)]` items kept: for a pin
    /// that asserts where a test-only item sits.
    fn production_tree_raw(module: &str) -> String {
        production_tree_parts(module).join("\n")
    }

    /// Both trees (`source_census`): a module the engine crate took over is read there.
    fn production_tree_parts(module: &str) -> Vec<String> {
        crate::source_census::production_tree_parts(module)
    }

    fn test_open_content_frame(key: &beebeeb_core::kdf::FileKey, bytes: &[u8]) -> Result<Vec<u8>, EngineError> {
        let mut reader = beebeeb_core::chunk_stream::ChunkDecryptor::for_push_with_file_key(
            beebeeb_core::kdf::FileKey::from_bytes(*key.as_bytes()),
            "legacy",
            beebeeb_core::chunk_stream::ExpectedChunkFormat::Unrecorded,
        );
        let data = reader.push_frame(&content_frame(bytes)?)?.data;
        reader.finish()?;
        Ok(data)
    }
    mod sf2237d {
        use super::*;
        include!("engine_bridge/2237d_tests.rs");
    }
    use super::*;
    use base64::Engine;
    use serde_json::json;
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::sync::Mutex;
    use std::thread;

    /// The settings as the suites see them: the real identity's file, in the test sandbox.
    fn settings() -> crate::config::DesktopConfig {
        crate::config::DesktopConfig::load_for(&crate::identity::REAL).unwrap()
    }

    mod app_rename_pull; // Fix-all 2, item 17: an app rename holds against the server's older rows.
    mod basics;
    mod beside_pull;
    mod fixture_lanes;
    mod send_lanes; // Several changes at once, and the rules that hold while they go.
    mod conflicts;
    mod cancelled_create; // 0.9.5: a new file deleted before the account has it stays deleted.
    mod finder_move;
    #[cfg(target_os = "macos")]
    mod put_back; // 0.9.5: an item put back from Finder's Trash.
    #[cfg(target_os = "macos")]
    mod refused_folder; // 0.9.5: a move into a folder the account refuses waits as long as the folder does.
    #[cfg(unix)] // `fp_create_in`
    mod waits_in_trash; // 0.9.5: what Finder makes in a folder that is in the Trash waits until it is live again.
    mod finder_queue;
    mod heal_2446;
    mod hydration;
    mod metadata;
    mod shared;
    mod trash_ops;
    mod unfinished_names;
    mod uploads;
    mod uploads_2;
    mod uploads_3;
    mod uploads_4;
    // LD-0113 Task D3: the backup uploader leaves the source untouched.
    mod backup_host;
    mod backup_uploads;
    // LD-0113 PR 2: the Backups root, the merge and the device manifest.
    mod backup_layout;
    mod conflicts_2;
    mod downloads;
    mod errors_types;
    mod finder_queue_2;
    mod finder_queue_3;
    mod finder_queue_4;
    mod finder_queue_5;
    mod finder_queue_6;
    mod finder_same_content; // dm-214: a modify with the file's own bytes queues no upload.
    mod first_list_retry; // fa2: a first list that failed is asked for again on a fast ladder (a Mac).
    mod follow_places_marks; // W22 (a): an online-only file moved here is marked in sync only when nothing of it waits.
    mod first_listing_speed; // RE-a: a 42k-row first listing, its budget and its progress.
    mod hydrate_files;
    #[cfg(unix)]
    mod staged_plain; // A download written to disk as it comes: whole at its place, or nothing.
    mod ipc;
    // S6: a kept file this PC does not hold is fetched again (Linux, through the queue).
    mod kept_refetch_s6;
    mod ld0105_u1_rows;
    mod ld0113_protect;
    mod logging;
    mod metadata_2;
    mod open_in_memory_routes;
    mod refusals;
    mod refusals_2;
    mod refusals_3;
    mod reg_1640;
    mod reg_1640_2;
    mod remote_move;
    mod review_2190;
    mod review_2190_2;
    mod review_t3;
    mod scan;
    mod shared_2;
    mod shared_places; // 0.9.7: two shares with one name on a PC.
    mod shared_beside; // What others change in a shared folder comes in beside a long step.
    // Task 2523: another device's version reaches the copy on this PC; a held edit is never hydrated over.
    mod stale_2523;
    // The data loss of 2026-12-17: bytes the engine placed itself are never the person's change.
    mod own_placement;
    // S6: a hydrate's start look; a save made after it is never replaced (Linux).
    mod start_look_s6;
    mod cursor_2272; // Task 2272: a failed op apply holds the cursor, retries, then parks.
    mod resnapshot_re3e; // RE3-e: a good snapshot is fetched once at start.
    mod sync;
    mod sync_2;
    mod sync_3;
    mod sync_4;
    mod sync_5;
    mod thumbnails;
    mod thumbnails_2;
    mod trash_markers;
    mod trash_ops_2;
    mod typed_ids;
    mod uploads_5;
    mod uploads_6;
    mod uploads_7;
    mod uploads_8;
    mod uploads_9;
    mod versions;
    mod versions_2;
    mod versions_3;
    mod video_frame;
    // Chunk format v2 (core 0.3.0): write then read, the completion name, resume, capabilities.
    mod format_v2;
    // rusqlite 0.41: a state database and a file of release 0.8.25, read by this build.
    mod upgrade_from_0_8_25;
    // Task 2407 (core 2404): each sync-folder site takes its conflict path on an 8.3 alias (stubbed check; Windows: real names).
    mod name_alias_2407;
    mod trashed_entries;
    mod unsent_before_delete;
    #[cfg(windows)]
    mod name_alias_2407_windows;
    // Task 2530: the ways out of a parked upload beyond the stale base.
    mod parked_exit;
    // Task 2409: Try again on a change that failed.
    mod unsent_retry;
    mod parent_trashed;
    // Chunk lanes: a chunk that fails twice is sent again by its lane; the session completes whole.
    mod chunk_lanes;
    // A large upload goes on with the same version, and never with another copy or session.
    mod upload_goes_on;
    // A large file goes straight to storage where the server offers it.
    mod upload_direct;

    use basics::{
        RecordedRequest, UploadMockServer, read_http_request_or_hangup, test_bridge, test_bridge_with_api,
        write_test_png,
    };
    use finder_queue_2::{capture_logs_async, fp_create};
    use finder_queue_5::{Refused, refuse, stop_refusing};
    #[cfg(unix)]
    use ipc::IpcHydrationMock;
    use metadata_2::patched_parents;
    use refusals_2::{reqwest_status_error, transient};
    use refusals_3::{PLANTED, assert_clean_line};
    #[cfg(target_os = "windows")]
    use reg_1640::{regression_1640_chunk, regression_1640_web_saves};
    use reg_1640::{
        regression_1640_edited_file_in_a_folder, regression_1640_edited_file_in_a_folder_in,
        regression_1640_synced_file,
    };
    use reg_1640_2::{regression_1640_new_placeholder, regression_1640_uploads_queued_for};
    use scan::{
        regression_2229_set_modified, task_2190_files_holding, task_2190_fu1_tick_after, task_2190_server_chunk,
        task_2190_web_saves,
    };
    use shared_2::{enqueue_test_operation, seed_bridge_entry, seed_bridge_row};
    use sync::{SyncMockServer, enc_name, snap_node};
    use sync_5::{landed_create, rule3_setup, thumbnail_blob};
    // The shared fixtures (`fixture_http.rs`, also built by the desktop shell's tests) name it bare.
    use crate::content_record::ContentRecord;
    use trash_markers::{MockServerFile, VersionedServerMock, VersionedServerState, mock_object_version_id};
    use uploads::{
        HydrationMockServer, TEST_FILE_ID, completion_name, encrypt_chunk_wire, http_bytes, http_json, http_json_dated,
        hydration_test_key, read_http_request, upload_mock_response, uploaded_plaintext, uploaded_record,
    };
    #[cfg(unix)]
    use uploads::{MockResponse, hydration_mock_response};
    use uploads_3::{ResumableUploadMock, ResumeMockMode, count_requests, init_item_id, resumable_create_op};
    #[cfg(target_os = "macos")] // the one test that restores over a landed save
    use uploads_5::list_seeded_version_as_protected;
    use uploads_5::{fp_save, protect_seeded_row, purge_as_revoked, queue_save, seed_uploaded_db_row, seed_uploaded_row};
    #[cfg(unix)]
    use uploads_7::{land_one_save, remote_update};
    use uploads_8::{assert_kept_uploading, failing_passes};
    use versions::{
        drain_upload_queue, finder_file_target, held_content_version, run_competing, versioned_server_answer,
    };
    #[cfg(unix)]
    use versions_2::{FP_ROOT, fp_create_in, listed_under, reparented_changes};
    use versions_2::{fp_save_moved, name_parent_status, seed_folder_row, seed_row_in_folder};
    #[cfg(target_os = "macos")]
    use versions_3::*;
}

/// The attempt resumed its persisted upload session, found it reaped (the server answered 404 or
/// 410) and abandoned it: the next attempt starts a fresh upload, so for a File Provider write the
/// failure is transient, never a counted one (spec §8.4). A 400 at any session, and a 404 or 410 at a
/// session opened in the same attempt, abandon the session too, but stay counted. It shows, and has
/// as its source, the failure it wraps, so every reading of the error's text and status stays as it
/// was.
#[derive(Debug)]
struct SessionAbandoned(anyhow::Error);

impl std::fmt::Display for SessionAbandoned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for SessionAbandoned {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        let inner: &(dyn std::error::Error + 'static) = self.0.as_ref();
        Some(inner)
    }
}

/// A Finder write could not be staged: the staging folder cannot be created or written to, and
/// on macOS nothing falls back to a folder the system may purge (spec §8.4). The reply is
/// `WriteRetryLater`, which the extension reports as a transient error, so the system keeps the
/// change and retries. Path-free on purpose: the text reaches the extension and the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-support"))), allow(dead_code))]
pub struct FinderStagingUnavailable(Option<std::io::ErrorKind>);

impl std::fmt::Display for FinderStagingUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(kind) => write!(f, "the staging folder is unavailable: {kind}"),
            None => f.write_str("the staging folder is unavailable: no data directory"),
        }
    }
}

impl std::error::Error for FinderStagingUnavailable {}

/// The result of [`EngineBridge::hydrate_file_range`]: the decrypted plaintext
/// covering the requested range, plus enough context for the caller to splice
/// out the exact `[required_offset, required_offset + required_length)` span.
#[cfg(any(target_os = "windows", any(test, feature = "test-support")))]
pub struct HydratedRange {
    /// Decrypted plaintext for chunks `[first_chunk, last_chunk]` — i.e. the
    /// smallest chunk-aligned span that covers the requested byte range. This
    /// is NOT necessarily aligned to the requested range itself; the caller
    /// must slice `data[required_offset - range_start_bytes ..]`.
    pub data: Zeroizing<Vec<u8>>,
    /// Absolute byte offset (into the full file) of `data[0]` — i.e.
    /// `first_chunk * chunk_size_bytes`.
    pub range_start_bytes: u64,
    /// `true` when `data` happens to cover the ENTIRE file (the covering-chunk
    /// range was `[0, chunk_count)`). Only then is a range hydration equivalent
    /// to a whole-file hydration for status-bookkeeping / resolve-or-error
    /// purposes.
    pub covers_whole_file: bool,
}

/// Test-only hooks at named points where the concurrency tests force an
/// interleaving (spec §13, "Concurrency tests"). Each hook fires once.
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub struct Seams {
    hooks: std::sync::Mutex<HashMap<&'static str, SeamHook>>,
    /// Staging bases this bridge uses instead of the process's (`stage_under`, macOS tests).
    staging_bases: std::sync::Mutex<Option<FinderStagingBases>>,
    /// The download transport this bridge uses (task 2173). Unset: `Auto`, so a test never reads
    /// the developer's `BB_TRANSPORT` or `desktop.toml`.
    transport: std::sync::Mutex<Option<crate::direct_download::Transport>>,
    /// Every direct storage fetch fails with this status, without a request (task 2173).
    storage_fail: std::sync::Mutex<Option<u16>>,
}

#[cfg(any(test, feature = "test-support"))]
type SeamHook = Box<dyn FnOnce() + Send>;

#[cfg(any(test, feature = "test-support"))]
impl Seams {
    pub fn arm(&self, name: &'static str, hook: impl FnOnce() + Send + 'static) {
        self.hooks.lock().unwrap().insert(name, Box::new(hook));
    }

    fn fire(&self, name: &'static str) {
        // Taken out first: the hook runs without the map's lock held.
        let hook = self.hooks.lock().unwrap().remove(name);
        if let Some(hook) = hook {
            hook();
        }
    }

    /// From now on this bridge stages Finder writes under `bases`, not the test sandbox.
    /// macOS only: its one caller is the macOS staging-folder test.
    #[cfg(target_os = "macos")]
    pub fn stage_under(&self, bases: FinderStagingBases) {
        *self.staging_bases.lock().unwrap() = Some(bases);
    }

    fn staging_bases(&self) -> Option<FinderStagingBases> {
        self.staging_bases.lock().unwrap().clone()
    }

    /// From now on this bridge downloads with `transport` (task 2173).
    pub fn use_transport(&self, transport: crate::direct_download::Transport) {
        *self.transport.lock().unwrap() = Some(transport);
    }

    /// From now on every direct storage fetch of this bridge fails with `status` (task 2173).
    pub fn fail_storage(&self, status: u16) {
        *self.storage_fail.lock().unwrap() = Some(status);
    }
}

mod types;
#[cfg(windows)]
pub use types::FetchedBytes;
use types::*;
pub use types::{
    CacheCleanupOutcome, CachePolicy, ConflictContentPreview, ConflictContentSide, ConflictDetected, FetchTicket,
    FetchedVersion, FpWrite, ParkedChoice, ParkedResolution, PinUpdateOutcome, SyncTickOutcome, TransferLoopOutcome,
    WireCounters, name_opens,
};
pub use types::{LocalEntry, NON_UUID, OpDone, PrunedEntry, RENAME_SETTLE_SECS, SyncFolderContent, log_alias_resolved};
// LD-0113 Amendment 7: the Windows-native rung removes a read-only Backups file the way the engine does.
#[cfg(all(any(test, feature = "test-support"), target_os = "windows"))]
pub use types::RemovedKind;
#[cfg(all(any(test, feature = "test-support"), target_os = "windows"))]
pub(crate) use types::engine_remove;
#[cfg(windows)]
pub(crate) use types::content_seq_for_wipe;

// The native app's open file: the whole file in memory, nothing recorded (`app::viewer_api`).
mod open_in_memory;
pub(crate) use open_in_memory::InMemoryOpen;
use open_in_memory::{OverInMemoryLimit, body_cap};
pub(crate) use upload_v2::RestoreSent;

mod errors;
use errors::*;
pub use errors::{
    AcceptsClosed, BehindAnotherWrite, EngineError, ItemInTrash, ParkNow, QueueStateMoved, QueuedCopyMissing,
    StagedCopyGone, ThumbnailNotYet, UnknownItem, UnsentLocalChange, engine_cause, error_category, error_http_status,
    loggable_id,
};
pub use errors::{OperationFailureClass, classify_operation_error, retry_delay_seconds};

mod content;
use content::*;
pub use content::{ContentFingerprint, PlaceSeen, cached_sha256_file_hex, content_frame, sha256_file_hex, sha256_hex};

mod media;
use media::*;

mod fs;
use fs::*;
pub use fs::{LocalPathVerdict, move_no_replace, path_is_engine_internal, relative_db_path};

mod meta;
pub(crate) use meta::recorded_pin;
#[cfg(windows)]
pub use meta::promote_fetched_content;
use meta::*;
pub use meta::{
    HydrateProgressFn, hydrate_dest_is_allowed, hydrate_final_status, item_content_version, item_version_identifier,
    wire_id_fields, write_hydrated_from_reader, write_hydrated_plaintext,
};
pub use meta::{HydrateSource, SharedRootRefreshOutcome};
// `test-support` exports it so the tests of a crate built on the engine can build the shared-folder fixture.
#[cfg(any(test, feature = "test-support"))]
pub use meta::SharedRootMapping;
#[cfg(any(test, feature = "test-support"))]
pub use meta_2::shared_roots_from_invite_response;

mod meta_2;
pub(crate) use meta_2::decrypt_shared_name_with_key;
pub(crate) use meta_2::is_opening_name;
pub use meta_2::parse_base_version_number;
use meta_2::*;

mod landing;
#[cfg(windows)]
pub use landing::retry_kept_originals;
use landing::*;
pub use landing::{finder_staging_candidates, keep_both_name};
mod staging_bases;
pub use landing::{
    FinderWriteItemKind, FinderWriteOutcome, FinderWriteTarget, VersionConflictEntry, version_conflict_feed_from_db,
};
mod ignored_names;
use ignored_names::wait_for_an_unfinished_file;
pub(crate) use ignored_names::{is_left_out_only_when_new, is_set_aside};
pub use ignored_names::{is_ignored_finder_name, is_system_file_name};
pub use staging_bases::FinderStagingBases;

pub mod syncflow;
// Folder digests (task 13): the sync drift check, started from the idle pull.
mod drift_check;
#[cfg(any(test, feature = "test-support"))]
pub use syncflow::sync_tick;
pub use syncflow::sync_tick_outcome;
use syncflow::*;
pub use syncflow::{
    init_conflict_class, is_failed_own_placement, local_file_path_under_sync_root, sync_folder_content,
};
