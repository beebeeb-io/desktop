//! Sign-in on the real engine (`EngineSignInSource`), against the engine's fake accounts on loopback, with the
//! routes the fake account does not have answered here in the server's shape: the code step
//! (`/auth/2fa/verify`) and the step-up of a locked vault's password (`/auth/confirm-opaque-*`).
//!
//! Each test drives the source as the screens do (`begin_*`, then `poll`) and reads both the event the screen gets
//! and what the engine holds afterwards. Every account, password, code and phrase is invented. Engine handles are
//! on the process's state folder, which nothing here writes in.

use std::sync::atomic::{AtomicBool, AtomicU8};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

use beebeeb_engine::app::EngineConfig;
use beebeeb_engine::host::ChannelHost;
use beebeeb_engine::identity::TEST;
use beebeeb_engine::signin::gate::GateState as EngineGate;
use beebeeb_engine::signin::memory_store::MemoryCredentials;
use beebeeb_engine::test_api::fake_account::{FakeAccount, TEST_PHRASE, account_handler};
use beebeeb_engine::test_api::{FakeApi, Handler, Reply, Request};
use serde_json::{Value, json};

use super::*;
use crate::frames::signin::source::{NewPasswordProblem, TwoFactorProblem};

const PASSWORD: &str = "an invented password for sign-in";
const TOTP: &str = "482019";
const BACKUP: &str = "48201395";
/// A valid phrase that is not the accounts' (BIP-39's second test vector).
const OTHER_PHRASE: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow";

const ANSWERS: u8 = 0;
const RATE_LIMITED: u8 = 1;
const NO_ANSWER: u8 = 2;
const BAD_GATEWAY: u8 = 3;
const SERVER_ERROR: u8 = 4;
const UNAVAILABLE: u8 = 5;
const GATEWAY_TIMEOUT: u8 = 6;

type Source = EngineSignInSource<MemoryCredentials>;

/// A door a request waits at until the test opens it: a step that is on its way, without any timing.
#[derive(Default)]
struct Door {
    open: Mutex<bool>,
    opened: Condvar,
}

impl Door {
    fn shut(&self) {
        *self.open.lock().unwrap() = false;
    }

    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.opened.notify_all();
    }

    fn pass(&self) {
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.opened.wait(open).unwrap();
        }
    }
}

/// Two accounts on one fake. A sign-in leg goes to the account its email names (an address nobody has is refused
/// as a wrong password is); anything else to the account whose token it carries.
struct Fake {
    fake: FakeApi,
    first: Arc<FakeAccount>,
    second: Arc<FakeAccount>,
    /// The first account asks for a code after its password.
    two_factor: Arc<AtomicBool>,
    /// How the password legs, the code step and the step-up answer.
    sign_in: Arc<AtomicU8>,
    code: Arc<AtomicU8>,
    step_up: Arc<AtomicU8>,
    /// How the twelve words' proof (`/auth/verify-recovery-check`) answers.
    phrase: Arc<AtomicU8>,
    /// The code step waits here before it answers.
    code_door: Arc<Door>,
}

fn email_of(req: &Request) -> String {
    req.json()
        .get("email")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_lowercase()
}

fn refused(mode: u8) -> Option<Reply> {
    match mode {
        RATE_LIMITED => Some(Reply::error(429, "rate_limited")),
        NO_ANSWER => Some(Reply::hang_up()),
        BAD_GATEWAY => Some(Reply::error(502, "bad_gateway")),
        UNAVAILABLE => Some(Reply::error(503, "unavailable")),
        GATEWAY_TIMEOUT => Some(Reply::error(504, "gateway_timeout")),
        SERVER_ERROR => Some(Reply::error(500, "server_error")),
        _ => None,
    }
}

