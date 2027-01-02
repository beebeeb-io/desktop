//! RC2-6b: an idle tick lists no folder; anything that can have changed something runs both passes.

use super::*;
use std::cell::Cell;
use std::collections::{HashMap, VecDeque};

use crate::os_state_reconcile::{ReconcileCounts, plan_reconcile};
use crate::state_db::{FileEntry, FileStatus, ItemKind};

/// A feed that says what it is told, then `Nothing`.
struct Told(VecDeque<Changes>);

impl ChangeFeed for Told {
    fn take(&mut self) -> Changes {
        self.0.pop_front().unwrap_or(Changes::Nothing)
    }
}

fn row(path: &str) -> (FileEntry, bool) {
    (
        FileEntry {
            file_id: path.into(),
            path: path.into(),
            status: FileStatus::CloudOnly,
            size_bytes: 1,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: ItemKind::File,
        },
        false,
    )
}

/// Two folders of files and one at the top: three folders to list.
fn rows() -> Vec<(FileEntry, bool)> {
    ["a/1.bin", "a/2.bin", "b/1.bin", "top.bin"]
        .into_iter()
        .map(row)
        .collect()
}

/// One tick's passes through the gate, the way the runner runs them: the placeholder refresh lists each folder
/// (counted as the refresh's `dirs_listed`), the reconcile plans from listings (`ReconcileCounts::dirs_listed`).
/// Returns (refresh dirs listed, reconcile dirs listed, why).
fn tick(
    gate: &mut PassGate,
    feed: &mut Told,
    work: TickWork,
    now: Instant,
    wall: SystemTime,
) -> (usize, usize, Option<RunWhy>) {
    let refresh_listed = Cell::new(0usize);
    let reconcile = Cell::new(ReconcileCounts::default());
    let ran = gate.step(feed, work, now, wall, |_| {
        refresh_listed.set(3);
        let plan = plan_reconcile(rows(), 0, |_| Ok(HashMap::new()), |_| None);
        reconcile.set(plan.counts);
        PassOutcome::default()
    });
    (
        refresh_listed.get(),
        reconcile.get().dirs_listed,
        ran.map(|(why, _)| why),
    )
}

fn told(changes: impl IntoIterator<Item = Changes>) -> Told {
    Told(changes.into_iter().collect())
}

/// The red test of RC2-6: with a feed that names nothing and a tick that applied nothing, a tick lists no folder.
#[test]
fn an_idle_tick_lists_no_folder_dirs_listed_is_zero_for_both_passes() {
    let (t0, w0) = (Instant::now(), SystemTime::now());
    let mut gate = PassGate::default();
    let mut feed = told([]);
    // The first tick of a run does the whole pass.
    assert_eq!(
        tick(&mut gate, &mut feed, TickWork::default(), t0, w0),
        (3, 3, Some(RunWhy::Owed))
    );
    for i in 1..=10u64 {
        let at = Duration::from_secs(30 * i);
        assert_eq!(
            tick(&mut gate, &mut feed, TickWork::default(), t0 + at, w0 + at),
            (0, 0, None),
            "idle tick {i}"
        );
    }
}

#[test]
fn dirs_listed_again_after_a_change_and_once_more_after_it() {
    let (t0, w0) = (Instant::now(), SystemTime::now());
    let s = |n: u64| Duration::from_secs(30 * n);
    let mut gate = PassGate::default();
    let mut feed = told([Changes::Nothing, Changes::Paths(["x".into()].into())]);
    tick(&mut gate, &mut feed, TickWork::default(), t0, w0);
    // A path named by the journal (a pin in Explorer, a deleted placeholder) runs both.
    assert_eq!(
        tick(&mut gate, &mut feed, TickWork::default(), t0 + s(1), w0 + s(1)),
        (3, 3, Some(RunWhy::FeedNamed))
    );
    // The tick after reads once more (a listing that showed the change late), then the gate closes.
    assert_eq!(
        tick(&mut gate, &mut feed, TickWork::default(), t0 + s(2), w0 + s(2)),
        (3, 3, Some(RunWhy::Owed))
    );
    assert_eq!(
        tick(&mut gate, &mut feed, TickWork::default(), t0 + s(3), w0 + s(3)),
        (0, 0, None)
    );
}

#[test]
fn dirs_listed_when_the_tick_applied_items_or_finished_operations() {
    let (t0, w0) = (Instant::now(), SystemTime::now());
    let s = |n: u64| Duration::from_secs(30 * n);
    for work in [
        TickWork {
            applied_items: 1,
            finished_ops: 0,
            ..Default::default()
        },
        TickWork {
            applied_items: 0,
            finished_ops: 2,
            ..Default::default()
        },
    ] {
        let mut gate = PassGate::default();
        let mut feed = told([]);
        tick(&mut gate, &mut feed, TickWork::default(), t0, w0);
        assert_eq!(
            tick(&mut gate, &mut feed, work, t0 + s(1), w0 + s(1)),
            (3, 3, Some(RunWhy::TickWork))
        );
    }
}

