//! Review of task drive-complete-mac-271: a 401 never ends a session unless the session itself is refused. Beebeeb
//! answers 401 for more than a deleted session (a locked account at a step-up's first request, a session too old for
//! a confirmation ...), so every feed's 401 is CONFIRMED with ONE `GET /api/v1/auth/me` made with the session's
//! current token: 401 ends the session at once, 2xx drops the suspicion, no answer (a 500, a dropped connection) ends
//! nothing.
//!
//! One test (a test binary has one process-wide state folder), in phases, on the real `Engine` and a fake API on
//! loopback with the session watcher running every 100 ms:
//!
//! - (a) a step-up start answered 401 while `/auth/me` answers 200: the session stays, the vault stays open;
//! - (b) a runner's 401 for a token that is no longer the session's (a password change replaced it): never confirmed,
//!   never asked, never ends the session. (The runner's own feed, with the session's own token, is confirmed.);
//! - (c) the same step-up start 401 while `/auth/me` answers 401: the session ends and the watcher closes the vault;
//!   while `/auth/me` answers 500, or hangs up: nothing ends.

mod common;

#[cfg(not(target_os = "macos"))]
#[test]
fn a_401_ends_the_session_only_when_the_session_is_refused() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
    use std::time::Duration;

    use beebeeb_engine::app::account_actions_api::ActionError;
    use beebeeb_engine::app::lock_api::LockState;
    use beebeeb_engine::test_api::server::{Switches, fixture_handler};
    use beebeeb_engine::test_api::{Reply, Request};
    use zeroize::Zeroizing;

    const NORMAL: u8 = 0;
    const STEP_UP_401: u8 = 1; // the step-up's first leg is answered 401, /auth/me as the fixture does
    const STEP_UP_401_ME_401: u8 = 2;
    const STEP_UP_401_ME_500: u8 = 3;
    const STEP_UP_401_ME_DROPPED: u8 = 4;
    const ME_401: u8 = 5; // only /auth/me is answered 401
    const STEP_UP: &str = "POST /api/v1/auth/confirm-opaque-start";
    const ME: &str = "GET /api/v1/auth/me";

    let mode = Arc::new(AtomicU8::new(NORMAL));
    let switches = Switches::default();
    let s = {
        let (mode, switches) = (mode.clone(), switches.clone());
        common::setup_with_account(move |account, _, _| {
            let write: beebeeb_engine::test_api::server::LineWriter = Arc::new(|_: &str| {});
            let inner = fixture_handler(account, write, Arc::new(AtomicU64::new(0)), switches);
            Arc::new(move |req: &Request| {
                let route = req.route();
                let mode = mode.load(Ordering::SeqCst);
                match (mode, route.as_str()) {
                    (STEP_UP_401..=STEP_UP_401_ME_DROPPED, STEP_UP) => Reply::error(401, "unauthorized"),
                    (STEP_UP_401_ME_401 | ME_401, ME) => Reply::error(401, "unauthorized"),
                    (STEP_UP_401_ME_500, ME) => Reply::error(500, "boom"),
                    (STEP_UP_401_ME_DROPPED, ME) => Reply::hang_up(),
                    _ => inner(req),
                }
            })
        })
    };
    let me_asked = || s.fake.routes().iter().filter(|r| r.as_str() == ME).count();
    let password = || Zeroizing::new(common::PASSWORD.to_string());
    let step_up = || s.engine.step_up_for(s.engine.session_turn(), password()).err();
    let still_open = |why: &str| {
        // The 100 ms watcher had many looks.
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!s.engine.account_session_refused(), "{why}: the session is not ended");
        assert_eq!(s.engine.lock_state(), LockState::Open, "{why}: the vault stays open");
    };

    s.sign_in();
    s.unlock();
    s.engine.watch_session_every(Duration::from_millis(100));
    assert!(!s.engine.account_session_refused(), "precondition");

    // ---- (a) a step-up start refused 401 while the session is accepted ----
    mode.store(STEP_UP_401, Ordering::SeqCst);
    let error = step_up();
    assert!(
        error.is_some() && error != Some(ActionError::SessionEnded),
        "the session is accepted: the step-up is refused for another reason, not the session's end: {error:?}"
    );
    still_open("(a) a step-up start 401, /auth/me 200");

    // ---- (b) a runner's 401 sent with a token that is no longer the session's ----
    mode.store(ME_401, Ordering::SeqCst); // were /auth/me asked, it would end the session
    let asked = me_asked();
    s.engine
        .note_runner_refusal_for_test(Some("a token the password change replaced"));
    s.engine.confirm_suspected_refusal_for_test();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(me_asked(), asked, "(b) a stale token's 401 asks nothing");
    still_open("(b) a 401 of a replaced token");
    // Control: the runner's 401 with the session's own token IS confirmed, and ends it.
    mode.store(NORMAL, Ordering::SeqCst);
    s.engine.note_runner_refusal_for_test(None);
    mode.store(ME_401, Ordering::SeqCst);
    assert!(
        common::wait_until(20, || s.engine.account_session_refused()),
        "(b) control: a 401 of the session's own token, confirmed by /auth/me 401, ends the session"
    );
    assert!(
        common::wait_until(20, || s.engine.lock_state() != LockState::Open),
        "(b) control: the watcher closes the vault"
    );

    // ---- (c) the mac-271 cases still hold ----
    mode.store(NORMAL, Ordering::SeqCst);
    s.engine
        .sign_out_keeping_local_data()
        .expect("the closed session signs out");
    s.sign_in();
    s.unlock();
    for (what, switch) in [
        ("/auth/me 500", STEP_UP_401_ME_500),
        ("/auth/me hung up", STEP_UP_401_ME_DROPPED),
    ] {
        mode.store(switch, Ordering::SeqCst);
        let error = step_up();
        assert!(
            error.is_some() && error != Some(ActionError::SessionEnded),
            "{what}: no answer about the session: {error:?}"
        );
        still_open(what);
    }
    mode.store(STEP_UP_401_ME_401, Ordering::SeqCst);
    assert_eq!(
        step_up(),
        Some(ActionError::SessionEnded),
        "ONE refused call, /auth/me 401"
    );
    assert!(s.engine.account_session_refused(), "the session is ended at once");
    assert!(
        common::wait_until(20, || s.engine.lock_state() != LockState::Open),
        "the watcher closes the vault"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn the_test_build_is_refused_on_macos() {
    common::assert_the_test_build_is_refused();
}