fn fake(tag: &str) -> Fake {
    let (first, _) = FakeAccount::register(&format!("{tag}-one@example.eu"), PASSWORD, TEST_PHRASE);
    let (second, _) = FakeAccount::register(&format!("{tag}-two@example.eu"), PASSWORD, TEST_PHRASE);
    let (first, second) = (Arc::new(first), Arc::new(second));
    let (one, two): (Handler, Handler) = (account_handler(first.clone()), account_handler(second.clone()));
    let (two_factor, sign_in, code, step_up, phrase, code_door) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU8::new(ANSWERS)),
        Arc::new(AtomicU8::new(ANSWERS)),
        Arc::new(AtomicU8::new(ANSWERS)),
        Arc::new(AtomicU8::new(ANSWERS)),
        Arc::new(Door::default()),
    );
    code_door.open();
    let (first_in, second_in) = (first.clone(), second.clone());
    let (two_factor_in, sign_in_in, code_in, step_up_in, phrase_in, door_in) = (
        two_factor.clone(),
        sign_in.clone(),
        code.clone(),
        step_up.clone(),
        phrase.clone(),
        code_door.clone(),
    );
    let fake = FakeApi::start(Arc::new(move |req: &Request| {
        let route = req.route();
        match route.as_str() {
            "POST /api/v1/opaque/login-start" | "POST /api/v1/opaque/login-finish" => {
                if let Some(reply) = refused(sign_in_in.load(Ordering::SeqCst)) {
                    return reply;
                }
                let email = email_of(req);
                let firsts = email == first_in.email;
                if !firsts && email != second_in.email {
                    // Nobody's address: answered as a wrong password, at the finish leg.
                    return if route.ends_with("start") {
                        one(req)
                    } else {
                        Reply::json(401, json!({}))
                    };
                }
                let reply = if firsts { one(req) } else { two(req) };
                let proven = route.ends_with("finish") && reply.status == 200;
                if proven && firsts && two_factor_in.load(Ordering::SeqCst) {
                    return Reply::ok(json!({ "requires_2fa": true, "partial_token": "an-invented-partial" }));
                }
                reply
            }
            "POST /api/v1/auth/2fa/verify" => {
                door_in.pass();
                if let Some(reply) = refused(code_in.load(Ordering::SeqCst)) {
                    return reply;
                }
                let body = req.json();
                let right =
                    body["partial_token"] == "an-invented-partial" && (body["code"] == TOTP || body["code"] == BACKUP);
                if right {
                    Reply::ok(json!({ "session_token": first_in.session_token }))
                } else {
                    Reply::error(401, "invalid_code")
                }
            }
            "POST /api/v1/auth/confirm-opaque-start" | "POST /api/v1/auth/confirm-opaque-finish" => {
                if let Some(reply) = refused(step_up_in.load(Ordering::SeqCst)) {
                    return reply;
                }
                let account = if req.bearer() == Some(second_in.session_token.as_str()) {
                    &second_in
                } else if req.bearer() == Some(first_in.session_token.as_str()) {
                    &first_in
                } else {
                    return Reply::error(401, "unauthorized");
                };
                if route.ends_with("start") {
                    account.opaque.login_start(&req.json())
                } else if account.opaque.login_finish(&req.json()) {
                    Reply::ok(
                        json!({ "confirmation_token": "an-invented-grant", "expires_at": "2026-01-01T00:05:00Z" }),
                    )
                } else {
                    Reply::error(401, "invalid_credentials")
                }
            }
            "POST /api/v1/auth/password-proof/start" | "POST /api/v1/auth/password-proof/finish" => {
                // The screen lock's grant-nothing proof: the step-up's OPAQUE legs, minting nothing. The finish
                // waits at the code door (a step that is on its way), and answers as the server's table does.
                if let Some(reply) = refused(step_up_in.load(Ordering::SeqCst)) {
                    return reply;
                }
                let Some(account) = [&first_in, &second_in]
                    .into_iter()
                    .find(|account| req.bearer() == Some(account.session_token.as_str()))
                else {
                    return Reply::error(401, "unauthorized");
                };
                if route.ends_with("start") {
                    account.opaque.login_start(&req.json())
                } else {
                    door_in.pass();
                    if account.opaque.login_finish(&req.json()) {
                        Reply::ok(json!({ "proven": true, "password_counter": 1 }))
                    } else {
                        Reply::error(403, "password_not_proven")
                    }
                }
            }
            "POST /api/v1/auth/verify-recovery-check" => {
                // The phrase's proof waits at the same door as the code step.
                door_in.pass();
                if let Some(reply) = refused(phrase_in.load(Ordering::SeqCst)) {
                    return reply;
                }
                if req.bearer() == Some(second_in.session_token.as_str()) {
                    two(req)
                } else {
                    one(req)
                }
            }
            _ if req.bearer() == Some(second_in.session_token.as_str()) => two(req),
            _ => one(req),
        }
    }));
    Fake {
        fake,
        first,
        second,
        two_factor,
        sign_in,
        code,
        step_up,
        phrase,
        code_door,
    }
}

fn engine_at(base: &str) -> Arc<Engine<MemoryCredentials>> {
    engine_and_store(base).0
}

