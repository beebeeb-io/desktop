use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use serde_json::json;

use super::*;
use crate::api_client::DirectUploadFailed;
use crate::direct_download::test_support::{Mock, Reply, Seen, capture_logs};

const BUCKET: &str = "bb-test-01";
const SIGNED: &str = "AKIDSECRETSIG2173";
const TOKEN: &str = "session-token-for-direct-upload-tests";
const FRAME: &[u8] = b"ciphertext-frame-0001";

fn future_expiry() -> String {
    (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339()
}

fn grant_link(auth: &str) -> Reply {
    Reply::json(
        200,
        json!({
            "transport": "object-upload-v1",
            "index": 0,
            "skipped": false,
            "method": "PUT",
            "url": format!("http://{auth}/{BUCKET}/u/0.bin?X-Amz-Signature={SIGNED}"),
            "headers": {"content-type": "application/octet-stream"},
            "expires_at": future_expiry(),
        }),
    )
}

/// A mock server that answers discovery with uploads offered and its own authority as the one
/// allowed bucket pair; every other request goes to `route`.
fn mock_with(route: impl Fn(&Seen, &str) -> Reply + Send + Sync + 'static) -> Mock {
    let authority: Arc<std::sync::Mutex<String>> = Arc::new(std::sync::Mutex::new(String::new()));
    let slot = authority.clone();
    let route = Arc::new(route);
    let mock = Mock::start(Arc::new(move |seen: &Seen| {
        let auth = slot.lock().unwrap().clone();
        if seen.method == "GET" && seen.path() == "/api/v1/transfer/capabilities" {
            Reply::json(
                200,
                json!({
                    "upload": ["object-upload-v1"],
                    "storage_hosts": [auth],
                    "storage_buckets": [{"host": auth, "bucket": BUCKET}],
                }),
            )
        } else {
            route(seen, &auth)
        }
    }));
    *authority.lock().unwrap() = mock.authority.clone();
    mock
}

#[test]
fn init_with_direct_names_the_upload_capability() {
    let direct = SealedFor::ThisAccount.init_capabilities(true);
    assert!(direct
        .split(", ")
        .any(|token| token == beebeeb_core::direct_transfer::CAP_OBJECT_UPLOAD_V1));
    assert!(direct.split(", ").any(|token| token == "file-write-v2"));
    assert!(!SealedFor::ThisAccount
        .init_capabilities(false)
        .contains("object-upload-v1"));
    let shared = SealedFor::ItsOwner.init_capabilities(true);
    assert!(shared.split(", ").any(|token| token == "shared-write-v1"));
    assert!(shared
        .split(", ")
        .any(|token| token == beebeeb_core::direct_transfer::CAP_OBJECT_UPLOAD_V1));
}

#[test]
fn a_whole_part_goes_grant_put_commit() {
    let mock = mock_with(|seen, auth| match (seen.method.as_str(), seen.path()) {
        ("POST", "/api/v1/uploads/sess-1/chunks/0/grant") => grant_link(auth),
        ("PUT", path) if path.starts_with("/bb-test-01/") => Reply::bare(200),
        ("POST", "/api/v1/uploads/sess-1/chunks/0/commit") => Reply::json(
            200,
            json!({"index": 0, "size": FRAME.len(), "skipped": false}),
        ),
        _ => Reply::bare(404),
    });
    let res = run_async(async {
        let client = link_client(mock.base.clone());
        client
            .upload_part_direct("sess-1", 0, Bytes::from_static(FRAME), SealedFor::ThisAccount, None)
            .await
    });
    let res = res.expect("the part is stored");
    assert_eq!(res.index, 0);
    assert_eq!(res.size, FRAME.len() as i64);
    assert_eq!(res.skipped, None);

    let seen = mock.seen();
    let puts: Vec<_> = seen.iter().filter(|s| s.method == "PUT").collect();
    assert_eq!(puts.len(), 1);
    let put = puts[0];
    assert_eq!(put.path(), "/bb-test-01/u/0.bin");
    assert_eq!(put.query(), format!("X-Amz-Signature={SIGNED}"));
    assert_eq!(put.body, FRAME);
    assert_eq!(put.header("content-type"), Some("application/octet-stream"));
    assert_eq!(put.header("authorization"), None);
    assert_eq!(put.header("cookie"), None);
    assert_eq!(put.header("x-beebeeb-capabilities"), None);

    let grants: Vec<_> = seen
        .iter()
        .filter(|s| s.path() == "/api/v1/uploads/sess-1/chunks/0/grant")
        .collect();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].method, "POST");
    assert_eq!(grants[0].header("authorization"), Some("Bearer tok"));
    assert_eq!(grants[0].body, br#"{"size":21}"#);
    let commits: Vec<_> = seen
        .iter()
        .filter(|s| s.path() == "/api/v1/uploads/sess-1/chunks/0/commit")
        .collect();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].method, "POST");
    assert_eq!(commits[0].header("authorization"), Some("Bearer tok"));
    assert_eq!(commits[0].body, br#"{"size":21}"#);
}

