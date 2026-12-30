//! W292: a large file goes straight to storage where the server offers it.
//!
//! A file of 64 MiB and more asks for direct transfer at its init; the server's answer decides the
//! session's way (`UploadResume.direct`). A direct session sends every part with `upload_part_direct`
//! in the same lanes, with the same pace and the same acknowledgements as the API path. When direct
//! gives up part-way, the session is abandoned and the same attempt opens a new one over the API. A
//! session that goes on after a restart keeps its way; the server says which parts it already holds
//! (they come back skipped).

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use super::*;

const BUCKET: &str = "bb-test-01";
const DIRECT_CAP: &str = "object-upload-v1";

/// 64 MiB in chunks of 16 MiB: four parts. The direct tests use a sparse file of zeros.
const LARGE_SIZE: u64 = 64 * 1024 * 1024;
const LARGE_CHUNK: i64 = 16 * 1024 * 1024;
const LARGE_PARTS: i64 = 4;

const OP_ID: &str = "op-upload-direct";
const LOCAL_ID: &str = "0f6c1d2e-3a4b-4c5d-8e9f-a0b1c2d3e4f5";

fn large_create_op(payload: &Path) -> PendingOperation {
    let mut op = uploads_3::resumable_create_op(payload);
    op.op_id = OP_ID.into();
    op.file_id = Some(LOCAL_ID.into());
    op.metadata_json = Some(
        serde_json::json!({
            "operation": "create_file",
            "name_encrypted": "{\"cipher_suite\":\"V1Aes256Gcm\"}",
            "display_name": "large.bin",
            "content_type": "application/octet-stream"
        })
        .to_string(),
    );
    op
}

fn sparse_payload(dir: &Path, size: u64) -> std::path::PathBuf {
    let payload = dir.join("large.bin");
    let file = std::fs::File::create(&payload).unwrap();
    file.set_len(size).unwrap();
    payload
}

