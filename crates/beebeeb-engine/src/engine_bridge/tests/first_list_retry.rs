//! Fix-all 2, row 04-first-sync (a Mac): the account's first file list that did not come is asked for again within
//! seconds, not minutes. What a person saw: every `GET /sync/snapshot` answered 500, the window said the files could not
//! be loaded, and after the server was well again the tries came 90, 150, 270 and 510 s apart (dm-110's 60 s back-off,
//! doubling, on a 30 s tick): the files came 17 minutes after sign-in.
//!
//! Through the engine's own client and bridge, against the engine's fake API (`test_api`) answering as that server
//! did. The wait is kept in the state database as unix seconds; a test moves it ([`StateDb::expire_snapshot_hold_for_test`])
//! instead of waiting for it.
#![cfg(target_os = "macos")]

use super::*;
use crate::test_api::{FakeApi, Handler, Reply};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

const KEY: [u8; 32] = [57u8; 32];
const SNAPSHOT: &str = "GET /api/v1/sync/snapshot";

/// A server whose list answers `status` (with `retry_after`, when given) for the first `failures` requests and then
/// an empty list. Nothing else is asked of it by a first list; any other route answers 404.
fn server(failures: u32, status: u16, retry_after: Option<u64>) -> FakeApi {
    let left = Arc::new(AtomicU32::new(failures));
    let handler: Handler = Arc::new(move |request| {
        if request.route() != SNAPSHOT {
            return Reply::error(404, "not_found");
        }
        let failing = left
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if !failing {
            return Reply::ok(serde_json::json!({ "seq_id": 1, "nodes": [] }));
        }
        let refusal = Reply::error(status, "boom");
        match retry_after {
            Some(seconds) => refusal.retry_after(seconds),
            None => refusal,
        }
    });
    FakeApi::start(handler)
}

fn lists_asked(fake: &FakeApi) -> usize {
    fake.routes().iter().filter(|route| route.as_str() == SNAPSHOT).count()
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// The seconds a failure just made the next try wait: `(least, most)` it can have been, given the clock before and
/// after the tick that failed (the wait is counted from a second inside that tick).
async fn failed_tick(bridge: &EngineBridge, root: &Path) -> (i64, i64) {
    let before = now();
    let tick = sync_tick_outcome(bridge, root).await;
    let after = now();
    assert!(tick.is_err(), "the server did not give the list: the tick fails");
    let until = bridge.db().snapshot_backoff_until().unwrap();
    (until - after, until - before)
}

/// The ladder: 2, 5, 10, 20, 40, then 60 s for as long as it fails, each with at most a quarter more (the jitter the
/// 429 pause has). A tick inside a wait asks nothing and says it checked nothing.
#[tokio::test]
async fn a_failed_first_list_is_asked_for_again_on_the_fast_ladder() {
    let dir = tempfile::tempdir().unwrap();
    let fake = server(u32::MAX, 500, None);
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), fake.base.clone(), KEY);
    assert_eq!(
        bridge.db().get_sync_cursor().unwrap(),
        None,
        "no list yet: the first list"
    );

    let ladder = [(2, 3), (5, 7), (10, 13), (20, 25), (40, 50), (60, 75), (60, 75)];
    for (round, (step, most)) in ladder.into_iter().enumerate() {
        let (least_wait, most_wait) = failed_tick(&bridge, dir.path()).await;
        assert!(
            most_wait >= step && least_wait <= most,
            "failure {}: the next try waits {step}..={most} s, the clock says {least_wait}..={most_wait}",
            round + 1
        );

        let asked = lists_asked(&fake);
        let held = sync_tick_outcome(&bridge, dir.path()).await.unwrap();
        assert!(!held.reached_server, "a tick inside the wait checked nothing");
        assert_eq!(lists_asked(&fake), asked, "and asked the server nothing");

        bridge.db().expire_snapshot_hold_for_test().unwrap();
    }
}

