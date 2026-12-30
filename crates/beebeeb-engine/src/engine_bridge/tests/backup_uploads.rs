//! LD-0113 Task D3: the backup uploader reads the person's own file in place and never deletes, moves, writes or
//! stages it (spec 2026-11-06 §6.1 point 4, §4.3; plan Task D3, Review Focus 2 and 3).

use super::*;
use crate::state_db::BackupEnqueue;

include!("fixture_backup.rs");

/// Spec §6.1 point 4 (the mutant test): a completed backup upload, a cancelled one, a resumed one, a sign-out with
/// backup ops queued and a turn-off of the folder each leave the source present and byte-identical (hash, length
/// and mtime before and after). Storing the source in `payload_path` turns it red (PR notes, "The required mutant").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_upload_leaves_source_byte_identical() {
    let mut checked = Vec::new();

    // 1. Completed: uploaded, recorded, the op gone.
    {
        let dir = tempfile::tempdir().unwrap();
        let source = person_file(dir.path(), "beach.txt", b"the person's own bytes");
        let before = source_state(&source);
        let server = UploadMockServer::start(false);
        let (bridge, sync_root) = backup_bridge(dir.path(), server.base_url.clone(), ALICE);
        let op_id = enqueue(&bridge, &source);
        let outcome = bridge.process_due_operations(&sync_root, 200).await.unwrap();
        assert_eq!(outcome.completed_op_ids, vec![op_id], "the upload completed");
        assert_eq!(
            bridge.db.backup_records("pictures").unwrap().len(),
            1,
            "and was recorded"
        );
        server.finish();
        assert_eq!(source_state(&source), before, "completed: the source changed");
        checked.push("completed");
    }

    // 2. Cancelled mid-upload (the pass is cut while chunk 1 hangs), then 3. restarted: a cut session is never
    //    continued (core's `resume_policy`: this build writes v2), so the retry abandons it and uploads the file whole
    //    in a new session.
    {
        let dir = tempfile::tempdir().unwrap();
        let source = person_file(dir.path(), "resume.bin", b"0123456789abcdefghij");
        let before = source_state(&source);
        let server = ResumableUploadMock::start(ResumeMockMode::HangOnce);
        let (bridge, sync_root) = backup_bridge(dir.path(), server.base_url.clone(), ALICE);
        let op_id = enqueue(&bridge, &source);
        let cut = tokio::time::timeout(
            Duration::from_millis(1500),
            bridge.process_due_operations(&sync_root, 200),
        )
        .await;
        assert!(cut.is_err(), "the first pass is cut mid-upload");
        let session = bridge
            .db
            .backup_upload_resume(&op_id)
            .unwrap()
            .expect("the session is kept for the retry");
        assert_eq!(session.acked_chunks, 1, "chunk 0 was acknowledged before the cut");
        assert_eq!(source_state(&source), before, "cancelled: the source changed");
        checked.push("cancelled");

        let outcome = bridge.process_due_operations(&sync_root, 200).await.unwrap();
        assert_eq!(outcome.completed_op_ids, vec![op_id.clone()], "the retry sends the file whole");
        assert_eq!(backup_ops(&bridge), 0);
        assert_eq!(bridge.db.backup_records("pictures").unwrap().len(), 1, "recorded once");
        let requests = server.finish();
        assert_eq!(
            count_requests(&requests, "POST", "/api/v1/uploads/init"),
            2,
            "a new session, never the cut one"
        );
        assert_eq!(
            requests
                .iter()
                .filter(|r| r.method == "POST" && r.path.ends_with("/upload/abandon"))
                .count(),
            1,
            "the cut session is abandoned on the server"
        );
        // Chunk lanes send chunk 2 while chunk 1 hangs, so it may reach the cut session before the cut; nothing
        // reaches it after the abandon.
        let abandon_at = requests
            .iter()
            .position(|r| r.method == "POST" && r.path.ends_with("/upload/abandon"))
            .expect("the cut session is abandoned");
        assert!(
            requests[abandon_at..].iter().all(|r| !r.path.starts_with("/api/v1/uploads/session-1/")),
            "nothing more is sent into the cut session"
        );
        assert!(count_requests(&requests, "PUT", "/api/v1/uploads/session-1/chunks/2") <= 1);
        assert_eq!(
            count_requests(&requests, "POST", "/api/v1/uploads/session-1/complete"),
            0
        );
        for index in 0..3 {
            assert_eq!(
                count_requests(&requests, "PUT", &format!("/api/v1/uploads/session-2/chunks/{index}")),
                1,
                "chunk {index} of the new session"
            );
        }
        assert_eq!(
            count_requests(&requests, "POST", "/api/v1/uploads/session-2/complete"),
            1
        );
        assert!(bridge.db.backup_upload_resume(&op_id).unwrap().is_none());
        assert_eq!(source_state(&source), before, "restarted: the source changed");
        checked.push("restarted");
    }

    // 4. Sign-out with backup ops queued, one with an open session: the keep step's read does not list them, and
    //    the sign-out purge (the same function the R10 reset runs) deletes nothing of the source.
    {
        let dir = tempfile::tempdir().unwrap();
        let in_flight = person_file(dir.path(), "in-flight.txt", b"chunk 0 fails, the session stays");
        let waiting = person_file(dir.path(), "waiting.txt", b"queued, never started");
        let before = (source_state(&in_flight), source_state(&waiting));
        let server = UploadMockServer::start(true);
        let (bridge, sync_root) = backup_bridge(dir.path(), server.base_url.clone(), ALICE);
        let in_flight_op = enqueue(&bridge, &in_flight);
        let outcome = bridge.process_due_operations(&sync_root, 200).await.unwrap();
        assert_eq!(
            outcome.retried_op_ids,
            vec![in_flight_op.clone()],
            "chunk 0 failed, so it retries"
        );
        assert!(
            bridge.db.backup_upload_resume(&in_flight_op).unwrap().is_some(),
            "with its session kept"
        );
        enqueue(&bridge, &waiting);
        assert_eq!(backup_ops(&bridge), 2, "precondition: two backup ops are queued");
        assert!(
            bridge.db.waiting_rows().unwrap().is_empty(),
            "the keep step and the purge guard never see a backup op"
        );
        // The sign-out purge itself was the 0.8.x Tauri shell's and went with it; its macOS rules are carried in
        // `native/beebeeb-drive-rune/docs/macos/sign-out-and-lock.md`.
        server.finish();
        assert_eq!(
            (source_state(&in_flight), source_state(&waiting)),
            before,
            "sign-out: a source changed"
        );
        checked.push("sign-out");
    }

    // 5. Turning the folder off mid-upload: its ops and sessions go, the session is abandoned on the server.
    {
        let dir = tempfile::tempdir().unwrap();
        let source = person_file(dir.path(), "turn-off.txt", b"the folder is turned off meanwhile");
        let before = source_state(&source);
        let server = UploadMockServer::start(true);
        let (bridge, sync_root) = backup_bridge(dir.path(), server.base_url.clone(), ALICE);
        let op_id = enqueue(&bridge, &source);
        bridge.process_due_operations(&sync_root, 200).await.unwrap();
        assert!(
            bridge.db.backup_upload_resume(&op_id).unwrap().is_some(),
            "precondition: a session is open"
        );
        assert_eq!(
            bridge.turn_off_backup_uploads("pictures").await.unwrap(),
            1,
            "the folder's op is dropped"
        );
        assert_eq!(backup_ops(&bridge), 0);
        assert_eq!(count_rows(&bridge, "backup_upload_resume"), 0, "with its session");
        let requests = server.finish();
        assert_eq!(
            requests.iter().filter(|r| r.path.ends_with("/upload/abandon")).count(),
            1,
            "abandoned"
        );
        assert_eq!(source_state(&source), before, "turn-off: the source changed");
        checked.push("turn-off");
    }

    assert_eq!(checked, ["completed", "cancelled", "restarted", "sign-out", "turn-off"]);
}

