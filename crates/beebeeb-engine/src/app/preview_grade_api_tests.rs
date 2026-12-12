//! dm-155: the grade table, and a stored preview served from the store the second time. Every name is invented.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use crate::account::SessionTransition;
use crate::host::ChannelHost;
use crate::identity::TEST;
use crate::photo_previews::{PreviewGrade, PreviewSetting};
use crate::session::Session;
use crate::signin::memory_store::MemoryCredentials;
use crate::test_api::{FakeApi, Reply, Request};

const FILE: &str = "d0000000-0000-4000-8000-000000000001";
const OTHERS: &str = "e0000000-0000-4000-8000-000000000001";
const KEY: [u8; 32] = [7; 32];

fn setting(format: PreviewFormat, px: u32) -> PreviewSetting {
    PreviewSetting {
        enabled: true,
        format,
        px,
    }
}

fn state(has: bool, format: Option<PreviewFormat>, px: Option<u32>) -> PreviewState {
    PreviewState {
        id: FILE.into(),
        has_preview: has,
        format,
        px,
        bytes: has.then_some(1234),
        updated_at: Some(5),
        size: Some(10),
    }
}

#[test]
fn the_grade_table() {
    let heic4k = setting(PreviewFormat::Heic, 3840);
    let jpeg4k = state(true, Some(PreviewFormat::Jpeg), Some(3840));
    assert_eq!(jpeg4k.grade(heic4k), PreviewGrade::Current);
    assert_eq!(
        state(true, Some(PreviewFormat::Jpeg), Some(1920)).grade(heic4k),
        PreviewGrade::Lower {
            px: 1920,
            format: PreviewFormat::Jpeg
        }
    );
    assert_eq!(state(false, None, None).grade(heic4k), PreviewGrade::Missing);
    assert_eq!(
        state(true, Some(PreviewFormat::Heic), Some(3840)).grade(setting(PreviewFormat::Jpeg, 1920)),
        PreviewGrade::Current
    );
}

fn engine_at(base: &str, account: &str) -> Engine<MemoryCredentials> {
    let (host, _messages) = ChannelHost::new(|| {});
    let config = super::super::EngineConfig {
        account_id: account.into(),
        state_dir: crate::state_paths::init_for_test(),
        api_base: base.to_string(),
    };
    let engine = Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the handle opens");
    {
        let _writes = engine.writes.write().unwrap();
        engine
            .acct
            .advance_session_generation_holding_session_write_lock(SessionTransition::Write);
        *engine.acct.session.lock().unwrap() = Some(Session {
            token: "an-invented-token".into(),
            master_key: KEY,
            email: None,
        });
    }
    engine
}

#[test]
fn a_second_call_is_served_from_the_store_and_a_changed_size_fetches_again() {
    let jpeg = vec![0xFF, 0xD8, 1, 2, 3, 4, 5];
    let sealed = Arc::new(Mutex::new(seal::seal_preview(&KEY, FILE, &jpeg).unwrap()));
    let gets = Arc::new(AtomicUsize::new(0));
    let (body, count) = (sealed.clone(), gets.clone());
    let api = FakeApi::start(Arc::new(move |req: &Request| {
        if req.method == "GET" && req.path.starts_with(&format!("/api/v1/files/{FILE}/thumbnail/preview")) {
            count.fetch_add(1, Ordering::SeqCst);
            return Reply::bytes(200, body.lock().unwrap().clone());
        }
        Reply::error(404, "not_found")
    }));
    let engine = engine_at(&api.base, "an-invented-preview-grade-slot");
    let session = engine.acct.session_generation();
    let mut expected = state(true, Some(PreviewFormat::Jpeg), Some(3840));
    expected.bytes = Some(sealed.lock().unwrap().len() as u64);

    let first = engine.stored_preview_for(session, FILE, &expected).expect("fetched");
    assert_eq!(&first.bytes[..], &jpeg[..]);
    assert_eq!(gets.load(Ordering::SeqCst), 1);
    let second = engine
        .stored_preview_for(session, FILE, &expected)
        .expect("from the store");
    assert_eq!(&second.bytes[..], &jpeg[..]);
    assert_eq!(gets.load(Ordering::SeqCst), 1, "no second request");

    // The server lists another size (the preview was replaced): fetched again.
    expected.bytes = expected.bytes.map(|bytes| bytes + 1);
    engine
        .stored_preview_for(session, FILE, &expected)
        .expect("fetched again");
    assert_eq!(gets.load(Ordering::SeqCst), 2);
}

