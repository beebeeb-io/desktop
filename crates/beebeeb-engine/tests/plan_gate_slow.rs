//! w33: a slow plan answer never holds up the start. The plan is asked in the background; the first pull and the
//! calls that publish do not wait for it, and the gate follows when the answer lands.
//! (One engine per test process: one test per file.)

mod common;

#[cfg(not(target_os = "macos"))]
#[test]
fn a_slow_plan_answer_holds_up_neither_the_unlock_nor_the_first_listing() {
    use beebeeb_engine::signin::gate::GateState;
    use std::time::{Duration, Instant};

    // The proof is an ordering, not a stopwatch: the plan answer is held back for PLAN_DELAY (under the engine's 10 s PLAN_TIMEOUT), well past any
    // loaded start takes, and the 7 rows must be listed while the gate has not yet heard the answer. A start that
    // waited on the plan could not list before the answer landed; a slow machine only moves both clocks.
    const PLAN_DELAY_MS: u64 = 8_000;

    let s = common::setup();
    s.account.set_plan_state("none");
    s.account.set_plan_delay_ms(PLAN_DELAY_MS);
    s.sign_in();

    let began = Instant::now();
    s.unlock();
    assert_ne!(s.engine.view().gate, GateState::NoPlan, "the unlock waited on the plan");
    let folder = s.home.join("Beebeeb Test");
    s.engine.start_sync(folder).expect("the start");
    let rows = common::wait_for_rows(&s.state_db(), 7);
    let first_listing = began.elapsed();
    let gate_at_listing = s.engine.view().gate;
    eprintln!("start-to-first-listing with an 8 s plan answer: {first_listing:?}");
    assert_eq!(rows, 7);
    assert_ne!(
        gate_at_listing,
        GateState::NoPlan,
        "the first listing waited on the plan: {first_listing:?}"
    );
    assert!(
        first_listing < Duration::from_millis(PLAN_DELAY_MS),
        "the first listing came after the plan answer was due: {first_listing:?}"
    );

    // The answer lands later: the gate follows, published and woken.
    assert!(
        common::wait_until(15, || s.engine.view().gate == GateState::NoPlan),
        "the plan answer is applied when it lands"
    );
    s.engine.stop();
}

#[cfg(target_os = "macos")]
#[test]
fn the_test_build_is_refused_on_macos() {
    common::assert_the_test_build_is_refused();
}
