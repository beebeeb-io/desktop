//! RC2-6b: the tick's two per-row placeholder passes (Windows: `refresh_placeholders` and
//! `reconcile_placeholder_state`) run only when something can have changed.
//!
//! On LargeAccount::REFERENCE (41,510 items, 2,741 folders) the two passes listed every folder of the sync root twice on
//! every 30 s tick, nothing changed or not: 1,133 file operations a second on an idle account, locked or not
//! (board/evidence/drive-complete/rc2-6). Both look for things the NTFS change journal names: a placeholder that left
//! its folder (a delete, a rename) and an attribute change made in Explorer (pin, unpin, "Free up space", a
//! hydration). So the tick reads its own journal feed (a second reader beside the scan's, with its own position) and
//! skips both passes when the feed names nothing, the tick applied no item and no queued operation finished.
//!
//! They still run in full: on the first tick of a run, when the feed cannot say ([`Changes::Unknown`], or no feed
//! at all off Windows / without a journal), after the machine slept, once an hour as the backstop, on the tick after
//! one that ran because something happened (a listing that showed an attribute change late is read again before the
//! journal record that named it is forgotten), and on the tick after a pass that left work to retry. A pass that
//! keeps leaving work waits longer each time ([`retry_after`]): one row that can never be placed must not keep the
//! whole drive being read. When the number of rows left changes, the waits start again: a new file that failed must not
//! wait the hour the old row has reached.

use std::time::{Duration, Instant, SystemTime};

use crate::watcher::{ChangeFeed, Changes};

/// The backstop: the passes run in full at least this often (the scan's `FULL_RECHECK_INTERVAL`, an hour).
pub const PASS_BACKSTOP: Duration = Duration::from_secs(60 * 60);

/// A gap between two ticks this long means the machine slept (the tick is 30 s; the scan uses 4 × its interval):
/// the journal may have wrapped meanwhile.
pub const SLEPT_GAP: Duration = Duration::from_secs(5 * 60);

/// How long the passes wait after the `failed`th run in a row that left work to retry: the next tick for the first
/// three (a folder or listing that lagged), then 1, 2, 4, ... minutes, at most [`PASS_BACKSTOP`]. A change still runs
/// them at once.
fn retry_after(failed: u32) -> Duration {
    match failed {
        0..=3 => Duration::ZERO,
        n => (Duration::from_secs(60) * 2u32.saturating_pow((n - 4).min(6))).min(PASS_BACKSTOP),
    }
}

/// The waits start again for a changed number of rows left at most this often: a number that moves on every run (files
/// another program holds for a moment) would otherwise read the whole drive on every tick. A change seen inside this
/// time starts them again when it is over.
const RESTART_EVERY: Duration = Duration::from_secs(15 * 60);

/// What this tick did besides the passes, as far as the gate cares.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TickWork {
    /// Items the pull applied (`tick.applied_item_ids`).
    pub applied_items: usize,
    /// Queued operations that finished (the queue step's count).
    pub finished_ops: usize,
}

/// What one gated run of the passes reported back: how much is left to retry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PassOutcome {
    /// Rows left for the next pass (a folder that could not be made or listed, a create that failed, a name check
    /// that did not finish). 0: a clean run.
    pub left: usize,
}

/// Why the passes run this tick; `None` from [`PassGate::due`] when they do not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunWhy {
    /// First tick of this run, the follow-up of a change, or the last run left work and its wait is over.
    Owed,
    /// The journal feed could not say what changed.
    FeedUnknown,
    /// The feed named a path under the sync root.
    FeedNamed,
    /// The pull applied items, or queued operations finished.
    TickWork,
    /// The machine slept since the last tick.
    Slept,
    /// The hourly backstop.
    Backstop,
}

impl RunWhy {
    /// A run that something happening caused, which owes one follow-up run.
    fn was_a_change(self) -> bool {
        matches!(self, RunWhy::FeedNamed | RunWhy::TickWork)
    }
}

/// The gate's memory across ticks. One per engine run: a fresh gate runs the passes on its first tick.
#[derive(Debug)]
pub struct PassGate {
    last_full: Option<Instant>,
    last_tick: Option<SystemTime>,
    owed: bool,
    /// Runs in a row that left work to retry, since the waits last started.
    failed: u32,
    /// The number of rows left when the waits last started, and when that was.
    waits_for: Option<(usize, Instant)>,
    /// When that work is tried again.
    retry_at: Option<Instant>,
}

impl Default for PassGate {
    fn default() -> Self {
        Self {
            last_full: None,
            last_tick: None,
            owed: true,
            failed: 0,
            waits_for: None,
            retry_at: None,
        }
    }
}

impl PassGate {
    /// Whether the passes run this tick, from what `feed` says and what the tick did. Takes the feed every call, so
    /// a change made while the passes run is named next tick.
    pub fn due(&mut self, feed: &mut dyn ChangeFeed, work: TickWork, now: Instant, wall: SystemTime) -> Option<RunWhy> {
        // Always taken: the feed's position moves on whether or not the passes run.
        let changes = feed.take();
        let slept = self
            .last_tick
            .is_some_and(|last| wall.duration_since(last).is_ok_and(|gap| gap >= SLEPT_GAP));
        self.last_tick = Some(wall);
        if self.owed || self.retry_at.is_some_and(|at| now >= at) {
            Some(RunWhy::Owed)
        } else if changes == Changes::Unknown {
            Some(RunWhy::FeedUnknown)
        } else if slept {
            Some(RunWhy::Slept)
        } else if self.last_full.is_none_or(|at| now.duration_since(at) >= PASS_BACKSTOP) {
            Some(RunWhy::Backstop)
        } else if work.applied_items > 0 || work.finished_ops > 0 {
            Some(RunWhy::TickWork)
        } else if matches!(changes, Changes::Paths(_)) {
            Some(RunWhy::FeedNamed)
        } else {
            None
        }
    }

    /// The passes ran (for `why`) and reported `outcome`. A run that did not finish (it panicked) passes
    /// `PassOutcome { left: 1 }`.
    pub fn ran(&mut self, why: RunWhy, outcome: PassOutcome, now: Instant) {
        self.last_full = Some(now);
        self.owed = why.was_a_change();
        if outcome.left == 0 {
            (self.failed, self.waits_for, self.retry_at) = (0, None, None);
            return;
        }
        // Another number than the waits started for: when they start again.
        let restart_at = self
            .waits_for
            .map(|(left, since)| (left != outcome.left).then(|| since + RESTART_EVERY));
        if restart_at.is_none_or(|at| at.is_some_and(|at| now >= at)) {
            (self.failed, self.waits_for) = (1, Some((outcome.left, now)));
            self.retry_at = Some(now + retry_after(1));
        } else {
            self.failed = self.failed.saturating_add(1);
            let next = now + retry_after(self.failed);
            self.retry_at = Some(restart_at.flatten().map_or(next, |at| next.min(at)));
        }
    }

    /// The whole gated step: decides, runs `passes` when due, records what it reported. `None`: skipped.
    pub fn step(
        &mut self,
        feed: &mut dyn ChangeFeed,
        work: TickWork,
        now: Instant,
        wall: SystemTime,
        passes: impl FnOnce() -> PassOutcome,
    ) -> Option<(RunWhy, PassOutcome)> {
        let why = self.due(feed, work, now, wall)?;
        let outcome = passes();
        self.ran(why, outcome, now);
        Some((why, outcome))
    }
}

#[cfg(test)]
#[path = "pass_gate_tests.rs"]
mod tests;
