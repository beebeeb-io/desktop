//! 0.9.4: a delete in the sync folder waits until no more deletes arrive. Explorer deletes a folder one thing at a
//! time, and the folder last (a plain folder is only found gone by the scan): sent at once, each file would be an item
//! of its own in the Trash. The wait is the retry time of the queued trash, so nothing asks per operation, and when the
//! app ends meanwhile the trash goes by itself ([`release`] at the next start, or its own time). A folder's trash takes
//! the place of the ones in it (`state_db/trash_fold.rs`).
//!
//! What is in a folder somebody else shared waits longer: when that whole folder is being deleted here, none of it is
//! sent ([`keep_shares_that_are_gone`]), and Explorer can stop half way to ask about a file that is open.

use super::*;
use crate::state_db::{OperationKind, PendingOperation};
use std::collections::HashSet;

/// How long after the last delete the trashes still wait, once a scan that began after it has ended. Longer than two
/// scans: a folder without a callback is found gone by the first and handled as deleted at the second.
pub(crate) const QUIET: Duration = Duration::from_secs(25);
/// The longest wait after the first delete.
const LONGEST: Duration = Duration::from_secs(10 * 60);
/// How long after the last delete in a shared folder its trashes still wait. No longest wait: only quiet ends it, or the
/// trash's own time.
const QUIET_IN_A_SHARE: Duration = Duration::from_secs(3 * 60);
/// The retry time a waiting trash gets, for when nothing releases it. Far past [`LONGEST`]: the deletes of a large folder
/// can take longer than that to handle, and none of them may be sent before the folder's own is.
pub(crate) const HELD_SECS: i64 = 60 * 60;
/// The retry time of what a press in the app deleted while more items of it are to go: longer than [`HELD_SECS`], so that
/// the end of the deletes in the sync folder does not release it.
pub(crate) const HELD_BY_A_PRESS_SECS: i64 = 2 * HELD_SECS;
/// The longest a trash waits for a scan to look at what is at its place, when no scan ends well.
const LOOKS_WITHIN: Duration = Duration::from_secs(60 * 60);
/// The longest a trash waits while the scans cannot read what is at its place (a program has it open). After that it goes:
/// the item is in the account's Trash then, where it can be put back.
pub(super) const HELD_WITHIN: Duration = Duration::from_secs(24 * 60 * 60);

/// Whether `error` says that something is there and could not be read now, not that nothing is there.
pub(crate) fn is_there_unread(error: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    !matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::InvalidFilename)
}

#[derive(Debug)]
struct Burst {
    first: Instant,
    last: Instant,
    /// A scan that began after `last` has ended.
    scanned: bool,
}

/// A trash with something at its place.
#[derive(Debug)]
struct SeenAgain {
    /// When a queue step first saw it.
    since: Instant,
    /// A scan could not read what is there: it can wait for [`HELD_WITHIN`], and the log has said so.
    in_use: bool,
}

#[derive(Debug, Default)]
struct Deletes {
    /// The deletes arriving now, if any.
    burst: Option<Burst>,
    /// The last trash of a shared item that was made to wait, while such trashes wait.
    in_shares: Option<Instant>,
    /// A loop scans the sync folder while this bridge runs (Windows). Without one nobody would look, so nothing waits.
    scans: bool,
    /// When the last scan began that ended and left nothing undone.
    last_look: Option<Instant>,
    /// The places of deleted files that scan could not judge ([`ScanMemo::unjudged`]).
    unjudged: HashSet<PathBuf>,
    /// By op id: a trash with something at its place.
    seen_again: HashMap<String, SeenAgain>,
}

/// The deletes that wait. One per bridge; only [`debounce_loop`] and an undo of a delete start it.
#[derive(Debug, Default)]
pub(crate) struct TrashHold(Mutex<Deletes>);

impl TrashHold {
    fn deletes(&self) -> std::sync::MutexGuard<'_, Deletes> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The person deleted something: called before its trash is queued. Or a delete is being taken back: a trash that waits
    /// is not released while that looks at the files. 0.9.5: also for a delete of an item that only the change journal told of
    /// (`scan::handle_deleted`): that is inside a scan already, so its trash waits for the next one. Never for a deleted
    /// file that is no item, or a program's temporary files would keep every trash waiting.
    pub(crate) fn delete_arrived(&self) {
        let now = Instant::now();
        let mut deletes = self.deletes();
        let first = deletes.burst.as_ref().map_or(now, |burst| burst.first);
        deletes.burst = Some(Burst {
            first,
            last: now,
            scanned: false,
        });
    }

    /// A scan that began at `began` ran to its end.
    pub(super) fn scan_ended(&self, began: Instant) {
        if let Some(burst) = self.deletes().burst.as_mut()
            && began > burst.last
        {
            burst.scanned = true;
        }
    }

    /// Whether a loop scans the sync folder from now on.
    pub(crate) fn scans_run(&self, runs: bool) {
        let mut deletes = self.deletes();
        deletes.scans = runs;
        if !runs {
            deletes.seen_again.clear();
        }
    }