/// A signed-out handle and the credential store it writes.
fn engine_and_store(base: &str) -> (Arc<Engine<MemoryCredentials>>, MemoryCredentials) {
    let store = MemoryCredentials::default();
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: "signin-test-slot".into(),
        state_dir: crate::engine_host::tests::process_state_dir(),
        api_base: base.to_string(),
    };
    let engine = Engine::open(&TEST, config, host, store.clone()).expect("the engine opens");
    engine.restore();
    (Arc::new(engine), store)
}

/// A source on a fresh signed-out handle, counting its wait down fast.
fn source(fake: &Fake) -> (Arc<Engine<MemoryCredentials>>, Source) {
    let engine = engine_at(&fake.fake.base);
    let source = EngineSignInSource::with_tick(engine.clone(), Duration::from_millis(2));
    (engine, source)
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(
            began.elapsed() < Duration::from_secs(60),
            "timed out waiting for {what}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

/// The next answer the screen gets.
fn next(source: &mut Source) -> SignInEvent {
    let began = Instant::now();
    loop {
        if let Some(event) = source.poll() {
            return event;
        }
        assert!(began.elapsed() < Duration::from_secs(60), "no answer came");
        thread::sleep(Duration::from_millis(5));
    }
}

fn requests(fake: &Fake, route: &str) -> usize {
    fake.fake.routes().iter().filter(|seen| seen.ends_with(route)).count()
}

fn words(phrase: &str) -> Vec<&str> {
    phrase.split(' ').collect()
}

/// Signed in as the first account and unlocked with the twelve words, through the source.
fn signed_in(fake: &Fake) -> (Arc<Engine<MemoryCredentials>>, Source) {
    let (engine, mut source) = source(fake);
    source.begin_sign_in(&fake.first.email, PASSWORD);
    assert_eq!(
        next(&mut source),
        SignInEvent::SignedIn(Ok(NextAfterSignIn::RecoveryPhrase))
    );
    source.begin_restore(&words(TEST_PHRASE));
    assert_eq!(
        next(&mut source),
        SignInEvent::PhraseRestored(Ok(NextAfterSignIn::Drive))
    );
    assert_eq!(source.gate(), GateState::Ready);
    (engine, source)
}

#[test]
fn the_password_the_code_and_the_twelve_words_sign_in_and_unlock() {
    let fake = fake("flow");
    fake.two_factor.store(true, Ordering::SeqCst);
    let (engine, mut source) = source(&fake);
    assert_eq!(source.gate(), GateState::SignedOut);

    source.begin_sign_in(&fake.first.email, PASSWORD);
    assert_eq!(next(&mut source), SignInEvent::SignedIn(Ok(NextAfterSignIn::TwoFactor)));
    assert_eq!(
        source.gate(),
        GateState::SignedOut,
        "nothing is signed in before the code"
    );

    // A wrong code: said as that, and the step stays.
    source.begin_two_factor("000000", CodeKind::Authenticator);
    assert_eq!(
        next(&mut source),
        SignInEvent::TwoFactor(Err(TwoFactorProblem::WrongCode))
    );
    assert_eq!(source.gate(), GateState::SignedOut);

    // The code: signed in, and this computer holds no key yet.
    source.begin_two_factor(TOTP, CodeKind::Authenticator);
    assert_eq!(
        next(&mut source),
        SignInEvent::TwoFactor(Ok(NextAfterSignIn::RecoveryPhrase))
    );
    assert_eq!(source.gate(), GateState::NeedsRecoveryPhrase);

    // Twelve valid words of another account: not this one's, nothing restored.
    source.begin_restore(&words(OTHER_PHRASE));
    assert_eq!(
        next(&mut source),
        SignInEvent::PhraseRestored(Err(PhraseProblem::WrongPhrase { bad_word: None }))
    );
    assert_eq!(source.gate(), GateState::NeedsRecoveryPhrase);

    source.begin_restore(&words(TEST_PHRASE));
    assert_eq!(
        next(&mut source),
        SignInEvent::PhraseRestored(Ok(NextAfterSignIn::Drive))
    );
    assert_eq!(source.gate(), GateState::Ready);
    assert_eq!(engine.account_email().as_deref(), Some(fake.first.email.as_str()));
    assert_eq!(source.poll(), None, "one answer per step");
}

#[test]
fn a_backup_code_passes_the_code_step() {
    let fake = fake("backup");
    fake.two_factor.store(true, Ordering::SeqCst);
    let (_engine, mut source) = source(&fake);
    source.begin_sign_in(&fake.first.email, PASSWORD);
    assert_eq!(next(&mut source), SignInEvent::SignedIn(Ok(NextAfterSignIn::TwoFactor)));
    source.begin_two_factor(BACKUP, CodeKind::Backup);
    assert_eq!(
        next(&mut source),
        SignInEvent::TwoFactor(Ok(NextAfterSignIn::RecoveryPhrase))
    );
    assert_eq!(source.gate(), GateState::NeedsRecoveryPhrase);
}

#[test]
fn a_wrong_password_and_an_address_nobody_has_get_the_same_answer_and_store_nothing() {
    let fake = fake("wrong");
    let (engine, mut source) = source(&fake);
    source.begin_sign_in(&fake.first.email, "not the password");
    let wrong_password = next(&mut source);
    source.begin_sign_in("nobody-at-all@example.eu", PASSWORD);
    let unknown_address = next(&mut source);
    assert_eq!(wrong_password, SignInEvent::SignedIn(Err(SignInProblem::Invalid)));
    assert_eq!(
        unknown_address, wrong_password,
        "the answer does not say whether the address exists"
    );
    assert_eq!(source.gate(), GateState::SignedOut);
    assert_eq!(engine.account_email(), None);
    assert_eq!(requests(&fake, "/auth/me"), 0, "no session was made");
}

#[test]
fn the_fifth_wrong_password_in_a_row_is_answered_with_the_lock_hint() {
    let fake = fake("hint");
    let (_engine, mut source) = source(&fake);
    for attempt in 1..=4 {
        source.begin_sign_in(&fake.first.email, "not the password");
        assert_eq!(
            next(&mut source),
            SignInEvent::SignedIn(Err(SignInProblem::Invalid)),
            "attempt {attempt}"
        );
    }
    source.begin_sign_in(&fake.first.email, "not the password");
    assert_eq!(next(&mut source), SignInEvent::SignedIn(Err(SignInProblem::LockedHint)));
    assert_eq!(source.gate(), GateState::SignedOut);
    // The right password still signs in (the hint is this app's count, not the server's verdict), and the count
    // starts again.
    source.begin_sign_in(&fake.first.email, PASSWORD);
    assert_eq!(
        next(&mut source),
        SignInEvent::SignedIn(Ok(NextAfterSignIn::RecoveryPhrase))
    );
}

#[test]
fn a_server_that_does_not_answer_is_offline_at_every_step() {
    let fake = fake("offline");
    fake.two_factor.store(true, Ordering::SeqCst);
    let (_engine, mut source) = source(&fake);
    fake.sign_in.store(NO_ANSWER, Ordering::SeqCst);
    source.begin_sign_in(&fake.first.email, PASSWORD);
    assert_eq!(next(&mut source), SignInEvent::SignedIn(Err(SignInProblem::Offline)));
    fake.sign_in.store(ANSWERS, Ordering::SeqCst);

    source.begin_sign_in(&fake.first.email, PASSWORD);
    assert_eq!(next(&mut source), SignInEvent::SignedIn(Ok(NextAfterSignIn::TwoFactor)));
    fake.code.store(NO_ANSWER, Ordering::SeqCst);
    source.begin_two_factor(TOTP, CodeKind::Authenticator);
    assert_eq!(
        next(&mut source),
        SignInEvent::TwoFactor(Err(TwoFactorProblem::Offline))
    );
    assert_eq!(source.gate(), GateState::SignedOut);
    // The step is still there: the same code passes once the server answers.
    fake.code.store(ANSWERS, Ordering::SeqCst);
    source.begin_two_factor(TOTP, CodeKind::Authenticator);
    assert_eq!(
        next(&mut source),
        SignInEvent::TwoFactor(Ok(NextAfterSignIn::RecoveryPhrase))
    );
}

/// The 2026-12-14 real run: the proxy in front of the API answered 502, and the screen said "We couldn't sign you
/// in" after 46 s. A gateway is "Beebeeb can't be reached" and a refused connection and a hang-up are the offline
/// words, promptly; the API's own 500 keeps the generic words; a wrong password stays a wrong password.
#[test]
fn an_unreachable_server_is_offline_within_seconds_and_never_a_wrong_password() {
    let fake = fake("gateway");
    let (_engine, mut source) = source(&fake);
    for (mode, said) in [
        (BAD_GATEWAY, SignInProblem::Unreachable),
        (NO_ANSWER, SignInProblem::Offline),
    ] {
        fake.sign_in.store(mode, Ordering::SeqCst);
        let began = Instant::now();
        source.begin_sign_in(&fake.first.email, PASSWORD);
        assert_eq!(next(&mut source), SignInEvent::SignedIn(Err(said)));
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "mode {mode}: {:?}",
            began.elapsed()
        );
    }
    fake.sign_in.store(SERVER_ERROR, Ordering::SeqCst);
    source.begin_sign_in(&fake.first.email, PASSWORD);
    assert_eq!(next(&mut source), SignInEvent::SignedIn(Err(SignInProblem::Other)));
    fake.sign_in.store(ANSWERS, Ordering::SeqCst);
    source.begin_sign_in(&fake.first.email, "not the password at all");
    assert_eq!(next(&mut source), SignInEvent::SignedIn(Err(SignInProblem::Invalid)));
    assert_eq!(source.gate(), GateState::SignedOut);
}

/// Fix-all 2, item 15b (run 2 and run 3): a gateway or proxy in front of the API that answers 502, 503 or 504 means
/// this computer is online and Beebeeb cannot be reached: ONE problem at every step that asks the server (the
/// password, the code, the twelve words), promptly, said as that and never as the generic failure or as "offline". A
/// request that got no answer at all (a hang-up here) stays "offline", and the API's own 500 stays the generic failure.
/// The twelve words' step read a gateway's answer as a failed check ("The master key check didn't finish") until now.
#[test]
fn a_gateway_that_says_the_api_is_down_is_unreachable_at_the_password_the_code_and_the_twelve_words() {
    for (mode, what, unreachable) in [
        (BAD_GATEWAY, "a 502", true),
        (UNAVAILABLE, "a 503", true),
        (GATEWAY_TIMEOUT, "a 504", true),
        (NO_ANSWER, "a hang-up", false),
    ] {
        let (password, code, phrase) = if unreachable {
            (
                SignInProblem::Unreachable,
                TwoFactorProblem::Unreachable,
                PhraseProblem::Unreachable,
            )
        } else {
            (
                SignInProblem::Offline,
                TwoFactorProblem::Offline,
                PhraseProblem::Offline,
            )
        };
        let fake = fake("no-answer");
        fake.two_factor.store(true, Ordering::SeqCst);
        let (_engine, mut source) = source(&fake);
        // The password's two legs.
        fake.sign_in.store(mode, Ordering::SeqCst);
        let began = Instant::now();
        source.begin_sign_in(&fake.first.email, PASSWORD);
        assert_eq!(
            next(&mut source),
            SignInEvent::SignedIn(Err(password)),
            "{what}: the password"
        );
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "{what}: {:?}",
            began.elapsed()
        );
        fake.sign_in.store(ANSWERS, Ordering::SeqCst);
        // The code.
        source.begin_sign_in(&fake.first.email, PASSWORD);
        assert_eq!(next(&mut source), SignInEvent::SignedIn(Ok(NextAfterSignIn::TwoFactor)));
        fake.code.store(mode, Ordering::SeqCst);
        source.begin_two_factor(TOTP, CodeKind::Authenticator);
        assert_eq!(next(&mut source), SignInEvent::TwoFactor(Err(code)), "{what}: the code");
        fake.code.store(ANSWERS, Ordering::SeqCst);
        source.begin_two_factor(TOTP, CodeKind::Authenticator);
        assert_eq!(
            next(&mut source),
            SignInEvent::TwoFactor(Ok(NextAfterSignIn::RecoveryPhrase))
        );
        // The twelve words ("Set up this device"): the proof of the key is asked of the server.
        fake.phrase.store(mode, Ordering::SeqCst);
        source.begin_restore(&words(TEST_PHRASE));
        assert_eq!(
            next(&mut source),
            SignInEvent::PhraseRestored(Err(phrase)),
            "{what}: the twelve words"
        );
        assert_eq!(
            source.gate(),
            GateState::NeedsRecoveryPhrase,
            "{what}: nothing was unlocked"
        );
        // The server's own 500 is its answer: the check did not finish, which the step says as that.
        fake.phrase.store(SERVER_ERROR, Ordering::SeqCst);
        source.begin_restore(&words(TEST_PHRASE));
        assert_eq!(
            next(&mut source),
            SignInEvent::PhraseRestored(Err(PhraseProblem::Other)),
            "{what}: a 500 stays the generic failure"
        );
        // And once the server answers, the same words open.
        fake.phrase.store(ANSWERS, Ordering::SeqCst);
        source.begin_restore(&words(TEST_PHRASE));
        assert_eq!(
            next(&mut source),
            SignInEvent::PhraseRestored(Ok(NextAfterSignIn::Drive)),
            "{what}: the same words open once the server answers"
        );
    }
}

