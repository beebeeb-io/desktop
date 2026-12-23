//! 0.9.4: a delete in the sync folder waits until no more deletes arrive. Explorer deletes a folder one thing at a
//! time, and the folder last (a plain folder is only found gone by the scan): sent at once, each file would be an item
//! of its own in the Trash. The wait is the retry time of the queued trash, so nothing asks per operation, and when the
//! app ends meanwhile the trash goes by itself ([`release`] at the next start, or its own time). A folder's trash takes
//! the place of the ones in it (`state_db/trash_fold.rs`).

use super::*;
use crate::state_db::{OperationKind, PendingOperation};

/// How long after the last delete the trashes still wait, once a scan that began after it has ended. Longer than two
/// scans: a folder without a callback is found gone by the first and handled as deleted at the second.
pub(crate) const QUIET: Duration = Duration::from_secs(25);
/// The longest wait after the first delete.
const LONGEST: Duration = Duration::from_secs(10 * 60);
/// The retry time a waiting trash gets, for when nothing releases it. Far past [`LONGEST`]: the deletes of a large folder
/// can take longer than that to handle, and none of them may be sent before the folder's own is.
const HELD_SECS: i64 = 60 * 60;

#[derive(Debug)]
struct Burst {
    first: Instant,
    last: Instant,
    /// A scan that began after `last` has ended.
    scanned: bool,
}

/// The deletes arriving now, if any. One per bridge; only [`debounce_loop`] and an undo of a delete start it.
#[derive(Debug, Default)]
pub(crate) struct TrashHold(Mutex<Option<Burst>>);

impl TrashHold {
    fn burst(&self) -> std::sync::MutexGuard<'_, Option<Burst>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The person deleted something: called before its trash is queued. Or a delete is being taken back: a trash that waits
    /// is not released while that looks at the files.
    pub(crate) fn delete_arrived(&self) {
        let now = Instant::now();
        let mut burst = self.burst();
        let first = burst.as_ref().map_or(now, |burst| burst.first);
        *burst = Some(Burst {
            first,
            last: now,
            scanned: false,
        });
    }

    /// A scan that began at `began` ran to its end.
    pub(super) fn scan_ended(&self, began: Instant) {
        if let Some(burst) = self.burst().as_mut()
            && began > burst.last
        {
            burst.scanned = true;
        }
    }

    /// Deletes are still arriving, or the scan after them is not done.
    pub(super) fn is_armed(&self) -> bool {
        self.burst().is_some()
    }

    /// `true` once, when the deletes ended (or took too long): what waited is released now. Not while a folder's own
    /// delete waits to be judged: its trash takes the place of the ones in it.
    pub(super) fn ended(&self) -> bool {
        let mut burst = self.burst();
        let over = burst.as_ref().is_some_and(|burst| {
            (burst.scanned && burst.last.elapsed() >= QUIET && !local_folders::a_folder_waits())
                || burst.first.elapsed() >= LONGEST
        });
        if over {
            *burst = None;
        }
        over
    }

    /// `op` waits when it is a trash queued while deletes are arriving.
    pub(crate) fn hold(&self, op: &mut PendingOperation) {
        if op.kind == OperationKind::TrashFile && self.is_armed() {
            op.next_retry_at += HELD_SECS;
        }
    }
}

/// The trashes that waited are due now, but for those in a shared folder that was deleted as a whole. A failure leaves
/// them to their own time.
pub(super) fn release(bridge: &EngineBridge, sync_root: &Path) {
    keep_shares_that_are_gone(bridge, sync_root);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64);
    match bridge.db().release_held_trashes(now) {
        Ok(0) => {}
        Ok(released) => tracing::info!(released, "upload driver: the deletes ended; their trashes are due"),
        Err(e) => tracing::warn!(error = %e, "upload driver: the waiting trashes could not be made due; they go later"),
    }
}
