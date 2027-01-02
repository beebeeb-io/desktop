//! The account sections on the real engine (`EngineAccountSource`), against the engine's fake accounts on
//! loopback with the account routes added here (the display name, the plan, the sessions and their sign-outs):
//! the fake and its helpers, what Account and Devices and sessions draw, every way a read can fail, a session
//! Beebeeb or the engine ended, another account, and the engine's own calls. The sign-outs are in
//! `account_tests_sign_out.rs`, the running app's window in `account_tests_window.rs`. Every name is invented.

use std::sync::atomic::{AtomicU8, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::frames::account::source::DeviceKind;
use beebeeb_engine::account_dto::Subscription;
use beebeeb_engine::app::EngineConfig;
use beebeeb_engine::host::ChannelHost;
use beebeeb_engine::identity::TEST;
use beebeeb_engine::signin::memory_store::MemoryCredentials;
use beebeeb_engine::test_api::fake_account::{FakeAccount, TEST_PHRASE, account_handler};
use beebeeb_engine::test_api::{FakeApi, Handler, Reply, Request};
use chrono::DateTime;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::*;

#[path = "app_lock_tests.rs"]
mod app_lock;
#[path = "account_bound_tests.rs"]
mod bound;
#[path = "account_tests_engine.rs"]
mod engine;
#[path = "account_kept_keys_tests.rs"]
mod kept_keys;
#[path = "account_tests_security.rs"]
mod security;
#[path = "account_tests_sign_out.rs"]
mod sign_out;
#[path = "account_tests_toasts.rs"]
mod toasts;
#[path = "account_tests_window.rs"]
mod window;

const PASSWORD: &str = "an invented password for the account";
const FIRST: &str = "account-first@example.eu";
const SECOND: &str = "account-second@example.eu";
const FIRST_NAME: &str = "Invented Person";
const PHONE: &str = "An invented phone";
const BROWSER: &str = "An invented browser";
const THIS_PC: &str = "An invented PC";

const ANSWER: u8 = 0;
const SERVER_ERROR: u8 = 1;
const SESSION_ENDED: u8 = 2;
const EMPTY: u8 = 3;
const UNREADABLE: u8 = 4;
const DROP_CONNECTION: u8 = 5;
/// A sign-out only: Beebeeb takes it, and a gateway in front answers 502.
const TAKEN_BEHIND_A_502: u8 = 6;
/// A sign-out only: something in front of Beebeeb answers 404, and the session stands.
const A_404_THAT_ENDED_NOTHING: u8 = 7;

/// What Beebeeb answers to the Security page's two reads, as the server's own tests pin them
/// (`beebeeb-api/tests/it/account_device_security_shapes.rs`, C1 and C3): the engine's contract fixtures, so the page's
/// values here come from the same bodies the engine's contract tests decode.
const SCORE_BODY: &str = include_str!("../../../../crates/beebeeb-engine/tests/fixtures/security-score-api.json");
const SECURITY_BODY: &str = include_str!("../../../../crates/beebeeb-engine/tests/fixtures/security-api.json");
const SCORE_BODY_EVERYTHING: &str =
    include_str!("../../../../crates/beebeeb-engine/tests/fixtures/security-score-api-everything.json");
const SECURITY_BODY_NO_DATE: &str =
    include_str!("../../../../crates/beebeeb-engine/tests/fixtures/security-api-no-date.json");

struct Person {
    account: Arc<FakeAccount>,
    phrase: String,
    name: Option<&'static str>,
    sessions: Mutex<Vec<Value>>,
}

/// One fake API for two accounts, with the account routes; the accounts' own handlers answer the rest.
struct Server {
    fake: FakeApi,
    people: [Arc<Person>; 2],
    /// How the display name and the sessions list answer.
    read_mode: Arc<AtomicU8>,
    /// How the display name alone answers (when `read_mode` answers).
    name_mode: Arc<AtomicU8>,
    plan_mode: Arc<AtomicU8>,
    /// The plan's `status`, as Beebeeb names it.
    plan_status: Arc<Mutex<&'static str>>,
    /// What Beebeeb says about the plan being one nothing is charged for (`is_mock`); `None`: it does not say.
    plan_mock: Arc<Mutex<Option<bool>>>,
    /// Sign-outs of these sessions are answered 500, whatever `change_mode` says.
    refused_ids: Arc<Mutex<Vec<&'static str>>>,
    /// The status they are answered with (500 at the start).
    refused_with: Arc<AtomicU16>,
    /// How a sign-out answers.
    change_mode: Arc<AtomicU8>,
    read_delay_ms: Arc<AtomicU64>,
    change_delay_ms: Arc<AtomicU64>,
    /// How long a password proof's last leg waits before the accounts' handler answers it (app lock's password step).
    proof_delay_ms: Arc<AtomicU64>,
    /// Every session id a DELETE named, in order, and how many times "all others" was asked.
    deleted: Arc<Mutex<Vec<String>>>,
    revoked_all: Arc<AtomicU64>,
    /// Runs once, while the next sessions list is being answered (the call is under way).
    during_read: Hook,
    /// Two-factor as each person's profile marks it. `None`: the profile does not say (the accounts' own
    /// handler answers, without the mark). A profile that says is as slow as `read_delay_ms`.
    two_factor: Arc<Mutex<[Option<bool>; 2]>>,
    /// Runs once, before the next sessions list that is asked to fail is answered.
    during_failed_read: Hook,
    /// The PC is offline: every request is dropped unanswered (counted in `routes`, answered for nothing).
    offline: Arc<std::sync::atomic::AtomicBool>,
    /// How `GET /account/security-score` and `GET /account/security` answer (the Security page's own read).
    score_mode: Arc<AtomicU8>,
    security_mode: Arc<AtomicU8>,
    /// The bodies they answer with, one per person: the fixtures of the engine's contract tests.
    score_body: Arc<Mutex<[Value; 2]>>,
    security_body: Arc<Mutex<[Value; 2]>>,
    /// How long both wait before they answer.
    security_delay_ms: Arc<AtomicU64>,
}

fn sessions_of_the_first() -> Vec<Value> {
    let ago = |minutes: i64| (Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339();
    vec![
        json!({ "id": "s-this", "device_name": THIS_PC, "device_kind": "desktop", "country_code": "nl",
                "last_active_at": ago(0), "created_at": ago(900), "is_current": true }),
        json!({ "id": "s-phone", "device_name": PHONE, "device_kind": "ios", "country_code": "DE",
                "last_active_at": ago(12), "created_at": ago(900), "is_current": false }),
        json!({ "id": "s-web", "device_name": BROWSER, "device_kind": "web", "country_code": "an-invented-city",
                "last_active_at": null, "created_at": ago(900), "is_current": false }),
    ]
}

fn person(email: &str, name: Option<&'static str>, sessions: Vec<Value>) -> Arc<Person> {
    let (account, phrase) = FakeAccount::register(email, PASSWORD, TEST_PHRASE);
    Arc::new(Person {
        account: Arc::new(account),
        phrase,
        name,
        sessions: Mutex::new(sessions),
    })
}

fn failed(mode: u8) -> Option<Reply> {
    match mode {
        SERVER_ERROR => Some(Reply::json(500, json!({ "error": "a server body" }))),
        SESSION_ENDED => Some(Reply::json(401, json!({ "error": "a server body" }))),
        UNREADABLE => Some(Reply::ok(json!("not the expected shape"))),
        DROP_CONNECTION => Some(Reply::empty(0)),
        _ => None,
    }
}

fn server() -> Server {
    let people = [
        person(FIRST, Some(FIRST_NAME), sessions_of_the_first()),
        person(
            SECOND,
            None,
            vec![
                json!({ "id": "t-this", "device_name": "Another invented PC", "device_kind": "desktop",
                         "country_code": "FI", "last_active_at": null, "is_current": true }),
            ],
        ),
    ];
    let rest: [Handler; 2] = [
        account_handler(people[0].account.clone()),
        account_handler(people[1].account.clone()),
    ];
    let (read_mode, plan_mode, change_mode) = (
        Arc::new(AtomicU8::new(ANSWER)),
        Arc::new(AtomicU8::new(ANSWER)),
        Arc::new(AtomicU8::new(ANSWER)),
    );
    let (read_delay_ms, change_delay_ms) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let (name_mode, plan_status) = (Arc::new(AtomicU8::new(ANSWER)), Arc::new(Mutex::new("active")));
    let (name_in, status_in) = (name_mode.clone(), plan_status.clone());
    let plan_mock = Arc::new(Mutex::new(Some(false)));
    let refused_ids: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let (mock_in, refused_in) = (plan_mock.clone(), refused_ids.clone());
    let refused_with = Arc::new(AtomicU16::new(500));
    let refused_with_in = refused_with.clone();
    let (deleted, revoked_all) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicU64::new(0)));
    let proof_delay_ms = Arc::new(AtomicU64::new(0));
    let proof_delay_in = proof_delay_ms.clone();
    let (people_in, read_in, plan_in, change_in, read_delay_in, change_delay_in, deleted_in, revoked_in) = (
        people.clone(),
        read_mode.clone(),
        plan_mode.clone(),
        change_mode.clone(),
        read_delay_ms.clone(),
        change_delay_ms.clone(),
        deleted.clone(),
        revoked_all.clone(),
    );
    let during_read: Hook = Arc::new(Mutex::new(None));
    let during_read_in = during_read.clone();
    let during_failed_read: Hook = Arc::new(Mutex::new(None));
    let during_failed_in = during_failed_read.clone();
    let signing_in_second = Mutex::new(false);
    let two_factor: Arc<Mutex<[Option<bool>; 2]>> = Arc::new(Mutex::new([None, None]));
    let two_factor_in = two_factor.clone();
    let offline: Arc<std::sync::atomic::AtomicBool> = Arc::default();
    let offline_in = offline.clone();
    let (score_mode, security_mode) = (Arc::new(AtomicU8::new(ANSWER)), Arc::new(AtomicU8::new(ANSWER)));
    let (score_mode_in, security_mode_in) = (score_mode.clone(), security_mode.clone());
    let body = |text: &str| serde_json::from_str::<Value>(text).expect("a fixture is JSON");
    let score_body = Arc::new(Mutex::new([body(SCORE_BODY), body(SCORE_BODY)]));
    let security_body = Arc::new(Mutex::new([body(SECURITY_BODY), body(SECURITY_BODY)]));
    let (score_body_in, security_body_in) = (score_body.clone(), security_body.clone());
    let security_delay_ms = Arc::new(AtomicU64::new(0));
    let security_delay_in = security_delay_ms.clone();
    let fake = FakeApi::start(Arc::new(move |req: &Request| {
        if offline_in.load(Ordering::SeqCst) {
            return failed(DROP_CONNECTION).expect("a dropped connection");
        }
        let who = match req.bearer() {
            Some(token) => usize::from(token == people_in[1].account.session_token),
            None => {
                let mut second = signing_in_second.lock().unwrap();
                if let Some(email) = req.json().get("email").and_then(|email| email.as_str()) {
                    *second = email == SECOND;
                }
                usize::from(*second)
            }
        };
        let person = &people_in[who];
        let route = req.route();
        let (read, plan, change) = (
            read_in.load(Ordering::SeqCst),
            plan_in.load(Ordering::SeqCst),
            change_in.load(Ordering::SeqCst),
        );
        let authed = req.bearer() == Some(person.account.session_token.as_str());
        match route.as_str() {
            // Who is signed in: the accounts' own handler answers it, unless a read is asked to fail.
            "GET /api/v1/auth/me" if authed && failed(read).is_some() => failed(read).expect("checked"),
            // A session that Beebeeb ended is ended for every call, `GET /auth/me` too: it is the question that
            // confirms a 401 of any call (review of drive-complete-mac-271).
            "GET /api/v1/auth/me"
                if authed
                    && [
                        name_in.load(Ordering::SeqCst),
                        plan,
                        change,
                        score_mode_in.load(Ordering::SeqCst),
                        security_mode_in.load(Ordering::SeqCst),
                    ]
                    .contains(&SESSION_ENDED) =>
            {
                failed(SESSION_ENDED).expect("checked")
            }
            "GET /api/v1/auth/me" if authed && two_factor_in.lock().unwrap()[who].is_some() => {
                let on = two_factor_in.lock().unwrap()[who];
                std::thread::sleep(Duration::from_millis(read_delay_in.load(Ordering::SeqCst)));
                Reply::ok(json!({
                    "user_id": person.account.user_id, "email": person.account.email, "email_verified": true,
                    "created_at": "2025-01-01T00:00:00Z", "role": "user", "totp_enabled": on,
                }))
            }
            "GET /api/v1/me/profile" => failed(read)
                .or_else(|| failed(name_in.load(Ordering::SeqCst)))
                .unwrap_or_else(|| {
                    if !authed {
                        return Reply::json(401, json!({}));
                    }
                    Reply::ok(json!({ "username": null, "display_name": person.name }))
                }),
            "GET /api/v1/billing/subscription" if authed => failed(plan).unwrap_or_else(|| {
                let first = who == 0;
                Reply::ok(json!({
                    // What the sign-in gate reads.
                    "plan_name": "Pro", "storage_limit_bytes": person.account.quota_bytes,
                    // What the Account pane reads.
                    "plan": "personal", "billing_cycle": "yearly", "status": *status_in.lock().unwrap(), "seats": 1,
                    "region": "eu",
                    "created_at": "2025-01-01T00:00:00Z",
                    "is_mock": *mock_in.lock().unwrap(),
                    "current_period_end": if first { json!("2099-03-14T12:00:00Z") } else { Value::Null },
                    "quota_bytes": if plan == EMPTY { 0 } else { 1_000_000_000_000_i64 },
                    "used_bytes": if first { 240_000_000_000_i64 } else { 1_500_000_000 },
                }))
            }),
            // The Security page's own read: the score with the server's honest block, and the Security read.
            "GET /api/v1/account/security-score" => failed(score_mode_in.load(Ordering::SeqCst)).unwrap_or_else(|| {
                if !authed {
                    return Reply::json(401, json!({}));
                }
                std::thread::sleep(Duration::from_millis(security_delay_in.load(Ordering::SeqCst)));
                Reply::ok(score_body_in.lock().unwrap()[who].clone())
            }),
            "GET /api/v1/account/security" => failed(security_mode_in.load(Ordering::SeqCst)).unwrap_or_else(|| {
                if !authed {
                    return Reply::json(401, json!({}));
                }
                std::thread::sleep(Duration::from_millis(security_delay_in.load(Ordering::SeqCst)));
                Reply::ok(security_body_in.lock().unwrap()[who].clone())
            }),
            "GET /api/v1/account/sessions" if failed(read).is_some() => {
                let hook = during_failed_in.lock().unwrap().take();
                if let Some(hook) = hook {
                    hook();
                }
                failed(read).expect("checked")
            }
            "GET /api/v1/account/sessions" => failed(read).unwrap_or_else(|| {
                if !authed {
                    return Reply::json(401, json!({}));
                }
                let now = person.sessions.lock().unwrap().clone();
                let hook = during_read_in.lock().unwrap().take();
                if let Some(hook) = hook {
                    hook();
                }
                std::thread::sleep(Duration::from_millis(read_delay_in.load(Ordering::SeqCst)));
                Reply::ok(json!({ "sessions": if read == EMPTY { Vec::new() } else { now } }))
            }),
            "POST /api/v1/account/sessions/revoke-all-others" => failed(change).unwrap_or_else(|| {
                if !authed {
                    return Reply::json(401, json!({}));
                }
                std::thread::sleep(Duration::from_millis(change_delay_in.load(Ordering::SeqCst)));
                revoked_in.fetch_add(1, Ordering::SeqCst);
                let mut sessions = person.sessions.lock().unwrap();
                let before = sessions.len();
                sessions.retain(|s| s["is_current"] == json!(true));
                Reply::ok(json!({ "revoked": before - sessions.len() }))
            }),
            other if other.starts_with("DELETE /api/v1/account/sessions/") => {
                let id = other.rsplit('/').next().unwrap_or_default().to_string();
                std::thread::sleep(Duration::from_millis(change_delay_in.load(Ordering::SeqCst)));
                deleted_in.lock().unwrap().push(id.clone());
                if refused_in.lock().unwrap().contains(&id.as_str()) {
                    return Reply::json(refused_with_in.load(Ordering::SeqCst), json!({ "error": "a server body" }));
                }
                failed(change).unwrap_or_else(|| {
                    if !authed {
                        return Reply::json(401, json!({}));
                    }
                    if change == A_404_THAT_ENDED_NOTHING {
                        return Reply::json(404, json!({ "error": "a proxy's body" }));
                    }
                    let mut sessions = person.sessions.lock().unwrap();
                    let before = sessions.len();
                    sessions.retain(|s| s["id"] != json!(id));
                    if sessions.len() == before {
                        // As Beebeeb does: no such session of this account.
                        return Reply::json(404, json!({ "error": "a server body" }));
                    }
                    if change == TAKEN_BEHIND_A_502 {
                        return Reply::json(502, json!({ "error": "a gateway's body" }));
                    }
                    Reply::ok(json!({ "revoked": true }))
                })
            }
            _ => {
                if route.ends_with("/password-proof/finish") {
                    std::thread::sleep(Duration::from_millis(proof_delay_in.load(Ordering::SeqCst)));
                }
                rest[who](req)
            }
        }
    }));
    Server {
        fake,
        people,
        read_mode,
        name_mode,
        plan_mode,
        plan_status,
        plan_mock,
        refused_ids,
        refused_with,
        change_mode,
        read_delay_ms,
        change_delay_ms,
        proof_delay_ms,
        deleted,
        revoked_all,
        during_read,
        two_factor,
        during_failed_read,
        offline,
        score_mode,
        security_mode,
        score_body,
        security_body,
        security_delay_ms,
    }
}

