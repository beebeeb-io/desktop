//! SQLite-backed per-file sync state.
//!
//! Tracks the local mirror's view of every file in the vault: cloud-only
//! placeholder, downloading, fully local, uploading, conflicting, or in
//! some error state. The OS extensions (File Provider on macOS, Cloud
//! Files on Windows, FUSE on Linux) read this table to render the right
//! Finder/Explorer overlay icon; the daemon writes it as it makes
//! progress.
//!
//! Spec: `docs/superpowers/plans/2026-05-07-desktop-sync-client.md`
//! Phase 1 Task 1.
//!
//! ## Schema
//!
//! Single `files` table keyed by `file_id` (the server's UUID for the
//! file). `path` is the relative path inside the sync root. `status`
//! drives the overlay icon; the rest are bookkeeping.
//!
//! WAL journal mode so reads from the OS extension don't block the
//! daemon's writes.

use crate::diagnostic_redaction::{
    DiagnosticErrorCode, KnownNames, PAUSE_REASON_LABELS, QUEUE_KIND_LABELS, allowed_label, classify_error_code,
    redact_for_export, redact_secrets_only,
};
use rusqlite::{Connection, OptionalExtension, Result, params};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

#[cfg(test)]
#[path = "reconcile_measure_tests.rs"]
mod reconcile_measure_tests;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// How many of this thread's next landings fail, and whether as "database is locked".
    /// A thread-local, so parallel tests never share it: under `#[tokio::test]` the landing
    /// runs on the test's own thread.
    static FAIL_LANDINGS: std::cell::Cell<(u32, bool)> = const { std::cell::Cell::new((0, false)) };
}

/// one `files` row as the ownership proof judges it.
#[cfg(any(target_os = "windows", target_os = "macos", test, feature = "test-support"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProofRow {
    pub file_id: String,
    pub parent_id: Option<String>,
    /// Its path under the sync root ('/'-separated). 128 of the 2,979 nested rows made on the maintainer's PC have no
    /// parent link, so a walk up falls back to the row at the path's folder.
    pub path: String,
    /// In the person's own files (`namespace = 'my_files'`), not a folder shared with them.
    pub my_files: bool,
    /// Judged against the server's tree: not made on this PC. A row made here has `current_version` and
    /// `remote_updated_at` both at 0 and a queued create names it.
    pub server_named: bool,
}

/// one queued operation, by what it acts on.
#[cfg(any(target_os = "windows", target_os = "macos", test, feature = "test-support"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProofOp {
    pub op_id: String,
    pub file_id: Option<String>,
    pub parent_id: Option<String>,
    /// `operation_queue.kind`, as stored.
    pub kind: String,
}

/// one change held as `found_while_paused`, as the card counts it.
#[cfg(any(target_os = "windows", target_os = "macos", test, feature = "test-support"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldChange {
    pub op_id: String,
    /// `operation_queue.kind`, as stored.
    pub kind: String,
    /// It creates its item (`CREATE_OP_SQL`).
    pub creates: bool,
    /// Its own row or its folder is in a folder shared with this account (`namespace != 'my_files'`).
    pub shared: bool,
}

/// T61, P9: the next `n` landings on this thread fail with a database error.
#[cfg(any(test, feature = "test-support"))]
pub fn fail_next_landings_for_test(n: u32) {
    FAIL_LANDINGS.with(|left| left.set((n, false)));
}

/// m-11's pause filter: the next `n` landings on this thread fail as SQLite's "database is
/// locked", which `classify_operation_error` reads as `Locked`, a pause.
#[cfg(any(test, feature = "test-support"))]
pub fn fail_next_landings_as_locked_for_test(n: u32) {
    FAIL_LANDINGS.with(|left| left.set((n, true)));
}