/// A backup upload whose `complete` committed on the server and whose answer was lost: the retry finds every chunk
/// acknowledged and the completion name stored, and sends `complete` again. Nothing else: no second session, no
/// chunk twice, no abandon, and the file is recorded once. Dropping the op here would leave the completed file
/// unrecorded, and the next pass would back it up a second time under a new id.
/// Mutant: the backup path without the complete-only rule (the op is dropped; nothing is recorded).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_backup_whose_complete_answer_was_lost_is_completed_again_and_recorded_once() {
    let dir = tempfile::tempdir().unwrap();
    let source = person_file(dir.path(), "lost-answer.bin", b"0123456789abcdefghij");
    let before = source_state(&source);
    let server = ResumableUploadMock::start(ResumeMockMode::CompleteLostOnce);
    let (bridge, sync_root) = backup_bridge(dir.path(), server.base_url.clone(), ALICE);
    let op_id = enqueue(&bridge, &source);

    let outcome = bridge.process_due_operations(&sync_root, 200).await.unwrap();
    assert_eq!(
        outcome.retried_op_ids,
        vec![op_id.clone()],
        "the lost answer is a retry"
    );
    let session = bridge
        .db
        .backup_upload_resume(&op_id)
        .unwrap()
        .expect("the session is kept");
    assert_eq!((session.acked_chunks, session.chunk_count), (3, 3));
    let stored = bridge
        .db
        .backup_upload_completion_name(&op_id)
        .unwrap()
        .expect("the completion name was stored before the first chunk");
    assert!(bridge.db.backup_records("pictures").unwrap().is_empty());

    let outcome = bridge.process_due_operations(&sync_root, 10_000).await.unwrap();
    assert_eq!(outcome.completed_op_ids, vec![op_id.clone()], "completed by the retry");
    assert_eq!(bridge.db.backup_records("pictures").unwrap().len(), 1, "recorded once");
    assert!(bridge.db.backup_upload_resume(&op_id).unwrap().is_none());
    assert_eq!(backup_ops(&bridge), 0);

    let requests = server.finish();
    assert_eq!(
        count_requests(&requests, "POST", "/api/v1/uploads/init"),
        1,
        "one session"
    );
    for index in 0..3 {
        assert_eq!(
            count_requests(&requests, "PUT", &format!("/api/v1/uploads/session-1/chunks/{index}")),
            1,
            "chunk {index} is sent once"
        );
    }
    let completes: Vec<&RecordedRequest> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/api/v1/uploads/session-1/complete")
        .collect();
    assert_eq!(completes.len(), 2, "complete, and complete again");
    for complete in &completes {
        assert_eq!(
            completion_name(complete).as_deref(),
            Some(stored.as_str()),
            "both carry the name stored before the first chunk"
        );
    }
    assert_eq!(
        requests.iter().filter(|r| r.path.ends_with("/upload/abandon")).count(),
        0,
        "a session whose complete may have committed is never abandoned"
    );
    assert_eq!(source_state(&source), before, "the source changed");
}

