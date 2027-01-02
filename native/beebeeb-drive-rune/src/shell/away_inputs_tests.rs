//! The follow-up of fx-wake-inputs (review of #464, P3-1), on the away lock's live window (`super`): what comes from
//! outside the window between a wake and the main window's first poll after it. An ask to show a place waits for the
//! cover (`host::under_the_wake_cover` covers the gap first), and the away lock tells the media keys of the cover
//! ([`WakeCover`]): at once at a resume, before any poll after a wake Windows did not announce, and when it is gone.
//! Every name is invented.

use super::*;
use crate::shell::app::{Intent, Outcome, Route, Screen, Section};

/// The window shows `section`.
fn shows(live: &Live, section: Section) -> bool {
    matches!(live.rt.state.shell.app.screen(), Screen::Drive(route) if route.section == section)
}

/// An ask to show a place (`host::request`: a `beebeeb://` link, the b's Settings…, the flyout) that comes after a wake
/// Windows did not announce, before the main window's first poll, waits: the gap that poll will find is covered first.
/// The poll finds the gap and says it; its answer (five minutes and twenty, of thirty) lifts the cover, and the ask
/// goes on.
/// Mutant (unkilled on fx-wake-inputs): in `host::under_the_wake_cover`, drop `s.shell.away.cover_a_gap_not_yet_found()`
/// -> red at "nothing is navigated before the first poll" (the ask is carried out: `Some(Changed)`).
#[test]
fn wake_hold_an_ask_before_the_first_poll_after_a_wake_waits() {
    let mut live = live();
    until_drawn(&mut live, FILE_NAME);
    thirty_minutes(&live);
    idle_for(&mut live, Duration::from_secs(5 * 60));
    looked(&mut live);
    assert!(!shows(&live, Section::Photos));
    slept(&mut live, Duration::from_secs(20 * 60));
    // No frame between the wake and the ask: the poll has not found the gap.
    let mut outcome = None;
    live.rt.update(|s, _| {
        outcome = Some(host::request(s, Intent::Go(Route::section(Section::Photos))));
    });
    assert_eq!(
        outcome,
        Some(Outcome::Deferred),
        "nothing is navigated before the first poll"
    );
    assert!(
        !shows(&live, Section::Photos),
        "nothing is navigated before the first poll"
    );
    assert!(registry::covered(&live.rt.state), "the ask covers the gap");
    until(&mut live, "the ask never went on", |live| shows(live, Section::Photos));
    assert!(!live.rt.state.shell.away.covers(), "it went on once the cover was gone");
    assert_eq!(
        live.engine.lock_state(),
        LockState::Open,
        "twenty-five minutes of thirty"
    );
}

/// The away lock tells the media keys' [`WakeCover`] of its cover. A resume covers at once, before any poll, and the
/// wake's answer lifts it. After a wake Windows did not announce, the gap the poll has not found yet holds the keys
/// before any poll runs, and the gap's answer lets them go. The shell's away lock tells the process's one, which the
/// shell's controls ask (`media::os_controls`' test checks that half).
/// Mutants: in `AwayLock::event`, drop `self.tell()` -> red at "the resume holds the keys at once"; in `AwayLock::poll`,
/// drop `self.tell()` -> red at "the answer lets the keys go"; in `WakeCover::covers_now`, drop the
/// `gap_not_yet_found` term -> red at "a gap the poll has not found yet holds the keys"; `AwayLock::default` telling
/// `WakeCover::default()` -> red at "the shell's away lock tells the shell's cover".
#[test]
fn wake_hold_the_away_lock_tells_the_media_keys() {
    assert!(
        AwayLock::default().tells.same_as(&WakeCover::shell()),
        "the shell's away lock tells the shell's cover"
    );
    let mut live = live();
    // A cover of its own: every test's away lock tells the process's one.
    let cover = WakeCover::default();
    away(&mut live.rt).tells = cover.clone();
    until_drawn(&mut live, FILE_NAME);
    thirty_minutes(&live);
    idle_for(&mut live, Duration::from_secs(5 * 60));
    looked(&mut live);
    assert!(!cover.covers_now(), "open, no wake: the keys act");

    // A wake Windows announced: the tray's resume, before any poll.
    live.rt.update(|s, tx| {
        host::on_tray(
            s,
            TrayEvent::Resumed {
                away: Duration::from_secs(3 * 60),
            },
            tx,
        )
    });
    assert!(cover.covers_now(), "the resume holds the keys at once");
    until(&mut live, "the resume's cover was never lifted", |live| {
        !live.rt.state.shell.away.covers()
    });
    assert!(!cover.covers_now(), "the answer lets the keys go");

    // A wake Windows did not announce: no resume, no poll yet. The clock moved on since the last poll told the cover.
    let gap = Duration::from_secs(20 * 60);
    slept(&mut live, gap);
    cover.lock().seen.as_mut().expect("the last poll told it").wall -= gap;
    assert!(cover.covers_now(), "a gap the poll has not found yet holds the keys");
    until(&mut live, "the gap's cover was never lifted", |live| {
        !live.rt.state.shell.away.covers()
    });
    assert!(!cover.covers_now(), "the gap's answer lets the keys go");
    assert_eq!(live.engine.lock_state(), LockState::Open);
}