    /// A scan that began at `began` ran to its end and left nothing for a whole walk. `unjudged`: the places of deleted
    /// files where it could not read what is there ([`ScanMemo::unjudged`]).
    pub(crate) fn look_ended(&self, began: Instant, unjudged: HashSet<PathBuf>) {
        let mut deletes = self.deletes();
        deletes.last_look = Some(began);
        deletes.unjudged = unjudged;
        // A trash that was taken back never asks again.
        deletes
            .seen_again
            .retain(|_, seen| seen.since.elapsed() <= 2 * if seen.in_use { HELD_WITHIN } else { LOOKS_WITHIN });
    }

    /// Something is at `place`, that of the item the trash `op_id` is of. `true`: no scan that began since a queue step
    /// first saw that has judged it yet, so the trash waits. `false` once: the next time it is seen counts as the first
    /// again.
    pub(crate) fn waits_for_a_look(&self, op_id: &str, place: &Path) -> bool {
        self.waits_for_a_look_at(op_id, place, Instant::now())
    }

    /// [`Self::waits_for_a_look`], asked at `now`.
    pub(super) fn waits_for_a_look_at(&self, op_id: &str, place: &Path, now: Instant) -> bool {
        let mut guard = self.deletes();
        let deletes = &mut *guard;
        if !deletes.scans {
            return false;
        }
        let new = !deletes.seen_again.contains_key(op_id);
        let seen = deletes.seen_again.entry(op_id.to_string()).or_insert(SeenAgain {
            since: now,
            in_use: false,
        });
        let waited = now.saturating_duration_since(seen.since);
        let mut newly_in_use = false;
        if deletes.unjudged.contains(&suppression::key(place)) {
            if waited >= HELD_WITHIN {
                // Its line stays: a try that fails does not wait as long once more.
                return false;
            }
            newly_in_use = !std::mem::replace(&mut seen.in_use, true);
        } else if deletes.last_look.is_some_and(|began| began >= seen.since) || waited >= LOOKS_WITHIN {
            // A try that fails and comes back later waits for one more scan: the item can be put back between the two.
            deletes.seen_again.remove(op_id);
            return false;
        }
        drop(guard);
        if new {
            tracing::info!("upload driver: something is at the place of a delete again; it waits for the next look");
        }
        if newly_in_use {
            tracing::info!("upload driver: a file at the place of a delete is in use; the delete waits");
        }
        true
    }

    /// Nothing is at the place of the trash `op_id`.
    pub(crate) fn nothing_there(&self, op_id: &str) {
        self.deletes().seen_again.remove(op_id);
    }

    /// Deletes are still arriving, or the scan after them is not done.
    pub(super) fn is_armed(&self) -> bool {
        self.deletes().burst.is_some()
    }

    /// `true` once, when the deletes ended (or took too long): what waited is released now, but for the
    /// trashes of shared items ([`Self::ended_in_shares`]). Not while a folder's own
    /// delete waits to be judged: its trash takes the place of the ones in it.
    pub(super) fn ended(&self) -> bool {
        let mut deletes = self.deletes();
        let over = deletes.burst.as_ref().is_some_and(|burst| {
            (burst.scanned && burst.last.elapsed() >= QUIET && !local_folders::a_folder_waits())
                || burst.first.elapsed() >= LONGEST
        });
        if over {
            deletes.burst = None;
        }
        over
    }

    /// `true` once, when no delete arrives any more and the last one of a shared item is [`QUIET_IN_A_SHARE`] ago: the
    /// trashes of shared items are released too.
    pub(super) fn ended_in_shares(&self) -> bool {
        let mut deletes = self.deletes();
        let over = deletes.burst.is_none() && deletes.in_shares.is_some_and(|last| last.elapsed() >= QUIET_IN_A_SHARE);
        if over {
            deletes.in_shares = None;
        }
        over
    }

    /// `op` waits when it is a trash queued while deletes are arriving. `shared`: of an item somebody else shared.
    pub(crate) fn hold(&self, op: &mut PendingOperation, shared: bool) {
        let mut deletes = self.deletes();
        if op.kind == OperationKind::TrashFile && deletes.burst.is_some() {
            op.next_retry_at += HELD_SECS;
            if shared {
                deletes.in_shares = Some(Instant::now());
            }
        }
    }
}

/// The trashes that waited are due now, but for those in a shared folder that was deleted as a whole.
/// `in_shares`: those of shared items too, else they wait on. `at_start`: also those of a press in the app
/// ([`HELD_BY_A_PRESS_SECS`]), which ended with the last run. A failure leaves them to their own time.
pub(super) fn release(bridge: &EngineBridge, sync_root: &Path, in_shares: bool, at_start: bool) {
    keep_shares_that_are_gone(bridge, sync_root);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64);
    let longest = if at_start { i64::MAX } else { HELD_SECS };
    match bridge
        .db()
        .release_held_trashes(now, QUIET.as_secs() as i64, longest, in_shares)
    {
        Ok(0) => {}
        Ok(released) => tracing::info!(released, "upload driver: the deletes ended; their trashes are due"),
        Err(e) => tracing::warn!(error = %e, "upload driver: the waiting trashes could not be made due; they go later"),
    }
}