#[test]
fn a_server_that_is_not_listening_is_offline_within_seconds() {
    let base = {
        let gone = fake("gone");
        gone.fake.base.clone()
    };
    let engine = engine_at(&base);
    let mut source = EngineSignInSource::with_tick(engine, Duration::from_millis(2));
    let began = Instant::now();
    source.begin_sign_in("anna@example.eu", PASSWORD);
    assert_eq!(next(&mut source), SignInEvent::SignedIn(Err(SignInProblem::Offline)));
    assert!(began.elapsed() < Duration::from_secs(5));
}

#[test]
fn too_many_tries_is_said_with_the_servers_wait_and_counted_down_to_zero() {
    let fake = fake("limit");
    fake.two_factor.store(true, Ordering::SeqCst);
    let (_engine, mut source) = source(&fake);
    fake.sign_in.store(RATE_LIMITED, Ordering::SeqCst);
    source.begin_sign_in(&fake.first.email, PASSWORD);
    assert_eq!(
        next(&mut source),
        SignInEvent::SignedIn(Err(SignInProblem::RateLimited { seconds: 30 }))
    );
    let mut ticks = Vec::new();
    while ticks.last() != Some(&0) {
        match next(&mut source) {
            SignInEvent::RetryAfter { seconds } => ticks.push(seconds),
            other => panic!("only the countdown answers here, not {other:?}"),
        }
    }
    assert_eq!(
        ticks,
        (0..30).rev().collect::<Vec<u32>>(),
        "every second, down to the end"
    );
    thread::sleep(Duration::from_millis(20));
    assert_eq!(source.poll(), None, "the countdown ended");

    // The code step's limit has no seconds: said as a limit, not as a wrong code.
    fake.sign_in.store(ANSWERS, Ordering::SeqCst);
    source.begin_sign_in(&fake.first.email, PASSWORD);
    assert_eq!(next(&mut source), SignInEvent::SignedIn(Ok(NextAfterSignIn::TwoFactor)));
    fake.code.store(RATE_LIMITED, Ordering::SeqCst);
    source.begin_two_factor(TOTP, CodeKind::Authenticator);
    assert_eq!(
        next(&mut source),
        SignInEvent::TwoFactor(Err(TwoFactorProblem::RateLimited))
    );
}

