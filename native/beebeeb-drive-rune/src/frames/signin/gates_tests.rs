//! w16-gates: the No plan buttons and the credential-store-unavailable card do what they say. The window runs on
//! the shell's fixture engine with a sign-in source whose calls the test holds; the gate is forced.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use super::super::source::{
    CodeKind, GateState as SourceGate, SharedSession, SignInEvent, SignInSource, Trial, TrialOffer, TrialStart,
};
use super::super::Ui;
use crate::engine_host::signin::OPENED;
use crate::frames::viewers::source::{Body, FixtureViewerSource, OpenError, OpenFile, ViewerSource};
use crate::shell::actions::{FixtureCall, FixtureEngine};
use crate::shell::app::{GateState, Screen};
use crate::shell::host::{self, Shell};
use crate::shell::platform::fake::FakePlatform;
use crate::shell::{registry, state, web_pages};
use crate::State;
use rune::{Env, Runtime};

#[derive(Clone, Default)]
struct Script {
    calls: Rc<RefCell<Vec<&'static str>>>,
    unfinished: Rc<Cell<bool>>,
    trial: Rc<Cell<Trial>>,
}

impl SignInSource for Script {
    fn gate(&self) -> SourceGate {
        SourceGate::SignedOut
    }
    fn shared_session(&self) -> Option<SharedSession> {
        None
    }
    fn begin_sign_in(&mut self, _: &str, _: &str) {}
    fn begin_hello(&mut self) {}
    fn cancel_hello(&mut self) {}
    fn begin_device_request(&mut self) {}
    fn cancel_device_request(&mut self) {}
    fn begin_two_factor(&mut self, _: &str, _: CodeKind) {}
    fn begin_restore(&mut self, _: &[&str]) {}
    fn begin_passkey(&mut self) {}
    fn begin_unlock(&mut self, _: &str) {}
    fn begin_screen_password(&mut self, _: &str) {}
    fn begin_recovery_verify(&mut self, _: &str, _: &[&str]) {}
    fn begin_set_password(&mut self, _: &str) {}
    fn poll(&mut self) -> Option<SignInEvent> {
        None
    }
    fn discard_partial_sign_in(&mut self) {}
    fn trial(&self) -> Trial {
        self.trial.get()
    }
    fn start_trial(&mut self) {
        self.calls.borrow_mut().push("start_trial");
    }
    fn recheck_gate(&mut self) {
        self.calls.borrow_mut().push("recheck_gate");
    }
    fn sign_out_unfinished(&self) -> bool {
        self.unfinished.get()
    }
    fn sign_out_from_gate(&mut self) {
        self.calls.borrow_mut().push("sign_out");
    }
}

fn window(gate: GateState) -> (Arc<FixtureEngine>, Script, Runtime<State>) {
    window_with(gate, Script::default())
}

fn window_with(gate: GateState, script: Script) -> (Arc<FixtureEngine>, Script, Runtime<State>) {
    let engine = Arc::new(FixtureEngine::ready());
    engine.set_gate(gate);
    let mut state = state::init_with(Shell::fixture_on(engine.clone(), Arc::new(FakePlatform::default())));
    state.signin = Some(Ui::new(Box::new(script.clone())));
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, registry::view, (1278.0, 798.0), env);
    rt.on_key = Some(host::on_key);
    rt.poll = Some(host::poll);
    rt.frame(0.0);
    settle(&mut rt);
    (engine, script, rt)
}

fn find(rt: &Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn settle(rt: &mut Runtime<State>) {
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.016);
}

