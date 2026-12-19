//! mac-271, the other side of the page's read limit: a call that moves a lot by design is not cut at 20 s.
//!
//! In a file of its own: the engine of a test process is one (`common::setup_with_account` sets the process's state
//! folder), so this test cannot share a process with `revoked_session_to_sign_in.rs`.

mod common;

/// The page's 20 s read limit is for a page's read. A call that moves a lot by design keeps its own limits: the media
/// list of a large account (a bulk read, the API client's ceiling is 15 minutes) still arrives when Beebeeb takes
/// longer than 20 s to answer it. With the limit on every account call it answered "offline" at 20 s although the
/// server was answering.
#[cfg(not(target_os = "macos"))]
#[test]
fn the_media_list_of_a_large_account_is_not_cut_at_the_pages_read_limit() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;
    use std::time::{Duration, Instant};

    use beebeeb_engine::test_api::server::{Switches, fixture_handler};
    use beebeeb_engine::test_api::{Reply, Request};

    let s = common::setup_with_account(move |account, _, _| {
        let write: beebeeb_engine::test_api::server::LineWriter = Arc::new(|_: &str| {});
        let inner = fixture_handler(account, write, Arc::new(AtomicU64::new(0)), Switches::default());
        Arc::new(move |req: &Request| {
            if req.route() == "GET /api/v1/files/media" {
                // A large account's list: longer than the page's 20 s, well inside the bulk read's own limits.
                std::thread::sleep(Duration::from_secs(23));
                return Reply::ok(serde_json::json!({ "files": [] }));
            }
            inner(req)
        })
    });
    s.sign_in();
    s.unlock();
    let turn = s.engine.session_turn();
    let asked = Instant::now();
    let states = s.engine.preview_states_for(turn);
    let took = asked.elapsed();
    assert!(
        states.is_ok(),
        "the media list arrives although it took {took:?}: {:?}",
        states.as_ref().err()
    );
    assert!(took >= Duration::from_secs(22), "the server really took its time: {took:?}");
    assert!(!s.engine.account_session_refused());
}

#[cfg(target_os = "macos")]
#[test]
fn the_test_build_is_refused_on_macos() {
    common::assert_the_test_build_is_refused();
}
