//! Long-running engine task: owns the lock file + state DB + API
//! client, runs a periodic sync tick, emits status events to the
//! WebView via Tauri.
//!
//! Phase 1 Task 3 of the desktop sync client plan. Replaces the
//! earlier `beebeeb_sync::SyncEngine` placeholder with a real loop
//! built around [`crate::engine_bridge`] + [`crate::api_client`] +
//! [`crate::state_db`].
//!
//! ## Lifecycle
//!
//! - `EngineRunner::spawn` is called from either:
//!   - `apply_session` (via `start_engine_if_possible`) immediately after
//!     the browser-login handoff installs a fresh session, or
//!   - `pick_sync_root` if a session is already in memory when the
//!     first-launch picker resolves.
//!
//! - The runner drops the prior runner first so a re-login or a
//!   sync-root change cleanly tears down the old task.
//!
//! - On `clear_session` (logout) or app shutdown, [`EngineRunner::abort`]
//!   is called: a oneshot fires, the task exits, the lock file is
//!   released via the `LockFile` `Drop` impl.
//!
//! ## Status events
//!
//! The task emits `engine-status` events. The payload, the seven `state`
//! values (`running` / `idle` / `syncing` / `paused` / `offline` / `error` /
//! `stopped`) and the rules that pick one live in [`crate::engine_status`]. The
//! tray tooltip listener (`attach_tray_status_listener` in `lib.rs`) and the
//! popover snapshot consume this stream.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(test)]
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::host::{ConflictAutoResolved, ConflictNotice, EngineEvent, EngineHost, Notice};

/// The program around the engine: where its events, notices and questions go.
pub type Host = Arc<dyn EngineHost>;

/// Tells the host that the engine task ended, when it drops (every way out of [`run`], an abort included).
struct EndedGuard(Host);

impl Drop for EndedGuard {
    fn drop(&mut self) {
        self.0.start_report(StartReport::Ended);
    }
}

use crate::sync_view::StartReport;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::api_client::{ApiClient, HeartbeatBody};
use crate::conflict::auto_resolution_deadline;
use crate::engine_bridge::{
    ConflictDetected, EngineBridge, OperationFailureClass, WireCounters, classify_operation_error, sync_tick_outcome,
};
use crate::engine_status::{Activity, Pull, StatusTracker, compute_activity, pulled_outcome, tick_outcome};
use crate::lockfile::LockFile;
use crate::state_db::{FileStatus, StateDb};
use crate::state_paths;

/// The heartbeat of this device: how to stop it, its task, and the id it was registered under.
type Heartbeat = (oneshot::Sender<()>, JoinHandle<()>, Arc<std::sync::OnceLock<String>>);

/// API base URL the engine talks to.
///
/// Returns the value of the `BB_API_BASE` environment variable when it is set
/// and non-empty, falling back to the production endpoint.  A trailing slash is
/// stripped so callers that do `format!("{base}/api/v1/...")` never produce a
/// double-slash.  Leading/trailing whitespace is also trimmed.
///
/// # Local dev / testing
///
/// ```bash
/// # Point the desktop at a local API server:
/// BB_API_BASE=http://localhost:3001 bun run tauri:dev
/// # or against a WSL2 IP:
/// BB_API_BASE=http://10.100.0.239:3001 bun run tauri:dev
/// ```
///
/// Packaged release builds ship without this variable set, so they always hit
/// `https://api.beebeeb.io`. A unit-test build never does: see [`TEST_API_BASE`].
pub fn api_base_url() -> String {
    api_base_url_from(std::env::var("BB_API_BASE").ok().as_deref())
}

/// The production API, the default of every build but a unit-test build.
#[cfg_attr(any(test, feature = "test-support"), allow(dead_code))]
const PRODUCTION_API_BASE: &str = "https://api.beebeeb.io";

/// A unit-test build has no production default: with `BB_API_BASE` unset it talks to a closed
/// loopback port, so no lib test can reach the production API (a test that needs a server starts
/// its own and sets `BB_API_BASE`). After a CLI test once ran against the developer's live session.
#[cfg(any(test, feature = "test-support"))]
pub const TEST_API_BASE: &str = "http://127.0.0.1:9";

/// The API base of a build whose host names none: production, except in a unit-test build (the closed loopback
/// port of [`TEST_API_BASE`]). Reads no environment: the native shell uses this, so `BB_API_BASE` cannot move it
/// to another server.
pub fn default_api_base() -> String {
    api_base_url_from(None)
}

/// [`api_base_url`] for a given `BB_API_BASE` value.
fn api_base_url_from(env: Option<&str>) -> String {
    let trimmed = env.unwrap_or_default().trim();
    if trimmed.is_empty() {
        #[cfg(any(test, feature = "test-support"))]
        return TEST_API_BASE.to_string();
        #[cfg(not(any(test, feature = "test-support")))]
        return PRODUCTION_API_BASE.to_string();
    }
    trimmed.trim_end_matches('/').to_string()
}

// ── Heartbeat telemetry ───────────────────────────────────────────────────────
//
// The runner loop publishes its current high-level engine state into a shared
// `TelemetryState`; the heartbeat producer task reads it each beat, snapshots
// the state DB for live counts/bytes, and POSTs a heartbeat. Decoupling the two
// (loop writes, producer reads) keeps the heartbeat cadence independent of the
// 5s sync tick — the Bandwidth view gets a steady beat even while a tick is
// mid-flight.

/// The loop's one wait, in the order `run`'s `select!` always had (`biased`: the cancel first, then the tick), plus the
/// send phase's wake. The phase's arm has no precondition. `select!` evaluates an `if` precondition once, when it
/// starts waiting, so an arm disabled then cannot be woken by `notify_one` until another arm fires: a phase armed while
/// the runner waits would get no queue step until the next tick, up to 30 s later. The `Notify` fires only when
/// `arm()` or the phase's driver wakes it (a wake with no phase running finds `phase_step_due` false), and `notify_one`
/// stores a permit when nobody waits, so a wake sent mid-tick is not lost.
///
/// `retry_at`: while the account's first file list has not come, when the wait a failure left is over (fix-all 2,
/// 04-first-sync: 2, 5, 10, 20, 40, then 60 s, see `first_list_retry`): the whole tick then, not at the next 30 s tick.
async fn next_wake(
    cancel: &mut oneshot::Receiver<()>,
    tick: &mut tokio::time::Interval,
    send_phase: &SendPhaseLink,
    transfers: &crate::transfer_progress::TransferBoard,
    retry_at: Option<tokio::time::Instant>,
) -> Wake {
    tokio::select! {
        biased;
        _ = cancel => Wake::Cancel,
        _ = tick.tick() => Wake::Tick,
        // w31: Try again on a first file list that failed: the whole tick now, not up to 30 s later.
        _ = transfers.pull_asked() => Wake::Tick,
        _ = retry_due(retry_at) => Wake::Tick,
        _ = send_phase.wake.notified() => Wake::Phase,
        _ = send_phase.nudge.notified() => Wake::Nudge,
    }
}

