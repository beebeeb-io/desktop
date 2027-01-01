//! The free trial on a real handle against the engine's fake account on loopback, with the onboarding document and the
//! start of the trial answered here in the server's shape. Every name and address is invented.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::super::{Engine, EngineConfig};
use super::*;
use crate::host::ChannelHost;
use crate::identity::TEST;
use crate::signin::gate::GateState;
use crate::signin::memory_store::MemoryCredentials;
use crate::test_api::fake_account::{FakeAccount, TEST_PHRASE, account_handler};
use crate::test_api::{FakeApi, Reply, Request};

const PASSWORD: &str = "an invented password for trials";
const START: &str = "POST /api/v1/billing/trial/start";
const PLAN: &str = "GET /api/v1/billing/subscription";

/// What happens at the server while a start is out, before its answer goes back.
type Meanwhile = Box<dyn FnOnce() + Send>;

struct Setup {
    engine: Arc<Engine<MemoryCredentials>>,
    api: FakeApi,
    account: Arc<FakeAccount>,
    document: Arc<Mutex<Reply>>,
    start: Arc<Mutex<Reply>>,
    meanwhile: Arc<Mutex<Option<Meanwhile>>>,
    /// The next answer about the plan is what is so when it is asked, and takes this long to come back.
    slow_plan: Arc<Mutex<Option<Duration>>>,
}

impl Setup {
    fn answer_start(&self, reply: Reply) {
        *self.start.lock().unwrap() = reply;
    }

    fn meanwhile(&self, step: impl FnOnce() + Send + 'static) {
        *self.meanwhile.lock().unwrap() = Some(Box::new(step));
    }

    fn sent(&self, route: &str) -> usize {
        self.api.routes().iter().filter(|r| *r == route).count()
    }

    fn wait_for(&self, what: &str, done: impl Fn(&Self) -> bool) {
        for _ in 0..400 {
            if done(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("{what} never happened");
    }
}

/// Signed in and unlocked, on an account without a plan: the No plan gate is up.
fn setup(tag: &str) -> Setup {
    let (account, phrase) = FakeAccount::register(&format!("{tag}@example.eu"), PASSWORD, TEST_PHRASE);
    let account = Arc::new(account);
    account.set_plan_state("none");
    let rest = account_handler(account.clone());
    let document = Arc::new(Mutex::new(Reply::ok(json!({ "schema": 1 }))));
    let start = Arc::new(Mutex::new(Reply::json(201, json!({ "status": "trialing" }))));
    let meanwhile: Arc<Mutex<Option<Meanwhile>>> = Arc::default();
    let slow_plan: Arc<Mutex<Option<Duration>>> = Arc::default();
    let slow_plan_in = slow_plan.clone();
    let token = account.session_token.clone();
    let (document_in, start_in, meanwhile_in) = (document.clone(), start.clone(), meanwhile.clone());
    let api = FakeApi::start(Arc::new(move |req: &Request| {
        let signed = req.bearer() == Some(token.as_str());
        match req.route().as_str() {
            "GET /api/v1/onboarding" if signed => document_in.lock().unwrap().clone(),
            START if signed => {
                let step = meanwhile_in.lock().unwrap().take();
                if let Some(step) = step {
                    step();
                }
                start_in.lock().unwrap().clone()
            }
            PLAN => {
                let answer = rest(req);
                let slow = slow_plan_in.lock().unwrap().take();
                if let Some(slow) = slow {
                    std::thread::sleep(slow);
                }
                answer
            }
            _ => rest(req),
        }
    }));
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: "trial-test-slot".into(),
        state_dir: crate::state_paths::init_for_test(),
        api_base: api.base.clone(),
    };
    let engine = Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the engine opens");
    engine.restore();
    engine
        .sign_in_password(&account.email, Zeroizing::new(PASSWORD.into()))
        .expect("the fake accepts the password");
    engine
        .unlock_with_phrase(Zeroizing::new(phrase))
        .expect("the phrase unlocks");
    let setup = Setup {
        engine: Arc::new(engine),
        api,
        account,
        document,
        start,
        meanwhile,
        slow_plan,
    };
    setup.wait_for("the No plan gate", |s| s.engine.view().gate == GateState::NoPlan);
    setup
}

fn offer(available: bool, reason: Value) -> Reply {
    Reply::ok(json!({
        "schema": 1,
        "stage": "account",
        "offers": { "trial": {
            "available": available,
            "unavailable_reason": reason,
            "length_days": 14,
            "cap_bytes": 100_000_000_000_u64,
            "start_endpoint": "/api/v1/somewhere/else",
        } },
        "steps": [],
    }))
}

#[test]
fn the_offer_is_what_the_document_says() {
    let s = setup("trial-offer");
    let offered = TrialOffer::Offered {
        days: 14,
        cap_bytes: 100_000_000_000,
    };
    for (document, expected) in [
        (offer(true, Value::Null), offered),
        (offer(false, json!("already_used")), TrialOffer::UsedBefore),
        (offer(false, json!("temporarily_unavailable")), TrialOffer::NotNow),
        (offer(false, json!("email_unverified")), TrialOffer::Unknown),
        // Without the offer, not the expected shape, and an error.
        (Reply::ok(json!({ "schema": 1, "offers": {} })), TrialOffer::Unknown),
        (Reply::ok(json!({ "schema": 1 })), TrialOffer::Unknown),
        (
            Reply::ok(json!({ "offers": { "trial": { "available": "yes" } } })),
            TrialOffer::Unknown,
        ),
        (Reply::error(500, "internal"), TrialOffer::Unknown),
    ] {
        *s.document.lock().unwrap() = document;
        assert_eq!(s.engine.trial_offer(), expected);
    }
    assert_eq!(s.sent(START), 0, "asking starts nothing");
    // The server offers a trial only to a system it knows.
    let requests = s.api.requests();
    let asked = requests.iter().find(|r| r.route() == "GET /api/v1/onboarding").unwrap();
    assert_eq!(asked.header("X-Beebeeb-Client-OS"), Some(std::env::consts::OS));
}

#[test]
fn a_started_trial_opens_the_gate() {
    let s = setup("trial-started");
    let account = s.account.clone();
    s.meanwhile(move || account.set_plan_state("trial"));
    let asked = s.sent(PLAN);
    assert_eq!(s.engine.start_trial(), TrialStart::Started);
    assert_eq!(s.engine.view().gate, GateState::Ready);
    assert_eq!(s.sent(PLAN), asked + 1);
    let requests = s.api.requests();
    let sent: Vec<_> = requests.iter().filter(|r| r.route() == START).collect();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].json(), json!({ "plan": "basic", "billing_cycle": "monthly" }));
}