/// A good list ends the ladder: no wait stays, and a list that never came before has its cursor.
#[tokio::test]
async fn a_good_first_list_ends_the_wait() {
    let dir = tempfile::tempdir().unwrap();
    let fake = server(2, 500, None);
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), fake.base.clone(), KEY);
    for _ in 0..2 {
        failed_tick(&bridge, dir.path()).await;
        bridge.db().expire_snapshot_hold_for_test().unwrap();
    }
    let tick = sync_tick_outcome(&bridge, dir.path()).await.unwrap();
    assert!(tick.reached_server, "the third try gets the list");
    assert_eq!(
        bridge.db().snapshot_backoff_until().unwrap(),
        0,
        "nothing is waited for any more"
    );
    assert_eq!(bridge.db().get_sync_cursor().unwrap(), Some(1));
    assert_eq!(lists_asked(&fake), 3);
}

/// What the server asks is kept: a 429 that says "come back in two minutes" is not asked again in two seconds.
#[tokio::test]
async fn a_retry_after_is_kept_by_the_ladder() {
    let dir = tempfile::tempdir().unwrap();
    let fake = server(u32::MAX, 429, Some(120));
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), fake.base.clone(), KEY);
    let (least_wait, _) = failed_tick(&bridge, dir.path()).await;
    assert!(
        least_wait >= 90,
        "the wait is the server's 120 s, not the first rung: {least_wait}"
    );
}

/// A failure that is not the line's or the server's (here a list that arrived and is not the list's shape) keeps the
/// slow back-off of dm-110: asking again in seconds would fetch the same body again and again for nothing.
#[tokio::test]
async fn a_failure_that_waiting_a_little_does_not_cure_keeps_the_slow_wait() {
    let dir = tempfile::tempdir().unwrap();
    let handler: Handler = Arc::new(|_| Reply::ok(serde_json::json!({ "not": "a list" })));
    let fake = FakeApi::start(handler);
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), fake.base.clone(), KEY);
    let (least_wait, _) = failed_tick(&bridge, dir.path()).await;
    assert!(least_wait > 30, "the first rung of the slow wait is 60 s: {least_wait}");
}

