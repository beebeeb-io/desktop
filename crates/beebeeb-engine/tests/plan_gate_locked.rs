//! The No plan gate behind a locked screen: a plan question that could not be sent while the screen was locked is
//! asked by the unlock, which is the same session (it does not move the session generation).
//! (One engine per test process: the state folder is resolved once, so one test per file.)

mod common;

#[cfg(not(target_os = "macos"))]
#[test]
fn the_unlock_of_the_screen_asks_the_plan_the_lock_kept_back() {
    use beebeeb_engine::signin::gate::GateState;

    let s = common::setup();
    s.sign_in();
    s.unlock();
    s.engine.lock_screen().expect("an open lock locks the screen");
    s.account.set_plan_state("none");
    let from = s.fake.requests().len();
    let asked = |route: &String| route == "GET /api/v1/billing/subscription";
    assert!(!s.routes_from(from).iter().any(asked), "nothing is asked behind the lock");

    s.engine
        .unlock_screen_platform_verified(s.engine.session_turn())
        .expect("the prompt of this lock opens it");
    assert!(
        common::wait_until(10, || s.engine.view().gate == GateState::NoPlan),
        "the unlock asked, and the answer is applied"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn the_test_build_is_refused_on_macos() {
    common::assert_the_test_build_is_refused();
}
