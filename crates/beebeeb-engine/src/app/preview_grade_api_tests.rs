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

/// win-39: after Photo previews was switched on, the page said "Couldn't reach Beebeeb" although the setting and the
/// summary answered at once: the slow media list (the averages) was inside the page's one wait and turned all of it Offline.
#[test]
fn a_slow_media_list_does_not_fail_the_pane_that_has_its_setting() {
    let api = FakeApi::start(Arc::new(move |req: &Request| {
        if req.path.starts_with("/api/v1/files/media") {
            std::thread::sleep(std::time::Duration::from_secs(4));
            return Reply::ok(serde_json::json!({ "files": [] }));
        }
        if req.path.starts_with("/api/v1/files/previews/summary") {
            return Reply::ok(serde_json::json!({ "count": 3, "total_bytes": 300, "by_setting": [] }));
        }
        Reply::ok(serde_json::json!({ "value": { "enabled": true, "format": "heic", "px": 2560 } }))
    }));
    let engine = engine_at(&api.base, "an-invented-pane-slow-media");
    let session = engine.acct.session_generation();
    let started = std::time::Instant::now();
    let facts = engine.photo_previews_for(session).expect("the pane has its setting");
    // The media list has its own short wait (1 s under test): the page does not wait out the slow list (4 s here),
    // which in the app was the whole call's 20 s and then "offline".
    assert!(started.elapsed() < std::time::Duration::from_secs(3), "{:?}", started.elapsed());
    assert!(facts.setting.enabled);
    assert_eq!(facts.summary.count, 3);
    assert!(facts.averages.is_empty());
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

/// A server on this machine that answers every `GET /files/media` as `cut` says: `true` sends the head of a body
/// and closes the connection under it (what the app saw of production on 0.9.0-mac.46), `false` an empty list.
/// Counts the requests.
fn cutting_media(cut: Arc<std::sync::atomic::AtomicBool>, hits: Arc<AtomicUsize>) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut head = [0u8; 4096];
            let _ = stream.read(&mut head);
            hits.fetch_add(1, Ordering::SeqCst);
            let answer = if cut.load(Ordering::SeqCst) {
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 4096\r\nconnection: close\r\n\r\n{\"files\":["
            } else {
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 12\r\nconnection: close\r\n\r\n{\"files\":[]}"
            };
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    base
}

/// fixall C4 (0.9.0-mac.46, 12:54-13:02 UTC: `GET /files/media` 48 times in 8 minutes, 7 a minute at the end, every
/// one cut by the server): a media read that failed is not asked again by the next asker. Its failure answers every
/// asker for a minute, then two, four, eight, ten at most; a read that answers ends it.
#[test]
fn c4_a_media_read_that_failed_is_not_asked_again_until_its_wait_is_over() {
    const ATTEMPTS: usize = 3; // one read sends a cut body again twice (`BULK_BODY_ATTEMPTS`)
    let cut = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let hits = Arc::new(AtomicUsize::new(0));
    let base = cutting_media(cut.clone(), hits.clone());
    let engine = engine_at(&base, "an-invented-media-cut");
    let engine = &engine;
    let session = engine.acct.session_generation();
    let _slot = engine.hold_media_slot(session);
    let reads = || hits.load(Ordering::SeqCst) / ATTEMPTS;
    let minute = std::time::Duration::from_secs(60);

    // Ten looks of the grid, the pane and the fill: one read, and each is told the same failure.
    let first = engine.preview_states_for(session).unwrap_err();
    assert_eq!(reads(), 1);
    for _ in 0..9 {
        assert_eq!(engine.preview_states_for(session).unwrap_err(), first);
    }
    assert_eq!(reads(), 1, "a failed read is not asked again at once");
    assert_eq!(hits.load(Ordering::SeqCst), ATTEMPTS);

    // A minute later it is read again; it fails again, and the wait is two minutes now.
    engine.age_media_failure(session, minute);
    assert_eq!(engine.preview_states_for(session).unwrap_err(), first);
    assert_eq!(reads(), 2, "asked again after the wait");
    engine.age_media_failure(session, minute);
    engine.preview_states_for(session).unwrap_err();
    assert_eq!(reads(), 2, "the second failure waits two minutes");
    engine.age_media_failure(session, minute);
    engine.preview_states_for(session).unwrap_err();
    assert_eq!(reads(), 3);

    // Never longer than ten minutes, however often it failed.
    for _ in 0..8 {
        engine.age_media_failure(session, minute * 10);
        engine.preview_states_for(session).unwrap_err();
    }
    assert_eq!(reads(), 11, "ten minutes is the longest wait");

    // A run that makes previews must see the server now: it reads whatever the wait says, and its failure is kept too.
    let fresh = engine.account_call_for(session, |api| async move {
        engine.shared_media_read(session, &api, true).await.map(|_| ())
    });
    assert!(fresh.is_err());
    assert_eq!(reads(), 12, "a fresh read is not held back");

    // The server answers again: the list, kept as any answer is, and the next failure starts at a minute again.
    cut.store(false, Ordering::SeqCst);
    engine.preview_states_for(session).unwrap_err();
    assert_eq!(
        hits.load(Ordering::SeqCst),
        12 * ATTEMPTS,
        "still waiting: the server is not asked"
    );
    engine.age_media_failure(session, minute * 10);
    assert!(engine.preview_states_for(session).expect("the list").is_empty());
    engine.preview_states_for(session).expect("kept");
    assert_eq!(hits.load(Ordering::SeqCst), 12 * ATTEMPTS + 1);
    engine.forget_media_read(session);
    cut.store(true, Ordering::SeqCst);
    engine.preview_states_for(session).unwrap_err();
    engine.age_media_failure(session, minute);
    engine.preview_states_for(session).unwrap_err();
    assert_eq!(
        hits.load(Ordering::SeqCst),
        12 * ATTEMPTS + 1 + 2 * ATTEMPTS,
        "the wait starts at a minute again"
    );
}

/// fixall C4: a session Beebeeb refuses (401) is not a failure to wait out: nothing of it is kept.
#[test]
fn c4_a_refused_session_is_not_kept_as_a_failed_media_read() {
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let api = FakeApi::start(Arc::new(move |req: &Request| {
        if req.path.starts_with("/api/v1/files/media") {
            count.fetch_add(1, Ordering::SeqCst);
        }
        Reply::error(401, "unauthorized")
    }));
    let engine = engine_at(&api.base, "an-invented-media-401");
    let engine = &engine;
    let session = engine.acct.session_generation();
    let read = || {
        engine.account_call_for(session, |api| async move {
            engine.shared_media_read(session, &api, false).await.map(|_| ())
        })
    };
    assert_eq!(read().unwrap_err(), AccountCallError::SessionEnded);
    assert_eq!(read().unwrap_err(), AccountCallError::SessionEnded);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "each ask reaches the server: its 401 is the session's news"
    );
}

/// fixall C4 follow-up: a media read that never reached the server (Offline) is not a failure to wait out: when the
/// network is back the next asker reads again, not ten minutes later.
#[test]
fn c4_an_offline_media_read_is_not_kept_after_the_link_is_back() {
    use std::io::{Read, Write};
    // Nothing listens on the port first (connection refused: the call never reached a server).
    let addr = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let engine = engine_at(&format!("http://{addr}"), "an-invented-media-offline");
    let session = engine.acct.session_generation();
    let first = engine.preview_states_for(session).unwrap_err();
    assert_eq!(first, PreviewsRefused::Offline);
    // The link is back: a server answers on the same address.
    let listener = std::net::TcpListener::bind(addr).expect("the port is free again");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut head = [0u8; 4096];
            let _ = stream.read(&mut head);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 12\r\nconnection: close\r\n\r\n{\"files\":[]}",
            );
        }
    });
    let states = engine
        .preview_states_for(session)
        .expect("asked again at once: Offline was not kept");
    assert!(states.is_empty());
}
