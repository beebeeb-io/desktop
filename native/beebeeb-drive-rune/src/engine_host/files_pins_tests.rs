//! The sidebar's pins on a real handle and the fake API: a list that got no answer at the start is read once Beebeeb was
//! reached, and one Beebeeb refused is not.

use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use beebeeb_engine::app::EngineConfig;
use beebeeb_engine::host::ChannelHost;
use beebeeb_engine::identity::TEST;
use beebeeb_engine::signin::memory_store::MemoryCredentials;
use beebeeb_engine::test_api::fake_account::{FakeAccount, TEST_PHRASE, account_handler};
use beebeeb_engine::test_api::{FakeApi, Reply, Request};
use serde_json::json;
use zeroize::Zeroizing;

use super::*;

const PASSWORD: &str = "an invented password for pins";

/// Polls until the read that is out has answered.
fn read_answered(pins: &mut Pins<MemoryCredentials>) {
    let began = Instant::now();
    pins.pump();
    while pins.reading {
        assert!(began.elapsed() < Duration::from_secs(30), "the read never answered");
        std::thread::sleep(Duration::from_millis(5));
        pins.pump();
    }
}

#[test]
fn pins_missed_at_the_start_are_read_once_beebeeb_was_reached() {
    let (account, phrase) = FakeAccount::register("pins-start@beebeeb.io", PASSWORD, TEST_PHRASE);
    let email = account.email.clone();
    let rest = account_handler(Arc::new(account));
    let status = Arc::new(AtomicU16::new(503));
    let answers = status.clone();
    let fake = FakeApi::start(Arc::new(move |request: &Request| {
        if request.route() != "GET /api/v1/preferences/pinned_folders" {
            return rest(request);
        }
        match answers.load(Ordering::SeqCst) {
            200 => Reply::ok(json!({ "value": { "folder_ids": ["f1"] } })),
            status => Reply::json(status, json!({})),
        }
    }));
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: "pins-test-slot".into(),
        state_dir: crate::engine_host::tests::process_state_dir(),
        api_base: fake.base.clone(),
    };
    let engine = Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the engine opens");
    engine
        .sign_in_password(&email, Zeroizing::new(PASSWORD.into()))
        .expect("the fake accepts the password");
    engine
        .unlock_with_phrase(Zeroizing::new(phrase))
        .expect("the phrase unlocks");

    let mut pins = Pins::new(Arc::new(engine));
    assert!(pins.pinned_ids().is_empty(), "wanted, not read yet");
    read_answered(&mut pins);
    assert!(pins.held.is_none());

    status.store(200, Ordering::SeqCst);
    assert!(pins.ask_again());
    read_answered(&mut pins);
    assert_eq!(pins.pinned_ids(), ["f1"]);
    assert!(!pins.ask_again(), "it is held");

    status.store(403, Ordering::SeqCst);
    pins.refresh();
    pins.pinned_ids();
    read_answered(&mut pins);
    assert_eq!(pins.pinned_ids(), ["f1"], "a failed read keeps what is held");
    assert!(!pins.ask_again(), "an answer that says no is an answer");
}
