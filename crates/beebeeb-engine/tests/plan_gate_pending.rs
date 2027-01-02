//! The No plan gate while the server has not answered yet: the view says the answer is out (`plan_pending`), so a
//! window does not start first-run setup that the answer then takes away. The wait ends with the answer, and with an
//! error (offline), so nothing hangs.
//! (One engine per test process: the state folder is resolved once, so one test per file.)

mod common;

#[cfg(not(target_os = "macos"))]
#[test]
fn the_view_says_the_plan_answer_is_out_until_it_lands_or_fails() {
    use beebeeb_engine::signin::gate::GateState;

    let s = common::setup();
    s.account.set_plan_state("none");
    s.account.set_plan_delay_ms(1_500);
    s.sign_in();
    assert!(!s.engine.view().plan_pending, "nothing is asked before the unlock");
    s.unlock();
    let view = s.engine.view();
    assert_eq!((view.gate, view.plan_pending), (GateState::Ready, true));
    assert!(common::wait_until(10, || !s.engine.view().plan_pending), "it ends");
    assert_eq!(s.engine.view().gate, GateState::NoPlan);

    // Offline: the ask fails, the wait ends and nothing blocks.
    s.engine.sign_out_keeping_local_data().expect("signs out");
    assert!(!s.engine.view().plan_pending);
    s.account.set_plan_unreachable(true);
    s.sign_in();
    s.unlock();
    assert!(common::wait_until(10, || !s.engine.view().plan_pending), "it ends offline");
    assert_eq!(s.engine.view().gate, GateState::Ready);
}

#[cfg(target_os = "macos")]
#[test]
fn the_test_build_is_refused_on_macos() {
    common::assert_the_test_build_is_refused();
}
