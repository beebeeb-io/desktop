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

/// mac-265: the macOS branch of `sync_tick` (the counted request, the back-off hold, the phase lines) against the
/// fake server. The test build's engine is refused on macOS, so the tick is driven on a bridge directly.
#[cfg(target_os = "macos")]
#[test]
fn a_cut_resnapshot_runs_again_on_the_next_start_and_then_never_on_macos() {
    use beebeeb_engine::api_client::ApiClient;
    use beebeeb_engine::engine_bridge::{EngineBridge, sync_tick};
    use beebeeb_engine::identity::TEST;
    use beebeeb_engine::resnapshot_stage::{finished_count, lines_for_test, reset_spacing_for_test, stage_for_test};
    use beebeeb_engine::state_db::StateDb;
    use beebeeb_engine::test_api::FakeApi;
    use beebeeb_engine::test_api::fake_account::{account_handler, test_account};
    use std::sync::Arc;
    use std::time::Duration;

    let (account, _phrase, first) = test_account();
    drop(first);
    let fake = FakeApi::start(account_handler(account.clone()));
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("state.db");
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let bridge = || {
        let db = Arc::new(StateDb::open(&db_path).unwrap());
        let api = Arc::new(ApiClient::new(
            fake.base.clone(),
            account.session_token.clone(),
            account.master_key,
        ));
        EngineBridge::new(&TEST, db, api)
    };
    let pending = || {
        StateDb::open(&db_path)
            .unwrap()
            .peek_resnapshot_request()
            .unwrap()
            .is_some()
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    // One start: a tick on a fresh bridge. `wait` is how long a tick that never returns (a cut waits for the quit)
    // is given.
    let tick = |wait: u64| {
        let bridge = bridge();
        let ended =
            rt.block_on(async { tokio::time::timeout(Duration::from_secs(wait), sync_tick(&bridge, &root)).await });
        (ended, bridge.is_stopping())
    };
    let has = |lines: &[String], part: &str| lines.iter().any(|l| l.contains(part));

    // The first start lists the account: a first listing no request asked for, so no phase line.
    let (ended, _) = tick(30);
    ended
        .expect("the first listing returns")
        .expect("the first listing succeeds");
    assert_eq!(StateDb::open(&db_path).unwrap().list_files().unwrap().len(), 7);
    assert!(!pending());
    lines_for_test(true);

    // Launch 1: staged, cut after 2 of 7 rows; the cut sets the stop flag and waits for the quit.
    stage_for_test(2);
    let (ended, stopping) = tick(10);
    let lines = lines_for_test(true);
    assert!(ended.is_err(), "a cut tick waits for the quit");
    assert!(stopping, "the cut sets the stop flag");
    assert!(has(&lines, "staged by env, cut after rows=2"), "{lines:?}");
    assert!(has(&lines, "listing asked"), "{lines:?}");
    assert!(has(&lines, "listed rows=7"), "{lines:?}");
    assert!(has(&lines, "cut at rows=2 of 7"), "{lines:?}");
    assert!(pending(), "a cut re-snapshot keeps its request");
    assert_eq!(finished_count(), 0);

    // Launch 2: no stage; the pending request runs to the end and is cleared.
    stage_for_test(0);
    let (ended, _) = tick(30);
    ended
        .expect("the re-snapshot returns")
        .expect("the re-snapshot succeeds");
    let lines = lines_for_test(true);
    assert!(has(&lines, "pending from an earlier run, running"), "{lines:?}");
    assert!(has(&lines, "listed rows=7"), "{lines:?}");
    assert!(has(&lines, "done rows=7"), "{lines:?}");
    assert_eq!(finished_count(), 1);
    assert!(!pending(), "a finished re-snapshot clears the request");

    // Launch 3: nothing pending, no pending line, no re-snapshot.
    stage_for_test(0);
    let (ended, _) = tick(30);
    ended.expect("the tick returns").expect("the tick succeeds");
    let lines = lines_for_test(true);
    assert!(!has(&lines, "pending"), "{lines:?}");
    assert!(!has(&lines, "running"), "{lines:?}");
    assert_eq!(finished_count(), 1);

    // A failed snapshot's back-off holds a pending request: "held", never "running".
    {
        let db = StateDb::open(&db_path).unwrap();
        db.note_snapshot_failed(chrono::Utc::now().timestamp(), None).unwrap();
        db.request_resnapshot().unwrap();
    }
    reset_spacing_for_test();
    stage_for_test(0);
    let (ended, _) = tick(30);
    ended.expect("the tick returns").expect("a held tick succeeds");
    let lines = lines_for_test(true);
    assert!(has(&lines, "held by back-off for"), "{lines:?}");
    assert!(!has(&lines, "running"), "{lines:?}");
    assert!(!has(&lines, "listing asked"), "{lines:?}");
    assert!(pending(), "a held request stays");
    assert_eq!(finished_count(), 1);
}