/// What is typed is kept before the look that may lock, and before no other. With a delay of thirty minutes and an
/// answer at five minutes that said "again in twenty-five", that is a look near the thirty minutes: not one before, not
/// one that is not due, none while one is out, and none where nothing locks.
#[test]
fn the_look_that_may_lock_is_known_before_it_is_asked() {
    let mut live = live();
    thirty_minutes(&live);
    idle_for(&mut live, Duration::from_secs(5 * 60));
    looked(&mut live);
    let (early, near) = (
        Some(Duration::from_secs(10 * 60)),
        Some(Duration::from_millis((29 * 60 + 59) * 1_000 + 500)),
    );
    let lock = away(&mut live.rt);
    assert_eq!(lock.locks_at, Some(Duration::from_secs(30 * 60)));
    assert!(!lock.may_lock_at_this_look(true, near), "the next look is not due");
    lock.due = None;
    assert!(!lock.may_lock_at_this_look(true, early), "ten minutes of thirty");
    assert!(lock.may_lock_at_this_look(true, near), "the look near thirty minutes");
    assert!(!lock.may_lock_at_this_look(false, near), "closed: nothing is asked");
    lock.looking = true;
    assert!(!lock.may_lock_at_this_look(true, near), "a look is out");
    lock.looking = false;

    // Time away that is held does not wait for the due look.
    lock.due = Some(Instant::now() + LOOK_AT_MOST_EVERY);
    lock.away = Some(Duration::from_secs(20 * 60));
    assert!(lock.may_lock_at_this_look(true, early), "a gap is held");
    lock.away = None;

    // No answer named the time: the shortest one the engine has counts.
    assert_eq!(SHORTEST_LOCK, LockAfter::SHORTEST_AWAY);
    let pressed = Some(Duration::from_secs(1));
    let locks_at = lock.locks_at.take();
    lock.due = None;
    assert!(lock.may_lock_at_this_look(true, early), "ten minutes, and no time is known");
    assert!(!lock.may_lock_at_this_look(true, pressed), "one second, and no time is known");
    // A cover that failed closed asks as the longest time away, and one no look speaks for yet does not wait.
    lock.cover = Cover::Failed;
    assert!(lock.may_lock_at_this_look(true, pressed), "the cover failed closed");
    lock.cover = Cover::Held;
    lock.due = Some(Instant::now() + LOOK_AT_MOST_EVERY);
    assert!(lock.may_lock_at_this_look(true, pressed), "the cover is held");
    lock.cover = Cover::Off;
    lock.locks_at = locks_at;

    // App lock off: the engine says no time, and nothing locks.
    live.engine
        .set_app_lock_for(live.engine.session_turn(), false, Some(AppLockProof::PlatformVerified))
        .unwrap();
    idle_for(&mut live, Duration::from_secs(5 * 60));
    looked(&mut live);
    let lock = away(&mut live.rt);
    lock.due = None;
    assert_eq!(lock.locks_at, None);
    assert!(!lock.may_lock_at_this_look(true, near), "app lock is off");
}

/// A gap no poll has found yet counts too: the poll that finds it may ask the look that locks.
#[test]
fn a_gap_not_yet_found_may_lock_at_the_next_look() {
    let mut live = live();
    thirty_minutes(&live);
    idle_for(&mut live, Duration::from_secs(5 * 60));
    looked(&mut live);
    let pressed = Some(Duration::from_secs(1));
    assert!(!away(&mut live.rt).may_lock_at_this_look(true, pressed));
    slept(&mut live, Duration::from_secs(20 * 60));
    assert!(away(&mut live.rt).may_lock_at_this_look(true, pressed));
}

/// A look was out when the PC went to sleep, and its answer waits at the first turn after the wake: it is taken in
/// before the next look is judged, so the look that says the gap is known as one that may lock. It counts once.
#[test]
fn an_answer_that_waits_is_taken_in_before_the_look_is_judged() {
    let mut live = live();
    thirty_minutes(&live);
    let minutes = |count: u64| Duration::from_secs(count * 60);
    idle_for(&mut live, minutes(5));
    looked(&mut live);
    slept(&mut live, minutes(20));
    let pressed = Some(Duration::from_secs(1));
    let lock = away(&mut live.rt);
    let answered = lock.answered;
    lock.looking = true;
    lock.asked_idle = Some(minutes(5));
    lock.tx
        .send(Looked {
            idle: true,
            number: lock.looks,
            answer: Some(AwayAnswer {
                locked: false,
                check_again_in: Some(minutes(25)),
            }),
        })
        .expect("the away lock holds the other end");
    assert!(!lock.may_lock_at_this_look(true, pressed), "a look is out");
    lock.take_answers();
    assert!(lock.may_lock_at_this_look(true, pressed), "its answer is in, and the gap is not said yet");
    assert!(!lock.looking);
    assert_eq!(lock.answered, answered + 1);
    // The gap's own look is the only other answer.
    answers(&mut live, answered + 2);
    assert_eq!(away(&mut live.rt).answered, answered + 2, "the answer that waited counts once");
}