/// Serves a 3-chunk plan (8 + 8 + 4 bytes) and, while chunk 1 of the first session is in flight, changes the
/// source the way another program saving it would: new bytes, the same length, a later mtime.
struct ChangingSourceMock {
    base_url: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    stop: Arc<AtomicBool>,
    handle: thread::JoinHandle<()>,
}

impl ChangingSourceMock {
    fn start(source: PathBuf) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (server_requests, server_stop) = (Arc::clone(&requests), Arc::clone(&stop));
        let handle = thread::spawn(move || {
            let mut inits = 0;
            let mut changed = false;
            let mut row_name = serde_json::Value::Null;
            let started = std::time::Instant::now();
            while !server_stop.load(Ordering::SeqCst) && started.elapsed() < Duration::from_secs(20) {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(e) => panic!("changing-source mock accept failed: {e}"),
                };
                stream.set_nonblocking(false).unwrap();
                let request = read_http_request(&mut stream);
                server_requests.lock().unwrap().push(request.clone());
                let (method, path) = (request.method.as_str(), request.path.as_str());
                let response = if method == "POST" && path == "/api/v1/uploads/init" {
                    inits += 1;
                    let init: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                    row_name = init["file_name"].clone();
                    let file_id = init["file_id"].as_str().unwrap().to_string();
                    http_json(
                        "201 Created",
                        serde_json::json!({
                            "file_id": file_id, "tenant_id": "tenant-1",
                            "object_version_id": format!("object-init-{inits}"),
                            "upload_session_id": format!("session-{inits}"),
                            "chunk_size_bytes": 8, "chunk_count": 3,
                            "storage_format_version": 1, "storage_pool_id": "pool-1", "region": "local"
                        }),
                    )
                } else if let Some(index) = (method == "PUT").then(|| path.rsplit_once("/chunks/")).flatten() {
                    let index: u32 = index.1.parse().unwrap();
                    if path == "/api/v1/uploads/session-1/chunks/1" && !changed {
                        changed = true;
                        std::fs::write(&source, b"ABCDEFGHIJKLMNOPQRST").unwrap();
                        let later = std::time::SystemTime::now() + Duration::from_secs(60);
                        std::fs::File::options()
                            .write(true)
                            .open(&source)
                            .unwrap()
                            .set_modified(later)
                            .unwrap();
                    }
                    http_json(
                        "200 OK",
                        serde_json::json!({ "index": index, "size": request.body.len(), "skipped": false }),
                    )
                } else if method == "POST" && path.ends_with("/complete") {
                    // A server that does not publish the completion name (version metadata off): its
                    // answer names the row as it was, here the name the init carried, so the client
                    // publishes the commitment itself.
                    http_json(
                        "200 OK",
                        serde_json::json!({ "version_number": 1, "size_bytes": 20, "name_encrypted": row_name }),
                    )
                } else if method == "PATCH" && path.starts_with("/api/v1/files/") {
                    http_json("200 OK", serde_json::json!({ "ok": true }))
                } else if method == "POST" && path.ends_with("/upload/abandon") {
                    http_json("200 OK", serde_json::json!({ "abandoned": true }))
                } else {
                    http_json(
                        "404 Not Found",
                        serde_json::json!({ "error": format!("unexpected {method} {path}") }),
                    )
                };
                let _ = stream.write_all(response.as_bytes());
            }
        });
        Self {
            base_url,
            requests,
            stop,
            handle,
        }
    }

    fn finish(self) -> Vec<RecordedRequest> {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.join().unwrap();
        self.requests.lock().unwrap().clone()
    }
}

