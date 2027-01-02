pub(super) fn test_bridge(db_path: &Path) -> EngineBridge {
    let db = Arc::new(StateDb::open(db_path).unwrap());
    let api = Arc::new(ApiClient::new(
        "https://api.beebeeb.io".into(),
        "token".into(),
        [7u8; 32],
    ));
    EngineBridge::new(&crate::identity::REAL, db, api)
}

pub(super) fn test_bridge_with_api(db_path: &Path, base_url: String, master_key: [u8; 32]) -> EngineBridge {
    let db = Arc::new(StateDb::open(db_path).unwrap());
    let api = Arc::new(ApiClient::new(base_url, "token".into(), master_key).with_rate_limits(
        std::time::Duration::from_millis(10),
        std::time::Duration::from_millis(100),
    ));
    EngineBridge::new(&crate::identity::REAL, db, api).with_session(crate::account::SessionGeneration::for_test(1))
}

#[derive(Debug, Clone)]
pub(super) struct RecordedRequest {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) body: Vec<u8>,
    /// LD-0113: the `X-Beebeeb-Origin` header, when the request carried one.
    pub(super) origin: Option<String>,
    /// The `X-Beebeeb-Capabilities` header, when the request carried one.
    pub(super) capabilities: Option<String>,
}

pub(super) struct UploadMockServer {
    pub(super) base_url: String,
    pub(super) requests: Arc<Mutex<Vec<RecordedRequest>>>,
    pub(super) handle: thread::JoinHandle<()>,
    pub(super) shutdown: Arc<AtomicBool>,
}

/// A chunk the server could not take: tried again.
const CHUNK_FAILS: &str = "500 Internal Server Error";

impl UploadMockServer {
    pub(super) fn start(fail_chunk: bool) -> Self {
        Self::start_inner(fail_chunk.then_some(CHUNK_FAILS), false)
    }

    /// Variant whose chunk is refused with an answer waiting does not cure and that leaves the session open (422): such
    /// an upload uses up its attempts. After a 500 it is tried again without end.
    pub(super) fn start_refusing_the_chunk() -> Self {
        Self::start_inner(Some("422 Unprocessable Entity"), false)
    }

    /// Variant whose `PUT …/thumbnail` responses are 500s — drives the
    /// task-1700 diagnosability test (failed post-complete work must be
    /// visible on the outcome, never silent).
    pub(super) fn start_failing_thumbnail_uploads(fail_chunk: bool) -> Self {
        Self::start_inner(fail_chunk.then_some(CHUNK_FAILS), true)
    }

    fn start_inner(chunk_answer: Option<&'static str>, fail_thumbnails: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let server_requests = Arc::clone(&requests);
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_shutdown = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            let started = std::time::Instant::now();
            // What a server remembers of a completed upload: the file's name is the completion name
            // of its last upload (chunk format v2). `GET /api/v1/files/{id}` serves it.
            let mut last_init_file: Option<String> = None;
            let mut names = std::collections::HashMap::<String, String>::new();
            loop {
                // Task 1700: shutdown is owned by `finish()`, not by an
                // idle timer. The old heuristic — stop 300ms after the
                // request count reached a minimum — raced the client's
                // post-complete thumbnail work: every mock response says
                // `Connection: close`, so the thumbnail PUTs need a fresh
                // accept, and under enough runner load the decode + 2×
                // WebP-encode + encrypt gap exceeds the window.
                // The listener then dies first, the upload fails with a
                // connection error, the product's warn swallows it (no
                // subscriber in tests), and the test panicked at the
                // thumbnail expect with no trail — exactly the Windows CI
                // flake of task 1700. Recording happens-before the
                // response is written, and the response happens-before
                // the client's next step, so by the time `finish()` runs
                // every recorded request is already in the list.
                if server_shutdown.load(Ordering::SeqCst) {
                    break;
                }
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // The listener above is non-blocking so this accept
                        // loop can poll it (see the WouldBlock arm below),
                        // but the *accepted* stream must be put back into
                        // blocking mode before handing it to
                        // `read_http_request`, which does a raw, un-retried
                        // `.read().unwrap()`. Without this, under enough
                        // scheduler contention the request bytes can still
                        // be in flight when `read` is called, and a
                        // non-blocking read returns `WouldBlock` instead of
                        // waiting — panicking the mock server's accept
                        // thread. `IpcHydrationMock::start` (below) already
                        // does this; this server predates that fix and was
                        // missing it, causing an intermittent
                        // `Os { code: 35, kind: WouldBlock }` panic under
                        // shared-machine load (confirmed via task 1546's
                        // and task 1538's independent gate runs: 3 distinct
                        // tests using this helper each panicked here under
                        // load and passed 3/3 when rerun in isolation).
                        stream.set_nonblocking(false).unwrap();
                        let request = read_http_request(&mut stream);
                        if request.method == "POST" && request.path == "/api/v1/uploads/init" {
                            last_init_file = serde_json::from_slice::<serde_json::Value>(&request.body)
                                .ok()
                                .and_then(|body| body["file_id"].as_str().map(str::to_string));
                        }
                        if request.method == "POST"
                            && request.path.ends_with("/complete")
                            && let (Some(file), Some(name)) = (last_init_file.clone(), completion_name(&request))
                        {
                            names.insert(file, name);
                        }
                        let served_row = (request.method == "GET")
                            .then(|| request.path.strip_prefix("/api/v1/files/"))
                            .flatten()
                            .filter(|id| !id.contains('/'))
                            .and_then(|id| names.get(id).map(|name| (id.to_string(), name.clone())));
                        let response = match served_row {
                            Some((id, name)) => http_json(
                                "200 OK",
                                serde_json::json!({ "id": id, "name_encrypted": name, "is_folder": false }),
                            ),
                            None => upload_mock_response(&request, chunk_answer, fail_thumbnails),
                        };
                        server_requests.lock().unwrap().push(request);
                        stream.write_all(response.as_bytes()).unwrap();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        // Only for a test that hangs; the flag above ends
                        // it. Counted from the start of the server, so far
                        // above what a test takes on a busy machine.
                        if started.elapsed() >= Duration::from_secs(300) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("upload mock accept failed: {e}"),
                }
            }
        });
        Self {
            base_url,
            requests,
            handle,
            shutdown,
        }
    }

    pub(super) fn finish(self) -> Vec<RecordedRequest> {
        self.shutdown.store(true, Ordering::SeqCst);
        self.handle.join().unwrap();
        Arc::try_unwrap(self.requests).unwrap().into_inner().unwrap()
    }
}

/// Headers-only variant for bodiless GETs that treats a peer hang-up before
/// the headers arrive as `None` instead of a panic (task 1670 issue 3: the
/// cancelled-hydrate test hangs the daemon up while it is connecting, and on
/// a busy CI runner that can land before the request line is sent).
pub(super) fn read_http_request_or_hangup(stream: &mut std::net::TcpStream) -> Option<RecordedRequest> {
    let mut buffer = Vec::new();
    let mut temp = [0u8; 4096];
    loop {
        let read = std::io::Read::read(stream, &mut temp).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&temp[..read]);
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buffer).to_string();
    let mut parts = head.lines().next()?.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    Some(RecordedRequest {
        method,
        path,
        body: Vec::new(),
        origin: None,
        capabilities: None,
    })
}