#[test]
fn another_account_signs_in_after_the_first_and_gets_only_its_own_session() {
    let fake = fake("other");
    let (engine, mut source) = signed_in(&fake);
    // One account at a time: a second sign-in is refused while the first is signed in, and changes nothing.
    source.begin_sign_in(&fake.second.email, PASSWORD);
    assert_eq!(next(&mut source), SignInEvent::SignedIn(Err(SignInProblem::Other)));
    assert_eq!(engine.user_id().as_deref(), Some(fake.first.user_id.as_str()));

    engine.sign_out_keeping_local_data().expect("signed out");
    assert_eq!(source.gate(), GateState::SignedOut);
    source.begin_sign_in(&fake.second.email, PASSWORD);
    assert_eq!(
        next(&mut source),
        SignInEvent::SignedIn(Ok(NextAfterSignIn::RecoveryPhrase))
    );
    assert_eq!(engine.user_id().as_deref(), Some(fake.second.user_id.as_str()));
    assert_eq!(engine.account_email().as_deref(), Some(fake.second.email.as_str()));
    source.begin_restore(&words(TEST_PHRASE));
    assert_eq!(
        next(&mut source),
        SignInEvent::PhraseRestored(Ok(NextAfterSignIn::Drive))
    );
    assert_eq!(source.gate(), GateState::Ready);
    assert_eq!(
        source.poll(),
        None,
        "nothing of the first account's steps is left to answer"
    );
}

