//! The account's first file list, when it did not come: how soon it is asked for again, and what a person's Try again
//! does about it (fix-all 2, row 04-first-sync, 2026-12-14).
//!
//! What a person saw: every `GET /sync/snapshot` answered 500; the Files window said "Your files couldn't be loaded"
//! and "Sync stopped"; after the server was well again the app's own tries came 90, 150, 270 and 510 s apart (dm-110's
//! 60 s back-off doubling, and the 30 s tick that ends it), so the files came 17 minutes after sign-in; Try again made
//! no request, because the back-off held the snapshot "whoever asked"; and a tick inside the back-off, which made no
//! request at all, was counted as a good check, so the status line said "Up to date" under that banner.
//!
//! Now (this module, `engine_bridge::syncflow`, `runner`, `engine_status`):
//! - A first list that failed because the line or the server did not answer (offline, a timeout, a dropped connection,
//!   an answer that broke off, a 5xx, a 429 or 503 that says for how long) is asked for again after 2, 5, 10, 20 and
//!   40 s, and then every 60 s ([`LADDER_SECS`]), each wait with up to a quarter more (the jitter the 429 pause has),
//!   and never shorter than a `Retry-After` the server sent. The runner's loop wakes at the end of the wait
//!   ([`retry_at`]), not at the next 30 s tick. A good list ends it (`StateDb::note_snapshot_ok`), and the ladder
//!   starts over.
//! - Any other failure (a list that arrived and is not the list's shape, a refused session, a local error) keeps dm-110's
//!   slow back-off: asking again in seconds would fetch the same ten megabytes again and again for nothing.
//! - Try again (`TransferBoard::ask_retry_now`) lifts the back-off and the loop pulls at once ([`on_tick_wake`]): one
//!   press, one request. A new engine run starts with no wait from the last one ([`fresh_start`]).
//! - The lines on stderr and in the log file say each wait and each Try again, in seconds and nothing else.
//!
//! Windows and Linux have no back-off on the first list (their tick asks again at every 30 s tick), so the ladder and the
//! lifting are a Mac's; what the status says (a tick that checked nothing is no check) is every OS's.
//!
//! Must not: log a name, a path, an address or a server's words.

use std::time::Duration;

use crate::state_db::StateDb;
use crate::transfer_progress::TransferBoard;

/// The waits after a failed first list that the line or the server caused, in seconds: the n-th failure in a row waits
/// the n-th, and every failure after the last one waits the last one: the ceiling that keeps a server that stays down
/// from being asked more than once a minute by each PC that has no list yet.
pub const LADDER_SECS: [i64; 6] = [2, 5, 10, 20, 40, 60];

/// The most that is added to a wait, in percent of it: the 429 pause's jitter (`api_client::headers::RATE_JITTER_PERCENT`),
/// so a server that comes back is not asked by every PC in the same second.
pub const JITTER_PERCENT: u64 = 25;

/// The rung after the one that waited `previous` seconds (0 before any): the first rung above it, or the ceiling. A wait
/// kept from the slow back-off (60 s and above) is answered with the ceiling.
pub fn next_step(previous: i64) -> i64 {
    LADDER_SECS
        .iter()
        .copied()
        .find(|rung| *rung > previous)
        .unwrap_or(LADDER_SECS[LADDER_SECS.len() - 1])
}

/// The seconds a try waits: `step`, with up to [`JITTER_PERCENT`] more (`jitter_permille` in 0..=1000 says how much of
/// it), rounded up to a whole second, and never shorter than `retry_after`, the server's own ask.
pub fn wait_secs(step: i64, retry_after: Option<i64>, jitter_permille: u32) -> i64 {
    let base_ms = u64::try_from(step.max(0)).unwrap_or(0).saturating_mul(1000);
    let jitter_ms = base_ms
        .saturating_mul(JITTER_PERCENT)
        .saturating_mul(u64::from(jitter_permille.min(1000)))
        / 100_000;
    let secs = i64::try_from(base_ms.saturating_add(jitter_ms).div_ceil(1000)).unwrap_or(i64::MAX);
    secs.max(retry_after.unwrap_or(0))
}

/// The Retry-After of a 429 or 503 somewhere in `error`'s chain, as the snapshot back-off reads it (60 to 1800 s).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn retry_after_of(error: &anyhow::Error) -> Option<i64> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<crate::api_client::DesktopApiError>())
        .and_then(crate::api_client::DesktopApiError::snapshot_retry_after)
}

/// Is this failure the line's or the server's: nothing answered usefully (offline, a timeout, a dropped connection, a 5xx),
/// an answer that broke off ([`broke_off`]), or the server asked to be left alone for a while? Those are cured by waiting,
/// so they take the fast ladder.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn is_the_lines_or_the_servers(error: &anyhow::Error) -> bool {
    crate::link_health::classify_error(error).is_some() || retry_after_of(error).is_some() || broke_off(error)
}