#[test]
fn a_part_already_there_counts_as_sent() {
    let mock = mock_with(|seen, _auth| match (seen.method.as_str(), seen.path()) {
        ("POST", "/api/v1/uploads/sess-1/chunks/0/grant") => Reply::json(
            200,
            json!({"transport": "object-upload-v1", "index": 0, "skipped": true}),
        ),
        _ => Reply::bare(404),
    });
    let res = run_async(async {
        let client = link_client(mock.base.clone());
        client
            .upload_part_direct("sess-1", 0, Bytes::from_static(FRAME), SealedFor::ThisAccount, None)
            .await
    });
    let res = res.expect("the part counts as sent");
    assert_eq!(res.index, 0);
    assert_eq!(res.size, FRAME.len() as i64);
    assert_eq!(res.skipped, Some(true));
    assert_eq!(mock.count(|s| s.method == "PUT"), 0);
    assert_eq!(mock.count(|s| s.path().ends_with("/commit")), 0);
}

#[test]
fn a_link_to_another_host_gives_up() {
    let mock = mock_with(|seen, _auth| match (seen.method.as_str(), seen.path()) {
        ("POST", "/api/v1/uploads/sess-1/chunks/0/grant") => Reply::json(
            200,
            json!({
                "transport": "object-upload-v1",
                "index": 0,
                "skipped": false,
                "method": "PUT",
                "url": format!("http://elsewhere.example/{BUCKET}/u/0.bin?X-Amz-Signature={SIGNED}"),
                "headers": {"content-type": "application/octet-stream"},
                "expires_at": future_expiry(),
            }),
        ),
        _ => Reply::bare(404),
    });
    let client = link_client(mock.base.clone());
    let res = run_async(async {
        client
            .upload_part_direct("sess-1", 0, Bytes::from_static(FRAME), SealedFor::ThisAccount, None)
            .await
    });
    assert!(matches!(res, Err(DirectUploadFailed::GaveUp)));
    assert_eq!(mock.count(|s| s.method == "PUT"), 0);
    assert_eq!(mock.count(|s| s.path().ends_with("/grant")), 1);
    assert!(run_async(client.direct_upload_offer()).is_none());
}

#[test]
fn a_put_that_fails_twice_then_works_is_retried_with_a_new_link() {
    let puts = Arc::new(AtomicUsize::new(0));
    let grants = Arc::new(AtomicUsize::new(0));
    let p = puts.clone();
    let g = grants.clone();
    let mock = mock_with(move |seen, auth| match (seen.method.as_str(), seen.path()) {
        ("POST", "/api/v1/uploads/sess-1/chunks/0/grant") => {
            g.fetch_add(1, Ordering::SeqCst);
            grant_link(auth)
        }
        ("PUT", _) => {
            if p.fetch_add(1, Ordering::SeqCst) < 2 {
                Reply::bare(503)
            } else {
                Reply::bare(200)
            }
        }
        ("POST", "/api/v1/uploads/sess-1/chunks/0/commit") => Reply::json(
            200,
            json!({"index": 0, "size": FRAME.len(), "skipped": false}),
        ),
        _ => Reply::bare(404),
    });
    let res = run_async(async {
        let client = link_client(mock.base.clone());
        client
            .upload_part_direct("sess-1", 0, Bytes::from_static(FRAME), SealedFor::ThisAccount, None)
            .await
    });
    assert!(res.is_ok());
    assert_eq!(puts.load(Ordering::SeqCst), 3);
    assert_eq!(grants.load(Ordering::SeqCst), 3);
    assert_eq!(mock.count(|s| s.path().ends_with("/commit")), 1);
}

