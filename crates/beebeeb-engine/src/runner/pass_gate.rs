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
//! They still run: on the first tick of a run, when the feed cannot say ([`Changes::Unknown`], or no feed
//! at all off Windows / without a journal), after the machine slept, once an hour as the backstop, on the tick after
//! one that ran because something happened (a listing that showed an attribute change late is read again before the
//! journal record that named it is forgotten), and on the tick after a pass that left work to retry. A pass that
//! keeps leaving work waits longer each time ([`retry_after`]): one row that can never be placed must not keep the
//! whole drive being read. When more is left than the last time, that wait starts over: a new row that failed once
//! does not wait for the old one.
//!
//! What they look at is a [`Scope`]: after a change, and on the tick after that, only the folders around the paths the feed
//! named or the mover left and filled ([`Freed`]), and the rows written since the last passes; everything in all the other cases. A pass that was asked for a few places and could not be sure
//! of them looks at everything, and says so ([`PassOutcome::narrow`]).

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use crate::watcher::{ChangeFeed, Changes};

/// The backstop: the passes run in full at least this often (the scan's `FULL_RECHECK_INTERVAL`, an hour).
pub const PASS_BACKSTOP: Duration = Duration::from_secs(60 * 60);

/// A gap between two ticks this long means the machine slept (the tick is 30 s; the scan uses 4 × its interval):
/// the journal may have wrapped meanwhile.
pub const SLEPT_GAP: Duration = Duration::from_secs(5 * 60);

/// How long the passes wait after the `failed`th run in a row that left work to retry (a run that left more than the
/// one before it counts as the first): the next tick for the first three (a folder or listing that lagged), then
/// 1, 2, 4, ... minutes, at most [`PASS_BACKSTOP`]. A change still runs them at once.
fn retry_after(failed: u32) -> Duration {
    match failed {
        0..=3 => Duration::ZERO,
        n => (Duration::from_secs(60) * 2u32.saturating_pow((n - 4).min(6))).min(PASS_BACKSTOP),
    }
}

/// More paths than this in one set: everything is looked at.
const PATHS_CAP: usize = 2_000;

/// What the passes look at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    All,
    /// The folders around these paths, and the rows written since the last passes.
    Around(BTreeSet<PathBuf>),
}

impl Scope {
    fn around(paths: BTreeSet<PathBuf>) -> Self {
        if paths.len() > PATHS_CAP {
            Scope::All
        } else {
            Scope::Around(paths)
        }
    }
}

/// Where rows may get their place now, though no path of the feed and no written row names them: items were moved to their
/// rows' places, or places became free.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Freed {
    #[default]
    Nothing,
    /// Around these paths, as the feed names them.
    Places(BTreeSet<PathBuf>),
    /// It is not known where: everything is looked at.
    Unknown,
}

impl Freed {
    /// At `paths`; [`Freed::Nothing`] when there are none.
    pub fn at(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        let paths: BTreeSet<PathBuf> = paths.into_iter().collect();
        if paths.is_empty() {
            Freed::Nothing
        } else {
            Freed::Places(paths)
        }
    }
}

/// What this tick did besides the passes, as far as the gate cares.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TickWork {
    /// Items the pull applied (`tick.applied_item_ids`).
    pub applied_items: usize,
    /// Queued operations that finished (the queue step's count).
    pub finished_ops: usize,
    /// The places that were left or filled this tick.
    pub places_freed: Freed,
}

/// What one gated run of the passes reported back: whether something is left to retry, and how much.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PassOutcome {
    /// A row was left for the next pass (a folder that could not be made or listed, a create that failed, a
    /// name check that did not finish, a listing that lagged).
    pub retry: bool,
    /// How many were left for the next pass.
    pub left: usize,
    /// Only a few places were looked at; `false`: everything was.
    pub narrow: bool,
    /// How many rows were looked at.
    pub rows: usize,
}

/// Why the passes run this tick; `None` from [`PassGate::due`] when they do not.
///
/// The log says it as a number (`why=`), as they stand here from 0: a word of it would not be in the log's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RunWhy {
    /// First tick of this run, the follow-up of a change, or the last run left work and its wait is over.
    Owed,
    /// The journal feed could not say what changed.
    FeedUnknown,
    /// The feed named a path under the sync root.
    FeedNamed,
    /// The pull applied items, queued operations finished, or places became free.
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
    /// The last pass over everything.
    last_full: Option<Instant>,
    last_tick: Option<SystemTime>,
    /// What the next tick looks at, whatever happens until then.
    owed: Option<Scope>,
    /// Runs in a row that left work to retry, counted from the last one that left more than the run before it.
    failed: u32,
    /// How many the last run left.
    last_left: usize,
    /// When that work is tried again.
    retry_at: Option<Instant>,
}