/// Review Focus 2: a file that changes while it uploads never lands torn. The session is abandoned
/// (`POST …/upload/abandon`) before `complete`, no record is written and the op is dropped; the next pass queues
/// the file again and uploads the new bytes, recording their fingerprint.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_upload_source_changed_midway_abandons_and_retries() {
    let dir = tempfile::tempdir().unwrap();
    let source = person_file(dir.path(), "edited.txt", b"0123456789abcdefghij");
    let server = ChangingSourceMock::start(source.clone());
    let (bridge, sync_root) = backup_bridge(dir.path(), server.base_url.clone(), ALICE);
    let first_op = enqueue(&bridge, &source);

    let outcome = bridge.process_due_operations(&sync_root, 200).await.unwrap();
    assert_eq!(
        outcome.retried_op_ids,
        vec![first_op.clone()],
        "the changed file is retried"
    );
    assert!(outcome.completed_op_ids.is_empty(), "and never reported as completed");
    assert!(
        bridge.db.backup_records("pictures").unwrap().is_empty(),
        "no record of the torn read"
    );
    assert_eq!(
        backup_ops(&bridge),
        0,
        "the op is dropped; the next pass queues the file again"
    );
    assert!(bridge.db.backup_upload_resume(&first_op).unwrap().is_none());

    // The next pass: it sees no record, so it queues the file again with what it finds now.
    let second_op = enqueue(&bridge, &source);
    let outcome = bridge.process_due_operations(&sync_root, 300).await.unwrap();
    assert_eq!(outcome.completed_op_ids, vec![second_op]);

    let requests = server.finish();
    let inits: Vec<String> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/api/v1/uploads/init")
        .map(|r| {
            serde_json::from_slice::<serde_json::Value>(&r.body).unwrap()["file_id"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(inits.len(), 2, "one session per pass");
    assert_eq!(
        count_requests(&requests, "POST", &format!("/api/v1/files/{}/upload/abandon", inits[0])),
        1,
        "the torn session is abandoned"
    );
    assert_eq!(
        count_requests(&requests, "POST", "/api/v1/uploads/session-1/complete"),
        0,
        "the torn session is never completed"
    );
    assert_eq!(
        count_requests(&requests, "POST", "/api/v1/uploads/session-2/complete"),
        1
    );
    assert_eq!(
        count_requests(&requests, "DELETE", &format!("/api/v1/files/{}", inits[0])),
        0,
        "never trashed"
    );
    // This server's `complete` does not publish the completion name (its answer names the row as it
    // was), so the client publishes the commitment itself, before the upload is recorded: one
    // metadata update whose name carries the record of the name `complete` was sent. Without it the
    // new version's v2 content would sit under a name with no commitment and open nowhere.
    // Mutant: no update after `complete` (the count is 0).
    let sent = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/api/v1/uploads/session-2/complete")
        .find_map(completion_name)
        .expect("complete carried the completion name");
    let published: Vec<serde_json::Value> = requests
        .iter()
        .filter(|r| r.method == "PATCH" && r.path == format!("/api/v1/files/{}", inits[1]))
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(published.len(), 1, "one metadata update after complete: {published:?}");
    let key = hydration_test_key([31u8; 32], &inits[1]);
    let opened = |sealed: &str| {
        let opened = beebeeb_core::encrypt::decrypt_file_metadata_with_key(&key, sealed).unwrap();
        (ContentRecord::of(&opened), opened.name)
    };
    let (sent_record, sent_name) = opened(&sent);
    assert!(
        sent_record.version.is_some(),
        "the completion name carries a commitment"
    );
    assert_eq!(
        opened(published[0]["name_encrypted"].as_str().unwrap()),
        (sent_record, sent_name),
        "the update carries this upload's commitment, under the row's name"
    );
    assert!(published[0].get("parent_id").is_none(), "the update moves nothing");
    let records = bridge.db.backup_records("pictures").unwrap();
    let now = beebeeb_backup::fingerprint(&source).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(
        (
            records[0].size,
            records[0].modified_ms,
            records[0].remote_id.to_string()
        ),
        (now.size, now.modified_ms, inits[1].clone()),
        "the record is of the new bytes, in the second session's file"
    );
    assert_eq!(
        std::fs::read(&source).unwrap(),
        b"ABCDEFGHIJKLMNOPQRST",
        "the other program's save is intact"
    );
}

/// Spec §6.1 point 4: a backup op writes its record and nothing else. It never takes the sync-root upload: no
/// `files` row, no landing, no finalization journal, no staged copy, no session in `upload_resume`, nothing in the
/// sync root; and the sync uploader refuses a backup claim outright.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_op_never_runs_sync_root_finalization() {
    let dir = tempfile::tempdir().unwrap();
    let source = person_file(dir.path(), "notes.txt", b"backed up, never finalized");
    let server = UploadMockServer::start(false);
    let (bridge, sync_root) = backup_bridge(dir.path(), server.base_url.clone(), ALICE);

    // The sync uploader refuses a backup claim, before any request or row.
    let refused_op = enqueue(&bridge, &source);
    let ClaimOutcome::Claimed(claimed) = bridge.db.claim_operation(&refused_op, 200).unwrap() else {
        panic!("the backup op is claimable");
    };
    assert_eq!(claimed.origin, crate::state_db::OpOrigin::Backup);
    let mut errors = Vec::new();
    let refusal = bridge
        .upload_version(&claimed.op, Some(&claimed), &sync_root, &mut errors)
        .await
        .expect_err("the sync uploader refuses a backup op");
    assert!(
        refusal.to_string().contains("never takes the sync-root upload path"),
        "{refusal}"
    );

    // The runner sends it to the backup uploader.
    let landings = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = Arc::clone(&landings);
    bridge.seams.arm("landing:after_complete", move || {
        seen.fetch_add(1, Ordering::SeqCst);
    });
    let outcome = bridge.process_due_operations(&sync_root, 300).await.unwrap();
    assert_eq!(outcome.completed_op_ids, vec![refused_op.clone()]);
    let requests = server.finish();
    let file_id = init_item_id(&requests);

    assert_eq!(landings.load(Ordering::SeqCst), 0, "the sync-root landing never ran");
    assert!(bridge.db.get_file(&file_id).unwrap().is_none(), "no files row");
    assert!(
        bridge.db.upload_finalizations().unwrap().is_empty(),
        "no finalization journal row"
    );
    assert!(
        bridge.db.staged_payloads_for_signout().unwrap().is_empty(),
        "no staged copy"
    );
    assert!(
        bridge.db.get_upload_resume(&refused_op).unwrap().is_none(),
        "no sync session row"
    );
    assert_eq!(
        count_requests(&requests, "PATCH", &format!("/api/v1/files/{file_id}")),
        0,
        "no metadata step"
    );
    assert_eq!(
        std::fs::read_dir(&sync_root).unwrap().count(),
        0,
        "nothing was written into the sync root"
    );
    let records = bridge.db.backup_records("pictures").unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].remote_id.to_string(),
        file_id,
        "the record names the uploaded file"
    );
    assert_eq!(std::fs::read(&source).unwrap(), b"backed up, never finalized");
}