#[test]
fn a_session_that_is_not_the_one_in_memory_gets_nothing() {
    let api = FakeApi::start(Arc::new(|_: &Request| Reply::error(404, "not_found")));
    let engine = engine_at(&api.base, "an-invented-preview-grade-moved");
    let old = engine.acct.session_generation();
    {
        let _writes = engine.writes.write().unwrap();
        engine
            .acct
            .advance_session_generation_holding_session_write_lock(SessionTransition::Write);
    }
    let expected = state(true, Some(PreviewFormat::Jpeg), Some(3840));
    assert_eq!(
        engine.stored_preview_for(old, FILE, &expected).unwrap_err(),
        ThumbRefused::NotSignedIn
    );
    assert_eq!(state(true, Some(PreviewFormat::Jpeg), Some(3840)).id, FILE, "{OTHERS}");
}

fn owner_id(n: u32) -> String {
    format!("{}{n:03}", &FILE[..FILE.len() - 3])
}

fn media_file(id: &str, has: bool, px: Option<i64>, format: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "is_folder": false,
        "has_preview": has,
        "preview_format": format,
        "preview_px": px,
        "preview_bytes": has.then_some(1234),
        "updated_at": 5,
        "size_bytes": 10,
    })
}

#[test]
fn preview_states_for_lists_own_files_and_grades_each() {
    let files = vec![
        media_file(&owner_id(1), false, None, None),
        media_file(&owner_id(2), true, Some(1920), Some("jpeg")),
        media_file(&owner_id(3), true, Some(3840), Some("heic")),
        // The server says it has a preview but gives no record of it (no size, no format).
        media_file(&owner_id(4), true, None, None),
        // Not an owner's id, and a folder: neither is listed.
        media_file("not-an-id", true, Some(3840), Some("jpeg")),
        media_file(OTHERS, true, Some(3840), Some("jpeg")),
        serde_json::json!({ "id": owner_id(5), "is_folder": true }),
    ];
    let api = FakeApi::start(Arc::new(move |req: &Request| {
        if req.method == "GET" && req.path.starts_with("/api/v1/files/media") {
            return Reply::ok(serde_json::json!({ "files": files }));
        }
        Reply::error(404, "not_found")
    }));
    let engine = engine_at(&api.base, "an-invented-preview-states-mix");
    let session = engine.acct.session_generation();
    let states = engine.preview_states_for(session).expect("listed");
    let want = setting(PreviewFormat::Heic, 3840);

    assert_eq!(states[&owner_id(1)].grade(want), PreviewGrade::Missing);
    assert_eq!(
        states[&owner_id(2)].grade(want),
        PreviewGrade::Lower {
            px: 1920,
            format: PreviewFormat::Jpeg
        }
    );
    assert_eq!(states[&owner_id(3)].grade(want), PreviewGrade::Current);
    assert_eq!(
        states[&owner_id(4)].grade(want),
        PreviewGrade::Current,
        "a preview with no record of its size is not called Lower"
    );
    assert!(states[&owner_id(4)].px.is_none() && states[&owner_id(4)].format.is_none());
    assert!(!states.contains_key("not-an-id"));
    assert!(!states.contains_key(&owner_id(5)), "a folder is not listed");
    if !matches!(item_class(OTHERS), Ok(ItemClass::Owner)) {
        assert!(!states.contains_key(OTHERS), "another's file is unknown");
    }
}

#[test]
fn preview_states_for_a_session_that_is_not_the_one_in_memory_gets_nothing() {
    let api = FakeApi::start(Arc::new(|_: &Request| Reply::ok(serde_json::json!({ "files": [] }))));
    let engine = engine_at(&api.base, "an-invented-preview-states-moved");
    let old = engine.acct.session_generation();
    {
        let _writes = engine.writes.write().unwrap();
        engine
            .acct
            .advance_session_generation_holding_session_write_lock(SessionTransition::Write);
    }
    assert_eq!(
        engine.preview_states_for(old).unwrap_err(),
        PreviewsRefused::NotSignedIn
    );
}