#[test]
fn dirs_listed_when_the_feed_cannot_say_after_sleep_and_hourly() {
    let (t0, w0) = (Instant::now(), SystemTime::now());
    let s = |n: u64| Duration::from_secs(30 * n);

    let mut gate = PassGate::default();
    let mut feed = told([Changes::Nothing, Changes::Unknown]);
    tick(&mut gate, &mut feed, TickWork::default(), t0, w0);
    assert_eq!(
        tick(&mut gate, &mut feed, TickWork::default(), t0 + s(1), w0 + s(1)),
        (3, 3, Some(RunWhy::FeedUnknown))
    );
    // An Unknown run owes no follow-up: it was the whole pass.
    assert_eq!(
        tick(&mut gate, &mut feed, TickWork::default(), t0 + s(2), w0 + s(2)),
        (0, 0, None)
    );

    // A tick long after the last (the machine slept).
    let mut gate = PassGate::default();
    let mut feed = told([]);
    tick(&mut gate, &mut feed, TickWork::default(), t0, w0);
    assert_eq!(
        tick(
            &mut gate,
            &mut feed,
            TickWork::default(),
            t0 + s(1),
            w0 + Duration::from_secs(3 * 3600)
        ),
        (3, 3, Some(RunWhy::Slept))
    );

    // The hourly backstop, on an hour of idle ticks.
    let mut gate = PassGate::default();
    let mut feed = told([]);
    tick(&mut gate, &mut feed, TickWork::default(), t0, w0);
    let mut ran = Vec::new();
    for i in 1..=125u64 {
        let (r, c, why) = tick(&mut gate, &mut feed, TickWork::default(), t0 + s(i), w0 + s(i));
        if why.is_some() {
            assert_eq!((r, c, why), (3, 3, Some(RunWhy::Backstop)));
            ran.push(i);
        }
    }
    assert_eq!(ran, [120], "once an hour");
}

#[test]
fn dirs_listed_on_the_next_tick_when_a_pass_left_work_to_retry() {
    let (t0, w0) = (Instant::now(), SystemTime::now());
    let s = |n: u64| Duration::from_secs(30 * n);
    let mut gate = PassGate::default();
    let mut feed = told([]);
    let ran = gate.step(&mut feed, TickWork::default(), t0, w0, |_| PassOutcome {
        retry: true,
        left: 1,
        ..Default::default()
    });
    assert_eq!(ran.map(|(why, _)| why), Some(RunWhy::Owed));
    assert_eq!(
        tick(&mut gate, &mut feed, TickWork::default(), t0 + s(1), w0 + s(1)),
        (3, 3, Some(RunWhy::Owed))
    );
    assert_eq!(
        tick(&mut gate, &mut feed, TickWork::default(), t0 + s(2), w0 + s(2)),
        (0, 0, None)
    );
}

/// A pass that always leaves work slows down to the hourly backstop; a change still runs it at once.
#[test]
fn a_pass_that_always_leaves_work_is_retried_less_and_less() {
    let (t0, w0) = (Instant::now(), SystemTime::now());
    let mut gate = PassGate::default();
    let mut feed = told([]);
    let mut ran = Vec::new();
    // Four hours of 30 s ticks.
    for i in 0..480u64 {
        let at = Duration::from_secs(30 * i);
        if gate
            .step(&mut feed, TickWork::default(), t0 + at, w0 + at, |_| PassOutcome {
                retry: true,
                left: 1,
                ..Default::default()
            })
            .is_some()
        {
            ran.push(i / 2);
        }
    }
    assert_eq!(ran, [0, 0, 1, 1, 2, 4, 8, 16, 32, 64, 124, 184], "the minutes it ran at");

    // A change does not wait for the retry.
    let at = Duration::from_secs(30 * 480);
    let work = TickWork {
        applied_items: 1,
        finished_ops: 0,
        ..Default::default()
    };
    let why = gate.step(&mut feed, work, t0 + at, w0 + at, |_| PassOutcome::default());
    assert_eq!(why.map(|(why, _)| why), Some(RunWhy::TickWork));
}