#[test]
fn direct_unavailable_gives_up_and_stops_offering() {
    let mock = mock_with(|seen, _auth| match (seen.method.as_str(), seen.path()) {
        ("POST", "/api/v1/uploads/sess-1/chunks/0/grant") => {
            Reply::json(409, json!({"error": "direct_unavailable"}))
        }
        _ => Reply::bare(404),
    });
    let client = link_client(mock.base.clone());
    let res = run_async(async {
        client
            .upload_part_direct("sess-1", 0, Bytes::from_static(FRAME), SealedFor::ThisAccount, None)
            .await
    });
    assert!(matches!(res, Err(DirectUploadFailed::GaveUp)));
    assert_eq!(mock.count(|s| s.path().ends_with("/grant")), 1);
    assert_eq!(mock.count(|s| s.method == "PUT"), 0);
    assert!(run_async(client.direct_upload_offer()).is_none());
}

#[test]
fn a_full_account_and_a_session_that_is_gone_keep_their_status() {
    for (status, code, refusal) in [
        (413, "quota_exceeded", Some(UploadRefusalCode::QuotaExceeded)),
        (404, "upload_session_not_found", None),
    ] {
        let mock = mock_with(move |seen, _auth| match (seen.method.as_str(), seen.path()) {
            ("POST", "/api/v1/uploads/sess-1/chunks/0/grant") => Reply::json(status, json!({"error": code})),
            _ => Reply::bare(404),
        });
        let client = link_client(mock.base.clone());
        let res = run_async(async {
            client
                .upload_part_direct("sess-1", 0, Bytes::from_static(FRAME), SealedFor::ThisAccount, None)
                .await
        });
        let Err(DirectUploadFailed::Failed(error)) = res else {
            panic!("the file does not go over the API for {status}");
        };
        let Some(DesktopApiError::UploadRefused(refused)) = error.downcast_ref::<DesktopApiError>() else {
            panic!("the answer {status} keeps its type");
        };
        assert_eq!(refused.status(), Some(status));
        assert_eq!(refused.code, refusal);
        assert!(!error.to_string().contains("sess-1"));
        assert_eq!(mock.count(|s| s.path().ends_with("/grant")), 1);
        assert!(run_async(client.direct_upload_offer()).is_some());
    }
}

#[test]
fn another_file_that_gave_up_ends_no_session() {
    let mock = mock_with(|seen, auth| match (seen.method.as_str(), seen.path()) {
        ("POST", "/api/v1/uploads/sess-1/chunks/0/grant") => grant_link(auth),
        ("PUT", _) => Reply::bare(200),
        ("POST", "/api/v1/uploads/sess-1/chunks/0/commit") => Reply::json(
            200,
            json!({"index": 0, "size": FRAME.len(), "skipped": false}),
        ),
        _ => Reply::bare(404),
    });
    let client = link_client(mock.base.clone());
    client.note_direct_upload_gave_up();
    assert!(run_async(client.direct_upload_offer()).is_none());
    let res = run_async(async {
        client
            .upload_part_direct("sess-1", 0, Bytes::from_static(FRAME), SealedFor::ThisAccount, None)
            .await
    });
    assert!(res.is_ok());
}

#[test]
fn commit_in_progress_waits_and_commits_again() {
    let commits = Arc::new(AtomicUsize::new(0));
    let c = commits.clone();
    let mock = mock_with(move |seen, auth| match (seen.method.as_str(), seen.path()) {
        ("POST", "/api/v1/uploads/sess-1/chunks/0/grant") => grant_link(auth),
        ("PUT", _) => Reply::bare(200),
        ("POST", "/api/v1/uploads/sess-1/chunks/0/commit") => {
            if c.fetch_add(1, Ordering::SeqCst) == 0 {
                Reply::json(409, json!({"error": "commit_in_progress"})).with_header("Retry-After", "1")
            } else {
                Reply::json(
                    200,
                    json!({"index": 0, "size": FRAME.len(), "skipped": false}),
                )
            }
        }
        _ => Reply::bare(404),
    });
    let res = run_async(async {
        let client = link_client(mock.base.clone());
        client
            .upload_part_direct("sess-1", 0, Bytes::from_static(FRAME), SealedFor::ThisAccount, None)
            .await
    });
    assert!(res.is_ok());
    let commit_times: Vec<_> = mock
        .seen()
        .into_iter()
        .filter(|s| s.path().ends_with("/commit"))
        .map(|s| s.at)
        .collect();
    assert_eq!(commit_times.len(), 2);
    assert!(commit_times[1].duration_since(commit_times[0]) >= Duration::from_millis(900));
    assert_eq!(mock.count(|s| s.path().ends_with("/grant")), 1);
    assert_eq!(mock.count(|s| s.method == "PUT"), 1);
}