#[test]
fn leaving_the_code_step_drops_its_answer_and_a_code_that_had_not_been_sent_yet() {
    let fake = fake("leave");
    fake.two_factor.store(true, Ordering::SeqCst);
    let (engine, mut source) = source(&fake);
    source.begin_sign_in(&fake.first.email, PASSWORD);
    assert_eq!(next(&mut source), SignInEvent::SignedIn(Ok(NextAfterSignIn::TwoFactor)));

    // The right code is at the server and not answered yet; a second press waits behind it; then the person
    // goes back.
    fake.code_door.shut();
    source.begin_two_factor(TOTP, CodeKind::Authenticator);
    wait_until("the code to be sent", || requests(&fake, "/auth/2fa/verify") == 1);
    source.begin_two_factor(TOTP, CodeKind::Authenticator);
    source.discard_partial_sign_in();
    fake.code_door.open();

    // The first code's sign-in finished at the server, so the engine signs that session out again; the second
    // code is never sent; neither answer reaches the screen.
    wait_until("the session to be signed out", || requests(&fake, "/auth/logout") == 1);
    wait_until("the gate to close", || source.gate() == GateState::SignedOut);
    assert_eq!(
        requests(&fake, "/auth/2fa/verify"),
        1,
        "a step that was left is not started"
    );
    assert_eq!(source.poll(), None, "an answer of a step that was left is dropped");
    assert_eq!(engine.account_email(), None);
}