fn future_expiry() -> String {
    (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339()
}

struct MockSession {
    file_id: String,
    object: String,
    direct: bool,
    size: i64,
}

struct DirectMockState {
    /// 0: first pass; 1: the server was restarted (parts in `held` are there already).
    phase: AtomicUsize,
    inits: AtomicUsize,
    sessions: Mutex<HashMap<String, MockSession>>,
}

struct DirectMock {
    base_url: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    state: Arc<DirectMockState>,
    stop: Arc<AtomicBool>,
    handle: thread::JoinHandle<()>,
}

impl DirectMock {
    /// `offer_direct`: discovery offers direct uploads. `give_up_at`: a grant for this index or above
    /// answers `409 direct_unavailable`. `wait_from`: during the first pass, grants for this index or
    /// above wait until the phase changes. `held`: parts the server holds after the phase is 1.
    fn start(offer_direct: bool, give_up_at: Option<u32>, wait_from: Option<u32>, held: Vec<u32>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let auth = base_url.trim_start_matches("http://").to_string();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::new(DirectMockState {
            phase: AtomicUsize::new(0),
            inits: AtomicUsize::new(0),
            sessions: Mutex::new(HashMap::new()),
        });
        let held: BTreeSet<u32> = held.into_iter().collect();
        let stop = Arc::new(AtomicBool::new(false));
        let server_requests = Arc::clone(&requests);
        let server_state = Arc::clone(&state);
        let server_stop = Arc::clone(&stop);
        let server_base = base_url.clone();
        let handle = thread::spawn(move || {
            let started = std::time::Instant::now();
            while !server_stop.load(Ordering::SeqCst) && started.elapsed() < Duration::from_secs(120) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        let requests = Arc::clone(&server_requests);
                        let state = Arc::clone(&server_state);
                        let stop = Arc::clone(&server_stop);
                        let auth = auth.clone();
                        let base = server_base.clone();
                        let held = held.clone();
                        thread::spawn(move || {
                            let request = read_http_request(&mut stream);
                            requests.lock().unwrap().push(request.clone());
                            let response = direct_mock_response(
                                &request, &state, &stop, &auth, &base, offer_direct, give_up_at, wait_from,
                                &held,
                            );
                            let _ = stream.write_all(&response);
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("direct upload mock accept failed: {e}"),
                }
            }
        });
        Self {
            base_url,
            requests,
            state,
            stop,
            handle,
        }
    }

    fn set_phase(&self, phase: usize) {
        self.state.phase.store(phase, Ordering::SeqCst);
    }

    fn finish(self) -> Vec<RecordedRequest> {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.join().unwrap();
        self.requests.lock().unwrap().clone()
    }
}

#[allow(clippy::too_many_arguments)]
fn direct_mock_response(
    request: &RecordedRequest,
    state: &DirectMockState,
    stop: &AtomicBool,
    auth: &str,
    base: &str,
    offer_direct: bool,
    give_up_at: Option<u32>,
    wait_from: Option<u32>,
    held: &BTreeSet<u32>,
) -> Vec<u8> {
    let method = request.method.as_str();
    let path = request.path.as_str();
    if method == "GET" && path == "/api/v1/transfer/capabilities" {
        let upload = if offer_direct { vec![DIRECT_CAP] } else { Vec::new() };
        return http_json(
            "200 OK",
            serde_json::json!({
                "upload": upload,
                "storage_hosts": [auth],
                "storage_buckets": [{"host": auth, "bucket": BUCKET}],
            }),
        )
        .into_bytes();
    }
    if method == "POST" && path == "/api/v1/uploads/init" {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap_or(serde_json::Value::Null);
        let file_id = body["file_id"].as_str().unwrap_or("server-file").to_string();
        let size = body["file_size_bytes"].as_i64().unwrap_or(0);
        let chunk_size = body["chunk_size_bytes"].as_i64().unwrap_or(LARGE_CHUNK);
        let chunk_count = body["chunk_count"].as_i64().unwrap_or(LARGE_PARTS);
        let advertised = request
            .capabilities
            .as_deref()
            .is_some_and(|caps| caps.split(", ").any(|token| token == DIRECT_CAP));
        let direct = offer_direct && advertised;
        let n = state.inits.fetch_add(1, Ordering::SeqCst) + 1;
        let session = format!("session-{n}");
        let object = format!("object-{n}");
        state.sessions.lock().unwrap().insert(
            session.clone(),
            MockSession {
                file_id: file_id.clone(),
                object: object.clone(),
                direct,
                size,
            },
        );
        let mut answer = serde_json::json!({
            "file_id": file_id,
            "tenant_id": "tenant-1",
            "object_version_id": object,
            "upload_session_id": session,
            "chunk_size_bytes": chunk_size,
            "chunk_count": chunk_count,
            "storage_format_version": 2,
            "storage_pool_id": "pool-1",
            "region": "local"
        });
        if direct {
            answer["transport"] = serde_json::json!(DIRECT_CAP);
        }
        return http_json("200 OK", answer).into_bytes();
    }
    if method == "PATCH" && path.starts_with("/api/v1/files/") {
        return http_json("200 OK", serde_json::json!({ "ok": true })).into_bytes();
    }
    if method == "PUT" && path.starts_with("/api/v1/files/") && path.contains("/thumbnail") {
        return http_json("200 OK", serde_json::json!({ "message": "thumbnail uploaded" })).into_bytes();
    }
    if method == "POST" && path.ends_with("/upload/abandon") {
        return http_json("200 OK", serde_json::json!({ "abandoned": true })).into_bytes();
    }
    if method == "POST" && path.ends_with("/upload/heartbeat") {
        return http_json("200 OK", serde_json::json!({ "alive": true })).into_bytes();
    }
    if let Some(rest) = path.strip_prefix("/api/v1/uploads/") {
        let mut parts = rest.split('/');
        let session = parts.next().unwrap_or_default().to_string();
        let action = parts.next().unwrap_or_default();
        let index: u32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
        let is_direct = state
            .sessions
            .lock()
            .unwrap()
            .get(&session)
            .map(|s| s.direct)
            .unwrap_or(false);
        if method == "POST" && action == "chunks" {
            let next = parts.next().unwrap_or_default();
            if next == "grant" && is_direct {
                if give_up_at.is_some_and(|from| index >= from) {
                    return http_json(
                        "409 Conflict",
                        serde_json::json!({ "error": "direct_unavailable" }),
                    )
                    .into_bytes();
                }
                if let Some(from) = wait_from
                    && index >= from
                    && state.phase.load(Ordering::SeqCst) == 0
                {
                    let started = std::time::Instant::now();
                    while state.phase.load(Ordering::SeqCst) == 0
                        && !stop.load(Ordering::SeqCst)
                        && started.elapsed() < Duration::from_secs(30)
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                }
                if state.phase.load(Ordering::SeqCst) > 0 && held.contains(&index) {
                    return http_json(
                        "200 OK",
                        serde_json::json!({ "transport": DIRECT_CAP, "index": index, "skipped": true }),
                    )
                    .into_bytes();
                }
                return http_json(
                    "200 OK",
                    serde_json::json!({
                        "transport": DIRECT_CAP,
                        "index": index,
                        "skipped": false,
                        "method": "PUT",
                        "url": format!("http://{auth}/{BUCKET}/u/{session}-{index}.bin?X-Amz-Signature=sig"),
                        "headers": {"content-type": "application/octet-stream"},
                        "expires_at": future_expiry(),
                    }),
                )
                .into_bytes();
            }
            if next == "commit" && is_direct {
                return http_json(
                    "200 OK",
                    serde_json::json!({ "index": index, "size": request.body.len(), "skipped": false }),
                )
                .into_bytes();
            }
        }
        if method == "PUT" && action == "chunks" && !is_direct {
            return http_json(
                "200 OK",
                serde_json::json!({ "index": index, "size": request.body.len() as i64, "skipped": false }),
            )
            .into_bytes();
        }
        if method == "POST" && action == "complete" {
            let (file_id, object, size) = state
                .sessions
                .lock()
                .unwrap()
                .get(&session)
                .map(|s| (s.file_id.clone(), s.object.clone(), s.size))
                .unwrap_or_else(|| ("server-file".to_string(), "object".to_string(), 0));
            let mut answer = serde_json::json!({
                "file_id": file_id,
                "version_number": 1,
                "current_object_version_id": object,
                "size_bytes": size,
                "mime_type": "application/octet-stream"
            });
            if let Some(name) = completion_name(request) {
                answer["name_encrypted"] = serde_json::json!(name);
            }
            return http_json("200 OK", answer).into_bytes();
        }
    }
    if method == "PUT" && path.starts_with(&format!("/{BUCKET}/")) {
        return http_bytes("200 OK", b"");
    }
    let _ = base;
    http_json(
        "404 Not Found",
        serde_json::json!({ "error": format!("unexpected {method} {path}") }),
    )
    .into_bytes()
}

fn has_direct_capability(request: &RecordedRequest) -> bool {
    request
        .capabilities
        .as_deref()
        .is_some_and(|caps| caps.split(", ").any(|token| token == DIRECT_CAP))
}

fn path_of<'a>(requests: &'a [RecordedRequest], method: &str, suffix: &str) -> Vec<&'a RecordedRequest> {
    requests
        .iter()
        .filter(|r| r.method == method && r.path.ends_with(suffix))
        .collect()
}