/// Spec Amendment 8: every request the backup pass makes carries `X-Beebeeb-Origin: backup`: the init, each
/// chunk, the complete and a photo's thumbnails of a completed upload, and the abandon of a changed one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_requests_carry_the_backup_origin_header() {
    let mut seen: Vec<RecordedRequest> = Vec::new();

    // A photo that uploads: init, chunk, complete, the two thumbnails.
    {
        let dir = tempfile::tempdir().unwrap();
        let pictures = dir.path().join("Pictures");
        std::fs::create_dir_all(&pictures).unwrap();
        let source = pictures.join("beach.png");
        write_test_png(&source);
        let server = UploadMockServer::start(false);
        let (bridge, sync_root) = backup_bridge(dir.path(), server.base_url.clone(), ALICE);
        let op_id = enqueue(&bridge, &source);
        let outcome = bridge.process_due_operations(&sync_root, 200).await.unwrap();
        assert_eq!(outcome.completed_op_ids, vec![op_id]);
        assert!(
            outcome.post_complete_errors.is_empty(),
            "{:?}",
            outcome.post_complete_errors
        );
        seen.extend(server.finish());
    }
    // A file that changes while it uploads: the abandon.
    {
        let dir = tempfile::tempdir().unwrap();
        let source = person_file(dir.path(), "edited.txt", b"0123456789abcdefghij");
        let server = ChangingSourceMock::start(source.clone());
        let (bridge, sync_root) = backup_bridge(dir.path(), server.base_url.clone(), ALICE);
        enqueue(&bridge, &source);
        bridge.process_due_operations(&sync_root, 200).await.unwrap();
        seen.extend(server.finish());
    }

    let kinds = |pred: &dyn Fn(&RecordedRequest) -> bool| seen.iter().filter(|r| pred(r)).count();
    assert_eq!(kinds(&|r| r.method == "POST" && r.path == "/api/v1/uploads/init"), 2);
    assert!(kinds(&|r| r.method == "PUT" && r.path.contains("/chunks/")) >= 2);
    assert_eq!(kinds(&|r| r.method == "POST" && r.path.ends_with("/complete")), 1);
    assert_eq!(
        kinds(&|r| r.method == "PUT" && r.path.contains("/thumbnail")),
        2,
        "medium and large"
    );
    assert_eq!(kinds(&|r| r.method == "POST" && r.path.ends_with("/upload/abandon")), 1);
    let without: Vec<String> = seen
        .iter()
        .filter(|r| r.origin.as_deref() != Some(beebeeb_types::backup::ORIGIN_BACKUP))
        .map(|r| format!("{} {} {:?}", r.method, r.path, r.origin))
        .collect();
    assert!(
        without.is_empty(),
        "{} of {} backup requests lack the origin header: {without:?}",
        without.len(),
        seen.len()
    );
}