fn click(rt: &mut Runtime<State>, key: &str) {
    let r = find(rt, key).unwrap_or_else(|| panic!("no element keyed {key}")).rect;
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn says(rt: &Runtime<State>, key: &str) -> String {
    find(rt, key)
        .unwrap_or_else(|| panic!("no element keyed {key}"))
        .text
        .unwrap_or_default()
}

fn opened() -> Vec<String> {
    OPENED.with(|o| o.borrow().clone())
}

#[test]
fn choose_a_plan_opens_the_plan_page() {
    let (_, script, mut rt) = window(GateState::NoPlan);
    OPENED.with(|o| o.borrow_mut().clear());
    click(&mut rt, "gate-btn-0");
    assert_eq!(opened(), vec![web_pages::url("plan").unwrap().to_string()]);
    assert!(rt.state.frames.gate_notice.is_none(), "no 'Not available yet'");
    assert!(script.calls.borrow().is_empty());
}

#[test]
fn check_again_asks_the_engine_to_recheck_the_gate() {
    let (_, script, mut rt) = window(GateState::NoPlan);
    click(&mut rt, "gate-btn-1");
    assert_eq!(*script.calls.borrow(), vec!["recheck_gate"]);
    assert!(rt.state.frames.gate_notice.is_none());
    assert_eq!(
        rt.state.shell.app.screen(),
        Screen::Gate(GateState::NoPlan),
        "the engine moves the gate, not the press"
    );
}

#[test]
fn sign_out_takes_the_existing_sign_out_path() {
    let (_, script, mut rt) = window(GateState::NoPlan);
    click(&mut rt, "gate-btn-2");
    assert_eq!(*script.calls.borrow(), vec!["sign_out"]);
    assert!(rt.state.frames.gate_notice.is_none());
}

/// A viewer source with one file whose unsaved changes are kept on this computer.
struct Kept(FixtureViewerSource);

impl ViewerSource for Kept {
    fn open(&mut self, id: &str) -> Result<OpenFile, OpenError> {
        self.0.open(id)
    }
    fn poll(&mut self, id: &str) -> Option<Body> {
        self.0.poll(id)
    }
    fn cancel(&mut self, id: &str) {
        self.0.cancel(id)
    }
    fn retry(&mut self, id: &str) -> Result<OpenFile, OpenError> {
        self.0.retry(id)
    }
    fn recovery_pending(&self) -> Vec<(String, String)> {
        vec![("invented-1".to_string(), "14:32".to_string())]
    }
}

#[test]
fn the_no_plan_sign_out_names_kept_changes_first() {
    let (_, script, mut rt) = window(GateState::NoPlan);
    crate::frames::viewers::wire(&mut rt.state, Box::new(|| Box::new(Kept(FixtureViewerSource::new()))));
    click(&mut rt, "gate-btn-2");
    assert!(script.calls.borrow().is_empty(), "the first press signs nobody out");
    assert_eq!(says(&rt, "gate-notice"), super::KEPT_GO);
    // Another button's press in between: Sign out says it again.
    click(&mut rt, "gate-btn-1");
    assert!(rt.state.frames.gate_notice.is_none());
    click(&mut rt, "gate-btn-2");
    assert_eq!(*script.calls.borrow(), vec!["recheck_gate"]);
    assert_eq!(says(&rt, "gate-notice"), super::KEPT_GO);

    click(&mut rt, "gate-btn-2");
    assert_eq!(*script.calls.borrow(), vec!["recheck_gate"], "the second half of a double click signs nobody out");
    assert_eq!(says(&rt, "gate-notice"), super::KEPT_GO);
    // The words stood there long enough.
    rt.state.frames.kept_told = std::time::Instant::now().checked_sub(crate::frames::SECOND_PRESS_AFTER);
    click(&mut rt, "gate-btn-2");
    assert_eq!(*script.calls.borrow(), vec!["recheck_gate", "sign_out"]);
    assert!(rt.state.frames.gate_notice.is_none());
}

#[test]
fn the_keystore_card_says_what_is_wrong_and_has_no_sign_out() {
    let (_, _, rt) = window(GateState::KeyStoreUnavailable);
    assert!(find(&rt, "not-built").is_none(), "a frame, not the not-built card");
    assert_eq!(says(&rt, "gate-title"), "Can't read your keys");
    assert_eq!(
        says(&rt, "gate-text"),
        if cfg!(target_os = "macos") {
            "macOS didn't answer. Nothing syncs until it does."
        } else {
            "Windows didn't answer. Nothing syncs until it does."
        }
    );
    assert_eq!(says(&rt, "gate-btn-0-label"), "Try again");
    assert_eq!(says(&rt, "gate-btn-1-label"), "Get help");
    assert_eq!(says(&rt, "gate-btn-2-label"), "Quit");
    assert!(find(&rt, "gate-btn-3").is_none());
}

#[test]
fn the_keystore_card_says_when_a_sign_out_is_not_finished() {
    let script = Script::default();
    script.unfinished.set(true);
    let (_, script, mut rt) = window_with(GateState::KeyStoreUnavailable, script);
    assert_eq!(says(&rt, "gate-title"), "Signing out isn't finished");
    assert_eq!(
        says(&rt, "gate-text"),
        if cfg!(target_os = "macos") {
            "macOS didn't remove your keys from the Keychain. Press Try again."
        } else {
            "Windows didn't remove your keys from Credential Manager. Press Try again."
        }
    );
    assert_eq!(says(&rt, "gate-btn-0-label"), "Try again");
    assert_eq!(says(&rt, "gate-btn-1-label"), "Get help");
    assert_eq!(says(&rt, "gate-btn-2-label"), "Quit");
    click(&mut rt, "gate-btn-0");
    assert_eq!(*script.calls.borrow(), vec!["recheck_gate"]);
}

#[test]
fn try_again_rechecks_and_the_card_leaves_when_the_store_answers() {
    let (engine, script, mut rt) = window(GateState::KeyStoreUnavailable);
    click(&mut rt, "gate-btn-0");
    assert_eq!(*script.calls.borrow(), vec!["recheck_gate"]);
    assert!(
        find(&rt, "gate-title").is_some(),
        "the store has not answered: the card stays"
    );
    engine.set_gate(GateState::Ready);
    rt.frame(1.0);
    settle(&mut rt);
    assert!(find(&rt, "gate-title").is_none(), "the card is gone");
}

#[test]
fn get_help_opens_the_support_page() {
    let (_, _, mut rt) = window(GateState::KeyStoreUnavailable);
    OPENED.with(|o| o.borrow_mut().clear());
    click(&mut rt, "gate-btn-1");
    assert_eq!(opened(), vec![web_pages::url("support").unwrap().to_string()]);
}

fn setup_window(gate: GateState) -> (Arc<FixtureEngine>, Runtime<State>) {
    let (engine, _, mut rt) = window(GateState::Ready);
    rt.state.setup_source = Some(Box::new(|| {
        Box::new(crate::frames::signin::setup::source::FixtureSetupSource::new(Default::default()))
    }));
    engine.set_plan_pending(true);
    engine.set_gate(gate);
    settle(&mut rt);
    (engine, rt)
}

fn shows(rt: &Runtime<State>, words: &str) -> bool {
    rt.elements()
        .into_iter()
        .any(|e| !e.exiting && (e.text.as_deref() == Some(words) || e.label.as_deref() == Some(words)))
}

/// First-run setup does not start before the plan answer is in: it showed, turned into "Choose a plan", and started
/// again later. The wait is the drawn loading strip.
#[test]
fn first_run_setup_waits_for_the_plan_answer() {
    let (engine, mut rt) = setup_window(GateState::FirstRun);
    assert!(rt.state.setup.is_none(), "no setup before the answer");
    assert!(shows(&rt, "Checking your plan\u{2026}"));
    assert!(find(&rt, "loading-bar").is_some(), "the drawn loading strip");

    // The answer: a plan (or no way to ask: offline ends the wait the same way).
    engine.set_plan_pending(false);
    settle(&mut rt);
    assert!(rt.state.setup.is_some(), "setup starts");
    assert!(!shows(&rt, "Checking your plan\u{2026}"));
    assert!(engine.calls().contains(&FixtureCall::StartSync), "sync is asked with the first run");

    // A later ask (the session moved) never takes a setup that is on the screen away.
    engine.set_plan_pending(true);
    settle(&mut rt);
    assert!(rt.state.setup.is_some());
}

#[test]
fn no_plan_answer_never_starts_the_first_run() {
    let (engine, mut rt) = setup_window(GateState::FirstRun);
    engine.set_gate(GateState::NoPlan);
    engine.set_plan_pending(false);
    settle(&mut rt);
    assert!(rt.state.setup.is_none());
    assert!(shows(&rt, "Choose a plan"));
}

/// The no-plan screen says Beebeeb continues by itself: it asks again when the person comes back to the window.
#[test]
fn coming_back_to_the_no_plan_screen_checks_the_plan() {
    let checks = |engine: &FixtureEngine| engine.calls().iter().filter(|c| **c == FixtureCall::CheckPlanAgain).count();
    let (engine, _, mut rt) = window(GateState::NoPlan);
    assert_eq!(checks(&engine), 0, "no timer asks");
    super::super::on_window_focus(&mut rt.state, false);
    assert_eq!(checks(&engine), 0, "leaving asks nothing");
    super::super::on_window_focus(&mut rt.state, true);
    assert_eq!(checks(&engine), 1);

    let (engine, _, mut rt) = window(GateState::Ready);
    super::super::on_window_focus(&mut rt.state, true);
    assert_eq!(checks(&engine), 0, "only the no-plan screen");
}

/// The no-plan screen of an account that may start a trial of 14 days and 10 GB, with `starting` and `refused`.
fn offered(starting: bool, refused: Option<TrialStart>) -> Script {
    let script = Script::default();
    script.trial.set(Trial {
        offer: Some(TrialOffer::Offered {
            days: 14,
            cap_bytes: 10_000_000_000,
        }),
        starting,
        refused,
    });
    script
}

#[test]
fn an_account_that_may_have_a_trial_is_offered_one_and_enter_alone_starts_none() {
    let (_, script, mut rt) = window_with(GateState::NoPlan, offered(false, None));
    assert_eq!(says(&rt, "gate-title"), "Start with a free trial");
    assert_eq!(
        says(&rt, "gate-text"),
        "Your account is ready. Try Beebeeb for 14 days with up to 10 GB. No card, nothing to cancel."
    );
    assert_eq!(
        says(&rt, "trial-after"),
        "If you do not choose a plan by then, your files become read-only and are deleted 14 days after it ends."
    );
    assert_eq!(says(&rt, "gate-trial-label"), "Start 14-day trial, no card");
    assert_eq!(says(&rt, "gate-plans-label"), "See the plans on beebeeb.io");
    assert_eq!(says(&rt, "gate-btn-2-label"), "Sign out");
    assert!(find(&rt, "gate-btn-0").is_none() && find(&rt, "gate-btn-1").is_none());
    assert!(find(&rt, "trial-refused").is_none() && find(&rt, "trial-why").is_none());
    rt.key(rune::KeyEvent {
        key: rune::Key::Enter,
        mods: rune::Mods::default(),
    });
    settle(&mut rt);
    assert!(script.calls.borrow().is_empty(), "Enter without the focus starts nothing");
    click(&mut rt, "gate-trial");
    assert_eq!(*script.calls.borrow(), vec!["start_trial"]);
}

#[test]
fn while_the_trial_starts_no_button_takes_a_press() {
    let (_, script, mut rt) = window_with(GateState::NoPlan, offered(true, None));
    assert_eq!(says(&rt, "gate-trial-label"), "Starting your trial\u{2026}");
    for key in ["gate-trial", "gate-plans", "gate-btn-2"] {
        click(&mut rt, key);
    }
    assert!(script.calls.borrow().is_empty());
}

#[test]
fn a_refused_start_says_why_above_the_buttons() {
    for (refused, words) in [
        (TrialStart::ConfirmEmail, "Confirm your email address first, then start the trial."),
        (
            TrialStart::TooMany,
            "Too many trials were started from your network today. Try again later.",
        ),
        (
            TrialStart::Failed,
            "We could not start the trial. Nothing was charged and your files are unchanged.",
        ),
        (
            TrialStart::NoAnswer,
            "We could not start the trial. Nothing was charged and your files are unchanged.",
        ),
    ] {
        let (_, _, rt) = window_with(GateState::NoPlan, offered(false, Some(refused)));
        assert_eq!(says(&rt, "trial-refused"), words, "{refused:?}");
        assert_eq!(says(&rt, "gate-trial-label"), "Start 14-day trial, no card");
    }
}

#[test]
fn without_a_trial_the_screen_keeps_its_buttons_and_says_why() {
    for (offer, words) in [
        (
            TrialOffer::UsedBefore,
            "This email inbox has already had a free trial, so this account starts without one. You can pick a plan now.",
        ),
        (
            TrialOffer::NotNow,
            "We are not starting new trials right now. You can still subscribe to a plan.",
        ),
    ] {
        let script = Script::default();
        script.trial.set(Trial {
            offer: Some(offer),
            ..Trial::default()
        });
        let (_, _, rt) = window_with(GateState::NoPlan, script);
        assert_eq!(says(&rt, "gate-title"), "Choose a plan");
        assert_eq!(says(&rt, "trial-why"), words);
        assert_eq!(says(&rt, "gate-btn-1-label"), "Check again");
    }
    let script = Script::default();
    script.trial.set(Trial {
        offer: Some(TrialOffer::Unknown),
        ..Trial::default()
    });
    let (_, _, rt) = window_with(GateState::NoPlan, script);
    assert_eq!(says(&rt, "gate-title"), "Choose a plan");
    assert!(find(&rt, "trial-why").is_none());
}