/// One row that never works has the passes waiting an hour; a new row that fails is tried on the next ticks.
#[test]
fn one_more_failure_starts_the_wait_over() {
    let (t0, w0) = (Instant::now(), SystemTime::now());
    let s = |n: u64| Duration::from_secs(30 * n);
    let mut gate = PassGate::default();
    let mut feed = told([]);
    let one = |_: &Scope| PassOutcome { retry: true, left: 1, ..Default::default() };
    let two = |_: &Scope| PassOutcome { retry: true, left: 2, ..Default::default() };

    // Three hours of 30 s ticks with one row left: the last run was at minute 124, the next is an hour later.
    let mut last = 0;
    for i in 0..360u64 {
        if gate
            .step(&mut feed, TickWork::default(), t0 + s(i), w0 + s(i), one)
            .is_some()
        {
            last = i;
        }
    }
    assert_eq!(last / 2, 124, "the wait is an hour by now");

    // A new row arrives and fails too.
    let work = TickWork {
        applied_items: 1,
        finished_ops: 0,
        ..Default::default()
    };
    let why = gate.step(&mut feed, work, t0 + s(360), w0 + s(360), two);
    assert_eq!(why.map(|(why, _)| why), Some(RunWhy::TickWork));

    // Tried again at once, then less and less: the same two rows do not start the wait over again.
    let mut ran = Vec::new();
    for i in 361..=370u64 {
        if let Some((why, _)) = gate.step(&mut feed, TickWork::default(), t0 + s(i), w0 + s(i), two) {
            assert_eq!(why, RunWhy::Owed, "tick {i}");
            ran.push(i);
        }
    }
    assert_eq!(ran, [361, 362, 363, 365, 369], "the ticks it ran at");
}

/// One tick, 30 s after the one before: why and what the passes were asked for. They answer as asked, with `left` rows left.
fn asked(gate: &mut PassGate, feed: &mut Told, work: TickWork, at: Duration, left: usize) -> Option<(RunWhy, Scope)> {
    static BEGAN: std::sync::OnceLock<(Instant, SystemTime)> = std::sync::OnceLock::new();
    let (t0, w0) = *BEGAN.get_or_init(|| (Instant::now(), SystemTime::now()));
    let mut scope = None;
    let (why, _) = gate.step(feed, work, t0 + at, w0 + at, |asked| {
        scope = Some(asked.clone());
        PassOutcome {
            retry: left > 0,
            left,
            narrow: *asked != Scope::All,
            rows: 1,
        }
    })?;
    Some((why, scope.unwrap()))
}

fn paths(names: &[&str]) -> BTreeSet<PathBuf> {
    names.iter().map(PathBuf::from).collect()
}

fn s(tick: u64) -> Duration {
    Duration::from_secs(30 * tick)
}

#[test]
fn a_named_path_is_looked_at_twice_and_nothing_else_is() {
    let mut gate = PassGate::default();
    let mut feed = told([
        Changes::Nothing,
        Changes::Paths(paths(&["d/x"])),
        Changes::Paths(paths(&["y"])),
    ]);
    let none = TickWork::default();
    assert_eq!(asked(&mut gate, &mut feed, none.clone(), s(0), 0), Some((RunWhy::Owed, Scope::All)));
    assert_eq!(
        asked(&mut gate, &mut feed, none.clone(), s(1), 0),
        Some((RunWhy::FeedNamed, Scope::Around(paths(&["d/x"]))))
    );
    // The second look takes along what was named since.
    assert_eq!(
        asked(&mut gate, &mut feed, none.clone(), s(2), 0),
        Some((RunWhy::Owed, Scope::Around(paths(&["d/x", "y"]))))
    );
    assert_eq!(asked(&mut gate, &mut feed, none.clone(), s(3), 0), None);

    let applied = TickWork {
        applied_items: 1,
        ..none.clone()
    };
    assert_eq!(
        asked(&mut gate, &mut feed, applied.clone(), s(4), 0),
        Some((RunWhy::TickWork, Scope::Around(paths(&[]))))
    );
}

#[test]
fn a_pass_over_a_few_places_does_not_put_off_the_hour() {
    let mut gate = PassGate::default();
    let mut feed = told((0..=119).map(|tick| match tick {
        116 => Changes::Paths(paths(&["x"])),
        _ => Changes::Nothing,
    }));
    let none = TickWork::default();
    let ran: Vec<_> = (0..=121)
        .filter_map(|tick| asked(&mut gate, &mut feed, none.clone(), s(tick), 0).map(|(why, scope)| (tick, why, scope)))
        .collect();
    let around = || Scope::Around(paths(&["x"]));
    assert_eq!(
        ran,
        [
            (0, RunWhy::Owed, Scope::All),
            (116, RunWhy::FeedNamed, around()),
            (117, RunWhy::Owed, around()),
            (120, RunWhy::Backstop, Scope::All),
        ]
    );
}