/// The first init's `file_id` in `requests`.
fn init_file_ids(requests: &[RecordedRequest]) -> Vec<String> {
    requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/api/v1/uploads/init")
        .map(|r| {
            serde_json::from_slice::<serde_json::Value>(&r.body).unwrap()["file_id"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect()
}

/// Plan Amendment 1 item 11: a `Changed` file uploads as a new version of its record's `remote_id`, never as a
/// second file, and the completed record keeps one key per remote file (a record of the same remote file under
/// another key goes).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changed_backup_uploads_a_new_version_of_the_remote_file() {
    let dir = tempfile::tempdir().unwrap();
    let source = person_file(dir.path(), "notes.txt", b"version one");
    let server = UploadMockServer::start(false);
    let (bridge, sync_root) = backup_bridge(dir.path(), server.base_url.clone(), ALICE);
    let first = enqueue(&bridge, &source);
    let outcome = bridge.process_due_operations(&sync_root, 200).await.unwrap();
    assert_eq!(outcome.completed_op_ids, vec![first]);
    let recorded = bridge.db.backup_records("pictures").unwrap();
    assert_eq!(recorded.len(), 1);
    let remote_id = recorded[0].remote_id;

    // The person edits the file; the pass pairs it with its record (here also under a new key: the remote file
    // keeps one key).
    std::fs::write(&source, b"version two, longer").unwrap();
    let mut changed = pictures_request(&source);
    changed.key = "Notes/notes.txt".to_string();
    changed.reason = beebeeb_core::backup::UploadReason::Changed;
    changed.record_key = Some("notes.txt".to_string());
    changed.remote_id = Some(remote_id);
    let BackupEnqueue::Queued(second) = bridge.enqueue_backup_upload(&changed).unwrap() else {
        panic!("the changed file is queued");
    };
    let outcome = bridge.process_due_operations(&sync_root, 300).await.unwrap();
    assert_eq!(outcome.completed_op_ids, vec![second]);

    let requests = server.finish();
    assert_eq!(
        init_file_ids(&requests),
        vec![remote_id.to_string(), remote_id.to_string()],
        "one remote file, two versions"
    );
    let records = bridge.db.backup_records("pictures").unwrap();
    assert_eq!(records.len(), 1, "one key per remote file: {records:?}");
    assert_eq!(
        (records[0].key.as_str(), records[0].remote_id),
        ("Notes/notes.txt", remote_id)
    );
    assert_eq!(records[0].size, 19, "the record is the new version's fingerprint");

    // `Changed` with no remote file is a contract violation, never a guess.
    let mut orphan = pictures_request(&source);
    orphan.reason = beebeeb_core::backup::UploadReason::Changed;
    assert!(bridge.enqueue_backup_upload(&orphan).is_err());
}

/// `BackupHost::enqueue_upload`: a key already queued is not queued twice, and a key whose `BackedUp` record has
/// the request's size and `modified_ms` (an upload that completed after the pass read the records) is dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_enqueue_drops_duplicates_and_keys_already_backed_up() {
    let dir = tempfile::tempdir().unwrap();
    let source = person_file(dir.path(), "dup.txt", b"queued once");
    let server = UploadMockServer::start(false);
    let (bridge, sync_root) = backup_bridge(dir.path(), server.base_url.clone(), ALICE);
    let op_id = enqueue(&bridge, &source);
    assert_eq!(
        bridge.enqueue_backup_upload(&pictures_request(&source)).unwrap(),
        BackupEnqueue::AlreadyQueued(op_id.clone())
    );
    assert_eq!(backup_ops(&bridge), 1);
    bridge.process_due_operations(&sync_root, 200).await.unwrap();
    assert_eq!(
        bridge.enqueue_backup_upload(&pictures_request(&source)).unwrap(),
        BackupEnqueue::AlreadyBackedUp,
        "the plan read the records before this upload completed"
    );
    assert_eq!(backup_ops(&bridge), 0);
    std::fs::write(&source, b"changed since, and longer").unwrap();
    assert!(matches!(
        bridge.enqueue_backup_upload(&pictures_request(&source)).unwrap(),
        BackupEnqueue::Queued(_)
    ));
    server.finish();
}

/// `BackupHost::turn_off` (spec §4.2 rule 11): every queued upload of the category is dropped and each open
/// session abandoned on the server; another category's op and the backup's records stay, and no source changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turn_off_drops_pending_ops_abandons_sessions_keeps_backup() {
    let dir = tempfile::tempdir().unwrap();
    let in_flight = person_file(dir.path(), "in-flight.txt", b"chunk 0 fails, the session stays");
    let waiting = person_file(dir.path(), "waiting.txt", b"queued, never started");
    let before = (source_state(&in_flight), source_state(&waiting));
    let server = UploadMockServer::start(true);
    let (bridge, sync_root) = backup_bridge(dir.path(), server.base_url.clone(), ALICE);
    let owner = bridge.db.backup_owner_key().unwrap().unwrap();
    bridge
        .db
        .hold_lock_for_test()
        .execute(
            "INSERT INTO backup_records (account_owner, category, key, size, modified_ms, remote_id, uploaded_at_ms)
                 VALUES (?1, 'pictures', 'earlier.jpg', 3, 1, '0193b1a6-0000-7000-8000-000000000001', 1)",
            [&owner],
        )
        .unwrap();
    let in_flight_op = enqueue(&bridge, &in_flight);
    bridge.process_due_operations(&sync_root, 200).await.unwrap();
    let session = bridge
        .db
        .backup_upload_resume(&in_flight_op)
        .unwrap()
        .expect("precondition: a session");
    enqueue(&bridge, &waiting);
    let mut documents = pictures_request(&waiting);
    documents.category = beebeeb_types::backup::Category::Documents;
    assert!(matches!(
        bridge.enqueue_backup_upload(&documents).unwrap(),
        BackupEnqueue::Queued(_)
    ));
    assert_eq!(backup_ops(&bridge), 3);

    assert_eq!(bridge.turn_off_backup_uploads("pictures").await.unwrap(), 2);
    let requests = server.finish();
    let abandons: Vec<&str> = requests
        .iter()
        .filter(|r| r.path.ends_with("/upload/abandon"))
        .map(|r| r.path.as_str())
        .collect();
    assert_eq!(
        abandons,
        vec![format!("/api/v1/files/{}/upload/abandon", session.server_file_id).as_str()]
    );
    assert_eq!(backup_ops(&bridge), 1, "the documents op stays");
    assert_eq!(count_rows(&bridge, "backup_upload_resume"), 0);
    assert_eq!(
        bridge.db.backup_records("pictures").unwrap().len(),
        1,
        "the backup's records stay"
    );
    assert_eq!((source_state(&in_flight), source_state(&waiting)), before);
}