fn assert_clean(text: &str, what: &str) {
    for needle in [SIGNED, "X-Amz-Signature", BUCKET, "/u/", TOKEN, "elsewhere.example"] {
        assert!(!text.contains(needle), "{what} holds {needle:?}");
    }
}

#[test]
fn no_link_and_no_token_reach_a_log_line_or_an_error() {
    let token_client = |base: String| ApiClient::new(base, TOKEN.into(), [0u8; 32]);

    // A link to another host, with a signature in it.
    let mock = mock_with(|seen, _auth| match (seen.method.as_str(), seen.path()) {
        ("POST", "/api/v1/uploads/sess-1/chunks/0/grant") => Reply::json(
            200,
            json!({
                "transport": "object-upload-v1",
                "index": 0,
                "skipped": false,
                "method": "PUT",
                "url": format!("http://elsewhere.example/{BUCKET}/u/0.bin?X-Amz-Signature={SIGNED}"),
                "headers": {"content-type": "application/octet-stream"},
                "expires_at": future_expiry(),
            }),
        ),
        _ => Reply::bare(404),
    });
    let base = mock.base.clone();
    let (res, logs) = run_async(capture_logs(async move {
        token_client(base)
            .upload_part_direct("sess-1", 0, Bytes::from_static(FRAME), SealedFor::ThisAccount, None)
            .await
    }));
    let err = res.expect_err("the link is refused");
    assert_clean(&logs, "logs of a refused link");
    assert_clean(&err.to_string(), "the refused link's error");
    assert_clean(&format!("{err:?}"), "the refused link's Debug");
    assert!(matches!(err, DirectUploadFailed::GaveUp));
    assert_eq!(mock.count(|s| s.method == "PUT"), 0);

    // A storage PUT that fails, then a grant that says direct_unavailable.
    let puts = Arc::new(AtomicUsize::new(0));
    let p = puts.clone();
    let mock = mock_with(move |seen, auth| match (seen.method.as_str(), seen.path()) {
        ("POST", "/api/v1/uploads/sess-1/chunks/0/grant") => {
            if p.load(Ordering::SeqCst) == 0 {
                grant_link(auth)
            } else {
                Reply::json(409, json!({"error": "direct_unavailable"}))
            }
        }
        ("PUT", _) => {
            p.fetch_add(1, Ordering::SeqCst);
            Reply::bare(500)
        }
        _ => Reply::bare(404),
    });
    let base = mock.base.clone();
    let (res, logs) = run_async(capture_logs(async move {
        token_client(base)
            .upload_part_direct("sess-1", 0, Bytes::from_static(FRAME), SealedFor::ThisAccount, None)
            .await
    }));
    let err = res.expect_err("the PUT failed");
    assert_clean(&logs, "logs of a failed PUT");
    assert_clean(&err.to_string(), "the failed PUT's error");
    assert_clean(&format!("{err:?}"), "the failed PUT's Debug");
    assert!(matches!(err, DirectUploadFailed::GaveUp));
    let put_seen: Vec<_> = mock.seen().into_iter().filter(|s| s.method == "PUT").collect();
    assert_eq!(put_seen.len(), 1);
    assert_eq!(put_seen[0].header("authorization"), None);
    assert_eq!(put_seen[0].header("cookie"), None);
    assert_eq!(put_seen[0].header("x-beebeeb-capabilities"), None);
    for (name, value) in &put_seen[0].headers {
        assert!(!value.contains(TOKEN), "storage header {name} holds the token");
        assert!(!value.contains(SIGNED), "storage header {name} holds the signature");
    }

    // An authorization answer is a failure, not a give-up.
    let mock = mock_with(|seen, _auth| match (seen.method.as_str(), seen.path()) {
        ("POST", "/api/v1/uploads/sess-1/chunks/0/grant") => Reply::bare(403),
        _ => Reply::bare(404),
    });
    let base = mock.base.clone();
    let (res, logs) = run_async(capture_logs(async move {
        token_client(base)
            .upload_part_direct("sess-1", 0, Bytes::from_static(FRAME), SealedFor::ThisAccount, None)
            .await
    }));
    let err = res.expect_err("the grant was refused");
    assert_clean(&logs, "logs of a refused grant");
    assert_clean(&err.to_string(), "the refused grant's error");
    assert_clean(&format!("{err:?}"), "the refused grant's Debug");
    assert!(matches!(err, DirectUploadFailed::Failed(_)));
}