#[test]
fn a_row_that_waits_for_its_next_try_is_not_forgotten_by_a_pass_over_a_few_places() {
    let mut gate = PassGate::default();
    let mut feed = told([]);
    let none = TickWork::default();
    // One row is left four times: the next try is a minute after the last.
    for tick in 0..=3 {
        assert_eq!(asked(&mut gate, &mut feed, none.clone(), s(tick), 1), Some((RunWhy::Owed, Scope::All)));
    }
    feed.0.push_back(Changes::Paths(paths(&["x"])));
    assert_eq!(
        asked(&mut gate, &mut feed, none.clone(), s(4), 0),
        Some((RunWhy::FeedNamed, Scope::Around(paths(&["x"]))))
    );
    assert_eq!(asked(&mut gate, &mut feed, none.clone(), s(5), 0), Some((RunWhy::Owed, Scope::All)));
    assert_eq!(asked(&mut gate, &mut feed, none.clone(), s(6), 0), None);

    // One that left work itself: everything at the next tick.
    feed.0.push_back(Changes::Paths(paths(&["x"])));
    assert_eq!(asked(&mut gate, &mut feed, none.clone(), s(7), 1).map(|(why, _)| why), Some(RunWhy::FeedNamed));
    assert_eq!(asked(&mut gate, &mut feed, none.clone(), s(8), 0), Some((RunWhy::Owed, Scope::All)));
}

#[test]
fn freed_places_an_unknown_change_and_too_many_paths_ask_for_everything() {
    let none = TickWork::default();
    let mut gate = PassGate::default();
    let mut feed = told([]);
    asked(&mut gate, &mut feed, none.clone(), s(0), 0);
    let freed = TickWork {
        places_freed: Freed::Unknown,
        ..none.clone()
    };
    assert_eq!(asked(&mut gate, &mut feed, freed.clone(), s(1), 0), Some((RunWhy::TickWork, Scope::All)));

    // During a second look.
    let mut gate = PassGate::default();
    let mut feed = told([Changes::Nothing, Changes::Paths(paths(&["x"])), Changes::Unknown]);
    asked(&mut gate, &mut feed, none.clone(), s(0), 0);
    asked(&mut gate, &mut feed, none.clone(), s(1), 0);
    assert_eq!(asked(&mut gate, &mut feed, none.clone(), s(2), 0), Some((RunWhy::FeedUnknown, Scope::All)));

    let many = (0..=PATHS_CAP).map(|n| PathBuf::from(n.to_string())).collect();
    let mut gate = PassGate::default();
    let mut feed = told([Changes::Nothing, Changes::Paths(many)]);
    asked(&mut gate, &mut feed, none.clone(), s(0), 0);
    assert_eq!(asked(&mut gate, &mut feed, none.clone(), s(1), 0), Some((RunWhy::FeedNamed, Scope::All)));
}

#[test]
fn places_the_mover_left_and_filled_are_looked_at_alone() {
    let none = TickWork::default();
    let moved = |names: &[&str]| TickWork {
        places_freed: Freed::at(paths(names)),
        ..none.clone()
    };
    assert_eq!(Freed::at(paths(&[])), Freed::Nothing);
    let mut gate = PassGate::default();
    let mut feed = told([Changes::Nothing, Changes::Paths(paths(&["x"]))]);
    // The first look of a run is over everything, whatever was moved.
    assert_eq!(asked(&mut gate, &mut feed, moved(&["a"]), s(0), 0), Some((RunWhy::Owed, Scope::All)));
    // With what the feed named.
    assert_eq!(
        asked(&mut gate, &mut feed, moved(&["d/new", "d/old"]), s(1), 0),
        Some((RunWhy::TickWork, Scope::Around(paths(&["d/new", "d/old", "x"]))))
    );
    // And with what the tick before looked at.
    assert_eq!(
        asked(&mut gate, &mut feed, moved(&["e"]), s(2), 0),
        Some((RunWhy::Owed, Scope::Around(paths(&["d/new", "d/old", "e", "x"]))))
    );
    assert_eq!(asked(&mut gate, &mut feed, none.clone(), s(3), 0), None);

    // More than one set holds.
    let many = TickWork {
        places_freed: Freed::at((0..=PATHS_CAP).map(|n| PathBuf::from(n.to_string()))),
        ..none.clone()
    };
    assert_eq!(asked(&mut gate, &mut feed, many, s(4), 0), Some((RunWhy::TickWork, Scope::All)));
}

#[test]
fn places_not_known_ask_for_everything_during_a_second_look_too() {
    let mut gate = PassGate::default();
    let mut feed = told([Changes::Nothing, Changes::Paths(paths(&["x"]))]);
    let unknown = TickWork {
        places_freed: Freed::Unknown,
        ..Default::default()
    };
    asked(&mut gate, &mut feed, TickWork::default(), s(0), 0);
    asked(&mut gate, &mut feed, TickWork::default(), s(1), 0);
    assert_eq!(asked(&mut gate, &mut feed, unknown, s(2), 0), Some((RunWhy::TickWork, Scope::All)));
}