#[test]
fn the_direct_threshold_is_64_mib() {
    use super::meta::upload_asks_direct;
    assert!(!upload_asks_direct(LARGE_SIZE - 1, false, false));
    assert!(upload_asks_direct(LARGE_SIZE, false, false));
    // Not for a share's file, and not for an op that gave direct up earlier in this run.
    assert!(!upload_asks_direct(LARGE_SIZE, true, false));
    assert!(!upload_asks_direct(LARGE_SIZE, false, true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_file_in_four_parts_goes_direct_and_completes() {
    let dir = tempfile::tempdir().unwrap();
    let payload = sparse_payload(dir.path(), LARGE_SIZE);
    let server = DirectMock::start(true, None, None, Vec::new());
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), server.base_url.clone(), [41u8; 32]);
    bridge.db.enqueue_operation(&large_create_op(&payload)).unwrap();

    let outcome = bridge.process_due_operations(dir.path(), 200).await.unwrap();
    assert_eq!(outcome.completed_op_ids, vec![OP_ID.to_string()]);
    assert!(outcome.retried_op_ids.is_empty());

    let requests = server.finish();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.method == "GET" && r.path == "/api/v1/transfer/capabilities")
            .count(),
        1,
        "the offer is asked once"
    );
    let inits: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/api/v1/uploads/init")
        .collect();
    assert_eq!(inits.len(), 1);
    assert!(has_direct_capability(inits[0]), "init asks for direct transfer");
    let init_body: serde_json::Value = serde_json::from_slice(&inits[0].body).unwrap();
    assert_eq!(init_body["chunk_count"].as_i64(), Some(4), "the file is four parts");

    let grants: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path.ends_with("/grant"))
        .collect();
    assert_eq!(grants.len(), 4, "every part is granted straight to storage");
    let storage_puts: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "PUT" && r.path.starts_with(&format!("/{BUCKET}/")))
        .collect();
    assert_eq!(storage_puts.len(), 4, "every part goes to storage");
    let commits: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path.ends_with("/commit"))
        .collect();
    assert_eq!(commits.len(), 4, "every part is committed");
    let api_puts: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "PUT" && r.path.starts_with("/api/v1/uploads/") && r.path.contains("/chunks/"))
        .collect();
    assert!(api_puts.is_empty(), "no part goes over the API");
    let completes: Vec<_> = path_of(&requests, "POST", "/complete");
    assert_eq!(completes.len(), 1);
    assert!(!requests.iter().any(|r| r.path.ends_with("/upload/abandon")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_give_up_at_the_second_part_starts_over_the_api_and_lands_once() {
    let dir = tempfile::tempdir().unwrap();
    let payload = sparse_payload(dir.path(), LARGE_SIZE);
    let server = DirectMock::start(true, Some(1), None, Vec::new());
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), server.base_url.clone(), [42u8; 32]);
    bridge.db.enqueue_operation(&large_create_op(&payload)).unwrap();

    let outcome = bridge.process_due_operations(dir.path(), 200).await.unwrap();
    assert_eq!(outcome.completed_op_ids, vec![OP_ID.to_string()], "lands once");
    assert!(outcome.retried_op_ids.is_empty(), "a give-up is no failed try");

    let requests = server.finish();
    let inits: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/api/v1/uploads/init")
        .collect();
    assert_eq!(inits.len(), 2, "the direct session and the API session");
    assert!(has_direct_capability(inits[0]));
    assert!(!has_direct_capability(inits[1]), "the new session goes over the API");

    let abandon_pos = requests
        .iter()
        .position(|r| r.method == "POST" && r.path.ends_with("/upload/abandon"))
        .expect("the direct session is abandoned");
    let second_init_pos = requests
        .iter()
        .position(|r| r.method == "POST" && r.path == "/api/v1/uploads/init" && !has_direct_capability(r))
        .unwrap();
    assert!(
        abandon_pos < second_init_pos,
        "the old session is abandoned before the new one opens"
    );
    let first_init_pos = requests
        .iter()
        .position(|r| r.method == "POST" && r.path == "/api/v1/uploads/init")
        .unwrap();
    let old_completes: Vec<_> = requests
        .iter()
        .enumerate()
        .filter(|(_, r)| {
            r.method == "POST" && r.path == "/api/v1/uploads/session-1/complete"
        })
        .map(|(i, _)| i)
        .collect();
    assert!(old_completes.is_empty(), "the abandoned session never completes");
    assert!(first_init_pos < abandon_pos);
    let completes: Vec<_> = path_of(&requests, "POST", "/complete");
    assert_eq!(completes.len(), 1);
    assert_eq!(completes[0].path, "/api/v1/uploads/session-2/complete");

    let api_puts: Vec<_> = requests
        .iter()
        .filter(|r| {
            r.method == "PUT" && r.path.starts_with("/api/v1/uploads/session-2/chunks/")
        })
        .collect();
    let mut indices: Vec<u32> = api_puts
        .iter()
        .map(|r| r.path.rsplit('/').next().unwrap().parse().unwrap())
        .collect();
    indices.sort_unstable();
    assert_eq!(indices, vec![0, 1, 2, 3], "all four parts go over the API in the new session");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_after_two_parts_sends_the_other_two_direct() {
    let dir = tempfile::tempdir().unwrap();
    let payload = sparse_payload(dir.path(), LARGE_SIZE);
    // First pass: parts 0 and 1 go direct; grants for 2 and 3 wait until the restart.
    let server = DirectMock::start(true, None, Some(2), vec![0, 1]);
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), server.base_url.clone(), [43u8; 32]);
    bridge.db.enqueue_operation(&large_create_op(&payload)).unwrap();

    {
        let first = bridge.process_due_operations(dir.path(), 200);
        tokio::pin!(first);
        loop {
            tokio::select! {
                outcome = &mut first => panic!("the first pass must be cut, not finish: {outcome:?}"),
                _ = tokio::time::sleep(Duration::from_millis(20)) => {
                    if bridge
                        .db
                        .get_upload_resume(OP_ID)
                        .unwrap()
                        .is_some_and(|row| row.acked_chunks >= 2 && row.direct)
                    {
                        break;
                    }
                }
            }
        }
    }
    // The process (or the line) was cut after two parts. The server comes back; it still holds 0 and 1.
    server.set_phase(1);
    let outcome = bridge.process_due_operations(dir.path(), 200).await.unwrap();
    assert_eq!(outcome.completed_op_ids, vec![OP_ID.to_string()]);
    assert!(outcome.retried_op_ids.is_empty());

    let requests = server.finish();
    let inits: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/api/v1/uploads/init")
        .collect();
    assert_eq!(inits.len(), 1, "the session keeps its way; no new session opens");
    assert!(has_direct_capability(inits[0]));
    assert!(!requests.iter().any(|r| r.path.ends_with("/upload/abandon")));

    // Only the other two parts go to storage: 0 and 1 come back skipped from the server.
    let storage_puts: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "PUT" && r.path.starts_with(&format!("/{BUCKET}/")))
        .collect();
    let put_parts: BTreeSet<String> = storage_puts
        .iter()
        .map(|r| {
            let name = r.path.trim_start_matches(&format!("/{BUCKET}/u/"));
            name.trim_end_matches(".bin")
                .rsplit('-')
                .next()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(put_parts, ["2", "3"].into_iter().map(str::to_string).collect(), "the other two parts go direct");
    let commits: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path.ends_with("/commit"))
        .collect();
    let committed: BTreeSet<String> = commits
        .iter()
        .map(|r| {
            r.path
                .trim_end_matches("/commit")
                .rsplit('/')
                .next()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(committed, ["2", "3"].into_iter().map(str::to_string).collect());
    let completes: Vec<_> = path_of(&requests, "POST", "/complete");
    assert_eq!(completes.len(), 1);
    assert_eq!(completes[0].path, "/api/v1/uploads/session-1/complete");
    // The skipped parts are granted but never PUT into storage; the complete comes after every commit.
    let last_commit = requests
        .iter()
        .rposition(|r| r.method == "POST" && r.path.ends_with("/commit"))
        .unwrap();
    let complete_pos = requests
        .iter()
        .position(|r| r.method == "POST" && r.path.ends_with("/complete"))
        .unwrap();
    assert!(last_commit < complete_pos, "complete only after every part is committed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_under_64_mib_never_asks_for_direct() {
    let dir = tempfile::tempdir().unwrap();
    let payload = dir.path().join("small.bin");
    std::fs::write(&payload, b"0123456789abcdefghij").unwrap();
    let server = DirectMock::start(true, None, None, Vec::new());
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), server.base_url.clone(), [44u8; 32]);
    let mut op = uploads_3::resumable_create_op(&payload);
    op.op_id = "op-upload-small".into();
    op.file_id = Some("local-file-small".into());
    bridge.db.enqueue_operation(&op).unwrap();

    let outcome = bridge.process_due_operations(dir.path(), 200).await.unwrap();
    assert_eq!(outcome.completed_op_ids, vec!["op-upload-small".to_string()]);

    let requests = server.finish();
    assert!(
        !requests
            .iter()
            .any(|r| r.method == "GET" && r.path == "/api/v1/transfer/capabilities"),
        "a small file never asks the server for direct transfer"
    );
    let inits: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/api/v1/uploads/init")
        .collect();
    assert_eq!(inits.len(), 1);
    assert!(!has_direct_capability(inits[0]));
    assert!(
        !requests.iter().any(|r| r.path.ends_with("/grant") || r.path.ends_with("/commit")),
        "no part goes through the direct calls"
    );
    assert_eq!(path_of(&requests, "POST", "/complete").len(), 1);
}