/// Ways the answer of a list can break off, as what a server writes before it closes the connection. What production
/// did on 2026-12-14 (its compression layer polled a streamed body past its end, and the panic dropped the connection) is
/// the third: every byte of the list, never the end of the body. The client has no status to report then, only a body that
/// was cut ("error decoding response body"), and what it names as the reason depends on the proxy in between.
const BROKEN_ANSWERS: [(&str, &str); 5] = [
    (
        "a length that is more than comes",
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 4096\r\nconnection: close\r\n\r\n{\"seq_id\":1,\"nodes\":[",
    ),
    (
        "a chunk cut in the middle",
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n40\r\n{\"seq_id\":1,\"nodes\":[",
    ),
    (
        "every byte of the list and never the end of the body",
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n17\r\n{\"seq_id\":1,\"nodes\":[]}\r\n",
    ),
    (
        "a chunk that is not the length it says",
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n14\r\n{\"seq_id\":1,\"nodes\":[]}\r\n",
    ),
    (
        "the head and nothing of the body",
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
    ),
];

/// A server that writes `answer` to every request and closes the connection; the flag stops it. The count is the
/// requests it answered.
fn breaking_server(answer: &'static str) -> (String, Arc<std::sync::atomic::AtomicBool>, Arc<AtomicU32>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hits = Arc::new(AtomicU32::new(0));
    let (stopped, counted) = (stop.clone(), hits.clone());
    std::thread::spawn(move || {
        while !stopped.load(Ordering::SeqCst) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let mut head = [0u8; 4096];
            let _ = stream.read(&mut head);
            counted.fetch_add(1, Ordering::SeqCst);
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    (base, stop, hits)
}

/// An answer that never comes whole is the line's or the server's failure, not a list that is the wrong shape: waiting
/// cures it, so it takes the fast ladder, whichever way it broke off. (Without this, the failure that started this row,
/// a server that dropped the connection under every list, would have waited 60 s for its first retry.)
#[tokio::test]
async fn a_list_whose_answer_breaks_off_is_asked_for_again_on_the_fast_ladder() {
    for (what, answer) in BROKEN_ANSWERS {
        let dir = tempfile::tempdir().unwrap();
        let (base, stop, hits) = breaking_server(answer);
        let bridge = test_bridge_with_api(&dir.path().join("state.db"), base, KEY);
        let (least_wait, most_wait) = failed_tick(&bridge, dir.path()).await;
        assert!(
            most_wait >= 2 && least_wait <= 3,
            "{what}: the first rung, {least_wait}..={most_wait}"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            3,
            "{what}: the client read the body again twice before it gave up"
        );

        bridge.db().expire_snapshot_hold_for_test().unwrap();
        let (least_wait, most_wait) = failed_tick(&bridge, dir.path()).await;
        assert!(
            most_wait >= 5 && least_wait <= 7,
            "{what}: the second rung, {least_wait}..={most_wait}"
        );
        stop.store(true, Ordering::SeqCst);
    }
}

/// Try again inside a wait: the wait is lifted before the pull, so the tick asks the server at once (one press, one
/// request), where a tick that nobody asked is held and asks nothing. The press is the board's, the lifting the loop's
/// first act at the tick (`first_list_retry::on_tick_wake`), the request the bridge's.
#[tokio::test]
async fn a_try_again_inside_the_wait_asks_the_server_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let fake = server(1, 500, None);
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), fake.base.clone(), KEY);
    failed_tick(&bridge, dir.path()).await;
    let asked = lists_asked(&fake);
    assert_eq!(asked, 1);

    let held = sync_tick_outcome(&bridge, dir.path()).await.unwrap();
    assert!(!held.reached_server, "nobody asked: the tick is held by the wait");
    assert_eq!(lists_asked(&fake), asked, "and made no request");

    let board = crate::transfer_progress::TransferBoard::new();
    board.ask_retry_now();
    crate::first_list_retry::on_tick_wake(&board, bridge.db(), true);
    let tick = sync_tick_outcome(&bridge, dir.path()).await.unwrap();
    assert_eq!(lists_asked(&fake), asked + 1, "one press, one request");
    assert!(tick.reached_server, "and the server, well again, gave the list");
    assert_eq!(bridge.db().get_sync_cursor().unwrap(), Some(1));
}

/// A Try again the server still answers with 500 is one request and a new first rung: the ladder starts over, so
/// the person's press does not leave the app waiting longer than it did before it.
#[tokio::test]
async fn a_try_again_that_fails_again_starts_the_ladder_over() {
    let dir = tempfile::tempdir().unwrap();
    let fake = server(u32::MAX, 500, None);
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), fake.base.clone(), KEY);
    for _ in 0..3 {
        failed_tick(&bridge, dir.path()).await;
        bridge.db().expire_snapshot_hold_for_test().unwrap();
    }
    let (least_wait, _) = failed_tick(&bridge, dir.path()).await;
    assert!(least_wait > 3, "the fourth failure waits 20 s: {least_wait}");
    let asked = lists_asked(&fake);

    let board = crate::transfer_progress::TransferBoard::new();
    board.ask_retry_now();
    crate::first_list_retry::on_tick_wake(&board, bridge.db(), true);
    let (least_wait, most_wait) = failed_tick(&bridge, dir.path()).await;
    assert_eq!(lists_asked(&fake), asked + 1, "one press, one request");
    assert!(
        most_wait >= 2 && least_wait <= 3,
        "the first rung again: {least_wait}..={most_wait}"
    );
}

/// A new run starts with no wait from the last: a list that failed with a long wait asks again at the next start.
#[tokio::test]
async fn a_new_run_asks_for_the_list_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let fake = server(1, 500, None);
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), fake.base.clone(), KEY);
    failed_tick(&bridge, dir.path()).await;
    crate::first_list_retry::fresh_start(bridge.db(), true, now());
    let tick = sync_tick_outcome(&bridge, dir.path()).await.unwrap();
    assert!(tick.reached_server, "the new run did not wait for the last run's wait");
    assert_eq!(lists_asked(&fake), 2);
}