/// Owned handle to the local SQLite state database.
///
/// One instance per running daemon process. The inner `Connection` is
/// wrapped in a `Mutex` so `StateDb: Send + Sync` and an `Arc<StateDb>`
/// can be shared with `tokio::spawn`-ed futures (rusqlite's
/// `Connection` is `Send` but `!Sync` on its own). Lock contention is
/// fine for our access pattern: the daemon does one tick every 5
/// seconds and OS-extension callbacks are infrequent.
pub struct StateDb(conn_lock::ConnLock, std::sync::atomic::AtomicU64);

#[cfg(test)]
mod tests {
    mod open_and_cache;

    /// Task 2240: file rows in a fresh state.db, enough to fill several times SQLite's default page cache (about 300
    /// bytes each). The scan's lookups find them as `dir/<i>.txt`.
    const TASK_2240_ROWS: usize = 20_000;

    fn task_2240_add_rows(path: &Path, from: usize, rows: usize, padding: usize) {
        let mut conn = Connection::open(path).unwrap();
        let tx = conn.transaction().unwrap();
        let content_type = "x".repeat(padding);
        for i in from..from + rows {
            tx.execute(
                "INSERT INTO files (file_id, path, content_type) VALUES (?1, ?2, ?3)",
                params![format!("f{i}"), format!("dir/{i}.txt"), content_type],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    }

    fn task_2240_db() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        StateDb::open(&path).unwrap();
        task_2240_add_rows(&path, 0, TASK_2240_ROWS, 200);
        (dir, path)
    }

    /// One pass of the scan's lookups when every file is settled: the row stamp of every file, as
    /// `run_one_scan_with` reads it. Returns the pages the pass read from the file.
    fn task_2240_pass(db: &StateDb) -> i64 {
        let before = db.page_reads();
        for i in 0..TASK_2240_ROWS {
            assert!(db.file_row_stamp_by_path(&format!("dir/{i}.txt")).unwrap().is_some());
        }
        db.page_reads() - before
    }

    fn task_2240_cache_size(db: &StateDb) -> i64 {
        db.0.lock()
            .unwrap()
            .query_row("PRAGMA cache_size", [], |row| row.get(0))
            .unwrap()
    }

    /// This test binary, as a path a child can start even when a rebuild or a cleanup replaced or removed the file at
    /// `current_exe()` during the run (a full suite beside other builds): on Linux `/proc/self/exe` names the running
    /// inode itself.
    fn own_binary() -> std::path::PathBuf {
        #[cfg(target_os = "linux")]
        {
            std::path::PathBuf::from("/proc/self/exe")
        }
        #[cfg(not(target_os = "linux"))]
        {
            std::env::current_exe().unwrap()
        }
    }

    /// Task 2240: runs `measure` in a fresh copy of this test binary that runs only the test `name`.
    ///
    /// A page-read count must not depend on the tests running beside it. The SQLite that rusqlite 0.32 bundled was
    /// built with `SQLITE_ENABLE_MEMORY_MANAGEMENT`, so all the connections of a process shared one page-cache LRU
    /// and a connection that read more than its own cache took the oldest pages of the others; the one rusqlite
    /// 0.41 bundles is built without it. The own process is kept: the measurement then holds whichever way the
    /// library is built. The parent passes only when the child ran exactly one test, passed, and printed what it
    /// measured.
    fn task_2240_in_own_process(name: &str, measure: impl FnOnce() -> String) {
        const CHILD: &str = "BB_TASK_2240_PAGE_CACHE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            println!("task 2240 child {name}: {}", measure());
            return;
        }
        let out = std::process::Command::new(own_binary())
            .args([
                "--exact",
                &format!("state_db::tests::open_and_cache::{name}"),
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "the child run of {name} failed:\n{stdout}\n{stderr}"
        );
        assert!(
            stdout.contains("test result: ok. 1 passed;"),
            "the child ran no test:\n{stdout}"
        );
        let proof = format!("task 2240 child {name}: ");
        let line = stdout.lines().find(|line| line.contains(&proof));
        println!(
            "{}",
            line.unwrap_or_else(|| panic!("the child never measured:\n{stdout}"))
        );
    }

    mod signout_and_activity;

    fn finalization(op: &str) -> UploadFinalization {
        UploadFinalization {
            op_id: op.into(),
            local_file_id: format!("local-{op}"),
            server_file_id: format!("server-{op}"),
            target_path: format!("dir/{op}.txt"),
            payload_path: format!("proof-{op}"),
            stamped: false,
            review: None,
        }
    }

    use super::*;

    /// Task 2190: a `local` file row for the held-edit tests.
    fn held_row(file_id: &str, path: &str) -> FileEntry {
        FileEntry {
            file_id: file_id.to_string(),
            path: path.to_string(),
            status: FileStatus::Local,
            size_bytes: 1,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: ItemKind::File,
        }
    }

    use tempfile::tempdir;

    // ── transfer activity + backlog (task 1683 slice 2) ──────────────────────

    fn queued_op(id: &str, kind: OperationKind, file_id: &str) -> PendingOperation {
        PendingOperation {
            op_id: id.into(),
            kind,
            file_id: Some(file_id.into()),
            parent_id: None,
            target_path: None,
            metadata_json: None,
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts: 0,
            max_attempts: 5,
            next_retry_at: 0,
            last_error: None,
            backup_source_key: None,
            created_at: 1,
            updated_at: 1,
        }
    }

    fn transfer(direction: &'static str, name: &str, at: i64) -> TransferActivityInput {
        TransferActivityInput {
            direction,
            file_id: Some(format!("id-{name}")),
            file_name: name.into(),
            rel_path: Some(format!("Work/{name}")),
            bytes: 10,
            occurred_at: at,
        }
    }

    mod files_and_purge;
    mod trashed_names;

    fn seed_contract_row(
        db: &StateDb,
        file_id: &str,
        path: &str,
        parent_id: Option<&str>,
        status: FileStatus,
        cache_bytes: i64,
    ) {
        db.upsert_file(&FileEntry {
            file_id: file_id.into(),
            path: path.into(),
            status,
            size_bytes: cache_bytes,
            modified_at: 0,
            content_hash: None,
            remote_updated_at: 0,
            parent_id: parent_id.map(str::to_string),
            item_kind: ItemKind::File,
        })
        .unwrap();
        let mut contract = db.get_file_contract_state(file_id).unwrap().unwrap();
        contract.parent_id = parent_id.map(str::to_string);
        contract.cache_bytes = cache_bytes;
        db.set_file_contract_state(&contract).unwrap();
    }

    // ── prune_absent direct unit coverage (issues 4/5/6) ──────────────────────

    /// Insert a settled own-tree row with an explicit `remote_updated_at`.
    fn seed_own_row(db: &StateDb, file_id: &str, status: FileStatus, remote_updated_at: i64) {
        db.upsert_file(&FileEntry {
            file_id: file_id.into(),
            path: format!("{file_id}.txt"),
            status,
            size_bytes: 1,
            modified_at: 0,
            content_hash: None,
            remote_updated_at,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
    }

    const FAR_FUTURE: i64 = 4_000_000_000; // > any realistic remote_updated_at

    mod prune_and_finder;

    fn queued(op_id: &str, kind: OperationKind, file_id: &str, payload: Option<&str>) -> PendingOperation {
        PendingOperation {
            op_id: op_id.into(),
            kind,
            file_id: Some(file_id.into()),
            parent_id: None,
            target_path: None,
            metadata_json: None,
            payload_path: payload.map(str::to_string),
            base_version: None,
            base_object_version_id: None,
            attempts: 0,
            max_attempts: 25,
            next_retry_at: 0,
            last_error: None,
            backup_source_key: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    mod landing_and_snapshots;
    // Task 2199 (dc-103b).
    mod content_seq;
    mod thumbnail_flag;

    // ── orphan-subtree + delete_file_subtree coverage (task 0806) ──────────────

    /// Seed an own-tree row at an explicit `path` with a given kind, so the
    /// path-prefix orphan logic can be exercised (a folder + its descendants).
    fn seed_own_at(db: &StateDb, file_id: &str, path: &str, is_dir: bool) {
        db.upsert_file(&FileEntry {
            file_id: file_id.into(),
            path: path.into(),
            status: FileStatus::CloudOnly,
            size_bytes: 1,
            modified_at: 0,
            content_hash: None,
            remote_updated_at: 0,
            parent_id: None,
            item_kind: if is_dir { ItemKind::Folder } else { ItemKind::File },
        })
        .unwrap();
        // upsert_file does NOT persist item_kind (it's owned by the contract row),
        // so a folder must have its kind stamped via the contract state.
        if is_dir {
            db.set_file_contract_state(&FileContractState {
                file_id: file_id.into(),
                namespace: Namespace::MyFiles,
                parent_id: None,
                shared_root_id: None,
                share_id: None,
                owner_email: None,
                permission_bits: 0,
                item_kind: ItemKind::Folder,
                content_type: None,
                current_version: 0,
                current_object_version_id: None,
                local_base_version: 0,
                local_hash: None,
                cache_path: None,
                cache_bytes: 0,
                pin_state: PinState::Inherit,
                inherited_pin_state: PinState::Inherit,
                last_sync_at: 0,
            })
            .unwrap();
        }
    }

    /// A row the server holds at `version`, under `object`.
    fn seed_restorable_row(db: &StateDb, file_id: &str, version: i64, object: &str) {
        db.upsert_file(&FileEntry {
            file_id: file_id.into(),
            path: "notes.txt".into(),
            status: FileStatus::Local,
            size_bytes: 1,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
        let mut contract = db.get_file_contract_state(file_id).unwrap().unwrap();
        contract.current_version = version;
        contract.current_object_version_id = Some(object.into());
        db.set_file_contract_state(&contract).unwrap();
    }

    fn version_and_object(db: &StateDb, file_id: &str) -> (i64, Option<String>) {
        let contract = db.get_file_contract_state(file_id).unwrap().unwrap();
        (contract.current_version, contract.current_object_version_id)
    }

    // ── bandwidth_samples (task 0810 — P3) ───────────────────────────────────

    mod change_log_and_account;

    // ── Mbps <-> kbps conversion (task 0810 — E) ─────────────────────────────
    //
    // The desktop UI exposes bandwidth caps as Mbps; config.rs stores them as
    // kbps.  These tests encode the conversion contract so a future refactor
    // can't silently break it.

    // ── task 0828 regression: orphaned children of an absent folder ───────────
    //
    // Scenario: a folder was already trashed on the server when the desktop's
    // snapshot ran, so the snapshot excluded the folder row.  The folder's
    // CHILDREN were ingested by a prior snapshot and stored with
    // `parent_id = <folder_id>` via `set_file_contract_state`.  When the
    // desktop later receives a `file_trash` sync op for the folder,
    // `get_file(folder_id)` returns `None` — the old `None => {}` no-op left
    // the children as permanent ghost rows.
    //
    // `delete_orphaned_children_of_absent_folder` must sweep and remove ALL
    // descendant rows even when the folder row itself is absent.

    // ------------------------------------------------------------------
    // Task 1697: per-domain change log + monotonic anchor (state_db).
    // RED-first: these were written against unmodified code and were seen
    // failing (no fp_changes table, no API) before the implementation.
    // ------------------------------------------------------------------

    use super::FpChangeKind;

    fn seed_child(db: &StateDb, file_id: &str, path: &str, kind: ItemKind) {
        seed_child_under(db, file_id, path, kind, None);
    }

    fn seed_child_under(db: &StateDb, file_id: &str, path: &str, kind: ItemKind, parent_id: Option<&str>) {
        db.upsert_file(&FileEntry {
            file_id: file_id.into(),
            path: path.into(),
            status: FileStatus::Local,
            size_bytes: 5,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: kind.clone(),
        })
        .unwrap();
        // parent_id is a contract-owned column (upsert_file never writes it);
        // the contract write is what puts the row in its real parent folder.
        let parent = parent_id.map(str::to_string);
        db.set_file_contract_state(&FileContractState {
            file_id: file_id.into(),
            namespace: Namespace::MyFiles,
            parent_id: parent,
            shared_root_id: None,
            share_id: None,
            owner_email: None,
            permission_bits: 0,
            item_kind: kind.clone(),
            content_type: None,
            current_version: 1,
            current_object_version_id: None,
            local_base_version: 0,
            local_hash: None,
            cache_path: None,
            cache_bytes: 0,
            pin_state: PinState::Inherit,
            inherited_pin_state: PinState::Unpinned,
            last_sync_at: 0,
        })
        .unwrap();
    }

    // ------------------------------------------------------------------
    // Task 1697 review fix (T2): `record_file_change` stamped
    // `recorded_at = 0`, so the macOS signal path's 7-day sweep
    // (`sweep_file_changes(now - 7d)`) deleted the ENTIRE fresh log right
    // after asking File Provider to enumerate it — Finder received an empty
    // feed and missed every update. RED-first: these tests were run against
    // the `recorded_at = 0` insert and were seen failing (0 fresh rows
    // survived the sweep; recorded_at read back 0).
    // ------------------------------------------------------------------

    fn recorded_at_of(db: &StateDb, file_id: &str) -> i64 {
        db.0.lock()
            .expect("state_db mutex poisoned")
            .query_row(
                "SELECT recorded_at FROM fp_changes WHERE file_id = ?1",
                params![file_id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    }

    // ── R10 (spec 2026-10-06 §5.6): local data is bound to the account that created it ──

    // ── Rule 5: the item's status follows the queue (spec §9.1–§9.2) ──────────

    mod backup;
    mod clock_plans;
    mod poll_cost;
    mod shell_ports;
    mod startup_and_accepts;
    mod unsent;

    /// A row the server holds at version 1.
    fn seed_v1_row(db: &StateDb, file_id: &str) {
        seed_own_row(db, file_id, FileStatus::Local, 10);
        let mut contract = db.get_file_contract_state(file_id).unwrap().unwrap();
        contract.current_version = 1;
        db.set_file_contract_state(&contract).unwrap();
    }

    /// One File Provider save of `file_id` on `base`, through the accept transaction.
    fn accept_save(db: &StateDb, op_id: &str, file_id: &str, base: Option<&str>) -> AcceptOutcome {
        let payload_path = format!("/staged/{op_id}");
        db.track_staged_payload(&payload_path, None, false).unwrap();
        db.accept_finder_write(
            &FinderAccept {
                retire_parked: None,
                op_id,
                file_id,
                kind: FinderAcceptKind::Modify { incoming_base: base },
                parent_id: None,
                target_path: Some("a.txt"),
                metadata_json: "{}",
                payload_path: &payload_path,
                size_bytes: 3,
                modified_at: 100,
                backup_source_key: None,
                now: 100,
            },
            &|_, _| Vec::new(),
        )
        .unwrap()
    }

    fn queued_token(outcome: AcceptOutcome) -> String {
        match outcome {
            AcceptOutcome::Queued { token, .. } => token,
            other => panic!("the save is queued: {other:?}"),
        }
    }

    fn status_of(db: &StateDb, file_id: &str) -> FileStatus {
        db.get_file(file_id).unwrap().unwrap().status
    }

    fn changes_of(db: &StateDb, file_id: &str) -> usize {
        db.list_file_changes(None)
            .unwrap()
            .map(|(changes, _)| changes.into_iter().filter(|change| change.file_id == file_id).count())
            .unwrap_or(0)
    }

    fn accept_late_save(db: &StateDb, payload_path: &str) -> AcceptOutcome {
        db.accept_finder_write(
            &FinderAccept {
                retire_parked: None,
                op_id: "op-late",
                file_id: "late",
                kind: FinderAcceptKind::Modify {
                    incoming_base: Some("1"),
                },
                parent_id: None,
                target_path: Some("late.txt"),
                metadata_json: "{}",
                payload_path,
                size_bytes: 4,
                modified_at: 20,
                backup_source_key: None,
                now: 30,
            },
            &|_, _| Vec::new(),
        )
        .unwrap()
    }

    fn seeded_for_a_late_accept() -> (tempfile::TempDir, StateDb) {
        let dir = tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        seed_own_row(&db, "late", FileStatus::Local, 10);
        let mut contract = db.get_file_contract_state("late").unwrap().unwrap();
        contract.current_version = 1;
        db.set_file_contract_state(&contract).unwrap();
        db.track_staged_payload("/staged/late", None, false).unwrap();
        (dir, db)
    }
}

/// Tasks 1888 + 2226 (spec §4 D1-D4, D8, D14; I1-I4, §5): the reconcile pass against a real database.
#[cfg(test)]
mod reconcile_tests {
    mod pass;
}

mod activity;
// LD-0113: backup ops, their sessions and records.
mod backup;
mod cache;
// LD-0105: a Windows placeholder's minted version (task 2180) and the poisoned placeholders (spec S6).
mod cf_streaming;
#[cfg_attr(not(target_os = "windows"), allow(unused_imports))]
pub use cf_streaming::RecordedIdentity;
mod custody;
mod files;
pub use files::RowSeen;
pub(crate) use files::held_name_in;
// The number that moves with every change of the rows the sums and the sidebar's figures come from.
mod files_mark;
// The rows written since the placeholder passes last looked.
mod files_touched;
pub use files_touched::{TOUCHED_CAP, Touched};
pub mod fp_listing;
pub mod fp_shared;
// Items an earlier version listed without the right to be moved, told to Finder again.
#[cfg(any(target_os = "macos", test, feature = "test-support"))]
mod fp_movable;
// What this PC keeps, one query each (the native This PC and Sync pane).
mod kept;
pub use kept::{KeptRow, KeptSummary};
mod guide_mark;
mod kept_marks;
mod landing;
mod missing_files;
pub use missing_files::LocalFile;
// A rename or move made here that the server does not have yet: what waits for it, and its undo.
mod local_moves;
use local_moves::{PastSave, past_refused_save_conn, save_move_waits_conn, sent_change_conn, unblock_move_out_conn};
use local_moves::{moves_into_deleted_go_back_conn, note_own_trash_of_moved_folders_conn, saves_follow_conn};
mod ops;
// Photo sources' folders from Files (DW-0604), per account.
mod photo_folders;
mod removals;
// 0.9.4: what a delete for good would take of files that were never sent.
mod unsent_before_delete;
pub use unsent_before_delete::{SubtreeDelete, UnsentCopy, UnsentFile, UnsentKeeping};
mod trash_fold;
// 0.9.5: an item taken out of the Trash, with what went there with it.
mod put_back;
#[cfg(target_os = "macos")]
pub(crate) use put_back::{ASK_WHAT_STAYS_KEY, ids_of_listed};
pub(crate) use trash_fold::FOR_GOOD_KEY;
pub use put_back::PutBack;
// 0.9.4: the deletes that were not done, listed for the person.
mod refused_deletes;
pub use refused_deletes::{DeleteEnd, RefusedDelete};
mod trash_settle;
mod schema;
// 0.9.8: why a file is not sent, for its mark in Finder.
mod send_trouble;
pub use send_trouble::SendTrouble;
use send_trouble::{record_changed_trouble_conn, trouble_before_conn};
// drive-mac-093-10: the names the search index matches, read by query.
pub(crate) mod search;
// Where the push of the search index to the server keeps its place (fix-all 2, item 16).
mod search_push;
mod search_recent;
mod share_marks;
pub use share_marks::{MarkKind, is_unreadable_mark, normalized_email};
// The items whose key a shared folder is still owed, and the ones answered "Not now" to (W16).
mod share_keys;
pub use share_keys::OwedShareKey;
// Task 2523: copies on this PC whose agreed content is behind the current version.
mod stale_copies;
pub use stale_copies::StaleCopy;
mod place_writes;
// M13: a staged copy's hash. W4: the version a plain file over an online-only one is based on.
mod staged_hash;
// The staged copies nothing names, and what they are while they stay.
mod unfinished_copies;
pub use unfinished_copies::UnfinishedCopy;
mod over_placeholder;
pub use place_writes::{DeadPlaceWrite, OwnPlacement, PlaceRecorded, PlaceWrite};
// 0.9.4: items whose entry in the sync folder is not where their row says.
mod moved_places;
mod shared_container;
pub(crate) mod share_places; // 0.9.7: two shares whose rows have one place.
pub use moved_places::{
    FOLLOWS_PLACES, MovedPlace, PlaceWait, WAITING_PLACES_REST, WaitingPlace, first_walk_can_begin, first_walk_owed, note_entry_gone, note_places_freed,
    take_places_freed,
};
// dc-103c: placeholders holding ranges of a version the server moved past.
mod stale_ranges;
#[cfg_attr(not(target_os = "windows"), allow(unused_imports))]
pub use stale_ranges::StaleRanges;
// Which version the bytes in a Windows placeholder are of, for the whole-file fetch.
mod fill;
pub use fill::{FilledVersion, STALE_RANGES};
mod account_switch;
mod signout;
mod sync;
// LD-0113: the server's `system_role` of a row (the Backups root).
mod system_role;
// dc-168: the server's `has_thumbnail` of a row.
mod thumbnail_flag;
// fa2-photos: the server's `created_at` of a row, the one date of a photo no later server operation touches.
mod server_created;
// The days of the photos that were here before their column was: how far they are filled in.
mod photo_days;
// dc-136b: a row whose newest server name could not be read.
mod name_unreadable;
// mac-253: the same marks asked for one folder.
mod folder_marks;
pub use name_unreadable::unlock_key_tag;
// Folder digests (task 13): what the sync drift check trusts of the server tree, and the mirror reads it compares.
pub(crate) mod folder_digests;
// fd-18: the backup digest cache, kept across restarts.
pub(crate) mod backup_digest_cache;
// LD-133: each backup folder's last completed scan, kept across restarts.
mod backup_scan_stats;
// What waits and what could not be backed up, for the Backups page.
mod backup_failures;
pub use backup_failures::{BackupDropNote, BackupFailure, BackupPassEnd, BackupUploadCounts};
// LD-142: "Back this up anyway" overrides, kept across restarts.
mod backup_skip_overrides;
pub use backup_scan_stats::BackupScanRow;
// M12: the change time and digest a backup record holds.
mod backup_change_time;
pub use backup_change_time::{BACKUP_FOUND_CHANGED_MS, BackupChangeNote, BackupChangeRow, BackupContentSeen};
mod test_hooks;
// Task 2409: the changes "Not sent" counts, one row each.
mod unsent;
// Task 2530: the ways out of a parked upload that This PC offers.
mod parked_exit;
pub use parked_exit::{ParkExit, ParkedSettle, RemoveParked};
use parked_exit::{park_exits_conn, settleable_at_conn};
// 0.9.4: a share that ended, and a change of it that was not sent.
mod ended_shares;
pub use ended_shares::EndedShares;
mod share_home;
pub use share_home::RestingSave;
use share_home::retire_with_its_chain_conn;
mod new_items_home;
pub use new_items_home::{NewItemHome, NewItemToTake};
// Task 2524: the held edits as This PC lists them.
mod held_overview;
pub use held_overview::{DOWNLOAD_AGAIN, HELD_UNCHECKED_NAMES, HeldEdits, HeldRow};
// What the Uploads panel cancels: a NEW file never in Beebeeb (its change, its row), and the sizes it shows.
mod unsent_cancel;
// The saves of a file an app is still writing: sent once it rests.
pub(crate) mod settling;
mod superseded;
pub use superseded::Superseded;
// New files and folders in a folder somebody else shared: where they are, and their move.
mod new_in_share;
pub use new_in_share::PlaceOfNew;
mod new_folder_id;
// What stays here although the list of an older server does not name it.
mod only_here;
// Which keys open the content of a shared file's version.
mod content_opens;
// 0.9.4: the uploads and new folders an older version stopped, sent again once.
mod release_refused;
pub use release_refused::OldStops;
pub use release_refused::RefusedShared;
// A refused edit in the sync folder: kept both.
#[cfg(not(target_os = "macos"))]
mod keep_both_edit;
#[cfg(not(target_os = "macos"))]
pub use keep_both_edit::{PlaceHolds, RefusedEdit, RefusingVersion};
use superseded::{retire_superseded_conn, take_over_waiting_conn, waiting_behind_its_create_conn};
use unsent::{NOT_DOWNLOADED_SQL, REFUSAL_PAUSES_SQL, UNSENT_KINDS_SQL, send_again_conn};
pub use unsent::{RetryOutcome, UnsentChange, UnsentPage};
pub use unsent_cancel::{CancelDone, CancelNew, was_cancelled};

mod types;
use types::*;
pub use types::{
    AcceptOutcome, BackupEnqueue, BackupLayout, BackupPassMark, BackupPassRecord, BackupStop, BackupStopWrite,
    BackupUploadOp, BackupUploadResume, ClaimOutcome, ClaimedOp, EngineStartRepair, FP_LOG_TOP, FileChange,
    FileContractState, FileEntry, FileStatus, FinderAccept, FinderAcceptKind, FinderEnqueue, QueuedRow,
    FinderWrite, FpChangeKind, ItemKind, ItemPresentation, KeptCopy, KeptCopyInput, KeptReason, LandingInput,
    LandingOutcome, LocalActivityEvent, LocalActivityEventInput, LocalActivityKind, LocalStatePurge, Namespace,
    NO_CONNECTION, NewBackupUpload, OpOrigin, OperationKind, OperationPauseReason, PERMISSION_OWNER, PERMISSION_READ,
    PERMISSION_SHARE, PERMISSION_WRITE, ParkReason, PendingOperation, PinState, PrunedRow, PurgeGuardRead,
    QueueDiagnostics, RetireParked, RevokedSharedCache, STOPPED_PARENT_TRASHED, STOPPED_RENAMED_ELSEWHERE, SnapshotVersion, TookOver, TransferActivity,
    TransferActivityInput, TransferBacklog, UploadFinalization, UploadResume, WAITS_FOR_ACCOUNT, WAITS_FOR_ITEM_KEY,
    WAITS_FOR_LINE, WAITS_FOR_OTHER_UPLOAD, WAITS_FOR_SPACE, WaitingRow, WriteOrigin,
};

pub use types::{SERVER_TIME_UNKNOWN, date_is_known};
mod types_surface;
pub use types_surface::{BandwidthSample, HeldGroup, QueueHold, StagedSaveSource, TreeRow};

// Win-27: the one-time repair of the copies 0.9.x left with a zero tail (`windows_cf::repair_zero_tail`).
mod zero_tail;
pub use zero_tail::{CameLast, SentWhileOpen, StagedLast, ZeroTailCandidate};

mod sql;
use sql::*;
pub use sql::{ALIAS_MAX_AGE_SECS, GuardedRow, LOCAL_ACTIVITY_MAX_ROWS, TRANSFER_ACTIVITY_MAX_ROWS, decode_os_state};
pub use sql::{is_file_provider_trash, page_cache_limit_kib, tree_holds_a_file};

mod conn;
// dc-163: the re-entrant connection lock and the first pull's write batch.
mod conn_lock;
pub use conn_lock::{PULL_BATCH_ROWS, WriteBatch};
use conn::*;

mod read_only;
pub use read_only::ReadOnlyOpenError;

mod error;
pub use error::StateDbError;
use error::*;

mod flags;
use flags::*;

mod ids;
use ids::*;
pub use ids::{LocalFileId, ServerFileId, VersionId};

mod parent_trashed;
mod reconcile;
pub use reconcile::RECONCILE_UNITS_PER_TX;
use reconcile::*;
