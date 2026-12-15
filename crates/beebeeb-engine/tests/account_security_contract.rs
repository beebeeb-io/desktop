//! The two reads of Sign-in and security, over HTTP: the engine's client asks a server for the score
//! (`GET /api/v1/account/security-score`) and the Security read (`GET /api/v1/account/security`), and decodes what the
//! real server's own tests pin (the fixtures of `tests/fixtures/`, taken from `account_device_security_shapes.rs`
//! C1 and C3). Nothing here is a made-up shape: the answers are the server's bodies. Every name is invented.

use std::sync::Arc;

use beebeeb_engine::api_client::ApiClient;
use beebeeb_engine::test_api::{FakeApi, Reply};
use serde_json::{Value, json};

const TOKEN: &str = "an-invented-session-token";
const SCORE: &str = include_str!("fixtures/security-score-api.json");
const SCORE_EVERYTHING: &str = include_str!("fixtures/security-score-api-everything.json");
const SCORE_FAILED_READ: &str = include_str!("fixtures/security-score-api-failed-read.json");
const SECURITY: &str = include_str!("fixtures/security-api.json");
const SECURITY_NO_DATE: &str = include_str!("fixtures/security-api-no-date.json");

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn body(text: &str) -> Value {
    serde_json::from_str(text).expect("a fixture is JSON")
}

/// A server that answers the two routes with these bodies, to the one session token, and nothing else.
fn serve(score: &str, security: &str) -> FakeApi {
    let (score, security) = (body(score), body(security));
    FakeApi::start(Arc::new(move |req| {
        let authed = req.bearer() == Some(TOKEN);
        match req.route().as_str() {
            _ if !authed => Reply::error(401, "unauthorized"),
            "GET /api/v1/account/security-score" => Reply::ok(score.clone()),
            "GET /api/v1/account/security" => Reply::ok(security.clone()),
            _ => Reply::error(404, "not_found"),
        }
    }))
}

fn client(fake: &FakeApi) -> ApiClient {
    ApiClient::new(fake.base.clone(), TOKEN.to_string(), [0; 32])
}

#[test]
fn the_client_asks_for_both_routes_and_reads_the_servers_bodies() {
    let fake = serve(SCORE, SECURITY);
    let (api, rt) = (client(&fake), runtime());
    let score = rt.block_on(api.security_score()).expect("the score reads");
    let security = rt.block_on(api.account_security()).expect("the Security read reads");
    assert_eq!(
        fake.routes(),
        ["GET /api/v1/account/security-score", "GET /api/v1/account/security"],
        "one request each, on these two routes"
    );
    let honest = score.honest.expect("the server's honest block");
    assert_eq!(
        (honest.totp_enabled, honest.passkey_count, honest.phrase_saved),
        (Some(false), Some(0), None)
    );
    assert_eq!(
        honest.all_devices_recognized, None,
        "not vouched for: not known, never false"
    );
    assert_eq!(
        security.password_changed_at.as_deref(),
        Some("2026-05-04T10:00:00+00:00")
    );
    let two_factor = security.two_factor.expect("two-factor");
    assert_eq!((two_factor.totp, two_factor.passkeys), (Some(false), Some(0)));
}

#[test]
fn an_account_with_everything_and_a_password_with_no_day_read_over_http_too() {
    let fake = serve(SCORE_EVERYTHING, SECURITY_NO_DATE);
    let (api, rt) = (client(&fake), runtime());
    let honest = rt
        .block_on(api.security_score())
        .expect("reads")
        .honest
        .expect("a block");
    assert_eq!(
        (
            honest.all_devices_recognized,
            honest.totp_enabled,
            honest.passkey_count,
            honest.phrase_saved
        ),
        (Some(true), Some(true), Some(2), Some(true))
    );
    let security = rt.block_on(api.account_security()).expect("reads");
    assert_eq!(
        security.password_changed_at, None,
        "the server has no day: none is made up"
    );
    assert_eq!(security.two_factor.and_then(|t| t.passkeys), Some(2));
}

/// The server's fallback for a score it could not read is a 200 that says "Unknown": it reads, with no honest block.
#[test]
fn the_servers_failed_read_fallback_reads_as_no_honest_block() {
    let fake = serve(SCORE_FAILED_READ, SECURITY);
    let rt = runtime();
    let score = rt.block_on(client(&fake).security_score()).expect("reads");
    assert_eq!(
        (score.score, score.label.as_str(), score.factors.len()),
        (0, "Unknown", 0)
    );
    assert!(score.honest.is_none());
}

/// A body that is not the shape, an error status and a refused session are failures of the call: never a value.
#[test]
fn a_body_that_is_not_the_shape_and_an_error_are_failures_not_values() {
    let rt = runtime();
    let wrong = FakeApi::start(Arc::new(|_| Reply::ok(json!("not the expected shape"))));
    assert!(rt.block_on(client(&wrong).account_security()).is_err());
    assert!(rt.block_on(client(&wrong).security_score()).is_err());
    let broken = FakeApi::start(Arc::new(|_| Reply::error(500, "server_error")));
    assert!(rt.block_on(client(&broken).account_security()).is_err());
    let fake = serve(SCORE, SECURITY);
    let stranger = ApiClient::new(fake.base.clone(), "another-token".into(), [0; 32]);
    assert!(rt.block_on(stranger.account_security()).is_err(), "no session: 401");
}