impl Server {
    fn asked(&self, route: &str) -> usize {
        self.fake.routes().iter().filter(|r| r.as_str() == route).count()
    }

    /// What Beebeeb answers person `who`'s two Security reads with, from the text of a fixture each.
    fn security_says(&self, who: usize, score: &str, security: &str) {
        let body = |text: &str| serde_json::from_str::<Value>(text).expect("a fixture is JSON");
        self.score_body.lock().unwrap()[who] = body(score);
        self.security_body.lock().unwrap()[who] = body(security);
    }

    /// Both Security reads answer in `mode` (`ANSWER`, `SERVER_ERROR`, ...).
    fn security_answers(&self, mode: u8) {
        self.score_mode.store(mode, Ordering::SeqCst);
        self.security_mode.store(mode, Ordering::SeqCst);
    }
}

type TestEngine = Arc<Engine<MemoryCredentials>>;

/// A handle of its own on the fake, signed out.
fn engine_on(server: &Server) -> TestEngine {
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: "account-test-slot".into(),
        state_dir: crate::engine_host::tests::process_state_dir(),
        api_base: server.fake.base.clone(),
    };
    let engine = Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the engine opens");
    engine.restore();
    Arc::new(engine)
}

fn sign_in(engine: &TestEngine, person: &Person) {
    engine
        .sign_in_password(&person.account.email, Zeroizing::new(PASSWORD.into()))
        .expect("the fake accepts the password");
    engine
        .unlock_with_phrase(Zeroizing::new(person.phrase.clone()))
        .expect("the phrase unlocks");
}

