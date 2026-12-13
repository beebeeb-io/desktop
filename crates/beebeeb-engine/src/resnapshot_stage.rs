//! mac-257: stage a re-snapshot that a quit cuts, so RC45 check 250 can be watched on a real launch.
//!
//! `BEEBEEB_STAGE_RESNAPSHOT_CUT=<rows>` is read once per process (release builds too). At the first tick it asks for a
//! re-snapshot by the normal `request_resnapshot` (what a Trash restore asks for). The bootstrap then stops after
//! `<rows>` rows by the quit's own path (the engine's stop flag is set and the tick waits for the quit) and is not marked
//! done: the request stays in `sync_state` until a finished bootstrap clears it, so the next launch runs it again.
//! Stderr lines carry numbers and words only. `syncflow.rs` only calls the functions here.

use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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
/// re-snapshot, or says that a request from an earlier run is pending.
pub(crate) fn begin_tick(db: &StateDb) {
    read_env();
    if STAGE_PENDING.swap(false, Ordering::SeqCst) {
        LOOKED.store(true, Ordering::SeqCst);
        if db.request_resnapshot().is_ok() {
            eprintln!(
                "resnapshot: staged by env, cut after rows={}",
                CUT_AFTER.load(Ordering::SeqCst)
            );
        }
        return;
    }
    if !LOOKED.swap(true, Ordering::SeqCst)
        && let Ok(Some(_)) = db.peek_resnapshot_request()
    {
        let reason = db.resnapshot_reason().ok().flatten();
        eprintln!(
            "resnapshot: pending from an earlier run, running (reason {})",
            reason.as_deref().unwrap_or("unknown")
        );
    }
}

/// The list the bootstrap fetched has `rows` rows.
pub(crate) fn listed(rows: usize) {
    LISTED.store(rows, Ordering::SeqCst);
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
    eprintln!(
        "resnapshot: cut at rows={at} of {} (not marked done)",
        CUT_OF.load(Ordering::SeqCst)
    );
    true
}

/// A bootstrap that served a request finished.
pub(crate) fn finished(for_request: bool, started: std::time::Instant) {
    if for_request {
        DONE.fetch_add(1, Ordering::SeqCst);
        eprintln!(
            "resnapshot: done rows={} ms={}",
            LISTED.load(Ordering::SeqCst),
            started.elapsed().as_millis()
        );
    }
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
}
