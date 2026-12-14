//! mac-257: stage a re-snapshot that a quit cuts, so RC45 check 250 can be watched on a real launch.
//!
//! `BEEBEEB_STAGE_RESNAPSHOT_CUT=<rows>` is read once per process (release builds too). At the first tick it asks for a
//! re-snapshot by the normal `request_resnapshot` (what a Trash restore asks for). The bootstrap then stops after
//! `<rows>` rows by the quit's own path (the engine's stop flag is set and the tick waits for the quit) and is not marked
//! done: the request stays in `sync_state` until a finished bootstrap clears it, so the next launch runs it again.
//! Stderr lines carry numbers and words only. `syncflow.rs` only calls the functions here.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

use crate::state_db::StateDb;

/// The env var, in rows.
pub const ENV: &str = "BEEBEEB_STAGE_RESNAPSHOT_CUT";

static ENV_READ: Once = Once::new();
/// Rows after which the next bootstrap is cut; 0 = no cut armed.
static CUT_AFTER: AtomicUsize = AtomicUsize::new(0);
/// The staged request is not made yet.
static STAGE_PENDING: AtomicBool = AtomicBool::new(false);
/// The first tick of this process has looked for a pending request.
static LOOKED: AtomicBool = AtomicBool::new(false);
/// A cut fired and its line is not written yet: (rows done, rows listed).
static CUT_AT: AtomicUsize = AtomicUsize::new(usize::MAX);
static CUT_OF: AtomicUsize = AtomicUsize::new(0);
/// Rows of the list the running bootstrap fetched.
static LISTED: AtomicUsize = AtomicUsize::new(0);
/// Re-snapshots finished for a request in this process.
static DONE: AtomicUsize = AtomicUsize::new(0);

/// A request from an earlier run was found at this process's first tick and its "running" line is not written yet.
static EARLIER_PENDING: AtomicBool = AtomicBool::new(false);
/// The tick serves a request: the phase lines are written (a first listing that no request asked for stays quiet).
static SERVING: AtomicBool = AtomicBool::new(false);
/// mac-265: how often the repeating lines (held, applied) are written.
const LINE_EVERY: Duration = Duration::from_secs(10);
#[cfg(target_os = "macos")]
static LAST_HELD: Mutex<Option<Instant>> = Mutex::new(None);
static LAST_APPLIED: Mutex<Option<Instant>> = Mutex::new(None);
/// Test support: every line written so far, in order.
#[cfg(any(test, feature = "test-support"))]
static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// One stderr line (numbers and fixed words only); test builds keep a copy.
fn say(line: String) {
    eprintln!("{line}");
    #[cfg(any(test, feature = "test-support"))]
    if let Ok(mut lines) = LINES.lock() {
        lines.push(line);
    }
}

/// `true` when `last` is empty or older than [`LINE_EVERY`]; stamps it.
fn due(last: &Mutex<Option<Instant>>) -> bool {
    let Ok(mut last) = last.lock() else { return false };
    let now = Instant::now();
    if last.is_some_and(|at| now.duration_since(at) < LINE_EVERY) {
        return false;
    }
    *last = Some(now);
    true
}

fn read_env() {
    ENV_READ.call_once(|| {
        let rows = std::env::var(ENV)
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if rows > 0 {
            CUT_AFTER.store(rows, Ordering::SeqCst);
            STAGE_PENDING.store(true, Ordering::SeqCst);
        }
    });
}

/// Called at the start of every tick, before the request is read. Once per process: asks for the staged
/// re-snapshot, or notes that a request from an earlier run is pending (its line is written by [`run_starts`], when
/// the re-snapshot really runs this tick).
pub(crate) fn begin_tick(db: &StateDb) {
    read_env();
    if STAGE_PENDING.swap(false, Ordering::SeqCst) {
        LOOKED.store(true, Ordering::SeqCst);
        if db.request_resnapshot().is_ok() {
            say(format!(
                "resnapshot: staged by env, cut after rows={}",
                CUT_AFTER.load(Ordering::SeqCst)
            ));
        }
        return;
    }
    if !LOOKED.swap(true, Ordering::SeqCst)
        && let Ok(Some(_)) = db.peek_resnapshot_request()
    {
        EARLIER_PENDING.store(true, Ordering::SeqCst);
    }
}

/// The back-off holds the snapshot this tick although a request is pending: `wait_secs` left. At most every 10 s.
#[cfg(target_os = "macos")]
pub(crate) fn held(wait_secs: i64) {
    if due(&LAST_HELD) {
        say(format!("resnapshot: held by back-off for {} s", wait_secs.max(0)));
    }
}

