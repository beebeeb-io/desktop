//! Task drive-complete-mac-271: a session Beebeeb refuses (HTTP 401 `{"error":"unauthorized"}`, the server's one
//! answer for a session a password change, a sign-out or an expiry deleted) is a signed-out app at once.
//!
//! One test (a test binary has one process-wide state folder), in phases, all on the real `Engine` and a fake API on
//! loopback that answers 401 `{"error":"unauthorized"}` (the fixture's `end-session` switch):
//!
//! - guards (e): a 500 and a dropped connection are failed calls and never set the session-ended flag;
//! - (a): ONE `account_profile` / `account_basics` call answered 401 is `SessionEnded` and sets the flag;
//! - (b): ONE refused device registration, and ONE refused sync tick, set the same flag;
//! - (c): `sign_out_for` on that refused session, with the engine running, returns `Ok` within 10 s, the credential
//!   store holds nothing afterwards, and the local files (`state.db`, `pending-uploads.json`) are kept as they were;
//! - (d): the same while Beebeeb does not answer at all, and a read that does not answer is a failed read (`Offline`)
//!   within a bounded time, never a call waiting for good.
//!
//! The TEST identity is refused on macOS (`EngineIdentity::refusal_on`): the scenario runs on Linux and Windows and
//! the macOS test asserts that refusal.

mod common;

