//! Fix-all 2, row 04-first-sync: the first file list that failed, how soon it is asked for again, and what Try again does.
//! The ladder, the state database's keeping of it, the failures that take it, the lines it says, and the loop's wake.
//! (The ladder through the engine's bridge against the fake API: `engine_bridge::tests::first_list_retry`.)

use super::*;
use crate::api_client::DesktopApiError;

fn open_db() -> (tempfile::TempDir, StateDb) {
    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    (dir, db)
}

/// The server's answer outside 2xx, as the client reports it.
fn http(status: u16, retry_after: Option<u64>) -> anyhow::Error {
    anyhow::Error::new(DesktopApiError::HttpStatus {
        status: reqwest::StatusCode::from_u16(status).unwrap(),
        snippet: "invented".into(),
        retry_after_secs: retry_after,
    })
}

/// 2, 5, 10, 20, 40, then 60 s for as long as it fails; a wait the slow back-off kept answers with the ceiling.
#[test]
fn the_ladder_is_2_5_10_20_40_and_then_60_seconds() {
    let mut previous = 0;
    let mut steps = Vec::new();
    for _ in 0..8 {
        previous = next_step(previous);
        steps.push(previous);
    }
    assert_eq!(steps, [2, 5, 10, 20, 40, 60, 60, 60]);
    for kept in [60, 120, 480, 1800] {
        assert_eq!(next_step(kept), 60, "{kept} s was the slow back-off's: the ceiling");
    }
    assert_eq!(next_step(-3), 2, "garbage starts the ladder over");
}

/// A wait is its rung and at most a quarter more, rounded up to a second, and never shorter than the server's ask.
#[test]
fn a_wait_has_at_most_a_quarter_more_and_never_less_than_the_server_asks() {
    assert_eq!(wait_secs(2, None, 0), 2);
    assert_eq!(wait_secs(2, None, 1000), 3, "2.5 s is waited as 3");
    assert_eq!(wait_secs(40, None, 500), 45);
    assert_eq!(wait_secs(60, None, 1000), 75);
    assert_eq!(wait_secs(60, None, 5000), 75, "a jitter past its range is cut to it");
    for step in LADDER_SECS {
        for permille in [0, 1, 250, 777, 1000] {
            let wait = wait_secs(step, None, permille);
            assert!(
                wait >= step && wait <= step + step / 4 + 1,
                "{step} s with {permille}: {wait}"
            );
        }
    }
    assert_eq!(wait_secs(2, Some(120), 0), 120, "the server's ask above the rung");
    assert_eq!(wait_secs(60, Some(30), 0), 60, "the rung above the server's ask");
}

/// The state database keeps the rung a failure reached; a good snapshot or a Try again starts the ladder over.
#[test]
fn the_state_database_keeps_the_rung_and_a_good_snapshot_or_a_try_again_starts_it_over() {
    let (_dir, db) = open_db();
    let mut waits = Vec::new();
    for round in 0..8 {
        let now = 10_000 + round;
        let wait = db.note_first_list_failed(now, None, 0).unwrap();
        assert_eq!(
            db.snapshot_backoff_until().unwrap(),
            now + wait,
            "the wait is counted from the failure"
        );
        waits.push(wait);
    }
    assert_eq!(waits, [2, 5, 10, 20, 40, 60, 60, 60]);

    db.note_snapshot_ok(20_000).unwrap();
    assert_eq!(db.snapshot_backoff_until().unwrap(), 0, "a good list clears the wait");
    assert_eq!(
        db.note_first_list_failed(30_000, None, 0).unwrap(),
        2,
        "and the ladder starts over"
    );

    db.reset_snapshot_backoff().unwrap();
    assert_eq!(db.snapshot_backoff_until().unwrap(), 0, "a Try again clears the wait");
    assert_eq!(
        db.note_first_list_failed(40_000, None, 0).unwrap(),
        2,
        "and the ladder starts over"
    );
    assert!(
        !db.base_pending_snapshot_due(20_100).unwrap(),
        "the time of the last good snapshot (20,000) is kept: it spaces the base-pending uploads' requests"
    );
}

/// The server's Retry-After is the floor of the wait, and the slow back-off never doubles from a rung of the ladder.
#[test]
fn a_retry_after_is_the_floor_and_the_slow_back_off_never_doubles_from_a_rung() {
    let (_dir, db) = open_db();
    assert_eq!(db.note_first_list_failed(5_000, Some(120), 0).unwrap(), 120);
    assert_eq!(db.snapshot_backoff_until().unwrap(), 5_120);
    assert_eq!(
        db.note_first_list_failed(6_000, None, 0).unwrap(),
        5,
        "the rung was 2, not 120: the ask was the floor of that one wait"
    );

    let (_dir, db) = open_db();
    db.note_first_list_failed(1, None, 0).unwrap();
    assert_eq!(
        db.note_snapshot_failed(2, None).unwrap(),
        60,
        "dm-110's first step, not 4 s"
    );
    assert_eq!(db.note_snapshot_failed(3, None).unwrap(), 120);
}