fn counting_media(files: Vec<serde_json::Value>, hits: Arc<AtomicUsize>) -> FakeApi {
    FakeApi::start(Arc::new(move |req: &Request| {
        if req.method == "GET" && req.path.starts_with("/api/v1/files/media") {
            hits.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(300));
            return Reply::ok(serde_json::json!({ "files": files }));
        }
        Reply::error(404, "not_found")
    }))
}

#[test]
fn two_asks_at_once_make_one_media_request_and_a_later_one_none() {
    let hits = Arc::new(AtomicUsize::new(0));
    let api = counting_media(vec![media_file(&owner_id(1), false, None, None)], hits.clone());
    let engine = engine_at(&api.base, "an-invented-media-single-flight");
    let session = engine.acct.session_generation();
    std::thread::scope(|scope| {
        let a = scope.spawn(|| engine.preview_states_for(session));
        let b = scope.spawn(|| engine.preview_states_for(session));
        assert_eq!(a.join().unwrap().expect("a").len(), 1);
        assert_eq!(b.join().unwrap().expect("b").len(), 1);
    });
    assert_eq!(hits.load(Ordering::SeqCst), 1, "one read for two askers");
    engine.preview_states_for(session).expect("kept");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "none within 60 s");
}

#[test]
fn another_session_makes_its_own_media_request() {
    let hits = Arc::new(AtomicUsize::new(0));
    let api = counting_media(vec![], hits.clone());
    let engine = engine_at(&api.base, "an-invented-media-other-session");
    let first = engine.acct.session_generation();
    engine.preview_states_for(first).expect("first");
    {
        let _writes = engine.writes.write().unwrap();
        engine
            .acct
            .advance_session_generation_holding_session_write_lock(SessionTransition::Write);
        *engine.acct.session.lock().unwrap() = Some(Session {
            token: "an-invented-token".into(),
            master_key: KEY,
            email: None,
        });
    }
    let second = engine.acct.session_generation();
    engine.preview_states_for(second).expect("second");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[test]
fn the_pane_answers_without_averages_when_the_media_read_is_429_and_fails_without_the_setting() {
    let setting_ok = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let flag = setting_ok.clone();
    let api = FakeApi::start(Arc::new(move |req: &Request| {
        if req.path.starts_with("/api/v1/files/media") {
            return Reply::error(429, "server_busy");
        }
        if req.path.starts_with("/api/v1/files/previews/summary") {
            return Reply::ok(serde_json::json!({ "count": 3, "total_bytes": 300 }));
        }
        if req.path.contains("preview") && flag.load(Ordering::SeqCst) {
            return Reply::ok(serde_json::json!({ "enabled": true, "format": "jpeg", "px": 1920 }));
        }
        Reply::error(500, "boom")
    }));
    let engine = engine_at(&api.base, "an-invented-pane-429");
    let session = engine.acct.session_generation();
    let facts = engine.photo_previews_for(session).expect("answers");
    assert_eq!(facts.summary.count, 3);
    assert!(facts.averages.is_empty());
    setting_ok.store(false, Ordering::SeqCst);
    assert_eq!(engine.photo_previews_for(session).unwrap_err(), PreviewsRefused::Failed);
}

fn http_status(code: u16, retry_after_secs: Option<u64>) -> anyhow::Error {
    anyhow::Error::from(crate::api_client::DesktopApiError::HttpStatus {
        status: reqwest::StatusCode::from_u16(code).unwrap(),
        snippet: String::new(),
        retry_after_secs,
    })
}

#[test]
fn a_429_with_retry_after_7_on_the_grade_fetch_is_rate_limited_for_7_seconds() {
    assert_eq!(
        fetch_failure(&http_status(429, Some(7))),
        ThumbRefused::RateLimited {
            retry_after: Duration::from_secs(7)
        }
    );
    assert_eq!(
        fetch_failure(&http_status(429, None)),
        ThumbRefused::RateLimited {
            retry_after: Duration::from_secs(60)
        }
    );
}

#[test]
fn a_500_on_the_grade_fetch_still_fails() {
    assert_eq!(fetch_failure(&http_status(500, None)), ThumbRefused::Failed);
}