#[test]
fn a_code_that_was_waiting_behind_another_when_the_person_left_is_never_sent() {
    let fake = fake("queued");
    fake.two_factor.store(true, Ordering::SeqCst);
    let (engine, mut source) = source(&fake);
    source.begin_sign_in(&fake.first.email, PASSWORD);
    assert_eq!(next(&mut source), SignInEvent::SignedIn(Ok(NextAfterSignIn::TwoFactor)));

    // A wrong code is at the server (it keeps the step); the right one waits behind it; the person goes back.
    fake.code_door.shut();
    source.begin_two_factor("000000", CodeKind::Authenticator);
    wait_until("the code to be sent", || requests(&fake, "/auth/2fa/verify") == 1);
    source.begin_two_factor(TOTP, CodeKind::Authenticator);
    source.discard_partial_sign_in();
    // The next thing asked runs after all of it: its answer says the earlier jobs are done.
    source.begin_sign_in(&fake.second.email, PASSWORD);
    fake.code_door.open();
    assert_eq!(
        next(&mut source),
        SignInEvent::SignedIn(Ok(NextAfterSignIn::RecoveryPhrase))
    );

    assert_eq!(
        requests(&fake, "/auth/2fa/verify"),
        1,
        "the waiting code was never sent"
    );
    assert_eq!(requests(&fake, "/auth/logout"), 0, "so nobody was signed in by it");
    assert_eq!(engine.user_id().as_deref(), Some(fake.second.user_id.as_str()));
}

/// Back wins over a restore that is on its way: the twelve words are right and their proof is at the server when
/// the person goes back. The restore finishes (it holds the engine's turn), and its result is undone before
/// anything else runs: no key stays in the credential store, no vault is open, the session is ended at the server.
#[test]
fn going_back_while_the_twelve_words_are_being_proven_leaves_no_key_and_no_open_vault() {
    let fake = fake("undo");
    let (engine, store) = engine_and_store(&fake.fake.base);
    let mut source = EngineSignInSource::with_tick(engine.clone(), Duration::from_millis(2));
    source.begin_sign_in(&fake.first.email, PASSWORD);
    assert_eq!(
        next(&mut source),
        SignInEvent::SignedIn(Ok(NextAfterSignIn::RecoveryPhrase))
    );
    assert!(!store.is_empty(), "the session is stored");

    fake.code_door.shut();
    source.begin_restore(&words(TEST_PHRASE));
    wait_until("the proof to be at the server", || {
        requests(&fake, "/auth/verify-recovery-check") == 1
    });
    source.discard_partial_sign_in();
    // The next thing asked runs after all of it: its answer says the earlier jobs are done.
    source.begin_sign_in(&fake.second.email, "not the password");
    fake.code_door.open();
    assert_eq!(next(&mut source), SignInEvent::SignedIn(Err(SignInProblem::Invalid)));

    assert_eq!(source.gate(), GateState::SignedOut, "not signed in, not open");
    assert!(store.is_empty(), "no token and no key stay on this computer");
    assert!(engine.keys_for_engine_start().is_err());
    assert_eq!(engine.account_email(), None);
    assert_eq!(
        requests(&fake, "/auth/logout"),
        1,
        "the session was ended at the server"
    );
    assert_eq!(source.poll(), None, "the restore's answer never reaches a screen");
}

/// A session that could not be ended is said to the window, in the channel, whatever step is current.
#[test]
fn a_session_that_could_not_be_ended_is_said_to_the_window() {
    let fake = fake("still");
    let (_engine, mut source) = source(&fake);
    still_signed_in(&source.answers);
    source.discard_partial_sign_in();
    assert_eq!(source.poll(), Some(SignInEvent::StillSignedIn));
}

/// A wait of no seconds is ended at once (the form must not stay off for "0 seconds").
#[test]
fn a_wait_of_no_seconds_is_over_at_once() {
    let fake = fake("zero");
    let (engine, mut source) = source(&fake);
    count_down(&engine, &source.answers, &source.attempts, 0, source.tick);
    assert_eq!(source.poll(), Some(SignInEvent::RetryAfter { seconds: 0 }));
    assert_eq!(source.poll(), None);
}