/// Returns at `at`, never when there is none.
async fn retry_due(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// The runner task body. Acquires the lock, opens the state DB,
/// builds the API client + engine bridge, ticks every
/// [`TICK_INTERVAL`] running [`sync_tick`], exits when the cancel
/// channel fires.
/// One INFO line for a finished phase of engine start or the first tick: its name, the milliseconds it took and a row
/// count. No name or path (spec §11). `phase` is spelled in words the log file's word list has, with spaces: any other
/// word is written there as `<…>`. The count is `row_count`: a bare number of six digits is not written.
fn phase_timing(phase: &'static str, started: std::time::Instant, row_count: usize) {
    tracing::info!(
        phase,
        ms = started.elapsed().as_millis() as u64,
        row_count,
        "engine phase timing"
    );
}

async fn run(
    identity: &'static crate::identity::EngineIdentity,
    app: Host,
    api_base: String,
    sync_root: PathBuf,
    session_token: zeroize::Zeroizing<String>,
    master_key: zeroize::Zeroizing<[u8; 32]>,
    controls: RunnerControls,
) {
    // Task 1538 Codex P1: destructured immediately so the rest of this
    // (already long-standing) function body is untouched — every field
    // below is used exactly as the old flat `cancel`/`sync_paused`/
    // `auth_health`/`ipc_bind_error`/`stopping` parameters were.
    let RunnerControls {
        mut cancel,
        sync_paused,
        auth_health,
        ipc_bind_error,
        stopping,
        send_phase,
        resume,
    } = controls;

    QUITTING.store(false, Ordering::SeqCst);
    // The token this runner sends: a 401 it feeds is held against the session only while this is still the session's
    // token (`AuthHealth::bind_feed_token`; a password change replaces it while this runner runs on).
    auth_health.bind_feed_token(&session_token);

    // Only consumed inside the `#[cfg(unix)]` IPC block below — Windows has
    // no Unix-socket daemon endpoint (see that block's own doc comment), so
    // the parameter would otherwise go unused on a Windows build.
    #[cfg(not(unix))]
    let _ = &ipc_bind_error;

    // However this task ends (a return below, the loop's end, an abort that drops it), the host hears that it
    // ended: a handle's view then never says sync runs when it does not (`crate::sync_view`).
    let _ended = EndedGuard(app.clone());
    let gate_started = std::time::Instant::now();

    #[cfg(target_os = "windows")]
    if let Err(error) = crate::windows_cf::wait_for_credential_release().await {
        emit_status(&app, "error", Some(&sync_root), Some(&error));
        return;
    }
    #[cfg(target_os = "windows")]
    crate::backup_protect::set_notifier(app.clone());
    // macOS: the working-set signal goes through the host's File Provider bridge (a host without one: no-op).
    crate::file_provider_port::install_from(app.as_ref());
    // Never in a folder another sync provider registered (the test build in the real app's, or the reverse).
    if let Err(msg) = crate::sync_root_owner::check(identity, &sync_root) {
        tracing::error!(error = %msg, "the sync folder belongs to another provider; the engine does not start");
        emit_status(&app, "error", Some(&sync_root), Some(&msg));
        return;
    }
    // Windows Cloud Files: connect the sync root before any placeholder work.
    // Beebeeb metadata now lives in the app-local state dir, but Cloud Files
    // placeholder seeding still needs a connected root later in this task.
    // An engine runs only on a root that is registered and connected: a
    // failed connect ends the task here, before any API client exists.
    #[cfg(target_os = "windows")]
    match crate::windows_cf::connect_root(identity, &sync_root) {
        Ok(explorer) => app.start_report(StartReport::Connected { explorer }),
        Err(code) => {
            let refused = crate::app::SyncStartRefused::RegistrationFailed { code };
            tracing::error!(
                kind = refused.kind(),
                "the sync folder is not connected; the engine does not start"
            );
            app.start_report(StartReport::Refused(refused));
            emit_status(&app, "error", Some(&sync_root), Some(&refused.to_string()));
            return;
        }
    }

    if let Err(e) = state_paths::prepare_beebeeb_state_dir_for_sync_root(identity, &sync_root) {
        let msg = format!("prepare app-local state dir: {e}");
        tracing::error!(error = %msg);
        emit_status(&app, "error", Some(&sync_root), Some(&msg));
        return;
    }

    // Acquire the mutual-exclusion lock in app-local state, outside the user's
    // synced files.
    let _lock = match LockFile::acquire(identity, "desktop") {
        Ok(l) => l,
        Err(msg) => {
            tracing::error!(error = %msg, "could not acquire .beebeeb-sync.lock");
            emit_status(&app, "error", Some(&sync_root), Some(&msg));
            return;
        }
    };

    // Open the state DB from app-local data. The migration step above already
    // created the directory and moved any legacy sync-root metadata out.
    let state_dir = match state_paths::beebeeb_state_dir_for(identity) {
        Ok(path) => path,
        Err(e) => {
            let msg = format!("resolve state dir: {e}");
            tracing::error!(error = %msg);
            emit_status(&app, "error", Some(&sync_root), Some(&msg));
            return;
        }
    };
    phase_timing("gate", gate_started, 0);
    let open_started = std::time::Instant::now();
    let db = match StateDb::open(state_dir.join(state_paths::STATE_DB_FILENAME)) {
        Ok(d) => Arc::new(d),
        Err(e) => {
            let msg = format!("open state.db: {e}");
            tracing::error!(error = %msg);
            emit_status(&app, "error", Some(&sync_root), Some(&msg));
            return;
        }
    };
    phase_timing("state open", open_started, 0);
    // LD-0113 §6.3: what this device backs up now (the device folder from the state DB's resolved layout), before
    // the engine bridge is registered for the delete and rename callbacks to ask.
    crate::backup_protect::refresh_own_backups(identity, &db);
    // No runner survives a restart: clear every queue claim, and remove the staged
    // copies the queue released and nothing references any more (spec §8.7 S3, S6).
    match db.engine_start_repair() {
        Ok(repair) => {
            crate::staged_payload::remove_released(&db, &repair.released_payloads);
            if repair.claims_cleared > 0 || !repair.released_payloads.is_empty() {
                tracing::info!(
                    claims_cleared = repair.claims_cleared,
                    released = repair.released_payloads.len(),
                    "engine start: queue claims cleared, released upload copies removed"
                );
            }
        }
        // A category only: the error's text can carry a path (spec §11).
        Err(e) => tracing::warn!(
            reason = crate::engine_bridge::error_category(&e),
            "engine start repair failed"
        ),
    }
    // Then the staged plaintext copies nothing will upload: an accept that never committed, a
    // copy whose row an older build's sign-out deleted (spec §8.7 S6). Here, after the claims
    // are cleared and before the IPC server below serves a write. A stopping engine's IPC handler
    // can still be inside an accept (its connection tasks are aborted, not awaited); the accept's
    // own transaction requires its copy's journal row, which the sweep deletes before it unlinks
    // the copy, so such an accept either committed first or queues nothing and is retried.
    #[cfg(target_os = "macos")]
    match crate::staged_payload::sweep_unreferenced(&db, &crate::engine_bridge::finder_staging_candidates(identity)) {
        Ok(sweep) => {
            if sweep.unfinished > 0 || sweep.unjournalled > 0 {
                tracing::info!(
                    unfinished = sweep.unfinished,
                    unjournalled = sweep.unjournalled,
                    "engine start: staged copies no queue row names removed"
                );
            }
            if let Some(reason) = sweep.failure {
                tracing::warn!(
                    kept = sweep.kept,
                    reason,
                    "engine start: staged copies no queue row names kept; removal is retried at the next start"
                );
            }
        }
        Err(e) => tracing::warn!(
            reason = crate::engine_bridge::error_category(&e),
            "engine start: removing staged copies no queue row names failed"
        ),
    }
    // Uploads an earlier build queued get a write id and are marked as from an earlier build,
    // so they are never handed over; their bases are left as they are (spec §10.2–§10.3). Before
    // the reconcile below, which keeps a row with an unparked Finder upload (one with a write id)
    // uploading. macOS only: on Windows it would hand write ids to Cloud Files uploads, which have
    // no base.
    #[cfg(target_os = "macos")]
    match db.mark_earlier_build_uploads() {
        Ok(0) => {}
        Ok(marked) => tracing::info!(
            marked,
            "engine start: uploads from an earlier build marked; their bases are unchanged"
        ),
        Err(e) => tracing::warn!(
            reason = crate::engine_bridge::error_category(&e),
            "engine start: marking earlier-build uploads failed"
        ),
    }
    // The count is the rows reset; a row whose Finder upload resumes stays `Uploading` and is
    // not counted (spec §9.2). Each reset changes how its item is presented, so the first tick's
    // working-set signal carries the reset ids (below, as the signal's opening debt).
    let reset_item_ids = match db.reconcile_stale_in_flight_on_startup() {
        Ok(reset_item_ids) => {
            let reset = reset_item_ids.len();
            if reset > 0 {
                tracing::info!(
                    reset,
                    "engine start: stale in-flight rows from a previous engine session reset"
                );
            }
            reset_item_ids
        }
        Err(e) => {
            tracing::warn!(
                reason = crate::engine_bridge::error_category(&e),
                "could not reconcile stale in-flight state rows on startup"
            );
            Vec::new()
        }
    };

    // 0.9.3: what an older version left of trashed items, once, before anything on disk is judged by the rows. On a Mac
    // too: there the wrongly marked items are missing from their folder and show in Finder's Trash.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    match db.settle_trash_once() {
        Ok(None) => {}
        Ok(Some(marked)) => tracing::info!(marked, "engine start: rows of trashed items settled; the list is asked once"),
        Err(e) => tracing::warn!(
            reason = crate::engine_bridge::error_category(&e),
            "engine start: rows of trashed items could not be settled"
        ),
    }

    // 0.9.10 (Windows): what was written last before this start has its whole content before the watcher or an upload
    // looks at it; the files that came last are looked at beside the engine, below.
    #[cfg(target_os = "windows")]
    let came_last = {
        let (db, root) = (db.clone(), sync_root.clone());
        tokio::task::spawn_blocking(move || crate::windows_cf::after_a_stop::at_start(&db, &root))
            .await
            .unwrap_or_default()
    };

    // The token's buffer MOVES into the client (nothing is copied); the key is copied into it once. Both
    // wrappers are dropped right here, so the wiped originals do not live as long as this task.
    let binding_started = std::time::Instant::now();
    let mut session_token = session_token;
    let api = Arc::new(ApiClient::new(
        api_base,
        std::mem::take(&mut *session_token),
        *master_key,
    ));
    drop(session_token);
    drop(master_key);
    #[cfg(target_os = "windows")]
    crate::windows_cf::track_credentials(&api);
    // Shares `stopping` with `EngineRunner::abort` (task 1538 Codex P1) so
    // this bridge — and every clone of it handed to the IPC socket server
    // (below) and the Windows upload watcher — observes a stop request the
    // instant `abort()` sets it, not just at this loop's next tick boundary.
    // Task 1683 slice 2: the board the popover snapshot reads (managed app state),
    // or a private one when this runner has no app state (tests).
    let transfers = app
        .transfer_board()
        .unwrap_or_default();
    // Spec D11: the bridge's queue reads the account's pass requests, so it sends nothing while a release
    // waits for a pass.
    let bridge = Arc::new(
        EngineBridge::new_with_stop_flag(identity, db.clone(), api.clone(), stopping)
            .with_transfers(transfers.clone())
            .with_resume(resume.clone())
            .with_pause(sync_paused.clone()),
    );
    // 0.9.4: what an older version stopped for good is sent again, once (what the server refused because that version was too old:
    // whenever there is some), and before the first tick's reconcile pass.
    {
        let bridge = bridge.clone();
        let release = move || bridge.release_what_an_older_version_stopped(now_secs());
        match tokio::task::spawn_blocking(release).await {
            Ok(Ok(None)) => {}
            Ok(Ok(Some(released))) => {
                tracing::info!(released, "engine start: uploads an earlier build stopped are sent again");
            }
            Ok(Err(e)) => tracing::warn!(
                reason = crate::engine_bridge::error_category(&e),
                "engine start: uploads an earlier build stopped could not be released"
            ),
            Err(_) => tracing::warn!("engine start: uploads an earlier build stopped could not be released"),
        }
    }
    // The changes of items from a share that the server refused an older version: once, too.
    {
        let (bridge, sync_root) = (bridge.clone(), sync_root.clone());
        let release = move || bridge.release_refused_shared_changes(&sync_root, now_secs());
        match tokio::task::spawn_blocking(release).await {
            Ok(Ok(None)) => {}
            Ok(Ok(Some(done))) if done == crate::state_db::RefusedShared::default() => {}
            Ok(Ok(Some(done))) => {
                tracing::info!(
                    released = done.released,
                    taken_back = done.taken_back,
                    "engine start: refused changes of shared items are sent again, old deletes of them are taken back"
                );
            }
            Ok(Err(e)) => tracing::warn!(
                reason = crate::engine_bridge::error_category(&e),
                "engine start: refused changes of shared items could not be released"
            ),
            Err(_) => tracing::warn!("engine start: refused changes of shared items could not be released"),
        }
    }
    // What each request saw of the link (offline vs server did not answer).
    let link = api.link();
    send_phase.attach(link.clone());
    let tracker = Arc::new(StatusTracker::new(Some(sync_root.to_string_lossy().into_owned())));
    // `syncing` needs a pulse: the tick awaits every due upload to completion, so
    // the post-tick counts are almost always zero (see `engine_status`).
    let _status_pulse = AbortWorkerOnDrop(
        tokio::spawn(run_status_pulse(
            app.clone(),
            tracker.clone(),
            db.clone(),
            transfers.clone(),
            sync_paused.clone(),
        ))
        .abort_handle(),
    );

    // ── Heartbeat telemetry (the WRITE/PRODUCE side of the Bandwidth view) ──
    //
    // Register THIS device + open ONE sync session, then spawn a producer task
    // that posts live telemetry on its own cadence. All best-effort: a failed
    // registration logs and ends the producer's task, so the sync engine runs
    // exactly as before, just without telemetry. The producer's cancel handle +
    // its `Arc<ApiClient>`/`Arc<StateDb>` clones live for the loop's lifetime;
    // teardown below (after the loop breaks) fires the cancel so the producer
    // stops — and drops its session token — on logout/lock/shutdown alongside
    // the rest of the engine.
    phase_timing("account binding", binding_started, 0);
    let telemetry = Arc::new(Mutex::new(TelemetryState {
        engine_state: "running".to_string(),
        current_file: None,
    }));
    // The registration asks the server twice. It runs in the producer's task, beside the start: a slow server, or none,
    // holds up neither Finder's socket below nor the first tick.
    // The session's id is kept here too, so the teardown below can post a final "stopped" beat under it.
    let mut heartbeat: Option<Heartbeat> = {
        let (hb_cancel_tx, mut hb_cancel_rx) = oneshot::channel::<()>();
        let registered_as = Arc::new(std::sync::OnceLock::new());
        let handle = tokio::spawn({
            let (api, db) = (api.clone(), db.clone());
            let (telemetry, sync_paused) = (telemetry.clone(), sync_paused.clone());
            let (wire, auth_health) = (bridge.wire.clone(), auth_health.clone());
            let registered_as = registered_as.clone();
            async move {
                let plan_started = std::time::Instant::now();
                let registered = tokio::select! {
                    biased;
                    _ = &mut hb_cancel_rx => return,
                    registered = register_session(&api, &auth_health) => registered,
                };
                phase_timing("plan ask", plan_started, usize::from(registered.is_some()));
                let Some((session_id, interval)) = registered else {
                    return;
                };
                let _ = registered_as.set(session_id.clone());
                let producer = spawn_heartbeat_producer(
                    api,
                    db,
                    session_id,
                    interval,
                    telemetry,
                    sync_paused,
                    wire,
                    auth_health,
                    hb_cancel_rx,
                );
                // An abort of this task ends the producer too: it owns the API client.
                let _producer_abort = AbortWorkerOnDrop(producer.abort_handle());
                let _ = producer.await;
            }
        });
        Some((hb_cancel_tx, handle, registered_as))
    };

    // Windows forced runner abort must also abort the separately spawned
    // heartbeat future; dropping a JoinHandle alone would detach its API owner.
    #[cfg(target_os = "windows")]
    let _heartbeat_abort = heartbeat
        .as_ref()
        .map(|(_, task, _)| AbortWorkerOnDrop(task.abort_handle()));

    let scaffold_started = std::time::Instant::now();
    // Task 1670 round 2: purge the macOS hydrate-cache staging dir on every
    // (re)start of this runner — this IS "daemon startup" in this
    // single-process architecture (there is no separate boot phase distinct
    // from the vault-unlock that calls `run`). Bounds any staged plaintext
    // that survived a crash between a previous session's write and its
    // per-request cleanup, or a force-quit mid-fetch, to at most one restart.
    // Runs BEFORE the IPC server below starts accepting HydrateFile requests
    // so a fresh session never inherits a stale entry. `purge_macos_hydrate_cache`
    // is a no-op on non-macOS (called unconditionally, like its other two call
    // sites in `lib.rs`, so this file doesn't need its own cfg gate).
    crate::purge_macos_hydrate_cache(identity, "daemon-startup");
    // Write contents the File Provider extension hands over arrive in the App
    // Group upload-staging directory. Harden it and purge copies orphaned by a
    // crash. Age-bound, not "everything": the extension may be staging a copy
    // right now (see `ipc_socket::UPLOAD_STAGING_MAX_AGE`).
    #[cfg(target_os = "macos")]
    crate::ipc_socket::macos_prepare_upload_staging(identity);

    // Spawn the Unix-socket IPC server alongside the sync loop. It
    // shares the same StateDb + EngineBridge handles, so OS extensions
    // (macOS File Provider, Linux FUSE) can query status and trigger
    // hydrations without waiting for the next tick.
    //
    // Windows has no separate extension process: the desktop binary is
    // itself the Cloud Files provider and Windows calls back into this
    // runtime in-process (see `crate::windows_cf`), so there is no
    // Unix-socket server on Windows.
    //
    // Keep an explicit cancel handle so lock/logout tears down the listener
    // that holds a cloned EngineBridge with the active master key.
    #[cfg(unix)]
    let (ipc_cancel_tx, ipc_cancel_rx) = oneshot::channel::<()>();
    #[cfg(unix)]
    let mut ipc_task = {
        let db_for_ipc = db.clone();
        let bridge_for_ipc = bridge.clone();
        let ipc_bind_error = ipc_bind_error.clone();
        tokio::spawn(async move {
            // A bind failure (task 1524 — e.g. the macOS sandbox refusing a
            // socket path outside the app's container) no longer panics this
            // task silently: `serve_ipc` returns the real `std::io::Error`,
            // which is logged here AND recorded for
            // `wait_for_file_provider_ipc_ready` (lib.rs) to report verbatim
            // to the "Install Finder location" caller instead of a generic
            // timeout.
            if let Err(e) = crate::ipc_socket::serve_ipc(db_for_ipc, bridge_for_ipc, ipc_cancel_rx).await {
                let msg = format!("{e}");
                tracing::error!(
                    error = %msg,
                    path = %crate::ipc_socket::ipc_socket_path(identity).display(),
                    "IPC socket failed to bind; Finder/File Provider cannot reach the sync daemon this session"
                );
                if let Ok(mut guard) = ipc_bind_error.lock() {
                    *guard = Some(msg);
                }
            }
        })
    };

    // Windows Cloud Files: stash the live bridge so the in-process fetch
    // callback can reach it, and seed Explorer with cloud-only placeholders
    // from the current file list. The sync root was already registered +
    // connected by `connect_root` at the top of `run` (before the lock/state.db
    // writes), so by here the root is live and the placeholder writes succeed.
    // All idempotent — safe to run on every (re)spawn.
    #[cfg(target_os = "windows")]
    crate::windows_cf::seed_placeholders(bridge.clone(), &sync_root);
    // Task 2191 (D9), revised in desktop 0.8.15: every file of unknown content that holds bytes
    // and reads in sync is marked not in sync. The pass runs BESIDE the engine, not before it:
    // 0.8.14 awaited it here, and on a PC with 37,169 such files nothing uploaded for over two
    // hours. Uploads, downloads, deletes and renames start at once; the tick's freeing work waits
    // for `STARTUP_GUARD` (spec U4). Nothing between here and the tick loop is awaited.
    #[cfg(target_os = "windows")]
    spawn_startup_guard(sync_root.clone(), came_last);

    // Task 0780 — the UPLOAD trigger. On Windows the desktop binary IS the
    // Cloud Files provider and there is no extension/IPC socket to fire
    // `QueueFinderCreate` when the user drops a file in the sync root, so a
    // local create previously never uploaded. The CF NOTIFY callbacks fire only
    // for I/O on EXISTING placeholders, NOT for a brand-new plain file a foreign
    // process drops in — so the create trigger is a periodic enumeration scan
    // that reads the disk directly (which always works). `watcher::spawn` starts
    // BOTH the CF NOTIFY dispatch loop (modify of existing placeholders +
    // delete/rename) AND the enumeration scan loop (the create trigger); both
    // funnel new files through the shared `classify_local_path` gate that filters
    // out engine-written placeholders, hydration writes, and legacy `.beebeeb/`
    // internals, then into the existing encrypted upload path. macOS/Linux get
    // creates via their OS extension over `ipc_socket`, so the watcher is
    // Windows-only here.
    //
    // The handle is held for the lifetime of the loop; dropping it on
    // logout/shutdown stops BOTH the debounce task and the scan task, so the
    // cloned EngineBridge (holding the session master key) is released with the
    // rest of the engine.
    #[cfg(target_os = "windows")]
    let _upload_watcher = crate::watcher::spawn(bridge.clone(), sync_root.clone());

    phase_timing("driver scaffold", scaffold_started, 0);
    emit_payload(&app, tracker.running());

    let mut tick = tokio::time::interval(TICK_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut sync_complete_notifications = SyncCompleteNotificationState::default();
    let mut quota_warning_notifications = QuotaWarningNotificationState::default();
    // Working-set signals a busy bridge gate dropped: owed to the next tick.
    // It opens with the rows the startup reconcile reset, which no signal has carried yet.
    let mut first_tick_logged = false;
    // Whether this run asked for the other devices' changes once.
    let mut pulled_this_run = false;
    // What was logged while the app stopped, or by this start itself, has had no signal either: one, when Finder has not
    // read to the end of the log. What cannot be read counts as unread.
    let mut reset_item_ids = reset_item_ids;
    if cfg!(target_os = "macos") && db.finder_has_unread_changes().unwrap_or(true) {
        reset_item_ids.push(OWED_SIGNAL_UNKNOWN_ID.to_string());
    }
    let mut owed_working_set_signal = OwedWorkingSetSignal::owing(reset_item_ids);
    let mut search_index = crate::desktop_search::IncrementalLocalIndex::new();
    // Fix-all 2 item 16: the push of the search index keeps its place in `state.db`, so the request cap or a restart
    // cuts it and the next window or start goes on from there.
    let mut search_sync = crate::desktop_search::SearchSyncState::resumable();

    // LD-0113: the backup passes (they replaced the known-folder mirror of task 0797). The scheduler keeps its own
    // cadence (a full pass every 10 minutes, a debounced one after a change in a backed-up folder).
    let mut backup_scheduler = crate::backup::scheduler::BackupScheduler::new();

    // Task 1670 round 3: a separate counter (the known-folder mirror's slow cadence had its own) for the
    // macOS hydrate-cache TTL sweep — see `MACOS_HYDRATE_SWEEP_EVERY_N_TICKS`
    // for why this exists.
    #[cfg(target_os = "macos")]
    let mut hydrate_sweep_tick_count: u64 = 0;
    #[cfg(target_os = "macos")]
    let mut upload_staging_sweep_tick_count: u64 = 1;
    // Spec §7.1: aliases older than 30 days go once a day (engine start sweeps them too).
    let mut last_alias_sweep = std::time::Instant::now();
    // When the refused saves without choices were last looked at: at the first tick that reached the server, then every
    // ten minutes.
    let mut last_refused_look: Option<std::time::Instant> = None;
    // Spec 2026-10-10 §6.2: when the send phase's wake last ran the queue step.
    let mut last_phase_run: Option<std::time::Instant> = None;
    // Task 2409: when a Try again's nudge last ran the queue step.
    let mut last_nudge_run: Option<std::time::Instant> = None;
    // Spec D11, D11b (task 1888): whether this engine run's first reconcile pass, with its key check and resume, has
    // committed. Until it has, the send phase's wake sends nothing.
    // F4 (macOS too): the pass then resumes the operations paused for `auth` after a tick that reached the server. A Mac
    // does not wait on it before sending (the File Provider sends its own saves), so only the pass reads this.
    let mut reconciled_this_run = false;
    // S6: the kept files' step, for this engine run (one batch at a time, each failing file's backoff).
    let kept_refetch = Arc::new(crate::engine_bridge::KeptRefetch::default());
    // RC2-6b: the placeholder passes' gate and its own change-journal feed (opened on the first tick, off the async
    // workers; a second reader beside the scan's, with its own position).
    #[cfg(target_os = "windows")]
    let mut pass_gate = Some((PassGate::default(), None::<Box<dyn crate::watcher::ChangeFeed>>));

    // w31: the account's file list has never arrived on this PC (no cursor). Until it has, the pull goes first: the
    // backup passes wait (on a large backup they took minutes, and the windows showed no file all that time), and the
    // board says so, so a window draws "getting your files" and not a finished, empty list.
    let mut awaiting_first_list = first_list_owed(&db);
    // Fix-all 2 (04-first-sync): a new run asks for the list at once; the wait the last run left is not this run's.
    crate::first_list_retry::fresh_start(&db, awaiting_first_list, now_secs());
    // 0.9.3: but a list the last run's process died in counts as a failed one (after the line above, which lifts waits):
    // the next waits 1 to 30 minutes, as after any other failure.
    match db.note_list_never_ended(now_secs()) {
        Ok(None) => {}
        Ok(Some(wait_secs)) => tracing::warn!(wait_secs, "engine start: the last list never ended; the next one waits"),
        Err(e) => tracing::warn!(
            reason = crate::engine_bridge::error_category(&e),
            "engine start: the mark of a list that never ended could not be read"
        ),
    }
    transfers.set_first_list(if awaiting_first_list {
        crate::transfer_progress::FirstList::Awaited
    } else {
        crate::transfer_progress::FirstList::Here
    });

    // w36: a nudge (a save, a New file, Try again) that arrives while the loop is inside a tick is sent beside that
    // tick, not after it: the sync changes only, the backup's uploads stay the tick's.
    let loop_state = Arc::new(LoopState::default());
    loop_state.set_reconciled(cfg!(target_os = "macos"));
    // What the server says over the live line: something changed, look now.
    let live = Arc::new(LiveLink::default());
    // The other devices' changes keep coming in while a queue step sends, however long that takes.
    let beside = BesidePull {
        bridge: bridge.clone(),
        sync_root: sync_root.clone(),
        state: Arc::clone(&loop_state),
        paused: Arc::clone(&sync_paused),
        tracker: tracker.clone(),
        app: app.clone(),
        live: Arc::clone(&live),
        pulled: Arc::new(AtomicBool::new(false)),
        shares: Default::default(),
        #[cfg(target_os = "windows")]
        kept: kept_refetch.clone(),
    };
    let mid_tick_sender = tokio::spawn(send_nudges_mid_tick(
        Arc::clone(&send_phase),
        Arc::clone(&loop_state),
        Arc::clone(&sync_paused),
        {
            let (beside, send_phase) = (beside.clone(), Arc::clone(&send_phase));
            move || mid_tick_step(beside.clone(), Arc::clone(&send_phase))
        },
    ));
    // A forced abort of this task ends the sender too: it holds the bridge.
    let _mid_tick_abort = AbortWorkerOnDrop(mid_tick_sender.abort_handle());
    let _soon = AbortWorkerOnDrop(
        tokio::spawn(run_soon(
            Arc::clone(&send_phase),
            transfers.clone(),
            Arc::clone(&sync_paused),
            Arc::clone(&live),
        ))
        .abort_handle(),
    );
    // The line on which the server says that something changed. It holds the client (the session's token): it ends
    // before the teardown, as the sender does.
    let live_line = tokio::spawn(run_live(
        api.clone(),
        Arc::clone(&live),
        transfers.clone(),
        Arc::clone(&sync_paused),
    ));
    let _live_abort = AbortWorkerOnDrop(live_line.abort_handle());

    // Windows at rest: when the running tick began, and from when the server's word may bring the next one forward.
    let mut tick_began: Option<tokio::time::Instant> = None;
    let mut looks_from = tokio::time::Instant::now();
    // A Sync anyway from before this start counts again, for the tick to weigh.
    crate::power::restore(identity);
    loop {
        if let Some(began) = tick_began.take() {
            let now = tokio::time::Instant::now();
            looks_from = now + (now - began).saturating_mul(10).max(GAP_AT_REST);
        }
        loop_state.set_busy(false);
        // Fix-all 2 (04-first-sync): while the list has not come, the loop wakes when the wait a failure left is over.
        let retry_at = if awaiting_first_list {
            crate::first_list_retry::retry_at(&db, now_secs())
        } else {
            None
        };
        let at_rest = next_wake(&mut cancel, &mut tick, &send_phase, &transfers, retry_at);
        // A Mac looks at what changed elsewhere while it waits too: the change is in Finder as soon as its row is here. (A
        // new file's entry on Windows waits for the tick's own passes.)
        let looks = cfg!(target_os = "macos") && pulled_this_run && crate::power::current().is_none();
        let wake = if looks {
            beside.beside(PullLock::Free, at_rest).await
        } else if cfg!(not(target_os = "macos")) && pulled_this_run && crate::power::current().is_none() {
            // Windows: a new file's entry in File Explorer is the tick's own work, so the server's word brings the whole
            // tick forward, but never so often that the ticks take more than a tenth of the time.
            tokio::select! {
                biased;
                wake = at_rest => wake,
                () = live.look_due(looks_from) => Wake::Tick,
            }
        } else {
            at_rest.await
        };
        loop_state.set_busy(true);
        match wake {
            Wake::Cancel => break,
            Wake::Tick => {
                tick_began = Some(tokio::time::Instant::now());
                live.looked();
                // Fix-all 2 (04-first-sync): a Try again a person pressed lifts the first list's wait before the pull,
                // so the pull below is a request to the server, not a tick that is held.
                crate::first_list_retry::on_tick_wake(&transfers, &db, awaiting_first_list);
                // Task 1670 round 3: run BEFORE the `sync_paused` check below
                // — bounding staged plaintext lifetime is a security property
                // independent of whether the user paused file sync, and
                // Finder can still hydrate files (via the always-running IPC
                // server) while sync is paused.
                #[cfg(target_os = "macos")]
                {
                    if hydrate_sweep_tick_count.is_multiple_of(MACOS_HYDRATE_SWEEP_EVERY_N_TICKS) {
                        let dir = crate::ipc_socket::macos_hydrate_cache_dir(identity);
                        match crate::ipc_socket::macos_sweep_stale_hydrate_cache_entries(
                            &dir,
                            crate::ipc_socket::MACOS_HYDRATE_CACHE_TTL,
                            std::time::SystemTime::now(),
                        ) {
                            Ok(removed) if removed > 0 => {
                                tracing::debug!(
                                    removed,
                                    dir = %dir.display(),
                                    "periodic macOS hydrate-cache TTL sweep"
                                );
                            }
                            Ok(_) => {}
                            Err(e) => {
                                tracing::warn!(
                                    error = %e,
                                    dir = %dir.display(),
                                    "periodic macOS hydrate-cache TTL sweep failed (best-effort)"
                                );
                            }
                        }
                    }
                    hydrate_sweep_tick_count = hydrate_sweep_tick_count.wrapping_add(1);
                }
                // Orphaned upload-staging copies: same age bound as at
                // startup, so a copy left by a crash of either process is gone
                // within about an hour, not at the next unlock.
                #[cfg(target_os = "macos")]
                {
                    if upload_staging_sweep_tick_count.is_multiple_of(MACOS_UPLOAD_STAGING_SWEEP_EVERY_N_TICKS) {
                        crate::ipc_socket::macos_sweep_upload_staging(identity);
                    }
                    upload_staging_sweep_tick_count = upload_staging_sweep_tick_count.wrapping_add(1);
                }
                if last_alias_sweep.elapsed() >= std::time::Duration::from_secs(86_400) {
                    // A fixed category, never the error text (spec §11).
                    if db
                        .sweep_aliases(now_secs(), crate::state_db::ALIAS_MAX_AGE_SECS)
                        .is_err()
                    {
                        tracing::warn!(reason = "database", "daily alias sweep failed");
                    }
                    last_alias_sweep = std::time::Instant::now();
                }

                // Task 2191 (D2, review-157 F2): the "not in sync" marks still to be made are local
                // work, so they run on every tick: paused, offline or not. R3: while the account's first
                // list is owed the pull goes first (the mark retry follows it, below), so the first
                // `/sync/snapshot` request never waits behind a walk of the old folder's placeholders.
                if !awaiting_first_list {
                    retry_marks_step(&sync_root).await;
                }
                // LD-0105 S6: empty the placeholders a failed fetch wrote into, on every tick (so at engine
                // start too: a poison outlives a restart, and no close event comes after one).
                #[cfg(target_os = "windows")]
                {
                    let poison_root = sync_root.clone();
                    if let Err(e) =
                        tokio::task::spawn_blocking(move || crate::windows_cf::poison::sweep_poisoned_now(&poison_root))
                            .await
                    {
                        tracing::warn!(error = %e, "poison sweep panicked; continuing");
                    }
                }
                // A file whose bytes a fetch found to be of another version opens only once it is emptied: on every tick
                // too (opening works while paused). Freeing work, so it waits for the start-up guard's pass.
                #[cfg(target_os = "windows")]
                let mut stale_refetch = Vec::new();
                #[cfg(target_os = "windows")]
                if crate::unknown_check::STARTUP_GUARD.allows_freeing() {
                    let marked_root = sync_root.clone();
                    match tokio::task::spawn_blocking(move || {
                        crate::windows_cf::stale_ranges::sweep_marked_now(&marked_root)
                    })
                    .await
                    {
                        Ok(kept) => stale_refetch = kept,
                        Err(e) => tracing::warn!(error = %e, "stale ranges: the pass panicked; next tick retries"),
                    }
                }

                // Skip all sync work while the user has paused sync.
                // The loop keeps running so it can receive the cancel
                // signal and so it wakes up promptly when resumed.
                let user_paused = sync_paused.load(Ordering::Relaxed);
                let hold = power_hold(identity, user_paused, awaiting_first_list);
                let mode = RunMode::of_flag(user_paused || hold.is_some());
                if mode.is_paused() {
                    backup_scheduler.pause();
                    if awaiting_first_list {
                        retry_marks_step(&sync_root).await;
                    }
                    emit_payload(&app, paused_payload(&tracker, hold));
                    set_telemetry_state(&telemetry, "paused");
                    // Windows breadcrumb flyout: reflect the paused state.
                    #[cfg(target_os = "windows")]
                    refresh_status_ui_snapshot(&db, mode, false);
                    // Task 2521: a paused tick pulls nothing, so with no heartbeat running (its
                    // registration failed, or its task ended) nothing would count an ended session's refusals. One
                    // small check of the session stands in for the pull: a 401 adds one to the run, an answer clears
                    // it. Bounded well under the stop's graceful wait, so a stop is never held up by it; a check
                    // that does not answer in time proves nothing and leaves the run.
                    if heartbeat.as_ref().is_none_or(|(_, beating, _)| beating.is_finished())
                        && let Ok(check) = tokio::time::timeout(PAUSED_SESSION_CHECK_TIMEOUT, api.session_check()).await
                    {
                        auth_health.note_api_answer(check.as_ref().err());
                        if check.is_ok() {
                            app.wake();
                        }
                    }
                    signal_the_owed_debt(&mut owed_working_set_signal, &db);
                    continue;
                }

                // Native completion is local work: retry even if the API is offline.
                #[cfg(target_os = "windows")]
                crate::windows_cf::upload_finalization::retry(&db, &sync_root);

                // LD-0113: the backup passes. Each reads a backed-up folder in place and queues its uploads
                // (`origin = 'backup'`), which this tick's queue sends; nothing is written under the sync root.
                // An unreadable config runs no pass, as the mirror did.
                let mut backups_after_pull = None;
                match crate::config::DesktopConfig::load_for(identity) {
                    Ok(cfg) => {
                        // The folders of the account this local data is bound to, and no other's (S13, P3-8).
                        let sources = crate::backup::sources_for_database(
                            &db,
                            &cfg,
                            Some(&db),
                            Some(&sync_root),
                            crate::backup::kfm::known_folder_paths,
                        );
                        // LD-0113 §6.2: a moved original (a Known Folder Move) or a newly resolved device folder
                        // changes what is protected; the folder switch refreshes at once (`set_known_folder_backup`).
                        crate::backup_protect::set_own_backups(crate::backup::own_backups_for(&db, &sources));
                        // w31: the passes themselves wait until the account's first file list is here (see
                        // `first_list_owed`); what is protected is still said, as on every tick.
                        if !awaiting_first_list && !pulled_this_run {
                            // The first pass of a run lists the whole backup: what changed elsewhere goes first.
                            backups_after_pull = Some(sources);
                        } else if !awaiting_first_list {
                            // A pass walks the folders and makes the new ones at the server one by one, minutes for a
                            // large backup: the other devices' changes keep coming in meanwhile.
                            let passes = backup_scheduler.tick(&bridge, &sync_root, sources, std::time::Instant::now());
                            beside.beside(PullLock::Free, passes).await;
                        }
                    }
                    Err(error) => tracing::debug!(%error, "backup: config unreadable; no pass this tick"),
                }

                let syncing_before_tick = sync_in_flight_count(&db, resting_upload_count(&db));
                let tick_started_at = now_secs();

                // w36: from the pull to the end of the passes no mid-tick step sends (they read the rows a landing
                // writes), and these wait for one that is being sent.
                let pull_and_passes = loop_state.pull.lock().await;

                let mut shared_roots_changed = false;
                #[cfg(target_os = "macos")]
                let log_before = db.fp_change_tip();
                // A shared folder is listed one folder at a time, minutes for a large one: the changes made elsewhere in
                // this account's own files keep coming in meanwhile. Not before the first pull of a run: its passes go
                // first. The pulls beside it do not look at the shares meanwhile.
                let mut looked_beside = beside.shares.lock().await;
                let refresh = bridge.refresh_shared_roots();
                let refreshed =
                    if pulled_this_run { beside.beside(PullLock::Held, refresh).await } else { refresh.await };
                // From here the looks beside a step compare with this one.
                *looked_beside = Default::default();
                drop(looked_beside);
                match refreshed {
                    Ok(outcome) if !outcome.removed_shared_file_ids.is_empty() => {
                        shared_roots_changed = true;
                        tracing::info!(
                            removed = outcome.removed_shared_file_ids.len(),
                            "revoked shared content removed from local Finder state"
                        );
                        signal_working_set_owing(
                            &mut owed_working_set_signal,
                            &db,
                            "shared_roots_changed",
                            &outcome.removed_shared_file_ids,
                        );
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!(error = %e, "shared root refresh failed");
                    }
                }
                // Also after a refresh that failed: it may have written a part of it, and the setting may be another one.
                // A setting that cannot be read changes nothing.
                #[cfg(target_os = "macos")]
                if let Ok(log_before) = log_before {
                    if let Ok(config) = crate::config::DesktopConfig::load_for(bridge.identity) {
                        match db.settle_fp_shared(config.finder_shows_shared) {
                            // Every kept file is looked at once more: Finder's copies come and go with the folder.
                            Ok(true) => crate::engine_bridge::kept_changed_by_a_press(),
                            Ok(false) => {}
                            Err(error) => tracing::warn!(
                                reason = crate::engine_bridge::error_category(&error),
                                "the folder of shared items could not be told to Finder; next tick retries"
                            ),
                        }
                    }
                    let told = db.fp_changed_after(log_before).unwrap_or_default();
                    if !told.is_empty() {
                        shared_roots_changed = true;
                        signal_working_set_owing(&mut owed_working_set_signal, &db, "shared_items_changed", &told);
                    }
                }
                let pull_started = std::time::Instant::now();
                // dc-164: while the first list comes in, placeholders appear folder by folder (top level first), not
                // only after the whole list; stopped before anything below reads the pulled rows.
                #[cfg(target_os = "windows")]
                let early_placeholders = awaiting_first_list.then(|| crate::windows_cf::EarlyPasses::start(&sync_root));
                let pulled = sync_tick_outcome(&bridge, &sync_root).await;
                pulled_this_run = true;
                beside.pulled.store(true, Ordering::SeqCst);
                #[cfg(target_os = "windows")]
                if let Some(early) = early_placeholders {
                    early.stop().await;
                }
                if !first_tick_logged {
                    phase_timing(
                        "first pull",
                        pull_started,
                        pulled.as_ref().map_or(0, |tick| tick.applied_item_ids.len()),
                    );
                }
                // R3: the marks the tick's start held back while the first list was owed.
                if awaiting_first_list {
                    retry_marks_step(&sync_root).await;
                }
                if awaiting_first_list {
                    awaiting_first_list = first_list_owed(&db);
                    if !awaiting_first_list {
                        crate::state_db::first_walk_can_begin();
                    }
                    // dm-41 (macOS): the first full listing is in: one change per cloud-only file, then one signal,
                    // so Finder lists the whole remote tree with the cloud badge.
                    #[cfg(target_os = "macos")]
                    if !awaiting_first_list {
                        match db.record_first_listing_changes() {
                            Ok(n) if n > 0 => signal_working_set_owing(&mut owed_working_set_signal, &db, "first_listing", &[]),
                            Ok(_) => {}
                            Err(e) => tracing::warn!(error = %e, "first-listing change rows failed"),
                        }
                    }
                    transfers.set_first_list(first_list_after_pull(
                        awaiting_first_list,
                        pulled.as_ref().is_ok_and(|tick| tick.reached_server),
                    ));
                }
                match pulled {
                    Ok(mut tick) => {
                        // `Ok` is not proof the session works: a refused pull also returns `Ok` (task 2521). Only a
                        // pull that came back clears the auth-failure streak (task 1546 finding 5); a 401 pull adds
                        // one; offline or a 5xx leaves it.
                        auth_health.note_tick(&tick);
                        // The windows hear now that the server was reached (`SyncView::server_answers`), not after the
                        // queue below, which can take hours.
                        if tick.reached_server {
                            app.wake();
                        }
                        // 0.9.4: entries of items renamed or moved elsewhere go to their rows' places, before anything
                        // below looks for them there and before the placeholder pass makes entries. Every tick while
                        // a line waits (the pass gate does not know about time); the table is empty nearly always.
                        // Off the async workers, under the pull's lock.
                        #[cfg(target_os = "windows")]
                        let followed = {
                            let moved = if db.any_moved_place().unwrap_or(true) {
                                let follow_root = sync_root.clone();
                                tokio::task::spawn_blocking(move || crate::windows_cf::follow_moved_places(&follow_root))
                                    .await
                                    .unwrap_or_else(|e| {
                                        tracing::warn!(error = %e, "items renamed elsewhere: the pass panicked; next tick retries");
                                        Freed::Unknown
                                    })
                            } else {
                                Freed::Nothing
                            };
                            // What was held back for these, or for the first walk of the sync folder, is placed now.
                            // Which rows those are is not said.
                            if crate::state_db::take_places_freed() {
                                Freed::Unknown
                            } else {
                                moved
                            }
                        };
                        // Task 10 — surface freshly detected conflicts.
                        // The engine bridge already flipped status to
                        // Conflict; we own the UI side: open a window
                        // per file, fire a notification, emit a Tauri
                        // event so the settings page can refresh its
                        // counts immediately.
                        for c in &tick.conflicts {
                            handle_new_conflict(&app, c);
                        }
                        // Task 13 — sweep for conflicts past their 24h
                        // deadline and apply Keep Both. Done after the
                        // detection step so a freshly-detected conflict
                        // (timestamp ≈ now) doesn't get auto-resolved
                        // on the very same tick.
                        sweep_auto_resolutions(&app, &bridge, &sync_root).await;
                        // Spec D11, D12, I6 (task 1888): the reconcile pass, then the key check and the resume of what
                        // a refused session paused, before this tick's queue step sends anything. A pass that fails
                        // resumes nothing and is tried again next tick; the queue step still runs (the parent-first
                        // gate keeps a ghost's children waiting), as before this pass existed. Only at a tick whose
                        // pull came back: `Ok` alone is also a swallowed `/sync/ops` failure (offline, a
                        // 5xx, a 401), which proves no token and leaves the rows the pass plans against stale.
                        // 0.9.3: after the pull (it says which folders are in the Trash), and before the pass and the
                        // queue step: a change whose folder is in the Trash gets the live folder of its name.
                        #[cfg(target_os = "windows")]
                        if tick.reached_server
                            && let Err(error) = bridge.repair_ops_under_trashed(&sync_root, now_secs()).await
                        {
                            tracing::warn!(%error, "queued changes whose folder is in the Trash: not set right; next tick retries");
                        }
                        let reconcile_started = std::time::Instant::now();
                        if tick.reached_server
                            && let Err(error) = bridge
                                .reconcile_then_resume(&sync_root, &resume, &mut reconciled_this_run)
                                .await
                        {
                            tracing::warn!(
                                %error,
                                "the reconcile pass did not complete; held changes stay paused, next tick retries"
                            );
                        }
                        #[cfg(not(target_os = "macos"))]
                        loop_state.set_reconciled(reconciled_this_run);
                        if !first_tick_logged {
                            phase_timing("reconcile", reconcile_started, tick.applied_item_ids.len());
                        }
                        // The first tick names each step from here to the placeholder passes, with the time since the one
                        // before it.
                        let mut step_started = std::time::Instant::now();
                        let mut step_ended = |phase: &'static str, row_count: usize| {
                            if !first_tick_logged {
                                phase_timing(phase, step_started, row_count);
                            }
                            step_started = std::time::Instant::now();
                        };
                        // Task 2523 (F1): another device's version reaches the copy on this PC. Only at a tick whose
                        // pull came back (the rows the pass reads are fresh), before the queue step (on Linux that
                        // step sends the re-downloads it queues). Off the async workers: it may hash files. Windows:
                        // freeing work, so it waits for the start-up guard's pass, as the stamp pass does (spec U4).
                        #[cfg(target_os = "windows")]
                        let stale_copies_allowed = crate::unknown_check::STARTUP_GUARD.allows_freeing();
                        // macOS (dm-72): the pass queues no fetch; it signals the File Provider once for a copy
                        // behind its version, and the system fetches Finder's copy again.
                        #[cfg(not(target_os = "windows"))]
                        let stale_copies_allowed = true;
                        // An edit made in the sync folder that the server refused is kept both first, so the pass below
                        // brings its file to the current version in this tick.
                        #[cfg(not(target_os = "macos"))]
                        let kept_both = if tick.reached_server && stale_copies_allowed && !send_phase.is_armed() {
                            bridge.keep_both_edits(&sync_root).await
                        } else {
                            0
                        };
                        #[cfg(target_os = "macos")]
                        let kept_both = 0;
                        step_ended("kept edits", kept_both as usize);
                        if tick.reached_server && stale_copies_allowed {
                            let (pass_bridge, pass_root) = (bridge.clone(), sync_root.clone());
                            match tokio::task::spawn_blocking(move || pass_bridge.refresh_stale_copies(&pass_root))
                                .await
                            {
                                // A kept file it emptied joins the kept files' step below (one fetch at a time).
                                #[cfg(target_os = "windows")]
                                Ok(Ok(pass)) => stale_refetch.extend(pass.refetch),
                                #[cfg(not(target_os = "windows"))]
                                Ok(Ok(_)) => {}
                                Ok(Err(error)) => {
                                    tracing::warn!(%error, "stale copies: the pass did not complete; next tick retries")
                                }
                                Err(error) => {
                                    tracing::warn!(%error, "stale copies: the pass panicked; next tick retries")
                                }
                            }
                        }
                        step_ended("stale copies", 0);
                        // Drive-complete win-04: the place of a save made in the app that left the queue without
                        // landing (refused as stale and settled) goes back to its row's version. Every tick; a kept
                        // file among them joins the kept files' step below.
                        #[cfg(target_os = "windows")]
                        {
                            let (sweep_bridge, sweep_root) = (bridge.clone(), sync_root.clone());
                            match tokio::task::spawn_blocking(move || {
                                crate::windows_cf::own_save::sweep(sweep_bridge.db(), &sweep_root)
                            })
                            .await
                            {
                                Ok(kept) => stale_refetch.extend(
                                    kept.into_iter()
                                        .map(|(file_id, place)| crate::engine_bridge::KeptPlace { file_id, place }),
                                ),
                                Err(error) => {
                                    tracing::warn!(%error, "own save: the sweep panicked; next tick retries")
                                }
                            }
                            step_ended("own save", 0);
                        }
                        // S6: a kept file this PC does not hold is fetched again, at the speed limit; none is started
                        // while a sign-out's send phase is armed (a paused tick returned above). Windows: off the tick.
                        #[cfg(target_os = "windows")]
                        if tick.reached_server && !send_phase.is_armed() {
                            let (kept_bridge, root) = (bridge.clone(), sync_root.clone());
                            let (state, paused) = (kept_refetch.clone(), sync_paused.clone());
                            crate::engine_bridge::spawn_kept_batch(kept_bridge, root, state, stale_refetch, paused);
                        }
                        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
                        if tick.reached_server && !send_phase.is_armed() {
                            crate::engine_bridge::queue_kept_step(&bridge, &sync_root, &kept_refetch).await;
                        }
                        #[cfg(target_os = "macos")]
                        if tick.reached_server && !send_phase.is_armed() {
                            crate::engine_bridge::spawn_finder_step(
                                bridge.clone(),
                                kept_refetch.clone(),
                                sync_paused.clone(),
                            );
                        }
                        drop(pull_and_passes);
                        step_ended("kept files", 0);
                        if tick.reached_server
                            && last_refused_look
                                .is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(600))
                        {
                            last_refused_look = Some(std::time::Instant::now());
                            bridge.learn_refusing_versions().await;
                        }
                        step_ended("refused files", 0);
                        // Once per database, a batch a tick: Finder reads again which items may be moved. The ids
                        // join the tick's one signal; nothing is asked of the server and nothing is downloaded.
                        #[cfg(target_os = "macos")]
                        match db.tell_movable_items(MOVABLE_ITEMS_PER_TICK) {
                            Ok(told) => tick.applied_item_ids.extend(told),
                            Err(error) => tracing::warn!(
                                reason = crate::engine_bridge::error_category(&error),
                                "the items that may be moved could not be told to Finder; next tick retries"
                            ),
                        }
                        #[cfg(target_os = "macos")]
                        step_ended("finder items", 0);
                        // RC2-6b: whether this tick changed what the windows list (they read their lists again only
                        // then, not after every check): items applied, a queued operation finished, a conflict, a
                        // shared root removed, or (below) a native pin or "Free up space" reconciled.
                        let mut tick_changed = !tick.applied_item_ids.is_empty()
                            || !tick.conflicts.is_empty()
                            || tick.rebuilt_agreed > 0
                            || shared_roots_changed;
                        // Something in a folder the account shares is asked about now.
                        tick_changed |= bridge.take_noted_for_members();
                        #[cfg(target_os = "windows")]
                        {
                            tick_changed |= followed != pass_gate::Freed::Nothing;
                        }
                        // The first backup, or what waits to be sent, can take hours from here on: Finder and the windows
                        // hear before it what this pull brought, and on Windows the pulls beside it place that.
                        if backups_after_pull.is_some() || db.anything_queued().unwrap_or(true) {
                            let applied = std::mem::take(&mut tick.applied_item_ids);
                            signal_working_set_owing(
                                &mut owed_working_set_signal,
                                &db,
                                "remote_changes_applied",
                                &applied,
                            );
                            // The bridge gate was busy: the first look beside the step signals it.
                            #[cfg(target_os = "macos")]
                            if owed_working_set_signal.is_owing() {
                                owe_working_set_signal(&std::mem::take(&mut owed_working_set_signal).ids);
                            }
                            loop_state.changed_beside.fetch_add(applied.len(), Ordering::SeqCst);
                            if tick_changed {
                                if let Some(status) = tracker.note_change_now() {
                                    emit_payload(&app, status);
                                }
                                app.wake();
                            }
                        }
                        if let Some(sources) = backups_after_pull {
                            let source_count = sources.len();
                            let passes = backup_scheduler.tick(&bridge, &sync_root, sources, std::time::Instant::now());
                            beside.beside(PullLock::Free, passes).await;
                            step_ended("backup start", source_count);
                        }
                        let step = queue_step(
                            &bridge,
                            &sync_root,
                            &db,
                            &mut owed_working_set_signal,
                            &tick.applied_item_ids,
                            &send_phase,
                            &tracker,
                        );
                        let completed_sync_work = beside.beside(PullLock::Free, step).await + kept_both;
                        step_ended("queue", completed_sync_work as usize);
                        tick_changed |= bridge.take_noted_for_members() || completed_sync_work > 0;
                        enforce_cache_budget(&app, &bridge, &mut quota_warning_notifications);
                        step_ended("cache limit", 0);

                        // Windows Cloud Files: rows discovered by this and later ticks need a placeholder minted
                        // (`refresh_placeholders`), and a native Explorer pin / "Free up space" (which never touches
                        // our DB) is reconciled back into state_db (`reconcile_placeholder_state`, after the refresh
                        // so new placeholders are there). RC2-6b: they run only when something can
                        // have changed (`pass_gate`) and look at those places alone where they can: an idle tick lists
                        // no folder.
                        // dc-164 / RC2-6b: off the async workers (file system calls for every folder).
                        let placeholders_started = std::time::Instant::now();
                        #[cfg(target_os = "windows")]
                        {
                            let work = TickWork {
                                applied_items: tick.applied_item_ids.len()
                                    + loop_state.changed_beside.swap(0, Ordering::SeqCst),
                                finished_ops: completed_sync_work as usize,
                                places_freed: followed,
                            };
                            let (mut gate, feed) = pass_gate.take().unwrap_or_default();
                            let pass_root = sync_root.clone();
                            match tokio::task::spawn_blocking(move || {
                                let mut feed = feed.unwrap_or_else(|| crate::watcher::change_feed::open(&pass_root));
                                let mut changed = 0usize;
                                let mut took = Duration::ZERO;
                                let ran = gate.step(
                                    feed.as_mut(),
                                    work,
                                    std::time::Instant::now(),
                                    SystemTime::now(),
                                    |scope| {
                                        let began = std::time::Instant::now();
                                        let (outcome, deltas) =
                                            crate::windows_cf::placeholder_passes(&pass_root, scope);
                                        changed = deltas;
                                        took = began.elapsed();
                                        outcome
                                    },
                                );
                                // One over everything held every row; they are dropped by now.
                                if ran.as_ref().is_some_and(|(_, outcome)| !outcome.narrow) {
                                    crate::give_back::after("passes");
                                }
                                (gate, feed, ran, changed, took)
                            })
                            .await
                            {
                                Ok((gate, feed, ran, changed, took)) => {
                                    pass_gate = Some((gate, Some(feed)));
                                    tick_changed |= changed > 0;
                                    if let Some((why, outcome)) = ran {
                                        let elapsed_ms = took.as_millis() as u64;
                                        let (narrow, rows) = (outcome.narrow, outcome.rows);
                                        // One over everything, or a slow one, says why it ran. Counts only.
                                        if !narrow || took > Duration::from_secs(1) {
                                            tracing::info!(why = why as u8, narrow, rows, elapsed_ms, "placeholder passes ran");
                                        } else {
                                            tracing::debug!(why = why as u8, narrow, rows, elapsed_ms, "placeholder passes ran");
                                        }
                                    }
                                }
                                // The gate and the feed are lost: the next tick's fresh gate runs the passes in full.
                                Err(e) => tracing::warn!(error = %e, "placeholder pass panicked; next tick retries"),
                            }
                        }
                        if !first_tick_logged {
                            phase_timing("placeholders", placeholders_started, 0);
                            first_tick_logged = true;
                        }

                        // Stamp every DB-Local file's placeholder in-sync so
                        // Explorer shows the green ✓ overlay. Runs after
                        // reconcile (which may have just flipped rows to Local)
                        // and after refresh (so newly-minted placeholders exist
                        // on disk). Idempotent — CfSetInSyncState on an already-
                        // in-sync placeholder is a Windows no-op. Bounded at
                        // MAX_IN_SYNC_STAMPS_PER_PASS files per tick.
                        // Task 1640: the pass may hash a file; off the async workers.
                        // Desktop 0.8.15: freeing work, so it waits until the start-up guard's pass
                        // has walked every file of unknown content (spec U4).
                        #[cfg(target_os = "windows")]
                        if crate::unknown_check::STARTUP_GUARD.allows_freeing() {
                            let stamp_root = sync_root.clone();
                            if let Err(e) = tokio::task::spawn_blocking(move || {
                                crate::windows_cf::stamp_local_files_in_sync(&stamp_root);
                                // Task 1640 (review N13): kept copies whose original was in use.
                                crate::windows_cf::retry_kept_originals(&stamp_root);
                            })
                            .await
                            {
                                tracing::warn!(error = %e, "stamp pass panicked; continuing");
                            }
                        }

                        // The days of photos that were here before their column was, a lot a tick, after what Explorer
                        // and Finder wait for. Off the async workers: it opens a record per photo. Photos reads its
                        // days when the last lot is in.
                        if tick.reached_server {
                            let days_bridge = bridge.clone();
                            match tokio::task::spawn_blocking(move || days_bridge.fill_photo_days()).await {
                                Ok(Ok(all_filled)) => tick_changed |= all_filled,
                                Ok(Err(error)) => {
                                    tracing::warn!(%error, "photo days: a lot was not filled in; the next tick tries again")
                                }
                                Err(error) => {
                                    tracing::warn!(%error, "photo days: a lot was not filled in; the next tick tries again")
                                }
                            }
                        }

                        let resting_after_tick = resting_upload_count(&db);
                        let syncing_after_tick = sync_in_flight_count(&db, resting_after_tick);
                        let unresolved_after_tick = unresolved_sync_issue_count(&db, resting_after_tick);
                        let should_notify_sync_complete = sync_complete_notifications.observe(
                            syncing_before_tick > 0 || completed_sync_work > 0,
                            syncing_after_tick,
                            unresolved_after_tick,
                        );

                        // `Ok` is not the whole story: `sync_tick` swallows a failed
                        // `GET /sync/ops`, so the link monitor decides whether this
                        // was really a check that reached the server.
                        if tick_changed {
                            tracker.note_change();
                        }
                        // Fix-all 2 (04-first-sync): `Ok` is a good check only when the pull came back. A tick that
                        // made no pull (a wait holds the first list) or whose pull failed is never "Up to date".
                        let pull = pull_of(&tick);
                        emit_payload(
                            &app,
                            finish_pulled_tick_payload(&tracker, pull, &link, tick_started_at, &db, &transfers),
                        );
                        // Feed the heartbeat producer the post-tick state. It
                        // promotes this to "syncing" itself when the DB snapshot
                        // shows files in flight, so a steady-state tick reads as
                        // "watching" while an active transfer reads as "syncing".
                        // A tick that made no pull leaves what the last one said (an error stays an error).
                        if !matches!(pull, Pull::Held) {
                            set_telemetry_state(&telemetry, "idle");
                        }
                        // Windows breadcrumb flyout: in-flight counts ⇒ Syncing,
                        // conflicts and changes at rest ⇒ Error, else In-Sync. Not paused, no engine
                        // error on a successful tick.
                        #[cfg(target_os = "windows")]
                        refresh_status_ui_snapshot(&db, RunMode::Running, false);

                        // A stop of the engine ends the walk between two pages: it runs on this task, with no await.
                        match search_index.refresh_unless(&db, &|| bridge.is_stopping()) {
                            // RS-g: sync_if_due makes no request unless a bucket changed since it was pushed (or the
                            // server was not asked for hours), pauses after a failure and caps the requests per window.
                            // A pass that met the cap is not a failure: the budget said so once for the window, and the
                            // push goes on from where it stopped.
                            Ok(_) => match search_sync.sync_if_due(&db, &search_index, api.as_ref()).await {
                                Some(Ok(summary)) => {
                                    tracing::debug!(
                                        indexed_file_count = summary.indexed_file_count,
                                        put_count = summary.put_count,
                                        delete_count = summary.delete_count,
                                        "desktop search index shards synced"
                                    );
                                }
                                Some(Err(error)) if crate::desktop_search::is_cap_reached(&error) => {}
                                Some(Err(error)) => {
                                    tracing::warn!(
                                        error = %error,
                                        "desktop search index shard sync failed; retrying after a pause"
                                    );
                                }
                                None => {}
                            },
                            Err(error) => {
                                tracing::warn!(error = %error, "desktop search index refresh failed");
                            }
                        }

                        if should_notify_sync_complete && let Err(e) = app.notify(Notice::SyncComplete) {
                            tracing::warn!(error = %e, "notify_sync_complete failed");
                        }
                    }
                    Err(e) => {
                        // Network blips and 401s during token rotation
                        // are normal — log and continue, surface the
                        // error to the WebView so the tray reflects it.
                        drop(pull_and_passes);
                        tracing::warn!(error = %e, "sync tick failed");
                        crate::local_state::note_damage(&db, e.as_ref());
                        // Task 1546 finding 5: a run of these that classify as
                        // auth failures (not network blips) is what flips
                        // `auth_health` and surfaces the persistent banner.
                        auth_health.note_api_answer(Some(&e));
                        emit_payload(
                            &app,
                            finish_tick_payload(&tracker, Err(&e), &link, tick_started_at, &db, &transfers),
                        );
                        set_telemetry_state(&telemetry, "error");
                        // A failed tick reaches none of the signal sites after the tick. Only the
                        // two signals of the shared items run earlier in the same iteration, and
                        // a delivered signal pays the debt: what it told is not owed here. A
                        // pending debt (the startup resets, or a signal a busy gate dropped) is
                        // paid here.
                        signal_the_owed_debt(&mut owed_working_set_signal, &db);
                        // Windows breadcrumb flyout: surface the tick failure as
                        // an Error state in the flyout too.
                        #[cfg(target_os = "windows")]
                        refresh_status_ui_snapshot(&db, RunMode::Running, true);
                    }
                }
            }
            // Spec 2026-10-10 §6.2: while a sign-out's send phase is armed, the tick's queue step alone, at most once a
            // second. Never the remote tick, the sweeps or the shared-root refresh. The queue step pays its own
            // working-set signal; there are no remote applies to merge here.
            Wake::Phase => {
                let now = std::time::Instant::now();
                if !phase_step_due(
                    send_phase.is_armed(),
                    RunMode::of_flag(sync_paused.load(Ordering::Relaxed)),
                    last_phase_run,
                    now,
                ) {
                    continue;
                }
                // Spec D11b (task 1888): nothing is sent before this run's first pass committed; the next tick runs it.
                #[cfg(not(target_os = "macos"))]
                if !reconciled_this_run {
                    continue;
                }
                last_phase_run = Some(now);
                let step = queue_step(
                    &bridge,
                    &sync_root,
                    &db,
                    &mut owed_working_set_signal,
                    &[],
                    &send_phase,
                    &tracker,
                );
                beside.beside(PullLock::Free, step).await;
            }
            // Task 2409: Try again made a failed change due; the queue step alone sends it now, as the phase's arm does,
            // at most once a second and never while paused. A nudge inside that second is asked again once the second
            // is out, never dropped. Nothing is sent before this run's first pass (D11b): the next tick runs that pass
            // and then the step.
            Wake::Nudge => {
                let now = std::time::Instant::now();
                let mode = RunMode::of_flag(sync_paused.load(Ordering::Relaxed));
                if !mode.is_paused()
                    && let Some(wait) = nudge_wait(last_nudge_run, now)
                {
                    let link = Arc::clone(&send_phase);
                    tokio::spawn(async move {
                        tokio::time::sleep(wait).await;
                        link.nudge();
                    });
                    continue;
                }
                if !phase_step_due(true, mode, last_nudge_run, now) {
                    continue;
                }
                #[cfg(not(target_os = "macos"))]
                if !reconciled_this_run {
                    continue;
                }
                last_nudge_run = Some(now);
                let step = queue_step(
                    &bridge,
                    &sync_root,
                    &db,
                    &mut owed_working_set_signal,
                    &[],
                    &send_phase,
                    &tracker,
                );
                beside.beside(PullLock::Free, step).await;
                // A press that changed what is kept: Finder is asked for the downloads now, not at the next tick.
                #[cfg(target_os = "macos")]
                if crate::engine_bridge::press_waits() && !send_phase.is_armed() {
                    crate::engine_bridge::spawn_finder_step(bridge.clone(), kept_refetch.clone(), sync_paused.clone());
                }
            }
        }
    }

    // w36: the sender holds the bridge (the database, the key): it ends before the teardown below.
    mid_tick_sender.abort();
    let _ = mid_tick_sender.await;
    live_line.abort();
    let _ = live_line.await;

    emit_payload(&app, tracker.stopped());

    // Stop the heartbeat producer, then post ONE final best-effort "stopped"
    // beat. Ordering: cancel + await the producer FIRST so it can't race a
    // normal beat against this final one, then send the definitive "stopped".
    //
    // Why this works at teardown: logout (`clear_session`) and lock
    // (`lock_vault`) both call `EngineRunner::abort().await` — which fires the
    // cancel that breaks the loop and runs THIS code — BEFORE they clear the
    // in-memory session / keychain, and neither calls a server-side session-
    // revocation endpoint. So `api`'s bearer token is still valid here; the POST
    // lands.
    //
    // Time budget: `EngineRunner::abort` only waits 3s for this whole `run()`
    // task, so the two phases below are bounded to 1s (producer stop, normally
    // instant — a biased cancel) + 1.5s (final beat) = ≤2.5s, comfortably under
    // that 3s window so the beat is never cut off mid-flight by `abort` moving
    // on to clear the keychain.
    //
    // What "stopped" buys the read side: the server stores the heartbeat status
    // verbatim, so the latest heartbeat row reads `stopped`. The current web
    // Bandwidth view (`devices.tsx`) does not yet treat a `stopped`
    // HEARTBEAT_status as instant-offline — it flips offline via the wall-clock
    // staleness TTL (no heartbeat for ~interval×15) — so this primarily PREVENTS
    // a misleading final "watching/syncing" beat from lingering and records a
    // truthful terminal state a frontend follow-up can honor for an immediate
    // flip. (We deliberately do NOT send `error`, which WOULD flip offline now
    // but would mislabel a clean logout as a failure.)
    // mac-282: a quit ends the process within the hour of its hook: no network round trip (the final beat; the
    // server marks the device offline by its heartbeat TTL) and no 2 s waits on a peer (the File Provider extension
    // holds its IPC connection open while the domain is registered).
    let quitting = quit_in_progress();
    if let Some((hb_cancel_tx, hb_handle, registered_as)) = heartbeat.take() {
        let _ = hb_cancel_tx.send(());
        let hb_wait = if quitting { Duration::from_millis(100) } else { Duration::from_secs(1) };
        if tokio::time::timeout(hb_wait, hb_handle).await.is_err() {
            tracing::debug!("heartbeat producer did not stop within 1s; abandoning");
        }
        let session_id = registered_as.get();

        // Task 2521: no last beat for a session Beebeeb no longer accepts. The stop that closes the
        // vault after its refusals sends nothing more with the refused token.
        if auth_health.is_expired() {
            tracing::debug!("no final 'stopped' heartbeat: the server no longer accepts this session");
        } else if quitting {
            tracing::debug!("no final 'stopped' heartbeat: the app is quitting");
        } else if let Some(session_id) = session_id {
            let final_beat = HeartbeatBody {
                status: "stopped".to_string(),
                // Report the last known counts so the row's progress numbers don't
                // reset to null on the terminal beat; zero speed, no current file.
                files_synced: db.count_by_status(FileStatus::Local).ok().map(i64::from),
                current_file: None,
                speed_bps: Some(0),
                ..Default::default()
            };
            // Best-effort + hard-bounded: swallow any error, never exceed ~1.5s.
            match tokio::time::timeout(
                Duration::from_millis(1500),
                api.post_heartbeat(session_id, &final_beat),
            )
            .await
            {
                Ok(Ok(())) => tracing::debug!(session_id = %session_id, "final 'stopped' heartbeat sent"),
                Ok(Err(e)) => tracing::debug!(error = %e, "final 'stopped' heartbeat failed (best-effort)"),
                Err(_) => tracing::debug!("final 'stopped' heartbeat timed out (best-effort)"),
            }
        }
    }

    #[cfg(unix)]
    {
        let _ = ipc_cancel_tx.send(());
        let ipc_wait = if quitting { Duration::from_millis(50) } else { Duration::from_secs(2) };
        if tokio::time::timeout(ipc_wait, &mut ipc_task)
            .await
            .is_err()
        {
            ipc_task.abort();
            let _ = ipc_task.await;
            let _ = std::fs::remove_file(crate::ipc_socket::ipc_socket_path(identity));
        }
    }
    // _lock + bridge drop here; SQLite closes, lock file deleted.
}