/// Review 2026-11-07, findings 1 and 2: a backup op that used up its retries holds its key for nothing (the pass
/// does not skip it and the next enqueue replaces it), and a session whose op the Settings switch purged is
/// abandoned on the server by the runner, not left open until the lease sweep.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_parked_backup_op_never_holds_its_key_and_a_purged_session_is_abandoned() {
    let dir = tempfile::tempdir().unwrap();
    let source = person_file(dir.path(), "outlook.pst", b"held open elsewhere");
    let server = UploadMockServer::start(true);
    let (bridge, sync_root) = backup_bridge(dir.path(), server.base_url.clone(), ALICE);
    let parked = enqueue(&bridge, &source);
    bridge.process_due_operations(&sync_root, 200).await.unwrap();
    let session = bridge
        .db
        .backup_upload_resume(&parked)
        .unwrap()
        .expect("precondition: a session");
    bridge
        .db
        .hold_lock_for_test()
        .execute(
            "UPDATE operation_queue SET attempts = max_attempts WHERE op_id = ?1",
            [&parked],
        )
        .unwrap();
    assert!(
        bridge.db.backup_held_keys("pictures").unwrap().is_empty(),
        "a parked op holds no key"
    );
    let fresh = match bridge.enqueue_backup_upload(&pictures_request(&source)).unwrap() {
        BackupEnqueue::Queued(op_id) => op_id,
        other => panic!("the parked op replaced, got {other:?}"),
    };
    assert_ne!(fresh, parked);
    assert_eq!(backup_ops(&bridge), 1);

    // The Settings switch purges the queue (no API client there); the runner abandons the session.
    bridge.process_due_operations(&sync_root, 200).await.unwrap();
    let open = bridge
        .db
        .backup_upload_resume(&fresh)
        .unwrap()
        .expect("precondition: the new op's session");
    assert_eq!(bridge.db.purge_backup_source_ops("pictures").unwrap(), 1);
    bridge.abandon_orphaned_backup_sessions().await;
    let requests = server.finish();
    let abandoned: Vec<&str> = requests
        .iter()
        .filter(|r| r.path.ends_with("/upload/abandon"))
        .map(|r| r.path.as_str())
        .collect();
    assert!(
        abandoned.contains(&format!("/api/v1/files/{}/upload/abandon", open.server_file_id).as_str()),
        "the purged op's session is abandoned: {abandoned:?} (the parked one was {})",
        session.server_file_id
    );
    assert_eq!(count_rows(&bridge, "backup_upload_resume"), 0);
}

/// W298: a switched-off backup source leaves no plan folder, and a folder of an op that is still there is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_off_a_backup_source_leaves_no_plan_folder() {
    let dir = tempfile::tempdir().unwrap();
    let source = person_file(dir.path(), "turn-off-plan.bin", b"the folder is switched off");
    let before = source_state(&source);
    let server = UploadMockServer::start(true);
    let (bridge, sync_root) = backup_bridge(dir.path(), server.base_url.clone(), ALICE);
    let op_id = enqueue(&bridge, &source);
    bridge.process_due_operations(&sync_root, 200).await.unwrap();
    assert!(
        bridge.db.backup_upload_resume(&op_id).unwrap().is_some(),
        "precondition: a session is open"
    );

    let state = tempfile::tempdir().unwrap();
    let going_out = state.path().join("going-out");
    let live = going_out.join(format!("backup-{op_id}"));
    std::fs::create_dir_all(&live).unwrap();
    std::fs::write(live.join("plan.json"), b"{}").unwrap();
    let orphan = going_out.join("backup-00000000-0000-4000-8000-000000000000");
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::write(orphan.join("plan.json"), b"{}").unwrap();

    crate::state_paths::STATE_DIR_OVERRIDE
        .scope(state.path().to_path_buf(), async {
            crate::engine_bridge::upload_goes_on::forget_gone(&crate::identity::TEST, &bridge.db);
            assert!(!orphan.exists(), "a folder without an op goes");
            assert!(live.exists(), "the folder of a live op stays");
            assert_eq!(
                bridge.turn_off_backup_uploads("pictures").await.unwrap(),
                1,
                "the folder's op is dropped"
            );
            assert!(!live.exists(), "the switched-off source leaves no folder");
        })
        .await;
    assert_eq!(backup_ops(&bridge), 0);
    assert_eq!(count_rows(&bridge, "backup_upload_resume"), 0);
    let requests = server.finish();
    assert_eq!(
        requests.iter().filter(|r| r.path.ends_with("/upload/abandon")).count(),
        1,
        "abandoned"
    );
    assert_eq!(source_state(&source), before, "the source is never written");
}