#[test]
fn going_back_from_the_twelve_words_signs_out_so_another_account_can_sign_in() {
    let fake = fake("back");
    let (engine, mut source) = source(&fake);
    source.begin_sign_in(&fake.first.email, PASSWORD);
    assert_eq!(
        next(&mut source),
        SignInEvent::SignedIn(Ok(NextAfterSignIn::RecoveryPhrase))
    );
    assert_eq!(engine.view().gate, EngineGate::NeedsRecoveryPhrase);

    source.discard_partial_sign_in();
    // Asked at once, before the engine took its turn: the sign-in waits behind the sign-out.
    source.begin_sign_in(&fake.second.email, PASSWORD);
    assert_eq!(
        next(&mut source),
        SignInEvent::SignedIn(Ok(NextAfterSignIn::RecoveryPhrase))
    );
    assert_eq!(engine.user_id().as_deref(), Some(fake.second.user_id.as_str()));
    assert_eq!(
        requests(&fake, "/auth/logout"),
        1,
        "the first session was ended at the server"
    );
}

#[test]
fn what_is_not_bound_answers_its_screens_refusal_at_once_and_asks_the_server_nothing() {
    let fake = fake("unbound");
    let (_engine, mut source) = source(&fake);
    assert_eq!(source.shared_session(), None);
    assert!(source.sign_up_available(), "sign-up is bound (owner ruling 2026-11-14)");
    // The recovery with the twelve words, its new password, the device request and the passkey sign-in are bound:
    // `the_recovery_and_the_device_request_are_bound_and_answer_from_the_engine` below, and `passkeys_tests`.
    source.begin_hello();
    assert_eq!(source.poll(), Some(SignInEvent::Hello(HelloOutcome::Cancelled)));
    // Leaving a step does not drop these: they belong to no step that can be left.
    source.begin_hello();
    source.discard_partial_sign_in();
    assert_eq!(source.poll(), Some(SignInEvent::Hello(HelloOutcome::Cancelled)));
    assert_eq!(fake.fake.routes().len(), 0, "nothing was asked of the server");
}

/// The recovery's two steps and the device request are bound (slices K6 and K5): the in-app doors are drawn, and
/// each call is a step of the engine that answers later, through the channel, never the at-once refusal of a call
/// that is not bound. The words reach the server only as core's check (the recovery's own tests), the device request
/// opens its socket at the server, and a new password with no recovery held is refused by the engine, which sends
/// nothing for it.
#[test]
fn the_recovery_and_the_device_request_are_bound_and_answer_from_the_engine() {
    let fake = fake("bound");
    let (_engine, mut source) = source(&fake);
    assert!(source.in_app_doors_available(), "both doors are drawn");

    source.begin_set_password("an invented new password");
    assert_eq!(
        next(&mut source),
        SignInEvent::PasswordSet(Err(NewPasswordProblem::Ended)),
        "no recovery is held: the engine refuses, and the screen says the recovery ended"
    );
    assert_eq!(
        fake.fake.routes().len(),
        0,
        "and a refused new password asks the server nothing"
    );

    source.begin_recovery_verify(&fake.first.email, &words(TEST_PHRASE));
    assert!(
        matches!(next(&mut source), SignInEvent::RecoveryPhraseVerified(_)),
        "the engine answers the words"
    );
    assert!(
        requests(&fake, "/onboarding") >= 1,
        "the engine read the server's numbers for the new password: {:?}",
        fake.fake.routes()
    );

    source.begin_device_request();
    assert!(
        matches!(next(&mut source), SignInEvent::DeviceRequested(Err(_))),
        "the fake has no device socket: the request ends before a code"
    );
    assert!(
        requests(&fake, "/auth/cli") >= 1,
        "the request went to the server's device socket: {:?}",
        fake.fake.routes()
    );
}

#[test]
fn a_secret_reaches_the_engine_as_it_was_typed_and_the_words_as_one_phrase() {
    assert_eq!(secret(PASSWORD).as_str(), PASSWORD);
    assert_eq!(phrase_of(&words(TEST_PHRASE)).as_str(), TEST_PHRASE);
    assert_eq!(phrase_of(&[]).as_str(), "");
}

// The two-level lock through this source: Windows Hello for a locked screen, the password for either level.
#[path = "signin_lock_tests.rs"]
mod lock;