#[test]
fn a_started_trial_opens_the_gate_also_when_the_plan_question_gets_no_answer() {
    let s = setup("trial-started-unreachable");
    s.account.set_plan_unreachable(true);
    assert_eq!(s.engine.start_trial(), TrialStart::Started);
    assert_eq!(s.engine.view().gate, GateState::Ready);
}

#[test]
fn each_refusal_is_its_own_answer_and_the_gate_stays() {
    let s = setup("trial-refused");
    let refusals = [
        (Reply::error(409, "trial_requires_payment_method"), TrialStart::NotNow),
        (Reply::error(409, "trial_temporarily_unavailable"), TrialStart::NotNow),
        (Reply::error(409, "trial_already_used"), TrialStart::UsedBefore),
        (Reply::error(409, "trial_previously_subscribed"), TrialStart::UsedBefore),
        // The server says there is a plan, and then that there is none.
        (Reply::error(409, "trial_has_active_subscription"), TrialStart::Failed),
        (Reply::error(409, "something_new"), TrialStart::Failed),
        (Reply::error(403, "email_unverified"), TrialStart::ConfirmEmail),
        (
            Reply::json(429, json!({ "error": "trial_rate_limited", "retry_after": 3600 })).retry_after(3600),
            TrialStart::TooMany,
        ),
        (Reply::error(400, "invalid plan"), TrialStart::Failed),
        (Reply::error(500, "internal"), TrialStart::Failed),
    ];
    let count = refusals.len();
    for (reply, expected) in refusals {
        s.answer_start(reply);
        assert_eq!(s.engine.start_trial(), expected);
        assert_eq!(s.engine.view().gate, GateState::NoPlan);
    }
    assert_eq!(s.sent(START), count, "one request per press");
}