#[cfg(not(target_os = "macos"))]
#[test]
fn a_refused_session_is_a_signed_out_app_at_once() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use beebeeb_engine::app::SyncStart;
    use beebeeb_engine::app::settings_api::AccountCallError;
    use beebeeb_engine::test_api::server::{Switches, fixture_handler};
    use beebeeb_engine::test_api::{Reply, Request};

    // How the fake answers, besides the fixture's own `session_ended` switch.
    const NORMAL: u8 = 0;
    const ME_500: u8 = 1; // `GET /api/v1/auth/me` is answered 500
    const ME_DROPPED: u8 = 2; // `GET /api/v1/auth/me` hangs up
    const DEVICE_401: u8 = 3; // the device registration is answered 401
    const SILENT: u8 = 4; // every call with a token waits (until `release`), as a server that never answers

    let mode = Arc::new(AtomicU8::new(NORMAL));
    let release = Arc::new(AtomicBool::new(false));
    let switches = Switches::default();
    let s = {
        let (mode, release, switches) = (mode.clone(), release.clone(), switches.clone());
        common::setup_with_account(move |account, _, _| {
            let write: beebeeb_engine::test_api::server::LineWriter = Arc::new(|_: &str| {});
            let inner = fixture_handler(account, write, Arc::new(AtomicU64::new(0)), switches);
            Arc::new(move |req: &Request| {
                let route = req.route();
                match mode.load(Ordering::SeqCst) {
                    ME_500 if route == "GET /api/v1/auth/me" => Reply::error(500, "boom"),
                    ME_DROPPED if route == "GET /api/v1/auth/me" => Reply::hang_up(),
                    DEVICE_401 if route == "POST /api/v1/clients/devices" => Reply::error(401, "unauthorized"),
                    SILENT if req.bearer().is_some() => {
                        let until = Instant::now() + Duration::from_secs(90);
                        while !release.load(Ordering::SeqCst) && Instant::now() < until {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        Reply::error(401, "unauthorized")
                    }
                    _ => inner(req),
                }
            })
        })
    };
    let clear_the_flag = || s.engine.note_call_for_test(false);

    // ---- (e) guards: a 500 and a dropped connection are failed calls, not a refused session ----
    s.sign_in();
    s.unlock();
    assert!(
        !s.engine.account_session_refused(),
        "precondition: the session is accepted"
    );
    mode.store(ME_500, Ordering::SeqCst);
    assert_eq!(s.engine.account_profile().err(), Some(AccountCallError::ServerError));
    assert!(!s.engine.account_session_refused(), "a 500 does not end the session");
    mode.store(ME_DROPPED, Ordering::SeqCst);
    assert_eq!(s.engine.account_profile().err(), Some(AccountCallError::Offline));
    assert!(
        !s.engine.account_session_refused(),
        "a dropped connection does not end the session"
    );
    mode.store(NORMAL, Ordering::SeqCst);
    assert!(s.engine.account_profile().is_ok(), "control: the account reads again");

    // ---- (a) ONE refused account call ends the session ----
    switches.session_ended.store(true, Ordering::SeqCst);
    assert_eq!(s.engine.account_profile().err(), Some(AccountCallError::SessionEnded));
    assert!(
        s.engine.account_session_refused(),
        "ONE 401 on account_profile marks the session ended"
    );
    clear_the_flag();
    assert!(!s.engine.account_session_refused());
    assert!(matches!(s.engine.account_basics(), Err(AccountCallError::SessionEnded)));
    assert!(
        s.engine.account_session_refused(),
        "ONE 401 on account_basics marks the session ended"
    );
    // Not-yet-refused settings calls are noted too (settings_api's one path).
    clear_the_flag();
    assert_eq!(s.engine.storage_region().err(), Some(AccountCallError::SessionEnded));
    assert!(
        s.engine.account_session_refused(),
        "ONE 401 on a settings call marks the session ended"
    );
    clear_the_flag();
    switches.session_ended.store(false, Ordering::SeqCst);
    assert!(s.engine.account_basics().is_ok(), "control: healthy again");

    // ---- (b) ONE refused device registration ends the session; (c) and Sign out finishes on it ----
    // The pending-uploads file a normal sign-out keeps.
    let pending = s.state_dir.join("pending-uploads.json");
    let pending_bytes = br#"[{"path":"/Beebeeb/queued.txt","queued_at":1794000000}]"#.to_vec();
    std::fs::create_dir_all(&s.state_dir).unwrap();
    std::fs::write(&pending, &pending_bytes).unwrap();
    s.state_db_with_one_row(&s.this_account());

    let (folder_1, folder_2) = (s.home.join("Beebeeb Test"), s.home.join("Beebeeb Test 2"));
    std::fs::create_dir_all(&folder_1).unwrap();
    std::fs::create_dir_all(&folder_2).unwrap();
    mode.store(DEVICE_401, Ordering::SeqCst);
    assert_eq!(
        s.engine.start_sync(folder_1),
        Ok(SyncStart::Started),
        "the engine starts (its registration is refused)"
    );
    assert!(
        common::wait_until(30, || s.engine.account_session_refused()),
        "ONE refused device registration marks the session ended (routes: {:?})",
        s.fake.routes()
    );
    let turn = s.engine.session_turn();
    let started = Instant::now();
    assert_eq!(
        s.engine.sign_out_for(turn),
        Ok(()),
        "Sign out on a refused session finishes"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "within 10 s: {:?}",
        started.elapsed()
    );
    assert!(
        s.entries().is_empty(),
        "nothing is left in the credential store: {:?}",
        s.entries()
    );
    assert!(!s.engine.has_session());
    assert_eq!(
        std::fs::read(&pending).unwrap(),
        pending_bytes,
        "pending uploads kept byte for byte"
    );
    assert!(s.state_db().exists(), "state.db kept");
    assert!(
        beebeeb_engine::state_db::StateDb::open(s.state_db())
            .unwrap()
            .has_account_data()
            .unwrap(),
        "the account's rows in state.db kept"
    );

    // ---- (b) ONE refused sync tick ends the session; (d) Sign out while Beebeeb does not answer ----
    mode.store(NORMAL, Ordering::SeqCst);
    switches.heartbeat_off.store(true, Ordering::SeqCst); // no heartbeat: only the tick can feed
    s.sign_in();
    s.unlock();
    assert!(!s.engine.account_session_refused());
    assert_eq!(s.engine.start_sync(folder_2), Ok(SyncStart::Started));
    assert!(
        common::wait_until(60, || s
            .fake
            .routes()
            .iter()
            .any(|r| r.starts_with("GET /api/v1/sync/snapshot"))),
        "precondition: the first pull bootstrapped"
    );
    assert!(!s.engine.account_session_refused());
    switches.session_ended.store(true, Ordering::SeqCst);
    // The tick period is 30 s (`runner::tick_loop::TICK_INTERVAL`): ONE refused tick is enough.
    let ended = Instant::now();
    assert!(
        common::wait_until(75, || s.engine.account_session_refused()),
        "ONE refused sync tick marks the session ended (routes: {:?})",
        s.fake.routes()
    );
    println!(
        "one refused tick marked the session ended {:?} after the end",
        ended.elapsed()
    );

    // A read that does not answer is a failed read within a bounded time, never a call waiting for good.
    clear_the_flag();
    mode.store(SILENT, Ordering::SeqCst);
    let asked = Instant::now();
    assert_eq!(s.engine.account_profile().err(), Some(AccountCallError::Offline));
    assert!(
        asked.elapsed() < Duration::from_secs(30),
        "a read leaves Loading after a bounded time: {:?}",
        asked.elapsed()
    );
    assert!(!s.engine.account_session_refused(), "no answer is not a refusal");

    // Sign out while the session is refused AND Beebeeb never answers the engine's calls.
    s.engine.note_call_for_test(true);
    assert!(s.engine.account_session_refused());
    let turn = s.engine.session_turn();
    let started = Instant::now();
    let signed_out = s.engine.sign_out_for(turn);
    let took = started.elapsed();
    release.store(true, Ordering::SeqCst);
    assert_eq!(signed_out, Ok(()), "Sign out finishes with no answer from Beebeeb");
    assert!(took < Duration::from_secs(10), "within 10 s: {took:?}");
    assert!(
        s.entries().is_empty(),
        "nothing is left in the credential store: {:?}",
        s.entries()
    );
    assert_eq!(
        std::fs::read(&pending).unwrap(),
        pending_bytes,
        "pending uploads kept byte for byte"
    );
    assert!(s.state_db().exists(), "state.db kept");

    // ---- (d) an engine stop that was not confirmed: forced on a refused session, still a refusal on a healthy one ----
    switches.session_ended.store(false, Ordering::SeqCst);
    switches.heartbeat_off.store(false, Ordering::SeqCst);
    mode.store(NORMAL, Ordering::SeqCst);
    s.sign_in();
    s.unlock();
    clear_the_flag();
    s.engine.record_unconfirmed_engine_stop_for_test();
    let turn = s.engine.session_turn();
    assert_eq!(
        s.engine.sign_out_for(turn),
        Err(beebeeb_engine::app::account_actions_api::ActionError::Failed),
        "guard: a healthy session with an unconfirmed stop is still refused (the task may hold the keys)"
    );
    assert!(s.engine.has_session(), "and nothing was cleared");
    s.engine.note_call_for_test(true);
    assert!(s.engine.account_session_refused());
    let started = Instant::now();
    assert_eq!(
        s.engine.sign_out_for(turn),
        Ok(()),
        "a refused session signs out although the stop was not confirmed"
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(
        s.entries().is_empty(),
        "nothing is left in the credential store: {:?}",
        s.entries()
    );
    assert!(!s.engine.has_session());
}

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
