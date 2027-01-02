//! The live line: when a word of the server becomes a look, and how long a failed line waits. On tokio's paused clock.

use super::super::live::{LiveLink, back_off};
use std::time::Duration;
use tokio::time::{Instant, timeout};

#[tokio::test(start_paused = true)]
async fn a_look_waits_for_the_word_and_a_moment_after_it() {
    let live = LiveLink::default();
    let start = Instant::now();
    assert!(
        timeout(Duration::from_secs(60), live.look_due(start)).await.is_err(),
        "nothing was said"
    );
    live.say();
    let said_at = Instant::now();
    live.look_due(start).await;
    let waited = said_at.elapsed();
    assert!(waited >= Duration::from_millis(300), "{waited:?}");
    assert!(waited < Duration::from_millis(400), "{waited:?}");
    assert!(
        timeout(Duration::from_secs(60), live.look_due(start)).await.is_err(),
        "one word is one look"
    );
}

#[tokio::test(start_paused = true)]
async fn a_look_never_comes_before_its_time() {
    let live = LiveLink::default();
    let start = Instant::now();
    live.say();
    live.look_due(start + Duration::from_secs(2)).await;
    assert!(start.elapsed() >= Duration::from_secs(2));
}

#[tokio::test(start_paused = true)]
async fn a_look_that_is_dropped_leaves_the_word_for_the_next() {
    let live = LiveLink::default();
    let start = Instant::now();
    live.say();
    assert!(
        timeout(Duration::from_millis(100), live.look_due(start)).await.is_err(),
        "dropped before its end"
    );
    assert!(
        timeout(Duration::from_secs(1), live.look_due(start)).await.is_ok(),
        "the word stayed"
    );
}

#[tokio::test(start_paused = true)]
async fn a_look_that_began_answers_what_was_said_before_it() {
    let live = LiveLink::default();
    live.say();
    live.looked();
    assert!(timeout(Duration::from_secs(60), live.look_due(Instant::now())).await.is_err());
}

#[test]
fn a_failed_line_waits_longer_each_time_up_to_a_cap() {
    assert_eq!(back_off(1, 500), Duration::from_secs(2));
    assert_eq!(back_off(20, 0), Duration::from_secs(150));
    assert_eq!(back_off(20, 1000), Duration::from_secs(450));
}