/// The tick runs a snapshot (`for_request`: a request asked for it). Writes the "running" line of a request from an
/// earlier run, once per process, with the reason mac-250 keeps.
pub(crate) fn run_starts(db: &StateDb, for_request: bool) {
    SERVING.store(for_request, Ordering::SeqCst);
    if for_request && EARLIER_PENDING.swap(false, Ordering::SeqCst) {
        let reason = db.resnapshot_reason().ok().flatten();
        say(format!(
            "resnapshot: pending from an earlier run, running (reason {})",
            reason.as_deref().unwrap_or("unknown")
        ));
    }
}

/// The request for the list is about to go out.
pub(crate) fn listing_asked() {
    if SERVING.load(Ordering::SeqCst) {
        say("resnapshot: listing asked".to_string());
    }
}

/// The apply is at row `done` of `total`. At most every 10 s.
pub(crate) fn applied(done: usize, total: usize) {
    if SERVING.load(Ordering::SeqCst) && due(&LAST_APPLIED) {
        say(format!("resnapshot: applied rows={done} of {total}"));
        tracing::info!(done, total, "resnapshot: applied");
    }
}

/// The re-snapshot that serves a request failed with `kind` (an `error_category`).
pub(crate) fn failed(kind: &str) {
    if SERVING.swap(false, Ordering::SeqCst) {
        say(format!("resnapshot: failed kind={kind}"));
        tracing::info!(kind, "resnapshot: failed");
    }
}

/// The list the bootstrap fetched has `rows` rows.
pub(crate) fn listed(rows: usize, fetch_ms: u64) {
    LISTED.store(rows, Ordering::SeqCst);
    if SERVING.load(Ordering::SeqCst) {
        // the apply's first line comes 10 s after the list
        *LAST_APPLIED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        say(format!("resnapshot: listed rows={rows} fetch_ms={fetch_ms}"));
        tracing::info!(rows, fetch_ms, "resnapshot: listed");
    }
}

/// Asked before row `done` of the apply: `true` when the cut is here (armed once, then spent).
pub(crate) fn cut_here(done: usize, total: usize) -> bool {
    let after = CUT_AFTER.load(Ordering::SeqCst);
    if after == 0 || done < after || CUT_AFTER.swap(0, Ordering::SeqCst) == 0 {
        return false;
    }
    CUT_OF.store(total, Ordering::SeqCst);
    CUT_AT.store(done, Ordering::SeqCst);
    true
}

/// After the apply failed: `true` when it was the cut (the line is written here).
pub(crate) fn take_cut() -> bool {
    let at = CUT_AT.swap(usize::MAX, Ordering::SeqCst);
    if at == usize::MAX {
        return false;
    }
    let total = CUT_OF.load(Ordering::SeqCst);
    say(format!("resnapshot: cut at rows={at} of {total} (not marked done)"));
    tracing::info!(at, total, "resnapshot: cut, not marked done");
    true
}

/// A bootstrap that served a request finished.
pub(crate) fn finished(for_request: bool, started: std::time::Instant) {
    if for_request {
        DONE.fetch_add(1, Ordering::SeqCst);
        let (rows, ms) = (LISTED.load(Ordering::SeqCst), started.elapsed().as_millis() as u64);
        say(format!("resnapshot: done rows={rows} ms={ms}"));
        tracing::info!(rows, ms, "resnapshot: done");
    }
    SERVING.store(false, Ordering::SeqCst);
}

/// Test support: re-snapshots finished for a request so far.
#[doc(hidden)]
pub fn finished_count() -> usize {
    DONE.load(Ordering::SeqCst)
}

/// Test support: what the env var does, without the env: stage a cut after `rows` rows (0 = none, and the
/// process looks for a pending request again, as a new launch does).
#[doc(hidden)]
pub fn stage_for_test(rows: usize) {
    ENV_READ.call_once(|| {});
    CUT_AFTER.store(rows, Ordering::SeqCst);
    STAGE_PENDING.store(rows > 0, Ordering::SeqCst);
    LOOKED.store(false, Ordering::SeqCst);
    EARLIER_PENDING.store(false, Ordering::SeqCst);
}

/// Test support: the lines written so far; `clear` empties the list.
#[doc(hidden)]
#[cfg(any(test, feature = "test-support"))]
pub fn lines_for_test(clear: bool) -> Vec<String> {
    let mut lines = LINES.lock().unwrap_or_else(|e| e.into_inner());
    if clear {
        std::mem::take(&mut *lines)
    } else {
        lines.clone()
    }
}

/// Test support: forget the 10 s spacing of the repeating lines.
#[doc(hidden)]
pub fn reset_spacing_for_test() {
    #[cfg(target_os = "macos")]
    {
        *LAST_HELD.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    *LAST_APPLIED.lock().unwrap_or_else(|e| e.into_inner()) = None;
}
