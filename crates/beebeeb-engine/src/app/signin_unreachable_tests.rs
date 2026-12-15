//! A sign-in while the API cannot be reached, said promptly and never as a wrong password or the generic failure: a
//! gateway's 502/503/504 is "Beebeeb can't be reached" (fix-all 2, item 15: this computer is online, the API behind
//! the gateway is down), a refused connection or a hang-up is "offline" (no answer at all). The API's own 500 keeps
//! the generic answer, a wrong password stays a wrong password. Fake API on loopback; every name is invented.

use std::sync::Arc;
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use super::super::{Engine, EngineConfig};
use crate::host::ChannelHost;
use crate::identity::TEST;
use crate::signin::gate::SignInProblem;
use crate::signin::memory_store::MemoryCredentials;
use crate::test_api::fake_account::{FakeAccount, TEST_PHRASE, account_handler};
use crate::test_api::{FakeApi, Handler, Reply, Request};

const PASSWORD: &str = "an invented password for the gateway";
const BOUND: Duration = Duration::from_secs(5);

fn engine(base: &str, slot: &str) -> Engine<MemoryCredentials> {
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: format!("signin-unreachable-{slot}"),
        state_dir: crate::state_paths::init_for_test(),
        api_base: base.to_string(),
    };
    let engine = Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the engine opens");
    engine.restore();
    engine
}

/// Signs in against a fake that answers the sign-in routes with `reply` (None: the account's own answers).
fn sign_in(slot: &str, password: &str, reply: Option<fn() -> Reply>) -> (Result<(), SignInProblem>, Duration) {
    let (account, _) = FakeAccount::register(&format!("{slot}@example.eu"), PASSWORD, TEST_PHRASE);
    let account = Arc::new(account);
    let rest = account_handler(account.clone());
    let handler: Handler = Arc::new(move |req: &Request| match (reply, req.route().as_str()) {
        (Some(reply), "POST /api/v1/opaque/login-start") => reply(),
        _ => rest(req),
    });
    let api = FakeApi::start(handler);
    let engine = engine(&api.base, slot);
    let began = Instant::now();
    let result = engine
        .sign_in_password(&account.email, Zeroizing::new(password.to_string()))
        .map(|_| ());
    (result, began.elapsed())
}

#[test]
fn a_gateway_answering_502_503_504_is_unreachable_at_once() {
    for (slot, reply) in [
        ("g502", (|| Reply::error(502, "bad_gateway")) as fn() -> Reply),
        ("g503", || Reply::error(503, "unavailable")),
        ("g504", || Reply::error(504, "gateway_timeout")),
    ] {
        let (result, took) = sign_in(slot, PASSWORD, Some(reply));
        assert_eq!(result, Err(SignInProblem::Unreachable), "{slot}");
        assert!(took < BOUND, "{slot}: took {took:?}");
    }
}

#[test]
fn a_hang_up_is_offline() {
    let (result, took) = sign_in("hangup", PASSWORD, Some(Reply::hang_up));
    assert_eq!(result, Err(SignInProblem::Offline));
    assert!(took < BOUND);
}

#[test]
fn a_connection_that_is_refused_is_offline() {
    // A port nothing listens on: the fake is started, its port taken, and it is dropped.
    let base = {
        let api = FakeApi::start(Arc::new(|_: &Request| Reply::hang_up()));
        api.base.clone()
    };
    let engine = engine(&base, "refused");
    let began = Instant::now();
    let result = engine.sign_in_password("anna@example.eu", Zeroizing::new(PASSWORD.to_string()));
    assert_eq!(result, Err(SignInProblem::Offline));
    assert!(began.elapsed() < BOUND);
}

#[test]
fn the_apis_own_500_keeps_the_generic_answer_and_a_wrong_password_stays_wrong() {
    let (result, _) = sign_in("s500", PASSWORD, Some(|| Reply::error(500, "server_error")));
    assert_eq!(result, Err(SignInProblem::Other));
    let (result, _) = sign_in("wrong", "not the password at all", None);
    assert_eq!(result, Err(SignInProblem::Invalid));
}