impl Default for PassGate {
    fn default() -> Self {
        Self {
            last_full: None,
            last_tick: None,
            owed: Some(Scope::All),
            failed: 0,
            last_left: 0,
            retry_at: None,
        }
    }
}

impl PassGate {
    /// Whether the passes run this tick and what they look at, from what `feed` says and what the tick did. Takes the
    /// feed every call, so a change made while the passes run is named next tick.
    pub fn due(
        &mut self,
        feed: &mut dyn ChangeFeed,
        work: TickWork,
        now: Instant,
        wall: SystemTime,
    ) -> Option<(RunWhy, Scope)> {
        // Always taken: the feed's position moves on whether or not the passes run.
        let changes = feed.take();
        let slept = self
            .last_tick
            .is_some_and(|last| wall.duration_since(last).is_ok_and(|gap| gap >= SLEPT_GAP));
        self.last_tick = Some(wall);
        if self.owed == Some(Scope::All) || self.retry_at.is_some_and(|at| now >= at) {
            return Some((RunWhy::Owed, Scope::All));
        }
        let (mut named, any_named) = match changes {
            Changes::Unknown => return Some((RunWhy::FeedUnknown, Scope::All)),
            Changes::Paths(paths) => (paths, true),
            Changes::Nothing => (BTreeSet::new(), false),
        };
        if slept {
            Some((RunWhy::Slept, Scope::All))
        } else if self.last_full.is_none_or(|at| now.duration_since(at) >= PASS_BACKSTOP) {
            Some((RunWhy::Backstop, Scope::All))
        } else if work.places_freed == Freed::Unknown {
            Some((RunWhy::TickWork, Scope::All))
        } else {
            let freed = match work.places_freed {
                Freed::Places(places) => places,
                Freed::Nothing | Freed::Unknown => BTreeSet::new(),
            };
            let any_freed = !freed.is_empty();
            named.extend(freed);
            if let Some(Scope::Around(before)) = &self.owed {
                Some((RunWhy::Owed, Scope::around(before.union(&named).cloned().collect())))
            } else if any_freed || work.applied_items > 0 || work.finished_ops > 0 {
                Some((RunWhy::TickWork, Scope::around(named)))
            } else if any_named {
                Some((RunWhy::FeedNamed, Scope::around(named)))
            } else {
                None
            }
        }
    }

    /// The passes ran (for `why`, asked for `scope`) and reported `outcome`. A run that did not finish (it panicked)
    /// passes `PassOutcome { retry: true, left: 1, .. }`.
    pub fn ran(&mut self, why: RunWhy, scope: Scope, outcome: PassOutcome, now: Instant) {
        let look_again = why.was_a_change().then_some(scope);
        if outcome.narrow {
            // It says nothing of a row somewhere else that waits for its next try, and does not put off the hour.
            self.owed = if outcome.retry { Some(Scope::All) } else { look_again };
            return;
        }
        self.last_full = Some(now);
        self.owed = look_again;
        self.failed = if !outcome.retry {
            0
        } else if outcome.left > self.last_left {
            // More than the last time: something new failed, and its wait starts at the beginning.
            1
        } else {
            self.failed.saturating_add(1)
        };
        self.last_left = outcome.left;
        self.retry_at = outcome.retry.then(|| now + retry_after(self.failed));
    }

    /// The whole gated step: decides, runs `passes` when due, records what it reported. `None`: skipped.
    pub fn step(
        &mut self,
        feed: &mut dyn ChangeFeed,
        work: TickWork,
        now: Instant,
        wall: SystemTime,
        passes: impl FnOnce(&Scope) -> PassOutcome,
    ) -> Option<(RunWhy, PassOutcome)> {
        let (why, scope) = self.due(feed, work, now, wall)?;
        let outcome = passes(&scope);
        self.ran(why, scope, outcome, now);
        Some((why, outcome))
    }
}

#[cfg(test)]
#[path = "pass_gate_tests.rs"]
mod tests;