/// The line's and the server's failures take the ladder; any other failure keeps the slow back-off. Each says its wait,
/// in seconds, and nothing else.
#[test]
fn a_failure_waiting_cures_takes_the_ladder_and_any_other_keeps_the_slow_back_off() {
    let waits = |error: anyhow::Error| {
        let (_dir, db) = open_db();
        lines_for_test(true);
        let wait = failed(&db, &error, 1_000).unwrap();
        assert_eq!(db.snapshot_backoff_until().unwrap(), 1_000 + wait);
        assert_eq!(lines_for_test(true), [wait_line(wait)], "one line, the seconds");
        wait
    };
    for (name, error) in [
        ("a 500", http(500, None)),
        ("a 502", http(502, None)),
        ("a 504", http(504, None)),
        (
            "a refused connection",
            anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::ConnectionRefused)),
        ),
        (
            "a timed out one",
            anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::TimedOut)),
        ),
        (
            "a dropped one",
            anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::ConnectionReset)),
        ),
    ] {
        let wait = waits(error);
        assert!((2..=3).contains(&wait), "{name}: the first rung, {wait}");
    }
    // A 429 or 503 that says for how long is waited for that long; without a header the 503 asks the minute of dm-110.
    assert_eq!(waits(http(429, Some(300))), 300);
    assert_eq!(waits(http(503, None)), 60);
    // A refused session, a list that is not the list's shape, a local error: the slow back-off.
    for (name, error) in [
        ("a 401", http(401, None)),
        ("a 404", http(404, None)),
        (
            "a body that is not the list",
            anyhow::anyhow!("the answer of /api/v1/sync/snapshot is not the shape this app reads"),
        ),
        (
            "a local error",
            anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
        ),
    ] {
        assert_eq!(waits(error), 60, "{name}: the first step of dm-110");
    }
}

/// Try again: answered once, the first list's wait lifted, said in the one line. With a list already here the wait of a
/// re-snapshot (dm-110) stays: it is not what the person sees.
#[test]
fn a_try_again_lifts_the_wait_of_a_first_list_once_and_says_so() {
    let (_dir, db) = open_db();
    let board = TransferBoard::new();
    db.note_first_list_failed(1_000, None, 0).unwrap();

    lines_for_test(true);
    on_tick_wake(&board, &db, true);
    assert_eq!(
        db.snapshot_backoff_until().unwrap(),
        1_002,
        "nobody asked: nothing changes"
    );
    assert!(lines_for_test(false).is_empty());

    board.ask_retry_now();
    on_tick_wake(&board, &db, true);
    assert_eq!(db.snapshot_backoff_until().unwrap(), 0, "the wait is lifted");
    assert_eq!(lines_for_test(true), [ASKED_LINE]);
    assert!(!board.take_retry_asked(), "answered once");

    on_tick_wake(&board, &db, true);
    assert!(lines_for_test(false).is_empty(), "and not again");

    db.note_snapshot_failed(2_000, None).unwrap();
    board.ask_retry_now();
    on_tick_wake(&board, &db, false);
    assert_eq!(
        db.snapshot_backoff_until().unwrap(),
        2_060,
        "a list that is here keeps dm-110's wait"
    );
    assert_eq!(lines_for_test(true), [ASKED_LINE], "the ask is still said");
}

/// The line is the ask in words, no more.
#[test]
fn the_lines_say_seconds_and_the_ask_and_nothing_else() {
    assert_eq!(wait_line(2), "first list: next try in 2 s");
    assert_eq!(ASKED_LINE, "first list: retry now asked by the person");
}

/// A new run with no list starts with no wait; with a list nothing is touched.
#[test]
fn a_new_run_with_no_list_asks_at_once() {
    let (_dir, db) = open_db();
    db.note_first_list_failed(1_000, Some(300), 0).unwrap();
    lines_for_test(true);
    fresh_start(&db, false, 1_001);
    assert_eq!(
        db.snapshot_backoff_until().unwrap(),
        1_300,
        "a list is here: nothing is touched"
    );
    assert!(lines_for_test(false).is_empty());

    fresh_start(&db, true, 1_001);
    assert_eq!(db.snapshot_backoff_until().unwrap(), 0);
    assert_eq!(
        db.note_first_list_failed(2_000, None, 0).unwrap(),
        2,
        "the ladder starts over"
    );
    assert_eq!(lines_for_test(true), ["first list: a new start asks at once"]);

    // A wait that had run out is gone without a word.
    fresh_start(&db, true, 9_000);
    assert_eq!(db.snapshot_backoff_until().unwrap(), 0);
    assert!(lines_for_test(false).is_empty());
}

/// The loop wakes at the end of the wait that runs, and for no other: a wait that is over is no deadline (the loop
/// would wake at once, again and again, while the tick that follows is skipped).
#[tokio::test(start_paused = true)]
async fn the_loop_wakes_at_the_end_of_the_wait_that_runs_and_for_no_other() {
    let (_dir, db) = open_db();
    assert!(retry_at(&db, 1_000).is_none(), "nothing failed");
    db.note_first_list_failed(1_000, None, 0).unwrap();
    let remaining = |at: tokio::time::Instant| at - tokio::time::Instant::now();
    assert_eq!(remaining(retry_at(&db, 1_000).unwrap()), Duration::from_secs(2));
    assert_eq!(
        remaining(retry_at(&db, 1_001).unwrap()),
        Duration::from_secs(1),
        "counted from the second the loop is in: never earlier than the end"
    );
    assert!(retry_at(&db, 1_002).is_none(), "over");
    assert!(retry_at(&db, 5_000).is_none(), "long over");
    db.reset_snapshot_backoff().unwrap();
    assert!(retry_at(&db, 1_000).is_none(), "a Try again lifted it");
}
