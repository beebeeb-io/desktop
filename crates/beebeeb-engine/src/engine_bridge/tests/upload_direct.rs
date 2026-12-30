//! A large file goes straight to storage where the server offers it.
//!
//! A file of 64 MiB and more asks for direct transfer at its init; the server's answer decides the
//! session's way (`UploadResume.direct`). A direct session sends every part with `upload_part_direct`
//! in the same lanes, with the same pace and the same acknowledgements as the API path. When direct
//! gives up part-way, the session is abandoned and the same attempt opens a new one over the API. A
//! session that goes on after a restart keeps its way and its version: its plan is on disk
//! (`upload_goes_on`).

use std::collections::HashMap;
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
    /// answers `409 direct_unavailable`.
    fn start(offer_direct: bool, give_up_at: Option<u32>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let auth = base_url.trim_start_matches("http://").to_string();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::new(DirectMockState {
            inits: AtomicUsize::new(0),
            sessions: Mutex::new(HashMap::new()),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let server_requests = Arc::clone(&requests);
        let server_state = Arc::clone(&state);
        let server_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let started = std::time::Instant::now();
            while !server_stop.load(Ordering::SeqCst) && started.elapsed() < Duration::from_secs(120) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        let requests = Arc::clone(&server_requests);
                        let state = Arc::clone(&server_state);
                        let auth = auth.clone();
                        thread::spawn(move || {
                            let request = read_http_request(&mut stream);
                            requests.lock().unwrap().push(request.clone());
                            let response = direct_mock_response(&request, &state, &auth, offer_direct, give_up_at);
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

    /// The server has the live direct session `session` of `file_id` already.
    fn holds_direct_session(&self, session: &str, file_id: &str, size: i64) {
        self.state.sessions.lock().unwrap().insert(
            session.to_string(),
            MockSession {
                file_id: file_id.to_string(),
                object: "object-1".to_string(),
                direct: true,
                size,
            },
        );
    }

    fn finish(self) -> Vec<RecordedRequest> {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.join().unwrap();
        self.requests.lock().unwrap().clone()
    }
}

fn direct_mock_response(
    request: &RecordedRequest,
    state: &DirectMockState,
    auth: &str,
    offer_direct: bool,
    give_up_at: Option<u32>,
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
        // The server's answer decides the plan: a large file is four parts here.
        let (chunk_size, chunk_count) = if size as u64 >= LARGE_SIZE {
            (LARGE_CHUNK, LARGE_PARTS)
        } else {
            (
                body["chunk_size_bytes"].as_i64().unwrap_or(LARGE_CHUNK),
                body["chunk_count"].as_i64().unwrap_or(1),
            )
        };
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
    if method == "POST" && path.ends_with("/heartbeat") {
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
                let asked: serde_json::Value = serde_json::from_slice(&request.body).unwrap_or(serde_json::Value::Null);
                return http_json(
                    "200 OK",
                    serde_json::json!({ "index": index, "size": asked["size"], "skipped": false }),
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
    let server = DirectMock::start(true, None);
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
    let server = DirectMock::start(true, Some(1));
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), server.base_url.clone(), [42u8; 32]);
    // An op that gave direct transfer up is remembered by its id for the whole run: this test's own id keeps it from
    // the other tests.
    let op = PendingOperation { op_id: "op-upload-gives-up".into(), ..large_create_op(&payload) };
    bridge.db.enqueue_operation(&op).unwrap();

    let outcome = bridge.process_due_operations(dir.path(), 200).await.unwrap();
    assert_eq!(outcome.completed_op_ids, vec![op.op_id.clone()], "lands once");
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

/// A direct session with parts 0 and 1 at the server and part 2 sealed when the program stopped: the plan on disk goes
/// on with the same version, and only the other parts are sent, straight to storage.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_after_two_parts_sends_the_other_two_direct() {
    const PART: usize = 4096;
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let plain: Vec<u8> = (0..4 * PART).map(|byte| (byte % 251) as u8).collect();
    let payload = dir.path().join("large.bin");
    std::fs::write(&payload, &plain).unwrap();
    let server = DirectMock::start(true, None);
    server.holds_direct_session("session-1", LOCAL_ID, plain.len() as i64);
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), server.base_url.clone(), [43u8; 32]);
    bridge.db.enqueue_operation(&large_create_op(&payload)).unwrap();

    let session = UploadResume {
        op_id: OP_ID.into(),
        payload_path: payload.to_string_lossy().into_owned(),
        payload_size: plain.len() as i64,
        payload_mtime_ns: payload_mtime_ns(&payload),
        upload_session_id: "session-1".into(),
        server_file_id: LOCAL_ID.into(),
        object_version_id: "object-1".into(),
        chunk_size_bytes: PART as i64,
        chunk_count: 4,
        acked_chunks: 0,
        metadata_applied: true,
        is_create: true,
        self_minted: true,
        direct: true,
        completed_version: None,
        completed_object_version_id: None,
        completed_mime_type: None,
    };
    bridge.db.put_upload_resume(&session).unwrap();
    let (key, record) = bridge.upload_material(None, true, LOCAL_ID).unwrap();
    let name_key = beebeeb_core::kdf::FileKey::from_bytes(*key.as_bytes());
    let mut writer = beebeeb_core::chunk_stream::ChunkEncryptor::from_reader_with_file_key(
        key,
        LOCAL_ID,
        plain.len() as u64,
        PART as u64,
        std::fs::File::open(&payload).unwrap(),
    )
    .unwrap()
    .with_recorded_pin(record.format)
    .unwrap();
    let plan_dir = state.path().join("going-out").join(OP_ID);
    let staged_hash = bridge.db.staged_payload_hash(&payload.to_string_lossy()).unwrap();
    let mut plan =
        crate::engine_bridge::upload_goes_on::start_in(plan_dir.clone(), &session, &payload, staged_hash.as_deref())
            .expect("the plan is made");
    let mut frames: Vec<Vec<u8>> = (0..3)
        .map(|index| plan.frame(index, &mut writer, None).unwrap())
        .collect();
    let name = upload_v2::seal_completion_name(
        &bridge.db,
        LOCAL_ID,
        &writer,
        &name_key,
        record,
        true,
        "large.bin",
        None,
        None,
    )
    .unwrap();
    bridge.db.set_upload_completion_name(OP_ID, &name).unwrap();
    plan.landed(0);
    plan.landed(1);
    bridge.db.set_upload_resume_acked(OP_ID, 2).unwrap();
    drop(plan);

    let outcome = crate::state_paths::STATE_DIR_OVERRIDE
        .scope(state.path().to_path_buf(), bridge.process_due_operations(dir.path(), 200))
        .await
        .unwrap();
    assert_eq!(outcome.completed_op_ids, vec![OP_ID.to_string()]);
    assert!(outcome.retried_op_ids.is_empty());

    let requests = server.finish();
    assert!(
        !requests.iter().any(|r| r.path == "/api/v1/uploads/init"),
        "the session keeps its way; no new session opens"
    );
    assert!(!requests.iter().any(|r| r.path.ends_with("/upload/abandon")));
    let mut stored: Vec<(String, Vec<u8>)> = requests
        .iter()
        .filter(|r| r.method == "PUT" && r.path.starts_with(&format!("/{BUCKET}/")))
        .map(|r| (r.path.split('?').next().unwrap_or_default().to_string(), r.body.clone()))
        .collect();
    stored.sort();
    assert_eq!(
        stored.iter().map(|(path, _)| path.as_str()).collect::<Vec<_>>(),
        [
            format!("/{BUCKET}/u/session-1-2.bin"),
            format!("/{BUCKET}/u/session-1-3.bin")
        ],
        "the other two parts go direct"
    );
    assert_eq!(stored[0].1, frames[2], "a part that was sealed before goes out as the same bytes");
    assert_eq!(path_of(&requests, "POST", "/commit").len(), 2);
    let completes = path_of(&requests, "POST", "/complete");
    assert_eq!(completes.len(), 1);
    assert_eq!(completes[0].path, "/api/v1/uploads/session-1/complete");
    let last_commit = requests
        .iter()
        .rposition(|r| r.method == "POST" && r.path.ends_with("/commit"))
        .unwrap();
    let complete_pos = requests
        .iter()
        .position(|r| r.method == "POST" && r.path.ends_with("/complete"))
        .unwrap();
    assert!(last_commit < complete_pos, "complete only after every part is committed");

    // The four parts together are one version that opens whole.
    frames.push(stored[1].1.clone());
    let (published, _) = uploaded_record(&requests, &name_key);
    let mut reader = published.decryptor(name_key, LOCAL_ID);
    let mut opened = Vec::new();
    for frame in &frames {
        opened.extend_from_slice(&reader.push_frame(frame).expect("a part opens").data);
    }
    reader.finish().expect("the version is whole");
    assert_eq!(opened, plain);
    assert!(!plan_dir.exists(), "a sent file leaves no plan");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_under_64_mib_never_asks_for_direct() {
    let dir = tempfile::tempdir().unwrap();
    let payload = dir.path().join("small.bin");
    std::fs::write(&payload, b"0123456789abcdefghij").unwrap();
    let server = DirectMock::start(true, None);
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