/// A backup with two of its four chunks at the server when the program stopped goes on from its plan: only the other
/// two are sent, the version opens whole, and the person's file is as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_backup_goes_on_after_a_restart_and_is_recorded_once() {
    const PIECE: usize = 1024;
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let plain: Vec<u8> = (0..4 * PIECE).map(|byte| (byte % 251) as u8).collect();
    let source = person_file(dir.path(), "film.bin", &plain);
    let before = source_state(&source);
    let server = ResumableUploadMock::start(ResumeMockMode::Live);
    let (bridge, sync_root) = backup_bridge(dir.path(), server.base_url.clone(), ALICE);
    let op_id = enqueue(&bridge, &source);
    let file_id = bridge.db.backup_upload_op(&op_id).unwrap().expect("the op is queued").file_id;

    let session = crate::state_db::BackupUploadResume {
        op_id: op_id.clone(),
        server_file_id: file_id.clone(),
        upload_session_id: "session-1".into(),
        object_version_id: "object-init-1".into(),
        chunk_size_bytes: PIECE as i64,
        chunk_count: 4,
        acked_chunks: 0,
        chunk_format: beebeeb_core::chunk_stream::ChunkFormat::V2.as_u8(),
        fingerprint: beebeeb_backup::fingerprint(&source).unwrap(),
    };
    bridge
        .db
        .hold_lock_for_test()
        .execute(
            "INSERT INTO backup_upload_resume (
                op_id, server_file_id, upload_session_id, object_version_id, chunk_size_bytes, chunk_count,
                acked_chunks, chunk_format, source_size, source_modified_ms, source_file_id, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0)",
            rusqlite::params![
                session.op_id,
                session.server_file_id,
                session.upload_session_id,
                session.object_version_id,
                session.chunk_size_bytes,
                session.chunk_count,
                session.acked_chunks,
                session.chunk_format,
                session.fingerprint.size as i64,
                session.fingerprint.modified_ms,
                session.fingerprint.file_id.map(|id| id.to_string()),
            ],
        )
        .unwrap();
    assert_eq!(
        bridge.db.backup_upload_resume(&op_id).unwrap().as_ref(),
        Some(&session),
        "precondition: the session is read back as it was opened"
    );

    // Chunks 0 to 2 were sealed, and the server has 0 and 1.
    let (key, record, _) = owned_material(&bridge.db, bridge.api.master_key(), &file_id).unwrap();
    let name_key = beebeeb_core::kdf::FileKey::from_bytes(*key.as_bytes());
    let mut writer = beebeeb_core::chunk_stream::ChunkEncryptor::from_reader_with_file_key(
        key,
        &file_id,
        plain.len() as u64,
        PIECE as u64,
        std::fs::File::open(&source).unwrap(),
    )
    .unwrap()
    .with_recorded_pin(record.format)
    .unwrap();
    let plan_dir = state.path().join("going-out").join(format!("backup-{op_id}"));
    let mut plan = crate::engine_bridge::upload_goes_on::start_backup_in(plan_dir.clone(), &session, &source)
        .expect("the plan is made");
    let mut frames: Vec<Vec<u8>> = (0..3)
        .map(|index| plan.frame(index, &mut writer, None).unwrap())
        .collect();
    let name = upload_v2::seal_completion_name(
        &bridge.db, &file_id, &writer, &name_key, record, true, "film.bin", None, None,
    )
    .unwrap();
    bridge.db.set_backup_upload_completion_name(&op_id, &name).unwrap();
    plan.landed(0);
    plan.landed(1);
    bridge.db.set_backup_upload_resume_acked(&op_id, 2).unwrap();
    drop(plan);

    let outcome = crate::state_paths::STATE_DIR_OVERRIDE
        .scope(state.path().to_path_buf(), bridge.process_due_operations(&sync_root, 200))
        .await
        .unwrap();
    assert_eq!(outcome.completed_op_ids, vec![op_id.clone()], "the backup goes on and lands");
    assert_eq!(backup_ops(&bridge), 0);
    assert_eq!(bridge.db.backup_records("pictures").unwrap().len(), 1, "recorded once");
    assert!(bridge.db.backup_upload_resume(&op_id).unwrap().is_none());

    let requests = server.finish();
    assert_eq!(count_requests(&requests, "POST", "/api/v1/uploads/init"), 0, "no new session");
    assert!(!requests.iter().any(|r| r.path.ends_with("/upload/abandon")));
    let mut sent: Vec<(String, Vec<u8>)> = requests
        .iter()
        .filter(|r| r.method == "PUT" && r.path.contains("/chunks/"))
        .map(|r| (r.path.clone(), r.body.clone()))
        .collect();
    sent.sort();
    assert_eq!(
        sent.iter().map(|(path, _)| path.as_str()).collect::<Vec<_>>(),
        ["/api/v1/uploads/session-1/chunks/2", "/api/v1/uploads/session-1/chunks/3"],
        "only the chunks the server does not have"
    );
    assert_eq!(sent[0].1, frames[2], "a chunk that was sealed before goes out as the same bytes");
    assert_eq!(count_requests(&requests, "POST", "/api/v1/uploads/session-1/complete"), 1);

    // The four chunks together are one version that opens whole.
    frames.push(sent[1].1.clone());
    let (published, _) = uploaded_record(&requests, &name_key);
    let mut reader = published.decryptor(name_key, &file_id);
    let mut opened = Vec::new();
    for frame in &frames {
        opened.extend_from_slice(&reader.push_frame(frame).expect("a chunk opens").data);
    }
    reader.finish().expect("the version is whole");
    assert_eq!(opened, plain);
    assert!(!plan_dir.exists(), "a finished backup leaves no plan folder");
    assert_eq!(source_state(&source), before, "the source is never written");
}