/// The most items one tick tells Finder it may move (`StateDb::tell_movable_items`): 200,000 take 100 ticks.
#[cfg(target_os = "macos")]
const MOVABLE_ITEMS_PER_TICK: usize = 2000;

static QUITTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// mac-282: the app is quitting (the process ends right after the engine's stop); the runner's teardown skips its
/// network and peer waits. Cleared where a runner starts: a quit can be called off.
pub fn mark_quitting() {
    QUITTING.store(true, Ordering::SeqCst);
}

pub(crate) fn quit_in_progress() -> bool {
    QUITTING.load(Ordering::SeqCst)
}

#[cfg(all(any(test, feature = "test-support"), target_os = "macos"))]
thread_local! {
    /// Test-only: how many times this thread asked the bridge to signal the working set.
    static SIGNALS_ASKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A failed tick and a paused one reach none of the signal sites after the tick, so they pay a pending debt here.
/// Only the shared-roots signal runs earlier in the same iteration, and a delivered signal pays the debt, so at most
/// one signal is delivered per tick. The signal is local and needs no network: without it, an offline start
/// kept the startup resets (and a signal a busy gate dropped) from the system until the network came back.
/// Nothing owed, nothing sent.
fn signal_the_owed_debt(owed_working_set_signal: &mut OwedWorkingSetSignal, db: &StateDb) {
    owed_working_set_signal.take_command_debt();
    if owed_working_set_signal.is_owing() {
        signal_working_set_owing(owed_working_set_signal, db, "owed_debt", &[]);
    }
}

/// One working-set signal with the debt carried: signals `owed + ids`, and owes them again when the gate
/// was busy. Every call site in the tick loop goes through this one.
fn signal_working_set_owing(owed: &mut OwedWorkingSetSignal, db: &StateDb, reason: &str, ids: &[String]) {
    owed.take_command_debt();
    let merged = owed.merged_with(ids);
    let dropped = signal_file_provider_working_set(db, reason, &merged);
    owed.record(dropped, merged);
}

/// The tick's queue step: one run of the local operation queue and the one working-set signal it owes. `applied` is
/// the tick's remote applies, merged into that one signal (task 1697 review fix T3); none when they were told before the
/// step. Spec 2026-10-10 §6.2 (task 1887): the send phase's wake runs this same step between ticks, with no remote
/// applies, so the phase adds no signal site; while a phase is armed, what each attempt met is noted on its link, the
/// tick's attempts included. Returns how many operations completed.
async fn queue_step(
    bridge: &Arc<EngineBridge>,
    sync_root: &Path,
    db: &StateDb,
    owed_working_set_signal: &mut OwedWorkingSetSignal,
    applied: &[String],
    send_phase: &SendPhaseLink,
    tracker: &StatusTracker,
) -> u32 {
    match bridge.process_due_operations(sync_root, now_secs()).await {
        Ok(outcome) => {
            if send_phase.is_armed() {
                send_phase.note(&outcome);
            }
            if outcome.dropped {
                // The windows read their lists again; not a completed transfer, so nothing is said to be synced. Counted
                // again now, so the report this tick ends with does not say "Sync stopped" for a change that is gone.
                recount_not_synced(db);
                tracker.note_change();
            }
            let completed = outcome.completed_op_ids.len() as u32;
            // Task 1697 review fix (T3): ONE signal per tick
            // carries the union of the local queue's
            // invalidations and the REMOTE ingestion applies —
            // in a mixed tick two signals would be redundant.
            let (reason, ids) = tick_working_set_signal(&outcome.invalidated_item_ids, applied);
            signal_working_set_owing(owed_working_set_signal, db, reason, &ids);
            if !outcome.paused_op_ids.is_empty() || !outcome.retried_op_ids.is_empty() {
                tracing::info!(
                    paused = outcome.paused_op_ids.len(),
                    retried = outcome.retried_op_ids.len(),
                    "sync operation queue processed with deferred work"
                );
            }
            completed
        }
        Err(e) => {
            tracing::warn!(error = %e, "operation queue processing failed");
            crate::local_state::note_damage(db, e.as_ref());
            // The local queue stalled, but this tick's REMOTE
            // ingestion may still have applied server-side
            // changes — Finder must hear about them anyway.
            if !applied.is_empty() {
                signal_working_set_owing(owed_working_set_signal, db, "remote_changes_applied", applied);
            }
            0
        }
    }
}

/// w36: the queue step a nudge gets while the loop is inside a tick ([`send_nudges_mid_tick`]): the due sync changes,
/// never the backup's uploads (a long backup queue must not stand before a save; the tick sends those). On a Mac the
/// items it changed are owed to the tick's one working-set signal; elsewhere that signal is a no-op.
///
/// While the tick's own step runs, this one only asks it to look at the queue again. Else it sends for as long as that
/// takes, with the pull lock held, so the pulls beside it are its own.
async fn mid_tick_step(beside: BesidePull, send_phase: Arc<SendPhaseLink>) {
    let step = beside.bridge.process_due_changes(&beside.sync_root, now_secs());
    match beside.beside(PullLock::Held, step).await {
        Ok(outcome) => {
            if send_phase.is_armed() {
                send_phase.note(&outcome);
            }
            #[cfg(target_os = "macos")]
            owe_working_set_signal(&outcome.invalidated_item_ids);
            if outcome.dropped {
                recount_not_synced(beside.bridge.db());
                beside.tracker.note_change();
            }
            tracing::debug!(
                completed = outcome.completed_op_ids.len(),
                paused = outcome.paused_op_ids.len(),
                retried = outcome.retried_op_ids.len(),
                "queue step beside a running tick"
            );
        }
        Err(error) => tracing::warn!(%error, "queue step beside a running tick failed; the tick's own step retries"),
    }
}

/// Aborts a spawned task when dropped. On Windows it also covers the forced-abort
/// path of the heartbeat producer; the status pulse uses it on every platform so a
/// force-aborted `run` cannot leave the pulse running with the DB handle.
struct AbortWorkerOnDrop(tokio::task::AbortHandle);

impl Drop for AbortWorkerOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

// ── Task 10 + 11: per-conflict UI fan-out ─────────────────────────────────────

// ── Task 13: 24-hour auto-resolution timer ────────────────────────────────────

/// The tick's pending-mark retry (task 2191 D2): Windows only, off the async thread.
async fn retry_marks_step(sync_root: &std::path::Path) {
    #[cfg(target_os = "windows")]
    {
        let mark_root = sync_root.to_path_buf();
        if let Err(e) = tokio::task::spawn_blocking(move || crate::windows_cf::retry_pending_marks(&mark_root)).await {
            tracing::warn!(error = %e, "pending-mark retry panicked; continuing");
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = sync_root;
}

#[cfg(test)]
mod tests {
    /// R3: with no cursor the pull comes before the mark retry in the tick (the retry itself lives in
    /// `retry_marks_step`, defined after the loop), and the start-of-tick call waits while the first list is owed.
    #[test]
    fn r3_with_no_cursor_the_pull_comes_before_the_mark_retry() {
        let src = include_str!("runner.rs");
        let src = &src[..src.find("#[cfg(test)]\nmod tests").unwrap()];
        let pull = src.find("sync_tick_outcome(").expect("the pull");
        let retry = src.find("retry_pending_marks(").expect("the retry");
        assert!(pull < retry, "sync_tick_outcome( must come before retry_pending_marks(");
        assert!(
            src.contains("if !awaiting_first_list {\n                    retry_marks_step"),
            "the start-of-tick retry waits while the first list is owed"
        );
    }

    use super::*;

    mod abort;
    mod beside_shares;
    mod heartbeat;
    mod live;
    mod mid_tick;
    mod tick;
    mod working_set;
}

mod telemetry;
pub use telemetry::AuthHealth;
pub use telemetry::device_name;
#[cfg(target_os = "macos")]
pub use telemetry::hostname_or_unknown;
pub(crate) use telemetry::is_session_refusal;
pub(crate) use telemetry::token_fingerprint;
use telemetry::*;

mod beside_pull;
use beside_pull::{BesidePull, PullLock};

mod live; // The server says that something changed: the change log is asked at once.
use live::{GAP_AT_REST, LiveLink, run_live};

mod soon; // A change made here, a wake-up from sleep and a window that opens do not wait for the next tick.
use soon::run_soon;
pub use soon::window_in_front;

mod lifecycle;
pub(crate) use lifecycle::with_startup_guard;
use lifecycle::*;
pub use lifecycle::{AbortOutcome, AttemptSignals, EngineRunner, ResumeTicket, SendPhaseLink};
pub use lifecycle::{Wake, nudge_wait, phase_step_due};

mod tick_loop;
pub use tick_loop::RunMode;
use tick_loop::*;

// RC2-6b: the tick's placeholder passes run only when something can have changed.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
mod pass_gate;
pub use pass_gate::{Freed, PassGate, PassOutcome, RunWhy, Scope, TickWork};

#[cfg(any(target_os = "macos", any(test, feature = "test-support")))]
pub(crate) mod finder_now; // A save made in the app is told to Finder at the save.

mod working_set_signal;
#[cfg(any(target_os = "macos", any(test, feature = "test-support")))]
pub use working_set_signal::owe_working_set_signal;
#[cfg(any(target_os = "macos", any(test, feature = "test-support")))]
pub(crate) use working_set_signal::OWED_SIGNAL_UNKNOWN_ID;
use working_set_signal::*;
