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
    let ran = gate.step(feed, work, now, wall, || {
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
        },
        TickWork {
            applied_items: 0,
            finished_ops: 2,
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
    let ran = gate.step(&mut feed, TickWork::default(), t0, w0, || PassOutcome { left: 1 });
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

/// 2026-12-21, a 341,597-row account: 38 names Windows refuses kept both passes running in full on every tick, for
/// days. A pass that always leaves work slows down to the hourly backstop; a change still runs it at once.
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
            .step(&mut feed, TickWork::default(), t0 + at, w0 + at, || PassOutcome { left: 1 })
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
    };
    let why = gate.step(&mut feed, work, t0 + at, w0 + at, PassOutcome::default);
    assert_eq!(why.map(|(why, _)| why), Some(RunWhy::TickWork));
}

/// One row fails for good, so the wait has grown to an hour. A new file whose first two tries fail is tried again on
/// the next tick, not an hour later; the row that fails for good then goes back to its own growing wait.
#[test]
fn a_new_row_that_fails_starts_the_waits_again() {
    let (t0, w0) = (Instant::now(), SystemTime::now());
    let mut gate = PassGate::default();
    let mut feed = told([]);
    let mut tries_of_the_new_file = Vec::new();
    let mut later = Vec::new();
    // Four hours in, a new file arrives; four hours more.
    for i in 0..960u64 {
        let at = Duration::from_secs(30 * i);
        let work = TickWork {
            applied_items: usize::from(i == 480),
            finished_ops: 0,
        };
        let new_file_fails = i >= 480 && tries_of_the_new_file.len() < 2;
        let ran = gate.step(&mut feed, work, t0 + at, w0 + at, || PassOutcome {
            left: 1 + usize::from(new_file_fails),
        });
        if ran.is_some() && i >= 480 {
            if tries_of_the_new_file.len() < 3 {
                tries_of_the_new_file.push(i - 480);
            } else {
                later.push(i - 480);
            }
        }
    }
    assert_eq!(tries_of_the_new_file, [0, 1, 2], "the ticks the new file was tried at");
    assert!(later.len() < 20, "the row that fails for good is tried less and less again: {later:?}");
}

/// A number that goes up and down on every run (files another program holds for a moment) is not a reason to read the
/// whole drive on every tick for good.
#[test]
fn a_number_of_rows_that_never_settles_still_slows_down() {
    let (t0, w0) = (Instant::now(), SystemTime::now());
    let mut gate = PassGate::default();
    let mut feed = told([]);
    let mut runs = 0usize;
    for i in 0..480u64 {
        let at = Duration::from_secs(30 * i);
        let left = 1 + runs % 2;
        if gate.step(&mut feed, TickWork::default(), t0 + at, w0 + at, || PassOutcome { left }).is_some() {
            runs += 1;
        }
    }
    assert!(runs < 150, "{runs} runs in 480 ticks");
}

/// A second new file that fails soon after the first waits for the quarter of an hour to end, no longer, however many
/// changes ran the passes meanwhile.
#[test]
fn a_second_change_soon_after_the_first_starts_the_waits_again_within_a_quarter_of_an_hour() {
    let (t0, w0) = (Instant::now(), SystemTime::now());
    let mut gate = PassGate::default();
    let mut feed = told([]);
    let mut ran = Vec::new();
    for i in 0..60u64 {
        let at = Duration::from_secs(30 * i);
        let work = TickWork {
            applied_items: usize::from((5..20).contains(&i)),
            finished_ops: 0,
        };
        let left = if i < 10 { 1 } else { 2 };
        if gate.step(&mut feed, work, t0 + at, w0 + at, || PassOutcome { left }).is_some() && i > 20 {
            ran.push(i);
        }
    }
    assert_eq!(ran[..3], [30, 31, 32], "{ran:?}");
}