fn signed_in(server: &Server) -> TestEngine {
    let engine = engine_on(server);
    sign_in(&engine, &server.people[0]);
    engine
}

type Source = EngineAccountSource<MemoryCredentials>;

/// Pump until nothing is out any more (at most 60 s).
fn settle(source: &mut Source) {
    let began = Instant::now();
    while source.pump().busy {
        assert!(began.elapsed() < Duration::from_secs(60), "an answer did not come back");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Pump until `done` holds, after a step whose worker COMPUTES: "Use your password" runs core's password check (the
/// OPAQUE proof and the screen-check record made again, about 1.4 s on an idle PC and past 10 s under a full test run's
/// load). The clock is not what tells a lost answer here. While the app lock's worker runs, its answer is still on its
/// way. Once none runs, the answer must arrive within `settle`'s 60 s like any other, or it was lost: the same red.
/// Only a worker that never ends (a hang) meets the last guard.
fn until_computed(source: &mut Source, mut done: impl FnMut(&mut Source) -> bool) {
    let (began, mut idle_since) = (Instant::now(), Instant::now());
    loop {
        // Asked before `done`: a worker that has ended sent its answer first, so `done`'s pump takes it in.
        let computing = source.app_lock.computing();
        if done(source) {
            return;
        }
        if computing {
            idle_since = Instant::now();
        }
        assert!(
            idle_since.elapsed() < Duration::from_secs(60),
            "an answer did not come back"
        );
        assert!(began.elapsed() < Duration::from_secs(120), "a worker never ended");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// `settle` after a step whose worker computes (`until_computed`).
fn settle_computed(source: &mut Source) {
    until_computed(source, |source| !source.pump().busy);
}

/// Wait until the engine's own background calls (a late one after sign-in or an unlock) have landed: the route count
/// holds still for 400 ms. The tests that count routes take their baseline after this.
fn quiet(server: &Server) {
    let (began, mut last, mut since) = (Instant::now(), server.fake.routes().len(), Instant::now());
    while since.elapsed() < Duration::from_millis(400) {
        assert!(began.elapsed() < Duration::from_secs(10), "the engine's calls never went quiet");
        std::thread::sleep(Duration::from_millis(20));
        let now = server.fake.routes().len();
        if now != last {
            (last, since) = (now, Instant::now());
        }
    }
}

fn opened(source: &mut Source, pane: Pane) {
    source.opened(pane);
    settle(source);
}

/// The toasts' clock runs `by` ahead, and the window polls.
fn later(source: &mut Source, by: Duration) -> Pumped {
    source.ahead += by;
    source.pump()
}

fn ids(source: &Source) -> Vec<String> {
    source.sessions().into_iter().map(|s| s.id).collect()
}

#[test]
fn account_draws_who_is_signed_in_and_the_plan() {
    let server = server();
    let mut source = Source::new(signed_in(&server));
    assert_eq!(
        server.asked("GET /api/v1/me/profile"),
        0,
        "nothing is asked before a pane opens"
    );
    assert_eq!(source.pane_state(Pane::Account), PaneState::Loading);
    assert_eq!(source.identity().email, "", "nothing of the account before it is read");
    opened(&mut source, Pane::Account);
    assert_eq!(source.pane_state(Pane::Account), PaneState::Ready);
    assert_eq!(
        source.identity(),
        Identity {
            name: FIRST_NAME.into(),
            initials: "IP".into(),
            email: FIRST.into()
        }
    );
    assert_eq!(
        source.plan(),
        Some(Plan {
            title: "Beebeeb plan \u{b7} 1 TB".into(),
            used: "240 GB".into(),
            rest: "used \u{b7} renews 14 Mar 2099".into(),
        })
    );
    let details = source
        .plan_details()
        .expect("a renewal day and a billing period: the dialog opens");
    assert_eq!(
        (
            details.size.as_str(),
            details.used.as_str(),
            details.renews.as_str(),
            details.billing.as_str()
        ),
        ("1 TB", "240 GB", "14 Mar 2099", "Yearly")
    );
    assert!((details.share - 0.24).abs() < 0.001);
    assert_eq!(
        source.products(),
        [(ProductKind::Drive, ProductState::ThisApp)],
        "this app only: no product that was not checked is listed"
    );
    // Fresh: opening again asks nothing.
    opened(&mut source, Pane::Account);
    assert_eq!(server.asked("GET /api/v1/me/profile"), 1);
}

#[test]
fn only_the_three_sections_answer_and_the_approval_and_delete_panes_are_wired() {
    let server = server();
    let source = Source::new(signed_in(&server));
    // Approving a sign-in answers too (`account_approve.rs`).
    assert_ne!(source.pane_state(Pane::ApproveCode), PaneState::Unwired);
    assert_ne!(source.pane_state(Pane::ApproveReview), PaneState::Unwired);
    assert_ne!(source.pane_state(Pane::Account), PaneState::Unwired);
    assert_ne!(source.pane_state(Pane::Security), PaneState::Unwired);
    assert_ne!(source.pane_state(Pane::Sessions), PaneState::Unwired);
    // The Name page and Sign-in activity answer too (`account_actions.rs`, `account_activity.rs`).
    assert_ne!(source.pane_state(Pane::Name), PaneState::Unwired);
    assert_ne!(source.pane_state(Pane::Activity), PaneState::Unwired);
    // The password change and the passkeys answer too (`account_password.rs`, `passkeys.rs`).
    assert_ne!(source.pane_state(Pane::Password), PaneState::Unwired);
    assert_ne!(source.pane_state(Pane::Passkeys), PaneState::Unwired);
    // Deleting the account answers too, on each of its pages: DW-A58, DW-A80 to DW-A83 (`account_deletion.rs`).
    assert_ne!(source.pane_state(Pane::Delete), PaneState::Unwired);
    assert_ne!(source.pane_state(Pane::DeleteFactor), PaneState::Unwired);
    assert_ne!(source.pane_state(Pane::DeleteLink), PaneState::Unwired);
    assert_ne!(source.pane_state(Pane::DeleteScheduled), PaneState::Unwired);
    assert_ne!(source.pane_state(Pane::DeleteUndone), PaneState::Unwired);
}

#[test]
fn an_account_without_a_name_or_a_plan_draws_the_email_and_no_card() {
    let server = server();
    let engine = engine_on(&server);
    sign_in(&engine, &server.people[1]);
    let mut source = Source::new(engine);
    opened(&mut source, Pane::Account);
    let who = source.identity();
    assert_eq!(
        (who.name.as_str(), who.email.as_str()),
        (SECOND, SECOND),
        "no name set: the email"
    );
    assert_eq!(
        who.initials, "AS",
        "from the part before the @: never a letter of the domain"
    );
    let plan = source.plan().expect("a plan with a size");
    assert_eq!(
        (plan.used.as_str(), plan.rest.as_str()),
        ("1.5 GB", "used"),
        "no renewal day: none is said"
    );
    assert!(
        source.plan_details().is_none(),
        "no renewal day: the dialog is not opened"
    );

    // A plan without a size, and a plan that does not read: no card, never a guessed plan.
    for mode in [EMPTY, UNREADABLE, SERVER_ERROR] {
        server.plan_mode.store(mode, Ordering::SeqCst);
        source.reload(Pane::Account);
        settle(&mut source);
        assert_eq!(source.pane_state(Pane::Account), PaneState::Ready, "mode {mode}");
        assert!(
            source.plan().is_none() && source.plan_details().is_none(),
            "mode {mode}"
        );
        assert_eq!(source.identity().email, SECOND);
    }
}

/// A read that fails with nothing held is the pane's "couldn't load". A read that fails over values that were
/// drawn keeps them (this session's, this account's), says it could not refresh, and offers to try again.
#[test]
fn a_read_that_fails_keeps_what_was_drawn_says_so_and_is_asked_again() {
    let server = server();
    // Nothing was read yet: nothing of an account, and the failed state.
    let mut source = Source::new(signed_in(&server));
    server.read_mode.store(SERVER_ERROR, Ordering::SeqCst);
    for pane in [Pane::Account, Pane::Sessions] {
        opened(&mut source, pane);
        assert_eq!(source.pane_state(pane), PaneState::Failed, "{pane:?}");
        assert_eq!(
            source.notice(),
            None,
            "{pane:?}: the pane itself says it, with its own Try again"
        );
    }
    assert_eq!(source.identity().email, "");
    assert!(source.plan().is_none() && source.products().is_empty());
    assert!(source.sessions().is_empty());
    server.read_mode.store(ANSWER, Ordering::SeqCst);
    source.reload(Pane::Account);
    source.reload(Pane::Sessions);
    settle(&mut source);
    assert_eq!(ids(&source).len(), 3);
    assert_eq!(source.notice(), None, "read whole: nothing to say");

    for mode in [SERVER_ERROR, UNREADABLE, DROP_CONNECTION] {
        // A 401 is the end of the session (`one_401_ends_the_session_for_every_pane_and_sign_out_still_finishes`).
        // Every read here is ONE failed read.
        let engine = source.engine.clone();
        server.read_mode.store(mode, Ordering::SeqCst);
        for pane in [Pane::Account, Pane::Sessions] {
            engine.note_call_for_test(false);
            source.opened(pane);
            source.reload(pane);
            settle(&mut source);
            assert_eq!(
                source.pane_state(pane),
                PaneState::Ready,
                "{pane:?}, mode {mode}: what was drawn stays"
            );
            assert_eq!(source.notice(), Some(NOT_REFRESHED), "{pane:?}, mode {mode}");
            assert!(source.notice_failed(), "{pane:?}, mode {mode}");
            assert_eq!(source.notice_action(), Some(TRY_AGAIN), "{pane:?}, mode {mode}");
            // It is not a toast: it does not fade while what is drawn is old.
            assert_eq!(later(&mut source, STAYS_FAILED * 2).wake_in, None);
            assert_eq!(source.notice(), Some(NOT_REFRESHED), "{pane:?}, mode {mode}");
        }
        assert_eq!(
            (source.identity().name.as_str(), source.identity().email.as_str()),
            (FIRST_NAME, FIRST),
            "mode {mode}"
        );
        assert!(source.plan().is_some(), "mode {mode}");
        assert_eq!(ids(&source).len(), 3, "mode {mode}");
        // Try again reads the pane that shows, once. (A dropped connection is asked twice more by the engine's
        // bounded transport retries: three asks make one read.)
        let asks = if mode == DROP_CONNECTION { 3 } else { 1 };
        let before = server.asked("GET /api/v1/account/sessions");
        engine.note_call_for_test(false);
        source.run_notice_action();
        assert_eq!(source.notice(), None, "mode {mode}: nothing is said while it is read");
        settle(&mut source);
        assert_eq!(server.asked("GET /api/v1/account/sessions"), before + asks, "mode {mode}");
        assert_eq!(source.notice(), Some(NOT_REFRESHED), "mode {mode}: it failed again");
        // A failed read is not fresh: the next opening asks again.
        engine.note_call_for_test(false);
        opened(&mut source, Pane::Sessions);
        assert_eq!(server.asked("GET /api/v1/account/sessions"), before + 2 * asks, "mode {mode}");
    }
    source.engine.note_call_for_test(false);
    server.read_mode.store(ANSWER, Ordering::SeqCst);
    source.run_notice_action();
    settle(&mut source);
    assert_eq!(source.notice(), None, "read again: nothing to say any more");
    assert_eq!(source.notice_action(), None);
    opened(&mut source, Pane::Account);
    assert_eq!(source.notice(), None);
    assert_eq!(source.identity().email, FIRST);
}

/// Task drive-complete-mac-271: ONE 401 on one of the account's own calls is the end of the session (Beebeeb answers
/// 401 for a session it deleted, nothing else): both panes say "Your session ended" at once, never "Loading", nothing
/// is asked or sent after it, Sign out of Drive is answered Done, and a call of the engine that works reads again.
#[test]
fn one_401_ends_the_session_for_every_pane_and_sign_out_still_finishes() {
    let server = server();
    let engine = signed_in(&server);
    let mut source = Source::new(engine.clone());
    opened(&mut source, Pane::Account);
    opened(&mut source, Pane::Sessions);
    assert_eq!(ids(&source).len(), 3);
    server.read_mode.store(SESSION_ENDED, Ordering::SeqCst);
    source.reload(Pane::Sessions);
    settle(&mut source);
    assert!(engine.account_session_refused(), "ONE 401 is the engine's word");
    for pane in [Pane::Sessions, Pane::Account, Pane::Security, Pane::Name] {
        assert_eq!(source.pane_state(pane), PaneState::SessionEnded, "{pane:?}: never Loading");
    }
    assert!(source.sessions().is_empty(), "nothing of the account for an ended session");
    assert_eq!(source.identity().email, "");
    assert_eq!(source.notice(), None);
    let asked = server.fake.routes().len();
    opened(&mut source, Pane::Account);
    opened(&mut source, Pane::Sessions);
    source.reload(Pane::Sessions);
    assert!(!source.sign_out_device("s-phone"));
    source.sign_out_everywhere_else();
    source.run_notice_action();
    settle(&mut source);
    assert_eq!(
        server.fake.routes().len(),
        asked,
        "nothing is asked or sent for an ended session"
    );
    assert_eq!(source.notice(), None, "and nothing is said over \"your session ended\"");

    // A call of the engine works again: the pane that shows reads by itself.
    server.read_mode.store(ANSWER, Ordering::SeqCst);
    engine.note_call_for_test(false);
    assert!(source.pump().changed);
    settle(&mut source);
    assert_eq!(source.pane_state(Pane::Sessions), PaneState::Ready);
    assert_eq!(ids(&source).len(), 3);

    // Ended again: Sign out of Drive on the refused session is answered Done, and the session is gone.
    engine.note_call_for_test(true);
    assert!(engine.account_session_refused());
    assert_eq!(source.sign_out_this_app(), SignOutAnswer::Pending);
    let began = Instant::now();
    let answer = loop {
        source.pump();
        if let Some(answer) = source.sign_out_result() {
            break answer;
        }
        assert!(began.elapsed() < Duration::from_secs(15), "the sign-out never answered");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(answer, SignOutAnswer::Done);
    assert!(!engine.has_session());
    assert_eq!(source.pane_state(Pane::Account), PaneState::SignedOut);
}

#[test]
fn signed_out_or_locked_nothing_is_asked_and_nothing_of_an_account_is_held() {
    let server = server();
    let engine = engine_on(&server);
    let mut source = Source::new(engine.clone());
    let asked = server.fake.routes().len();
    opened(&mut source, Pane::Account);
    opened(&mut source, Pane::Sessions);
    assert_eq!(source.pane_state(Pane::Account), PaneState::SignedOut);
    assert_eq!(source.pane_state(Pane::Sessions), PaneState::SignedOut);
    assert_eq!(server.fake.routes().len(), asked, "signed out: nothing is asked");

    sign_in(&engine, &server.people[0]);
    // The pane that shows is read for the new session without a reopening.
    assert!(source.pump().changed);
    settle(&mut source);
    assert_eq!(ids(&source).len(), 3);
    engine.lock();
    assert_eq!(source.pane_state(Pane::Sessions), PaneState::SignedOut, "locked");
    assert!(
        source.sessions().is_empty(),
        "an accessor hands out nothing before the poll saw the lock"
    );
    assert!(!source.sign_out_device("s-phone"), "and nothing is sent");
    assert!(source.pump().changed, "the poll drops what it held");
    assert!(server.deleted.lock().unwrap().is_empty());
}

#[test]
fn devices_and_sessions_lists_one_row_per_session_by_country() {
    let server = server();
    let mut source = Source::new(signed_in(&server));
    opened(&mut source, Pane::Sessions);
    let rows = source.sessions();
    let brief: Vec<_> = rows
        .iter()
        .map(|s| {
            (
                s.id.as_str(),
                s.name.as_str(),
                s.kind,
                s.apps.as_str(),
                s.country.as_str(),
                s.this_device,
            )
        })
        .collect();
    assert_eq!(
        brief,
        [
            ("s-this", THIS_PC, DeviceKind::Laptop, "Desktop app", "NL", true),
            // `ios` is a phone's app or its browser: the words name the system only.
            ("s-phone", PHONE, DeviceKind::Phone, "iPhone or iPad", "DE", false),
            // Not two letters: never shown (a city can not reach the pane).
            ("s-web", BROWSER, DeviceKind::Browser, "Web browser", "", false),
        ]
    );
    // How long ago, on this computer's clock (the words themselves: the test of `ago`); no time is said so.
    assert!(rows[1].last_active.ends_with(" min ago"), "{}", rows[1].last_active);
    assert_eq!(rows[2].last_active, "not recorded");
    assert_eq!(
        kind_of("an-unknown-kind"),
        (DeviceKind::Browser, "Other client"),
        "never a guess"
    );
    assert_eq!(kind_of("api").1, "Other client");
    assert_eq!(kind_of("app"), (DeviceKind::Laptop, "Beebeeb app"));
    assert_eq!(kind_of("android"), (DeviceKind::Phone, "Android"));
    assert_eq!(kind_of("cli"), (DeviceKind::CommandLine, "Command line"));
    for row in &rows {
        assert!(!row.apps_sentence.contains(" and "), "no product list is claimed");
    }

    // The empty answer: the pane is ready, with no row.
    server.read_mode.store(EMPTY, Ordering::SeqCst);
    source.reload(Pane::Sessions);
    settle(&mut source);
    assert_eq!(source.pane_state(Pane::Sessions), PaneState::Ready);
    assert!(source.sessions().is_empty());
}

/// The engine held the session as ended (its own calls were answered 401 again and again): nothing is asked, the
/// pane says so, and once a later call of the engine works the pane reads again by itself.
#[test]
fn a_session_the_engine_held_as_ended_is_asked_again_once_a_later_call_works() {
    let server = server();
    let engine = signed_in(&server);
    let mut source = Source::new(engine.clone());
    for _ in 0..3 {
        engine.note_call_for_test(true);
    }
    assert!(
        engine.account_session_refused(),
        "precondition: the engine's 401 streak"
    );
    quiet(&server);
    let asked = server.fake.routes().len();
    source.opened(Pane::Account);
    let pumped = source.pump();
    assert_eq!(source.pane_state(Pane::Account), PaneState::SessionEnded);
    assert_eq!(source.pane_state(Pane::Sessions), PaneState::SessionEnded);
    assert!(!pumped.busy, "nothing is out");
    assert!(
        pumped.watch,
        "the window looks again: nothing else wakes it when the engine's flag clears"
    );
    source.reload(Pane::Account);
    assert_eq!(
        server.fake.routes().len(),
        asked,
        "nothing is asked while the engine refuses the session"
    );

    // The engine's next call works.
    engine.note_call_for_test(false);
    assert!(source.pump().changed);
    assert_eq!(
        source.pane_state(Pane::Account),
        PaneState::Loading,
        "asked again, without a reopening"
    );
    settle(&mut source);
    assert_eq!(source.pane_state(Pane::Account), PaneState::Ready);
    assert_eq!(source.identity().email, FIRST);
    assert!(!source.pump().watch);

    // No pane on screen: nothing is watched, and nothing is read when the flag clears.
    for _ in 0..3 {
        engine.note_call_for_test(true);
    }
    source.reload(Pane::Account);
    source.closed();
    assert!(!source.pump().watch);
    quiet(&server);
    let asked = server.fake.routes().len();
    engine.note_call_for_test(false);
    source.pump();
    settle(&mut source);
    assert_eq!(server.fake.routes().len(), asked);
}

/// A pane that is not on screen is not read again for a new session.
#[test]
fn nothing_is_read_again_for_a_pane_that_is_no_longer_on_screen() {
    let server = server();
    let engine = signed_in(&server);
    let mut source = Source::new(engine.clone());
    opened(&mut source, Pane::Account);
    let again = |engine: &TestEngine| {
        engine.lock();
        engine
            .unlock_with_phrase(Zeroizing::new(server.people[0].phrase.clone()))
            .expect("the phrase unlocks");
    };
    // On screen: a new session is read once, without a reopening.
    again(&engine);
    source.pump();
    settle(&mut source);
    assert_eq!(server.asked("GET /api/v1/me/profile"), 2);
    assert_eq!(source.pane_state(Pane::Account), PaneState::Ready);

    source.closed();
    again(&engine);
    for _ in 0..3 {
        source.pump();
    }
    settle(&mut source);
    assert_eq!(
        server.asked("GET /api/v1/me/profile"),
        2,
        "no pane shows: nothing is asked"
    );
    assert_eq!(
        source.identity().email,
        "",
        "and the old session's answer is not handed out"
    );
    opened(&mut source, Pane::Account);
    assert_eq!(server.asked("GET /api/v1/me/profile"), 3);
    assert_eq!(source.identity().email, FIRST);
}

/// The name could not be read: the email stands in, as for an account with no name, and the rest draws.
#[test]
fn a_name_that_cannot_be_read_is_the_email_and_not_a_failed_pane() {
    let server = server();
    let mut source = Source::new(signed_in(&server));
    for mode in [SERVER_ERROR, UNREADABLE] {
        server.name_mode.store(mode, Ordering::SeqCst);
        source.reload(Pane::Account);
        settle(&mut source);
        assert_eq!(source.pane_state(Pane::Account), PaneState::Ready, "mode {mode}");
        let who = source.identity();
        assert_eq!((who.name.as_str(), who.email.as_str()), (FIRST, FIRST), "mode {mode}");
        assert_eq!(who.initials, "AF", "mode {mode}");
        assert!(source.plan().is_some(), "mode {mode}: the plan still draws");
        // Drawn, but not fresh: the next opening asks again (a read that answered whole does not).
        let asked = server.asked("GET /api/v1/me/profile");
        opened(&mut source, Pane::Account);
        assert_eq!(server.asked("GET /api/v1/me/profile"), asked + 1, "mode {mode}");
    }
    // The plan alone failing is the same: drawn without the card, and asked again at the next opening.
    server.name_mode.store(ANSWER, Ordering::SeqCst);
    server.plan_mode.store(SERVER_ERROR, Ordering::SeqCst);
    opened(&mut source, Pane::Account);
    assert_eq!(source.identity().name, FIRST_NAME);
    let asked = server.asked("GET /api/v1/me/profile");
    opened(&mut source, Pane::Account);
    assert_eq!(server.asked("GET /api/v1/me/profile"), asked + 1);
    server.plan_mode.store(ANSWER, Ordering::SeqCst);
    opened(&mut source, Pane::Account);
    opened(&mut source, Pane::Account);
    assert_eq!(server.asked("GET /api/v1/me/profile"), asked + 2, "whole: fresh");
    // A 401 on the name is a 401 for the whole read: the session ended, nothing of the account is drawn.
    server.name_mode.store(SESSION_ENDED, Ordering::SeqCst);
    source.reload(Pane::Account);
    settle(&mut source);
    assert_eq!(source.pane_state(Pane::Account), PaneState::SessionEnded);
}

/// A part that fails on a re-read (the name, the plan) keeps what was drawn for it: never the email in place
/// of the name, never a card that disappears. The pane says it could not refresh; a part that was never read is
/// said as missing.
#[test]
fn a_part_that_fails_on_a_re_read_keeps_what_was_drawn_and_says_so() {
    let server = server();
    let mut source = Source::new(signed_in(&server));
    opened(&mut source, Pane::Account);
    let (who, plan, details) = (source.identity(), source.plan(), source.plan_details());
    assert_eq!((who.name.as_str(), who.initials.as_str()), (FIRST_NAME, "IP"));
    assert!(plan.is_some() && details.is_some());
    assert_eq!(source.notice(), None);

    for (name, plan_mode) in [(SERVER_ERROR, ANSWER), (ANSWER, UNREADABLE), (UNREADABLE, SERVER_ERROR)] {
        server.name_mode.store(name, Ordering::SeqCst);
        server.plan_mode.store(plan_mode, Ordering::SeqCst);
        source.reload(Pane::Account);
        settle(&mut source);
        let what = format!("name {name}, plan {plan_mode}");
        assert_eq!(source.pane_state(Pane::Account), PaneState::Ready, "{what}");
        assert_eq!(
            source.identity(),
            who,
            "{what}: the name and the initials that were drawn"
        );
        assert_eq!(source.plan(), plan, "{what}: the card that was drawn");
        assert_eq!(source.plan_details().is_some(), details.is_some(), "{what}");
        assert_eq!(source.notice(), Some(NOT_REFRESHED), "{what}");
        assert_eq!(source.notice_action(), Some(TRY_AGAIN), "{what}");
        // Not fresh: the next opening asks again.
        let asked = server.asked("GET /api/v1/me/profile");
        opened(&mut source, Pane::Account);
        assert_eq!(server.asked("GET /api/v1/me/profile"), asked + 1, "{what}");
    }
    // Try again, and Beebeeb answers whole: nothing is said any more, and it is fresh.
    server.name_mode.store(ANSWER, Ordering::SeqCst);
    server.plan_mode.store(ANSWER, Ordering::SeqCst);
    source.run_notice_action();
    settle(&mut source);
    assert_eq!(source.notice(), None);
    assert_eq!(source.identity(), who);
    let asked = server.asked("GET /api/v1/me/profile");
    opened(&mut source, Pane::Account);
    assert_eq!(server.asked("GET /api/v1/me/profile"), asked, "whole: fresh");

    // A part that was NEVER read (a first read with the name failing): the email stands in, and the pane
    // says something is missing. Another account's pane never borrows the first one's name.
    let engine = source.engine.clone();
    engine.lock();
    engine
        .unlock_with_phrase(Zeroizing::new(server.people[0].phrase.clone()))
        .expect("the phrase unlocks");
    server.name_mode.store(SERVER_ERROR, Ordering::SeqCst);
    source.pump();
    settle(&mut source);
    assert_eq!(
        source.identity().name,
        FIRST,
        "another session: nothing is kept from the one before"
    );
    assert_eq!(source.notice(), Some(NOT_ALL_READ));
    assert_eq!(source.notice_action(), Some(TRY_AGAIN));
    server.name_mode.store(ANSWER, Ordering::SeqCst);
    source.run_notice_action();
    settle(&mut source);
    assert_eq!(source.identity().name, FIRST_NAME);
    assert_eq!(source.notice(), None);
}

/// A plan as Beebeeb sends it. `mock`: what it says about the plan being one nothing is charged for.
fn plan_with(status: &str, ends: Option<&str>, mock: Option<bool>) -> Subscription {
    serde_json::from_value(json!({
        "plan": "personal", "billing_cycle": "yearly", "status": status, "seats": 1, "region": "eu",
        "current_period_end": ends, "quota_bytes": 1_000_000_000_000_i64, "used_bytes": 239_960_000_000_i64,
        "is_mock": mock,
    }))
    .expect("the plan reads")
}

/// How the plan's period ends is said from the plan's status: "renews" only for a plan that will renew (Beebeeb
/// says it is charged again, and the day is still ahead). Unknown says less, never more.
#[test]
fn the_plan_says_how_its_period_ends_and_never_renews_for_a_plan_that_does_not() {
    const DAY: Option<&str> = Some("2027-03-14T12:00:00Z");
    let at = |when: &str| DateTime::parse_from_rfc3339(when).expect("reads").with_timezone(&Utc);
    let now = at("2026-11-13T09:00:00Z");
    let said_at = |status: &str, ends: Option<&str>, mock: Option<bool>, now: DateTime<Utc>| {
        let (card, details) = plan_of(&plan_with(status, ends, mock), now).expect("a plan with a size");
        (card.rest, details.map(|d| (d.day_label, d.renews)))
    };
    let said = |status: &str, ends: Option<&str>| said_at(status, ends, Some(false), now);
    let on = |label: &'static str| Some((label, "14 Mar 2027".to_string()));
    assert_eq!(
        said("active", DAY),
        ("used \u{b7} renews 14 Mar 2027".into(), on("Renews"))
    );
    assert_eq!(
        said("cancelling", DAY),
        ("used \u{b7} cancels on 14 Mar 2027".into(), on("Cancels on"))
    );
    assert_eq!(
        said("trialing", DAY),
        ("used \u{b7} trial ends 14 Mar 2027".into(), on("Trial ends"))
    );
    assert_eq!(said("paused", DAY), ("used \u{b7} paused".into(), None));
    assert_eq!(said("paused", None), ("used \u{b7} paused".into(), None));
    // A status with no words here, or one this app does not know: less is said, never more.
    for status in ["past_due", "cancelled", "a-status-from-next-year", "", "Active"] {
        assert_eq!(said(status, DAY), ("used".into(), None), "{status:?}");
    }
    for status in ["active", "cancelling", "trialing"] {
        assert_eq!(said(status, None), ("used".into(), None), "{status:?} without a day");
    }
    // An `active` plan nothing is charged for does not renew, and one Beebeeb says nothing about is not
    // claimed to: "used", no date, no dialog row.
    for mock in [Some(true), None] {
        assert_eq!(said_at("active", DAY, mock, now), ("used".into(), None), "{mock:?}");
    }
    // The other endings do not depend on it: a plan that was cancelled ends on its day either way.
    assert_eq!(
        said_at("cancelling", DAY, Some(true), now),
        ("used \u{b7} cancels on 14 Mar 2027".into(), on("Cancels on"))
    );
    // A day that has passed is never drawn as one to come, whatever the status; the very moment counts as passed.
    for when in ["2027-03-14T12:00:00Z", "2027-03-15T00:00:00Z", "2031-01-01T00:00:00Z"] {
        for status in ["active", "cancelling", "trialing"] {
            assert_eq!(
                said_at(status, DAY, Some(false), at(when)),
                ("used".into(), None),
                "{status:?} at {when}"
            );
        }
    }
    assert_eq!(
        said_at("active", DAY, Some(false), at("2027-03-14T11:59:59Z")).0,
        "used \u{b7} renews 14 Mar 2027",
        "still ahead"
    );
    // The size is the storage figure's own formatter: the same bytes read the same on the Storage page.
    let (card, _) = plan_of(&plan_with("active", DAY, Some(false)), now).expect("a plan with a size");
    assert_eq!(card.used, "240 GB");
    assert_eq!(card.used, crate::engine_host::drive_settings::size_words(239_960_000_000));
}

/// Nothing personal reaches a log through `{:?}`.
#[test]
fn the_types_that_hold_personal_values_do_not_print_them() {
    let who = Identity {
        name: FIRST_NAME.into(),
        initials: "IP".into(),
        email: FIRST.into(),
    };
    let printed = format!("{who:?}");
    assert!(
        !printed.contains(FIRST) && !printed.contains(FIRST_NAME) && !printed.contains("IP"),
        "{printed}"
    );
    let server = server();
    let mut source = Source::new(signed_in(&server));
    opened(&mut source, Pane::Sessions);
    let printed = format!("{:?}", source.sessions());
    for words in [PHONE, BROWSER, THIS_PC, "s-phone", "s-web", "s-this"] {
        assert!(!printed.contains(words), "{words}: {printed}");
    }
    let printed = format!(
        "{:?}",
        [
            crate::frames::account::Dialog::SignOutDevice("s-phone".into()),
            crate::frames::account::Dialog::PasskeyMenu("s-phone".into()),
            crate::frames::account::Dialog::RemovePasskey("s-phone".into()),
        ]
    );
    assert!(!printed.contains("s-phone"), "{printed}");
}

#[test]
fn another_account_never_sees_the_first_ones_name_plan_or_sessions() {
    let server = server();
    let engine = signed_in(&server);
    let mut source = Source::new(engine.clone());
    opened(&mut source, Pane::Account);
    opened(&mut source, Pane::Sessions);
    assert_eq!(source.identity().name, FIRST_NAME);
    // The first account's list is slow: its answer lands after the second account signed in.
    server.read_delay_ms.store(400, Ordering::SeqCst);
    source.reload(Pane::Sessions);
    engine.sign_out_keeping_local_data().expect("signs out");
    assert_eq!(source.identity().email, "");
    assert!(source.sessions().is_empty() && source.plan().is_none());
    sign_in(&engine, &server.people[1]);
    assert!(
        source.sessions().is_empty(),
        "before the poll: still nothing of the first"
    );
    assert_eq!(source.identity().email, "");
    server.read_delay_ms.store(0, Ordering::SeqCst);
    settle(&mut source);
    std::thread::sleep(Duration::from_millis(500));
    settle(&mut source);
    assert_eq!(ids(&source), ["t-this"], "the second account's own list");
    opened(&mut source, Pane::Account);
    assert_eq!(source.identity().email, SECOND);
    assert!(
        !source.sign_out_device("s-phone"),
        "a row of the first account is not a row of this list"
    );
    assert!(server.deleted.lock().unwrap().is_empty());
}

#[test]
fn initials_and_times_read_as_the_board_writes_them() {
    assert_eq!(initials_of("Invented Middle Person"), "IP");
    assert_eq!(
        initials_of("Invented @ Northwind"),
        "IN",
        "a name that was set is taken whole"
    );
    assert_eq!(initials_of("solo"), "S");
    assert_eq!(initials_of(""), "");
    let now = 1_000_000;
    assert_eq!(ago(None, now), "not recorded");
    assert_eq!(ago(Some(now - 59), now), "now");
    assert_eq!(ago(Some(now - 12 * 60 - 30), now), "12 min ago");
    assert_eq!(ago(Some(now + 30), now), "now", "a clock ahead is not the future");
    assert_eq!(ago(Some(now - 3_600), now), "1 hour ago");
    assert_eq!(ago(Some(now - 7_200), now), "2 hours ago");
    assert_eq!(ago(Some(now - 86_400), now), "1 day ago");
    assert_eq!(ago(Some(now - 3 * 86_400), now), "3 days ago");
}

/// A one-shot hook a test sets to run during a read.
type Hook = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;