/// An answer that did not come whole: the request went out and the transport failed under it, whatever the error says
/// of why (a closed connection, a cut stream, a reset: which of them the client names depends on the proxy in between,
/// and `link_health` recognises only some). Production on 2026-12-14 dropped the connection after every byte of the list:
/// no status, "error decoding response body". A request that was never built, a redirect loop and a status the server
/// gave are not this.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn broke_off(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<reqwest::Error>())
        .any(|e| e.status().is_none() && !e.is_builder() && !e.is_redirect())
}

/// A first list failed with `error` at `now` (unix seconds): keeps when the next try is, says it, and returns the seconds
/// that try waits. The line's and the server's failures take [`LADDER_SECS`]; any other keeps dm-110's slow back-off.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn failed(db: &StateDb, error: &anyhow::Error, now: i64) -> rusqlite::Result<i64> {
    let wait = if is_the_lines_or_the_servers(error) {
        db.note_first_list_failed(now, retry_after_of(error), jitter_permille())?
    } else {
        db.note_snapshot_failed(now, None)?
    };
    wait_said(wait);
    Ok(wait)
}

/// Says one wait, on stderr and in the log file: seconds, nothing else.
pub fn wait_said(wait_secs: i64) {
    say(wait_line(wait_secs));
    tracing::info!(wait_secs, "first list: the next try waits");
}

/// The stderr line for a wait: seconds, nothing else.
pub fn wait_line(wait_secs: i64) -> String {
    format!("first list: next try in {wait_secs} s")
}

/// The stderr line for a Try again that a person asked.
pub const ASKED_LINE: &str = "first list: retry now asked by the person";

/// The runner's first act at a tick: a Try again made since the last tick is answered here. The back-off of the first
/// list is lifted, so the pull that follows asks the server at once, and the ladder starts over. With a list already here
/// the tick (an ops pull) is not held by anything, and the re-snapshot back-off of dm-110 stays.
pub fn on_tick_wake(board: &TransferBoard, db: &StateDb, first_list_owed: bool) {
    if !board.take_retry_asked() {
        return;
    }
    say(ASKED_LINE.to_string());
    tracing::info!("first list: retry now asked by the person");
    if first_list_owed {
        // A failed write keeps the wait; the tick that follows is then held, and its failure says so as before.
        let _ = db.reset_snapshot_backoff();
    }
}

/// A new engine run (sign-in, unlock, a start after a quit) with no list yet asks at once: the wait the last run left in
/// the state database is not this run's.
pub(crate) fn fresh_start(db: &StateDb, first_list_owed: bool, now: i64) {
    if !first_list_owed {
        return;
    }
    let held = db.snapshot_backoff_until().unwrap_or(0) > now;
    if db.reset_snapshot_backoff().is_ok() && held {
        say("first list: a new start asks at once".to_string());
    }
}

/// When the loop is to wake for the next try of the first list: the end of the wait a failure left, `None` when no wait
/// is running (a wait that has run out is not a deadline: the loop would wake at once, again and again, while the tick
/// that follows is skipped, a paused sync's for one). The wake is never earlier than the wait's end, so the tick it starts
/// is not held (the end is in whole seconds and `now_secs` is cut down to one).
pub(crate) fn retry_at(db: &StateDb, now_secs: i64) -> Option<tokio::time::Instant> {
    let until = db.snapshot_backoff_until().ok()?;
    let remaining = u64::try_from(until.checked_sub(now_secs)?)
        .ok()
        .filter(|secs| *secs > 0)?;
    Some(tokio::time::Instant::now() + Duration::from_secs(remaining))
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn jitter_permille() -> u32 {
    rand::Rng::gen_range(&mut rand::thread_rng(), 0..=1000)
}

/// One stderr line (words and seconds only, `resnapshot_stage::say`'s way); test builds keep a copy per thread.
fn say(line: String) {
    eprintln!("{line}");
    #[cfg(any(test, feature = "test-support"))]
    LINES.with(|lines| lines.borrow_mut().push(line));
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static LINES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Test support: the lines this thread has said; `clear` empties the list.
#[doc(hidden)]
#[cfg(any(test, feature = "test-support"))]
pub fn lines_for_test(clear: bool) -> Vec<String> {
    LINES.with(|lines| {
        if clear {
            std::mem::take(&mut *lines.borrow_mut())
        } else {
            lines.borrow().clone()
        }
    })
}

#[cfg(test)]
#[path = "first_list_retry_tests.rs"]
mod tests;