#[test]
fn an_account_that_has_a_plan_already_counts_as_started() {
    // While the account's one trial runs, the server says that it was used.
    for (tag, reply) in [
        ("trial-active", Reply::error(409, "trial_has_active_subscription")),
        ("trial-runs", Reply::error(409, "trial_already_used")),
        ("trial-error", Reply::error(500, "internal")),
    ] {
        let s = setup(tag);
        s.account.set_plan_state("trial");
        s.answer_start(reply);
        assert_eq!(s.engine.start_trial(), TrialStart::Started, "{tag}");
        assert_eq!(s.engine.view().gate, GateState::Ready, "{tag}");
        assert_eq!(s.sent(START), 1, "{tag}");
    }
}

#[test]
fn a_late_answer_to_an_earlier_plan_question_does_not_close_the_gate_again() {
    let s = setup("trial-late-plan");
    // The window asks for the plan (none yet); the answer is under way while the trial starts.
    *s.slow_plan.lock().unwrap() = Some(Duration::from_millis(2000));
    let asked = s.sent(PLAN);
    let engine = s.engine.clone();
    let earlier = std::thread::spawn(move || engine.recheck_gate());
    s.wait_for("the earlier question", |s| {
        s.sent(PLAN) == asked + 1 && s.slow_plan.lock().unwrap().is_none()
    });
    std::thread::sleep(Duration::from_millis(100));
    let account = s.account.clone();
    s.meanwhile(move || account.set_plan_state("trial"));
    assert_eq!(s.engine.start_trial(), TrialStart::Started);
    assert!(!earlier.is_finished(), "the earlier answer is still under way");
    earlier.join().unwrap();
    assert_eq!(s.engine.view().gate, GateState::Ready);
}

#[test]
fn a_refusal_that_may_be_a_running_trial_says_nothing_about_it_without_the_plan() {
    let s = setup("trial-used-unreachable");
    s.account.set_plan_unreachable(true);
    s.answer_start(Reply::error(409, "trial_already_used"));
    assert_eq!(s.engine.start_trial(), TrialStart::NoAnswer);
    assert_eq!(s.engine.view().gate, GateState::NoPlan);
}

#[test]
fn no_answer_asks_for_the_plan_before_anything_is_said() {
    let s = setup("trial-silent");
    // Nothing started: the same press can be made again.
    for silent in [Reply::hang_up(), Reply::error(504, "gateway_timeout")] {
        s.answer_start(silent);
        assert_eq!(s.engine.start_trial(), TrialStart::NoAnswer);
        assert_eq!(s.engine.view().gate, GateState::NoPlan);
    }
    assert_eq!(s.sent(START), 2, "never sent twice by itself");

    // It did start, only the answer was lost.
    s.answer_start(Reply::hang_up());
    let account = s.account.clone();
    s.meanwhile(move || account.set_plan_state("trial"));
    assert_eq!(s.engine.start_trial(), TrialStart::Started);
    assert_eq!(s.engine.view().gate, GateState::Ready);
    assert_eq!(s.sent(START), 3);
}

#[test]
fn an_answer_for_a_session_that_moved_on_is_dropped() {
    let s = setup("trial-moved");
    let engine = s.engine.clone();
    s.meanwhile(move || {
        engine.lock();
    });
    let asked = s.sent(PLAN);
    assert_eq!(s.engine.start_trial(), TrialStart::NoAnswer);
    assert_ne!(s.engine.view().gate, GateState::Ready);
    assert_eq!(s.sent(PLAN), asked);

    // No session: nothing is sent.
    assert_ne!(s.engine.start_trial(), TrialStart::Started);
    assert_eq!(s.engine.trial_offer(), TrialOffer::Unknown);
    assert_eq!(s.sent(START), 1);
}

#[test]
fn a_second_press_while_one_is_out_sends_nothing() {
    let s = setup("trial-twice");
    let account = s.account.clone();
    s.meanwhile(move || {
        std::thread::sleep(Duration::from_millis(1500));
        account.set_plan_state("trial");
    });
    let engine = s.engine.clone();
    let first = std::thread::spawn(move || engine.start_trial());
    s.wait_for("the first press", |s| s.sent(START) == 1);
    assert_eq!(s.engine.start_trial(), TrialStart::Started);
    assert_eq!(first.join().unwrap(), TrialStart::Started);
    assert_eq!(s.sent(START), 1);
}
