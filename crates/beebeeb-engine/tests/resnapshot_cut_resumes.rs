//! mac-257: a re-snapshot cut by a quit is not marked done. Stage a cut after 2 of the account's 7 rows: the engine
//! stops with the request still pending; a new engine on the same state runs the re-snapshot to the end and clears
//! it; a third start runs none. Sync correctness after a cut is data, hence the test.

mod common;

#[cfg(not(target_os = "macos"))]
#[test]
fn a_cut_resnapshot_runs_again_on_the_next_start_and_then_never() {
    use beebeeb_engine::resnapshot_stage::{finished_count, stage_for_test};
    use beebeeb_engine::state_db::StateDb;
    use std::time::{Duration, Instant};

    let s = common::setup();
    s.sign_in();
    s.unlock();
    let folder = s.home.join("Beebeeb Test");
    let pending = || {
        StateDb::open(s.state_db())
            .unwrap()
            .peek_resnapshot_request()
            .unwrap()
            .is_some()
    };

    // The first start lists the account (a first listing, no request).
    s.engine.start_sync(folder.clone()).unwrap();
    assert_eq!(common::wait_for_rows(&s.state_db(), 7), 7);
    s.engine.stop();
    assert!(!pending(), "nothing asked yet");

    // Launch 1: staged, cut after 2 rows, then the quit.
    stage_for_test(2);
    s.engine.start_sync(folder.clone()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !pending() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    // Let the cut happen (the request is asked at the tick, the cut follows in it).
    std::thread::sleep(Duration::from_secs(3));
    s.engine.stop();
    assert!(pending(), "a cut re-snapshot leaves its request pending");
    assert_eq!(finished_count(), 0, "the cut one is not done");

    // Launch 2: no stage; the pending request runs to the end.
    stage_for_test(0);
    s.engine.start_sync(folder.clone()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while finished_count() == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    s.engine.stop();
    assert_eq!(finished_count(), 1, "the next start ran the re-snapshot");
    assert!(!pending(), "a finished re-snapshot clears the request");

    // Launch 3: none.
    stage_for_test(0);
    s.engine.start_sync(folder).unwrap();
    std::thread::sleep(Duration::from_secs(3));
    s.engine.stop();
    assert_eq!(finished_count(), 1, "a third start runs no re-snapshot");
    assert!(!pending());
}

#[cfg(target_os = "macos")]
#[test]
fn the_test_build_is_refused_on_macos() {
    common::assert_the_test_build_is_refused();
}
