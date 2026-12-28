//! Chunk lanes (`engine_bridge/chunk_lanes.rs`): a gap in the committed chunks would complete a file with a
//! chunk missing, so a failed chunk is sent again by its own lane and the record only grows in order.

use super::uploads_3::{ResumableUploadMock, ResumeMockMode};
use super::*;
use crate::engine_bridge::chunk_lanes::{ChunkAcked, UPLOAD_LANES, UploadPace, send_in_lanes, send_rest_in_lanes};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicUsize};

fn frames() -> Vec<Vec<u8>> {
    (0..6u8).map(|i| vec![i; 100 + usize::from(i)]).collect()
}

fn client(base_url: String) -> ApiClient {
    ApiClient::new(base_url, "token".into(), [5u8; 32])
        .with_rate_limits(Duration::from_millis(10), Duration::from_millis(100))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chunk_lanes_chunk_2_of_6_failing_twice_is_sent_again_and_the_session_completes_whole() {
    let server = ResumableUploadMock::start(ResumeMockMode::Plain);
    let api = client(server.base_url.clone());
    // A link that drops: this listener takes chunk 2's first two sends and closes each connection
    // without an answer (a real transport error, at once on every OS).
    let dropper = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = client(format!("http://{}", dropper.local_addr().unwrap()));
    let dropping = thread::spawn(move || {
        for _ in 0..2 {
            let (stream, _) = dropper.accept().unwrap();
            drop(stream);
        }
    });
    let started = std::time::Instant::now();
    let frames = frames();
    let attempts_of_2 = AtomicU32::new(0);
    let mut sealed = Vec::new();
    let mut acks: Vec<ChunkAcked> = Vec::new();
    let peak = send_in_lanes(
        6,
        UPLOAD_LANES,
        |index| {
            sealed.push(index);
            Ok(frames[index as usize].clone())
        },
        |index, frame| {
            let (api, dead, attempts_of_2) = (&api, &dead, &attempts_of_2);
            async move {
                let client = if index == 2 && attempts_of_2.fetch_add(1, Ordering::SeqCst) < 2 {
                    dead
                } else {
                    api
                };
                client
                    .upload_session_chunk_shared("session-1", index as u32, frame)
                    .await?;
                Ok(Duration::ZERO)
            }
        },
        |acked| {
            acks.push(acked);
            Ok(())
        },
    )
    .await
    .expect("every chunk is held");
    dropping.join().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the lane resends at once, not after a timeout: {:?}",
        started.elapsed()
    );
    api.complete_upload_session("session-1", None).await.expect("complete");
    let requests = server.finish();

    assert_eq!(
        sealed,
        (0..6).collect::<Vec<_>>(),
        "each chunk is sealed once, in order"
    );
    assert_eq!(
        attempts_of_2.load(Ordering::SeqCst),
        3,
        "chunk 2: two failures, then it passed"
    );
    assert!(peak.in_flight <= UPLOAD_LANES, "at most four lanes: {peak:?}");
    let largest = frames.iter().map(Vec::len).max().unwrap();
    assert!(
        peak.in_flight_bytes <= UPLOAD_LANES * largest,
        "the byte budget: {peak:?}"
    );
    assert!(peak.in_flight > 1, "the chunks went out in parallel: {peak:?}");

    // The record grows in order and never passes a chunk the server does not hold.
    let mut held = std::collections::BTreeSet::new();
    let mut last = 0;
    for acked in &acks {
        held.insert(acked.index);
        assert!(acked.committed >= last, "the record never shrinks");
        assert!(
            (0..acked.committed).all(|i| held.contains(&i)),
            "no gap below {}",
            acked.committed
        );
        last = acked.committed;
    }
    assert_eq!(acks.last().map(|a| (a.committed, a.done)), Some((6, 6)));

    let chunk_puts: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "PUT" && r.path.starts_with("/api/v1/uploads/session-1/chunks/"))
        .collect();
    for (index, frame) in frames.iter().enumerate() {
        let sent: Vec<_> = chunk_puts
            .iter()
            .filter(|r| r.path == format!("/api/v1/uploads/session-1/chunks/{index}"))
            .collect();
        assert_eq!(sent.len(), 1, "chunk {index} reached the server once");
        assert_eq!(&sent[0].body, frame, "chunk {index} carries its own frame");
    }
    let total: usize = chunk_puts.iter().map(|r| r.body.len()).sum();
    assert_eq!(total, frames.iter().map(Vec::len).sum::<usize>(), "the right total");
    let complete_at = requests
        .iter()
        .position(|r| r.method == "POST" && r.path == "/api/v1/uploads/session-1/complete")
        .expect("complete was sent");
    assert_eq!(complete_at, requests.len() - 1, "complete only after every chunk");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chunk_lanes_a_fatal_chunk_stops_the_lanes_and_the_record_keeps_only_the_unbroken_run() {
    let server = ResumableUploadMock::start(ResumeMockMode::Plain);
    let api = client(server.base_url.clone());
    let frames = frames();
    let mut acks: Vec<ChunkAcked> = Vec::new();
    let result = send_in_lanes(
        6,
        UPLOAD_LANES,
        |index| Ok(frames[index as usize].clone()),
        |index, frame| {
            let api = &api;
            async move {
                if index == 1 {
                    // A refusal that is not transient: a 500 keeps today's meaning (the op retries later).
                    return Err(anyhow::Error::new(crate::api_client::DesktopApiError::HttpStatus {
                        status: reqwest::StatusCode::INTERNAL_SERVER_ERROR,
                        snippet: String::new(),
                        retry_after_secs: None,
                    }));
                }
                api.upload_session_chunk_shared("session-1", index as u32, frame)
                    .await?;
                Ok(Duration::ZERO)
            }
        },
        |acked| {
            acks.push(acked);
            Ok(())
        },
    )
    .await;
    server.finish();
    assert!(result.is_err(), "the fatal error is the upload's");
    assert!(
        acks.iter().all(|a| a.committed <= 1),
        "never past the failed chunk: {acks:?}"
    );
    assert!(acks.iter().all(|a| a.index != 1));
}

// ── Bytes held: an allocator that counts what the test's own thread holds ─────────────────────────────────────
//
// Only allocations made on a thread that turned tracking on are counted, so the mock server (its own threads)
// and the other tests do not move the count. The test runs on a current-thread runtime: the lanes, reqwest and
// hyper's connection tasks all run on it.

struct HeldBytes;

thread_local! {
    static TRACKED: Cell<bool> = const { Cell::new(false) };
}
static HELD: AtomicIsize = AtomicIsize::new(0);
static HELD_PEAK: AtomicIsize = AtomicIsize::new(0);

fn tracked() -> bool {
    TRACKED.try_with(Cell::get).unwrap_or(false)
}

fn held_add(delta: isize) {
    let now = HELD.fetch_add(delta, Ordering::Relaxed) + delta;
    HELD_PEAK.fetch_max(now, Ordering::Relaxed);
}

// SAFETY: every call goes to `System` unchanged; the counters only read the layouts.
unsafe impl GlobalAlloc for HeldBytes {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() && tracked() {
            held_add(layout.size() as isize);
        }
        ptr
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if tracked() {
            HELD.fetch_sub(layout.size() as isize, Ordering::Relaxed);
        }
        // SAFETY: the caller's contract, passed on.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        let new = unsafe { System.realloc(ptr, layout, new_size) };
        if !new.is_null() && tracked() {
            held_add(new_size as isize - layout.size() as isize);
        }
        new
    }
}

#[global_allocator]
static ALLOCATOR: HeldBytes = HeldBytes;

/// The byte budget, measured: with four lanes the upload holds at most (lanes + 1) frames, whatever the
/// client does with a frame per attempt (no copy of the body).
#[test]
fn chunk_lanes_hold_at_most_lanes_plus_one_frames_in_bytes() {
    const FRAME: usize = 1024 * 1024;
    const CHUNKS: u64 = 8;
    let server = ResumableUploadMock::start(ResumeMockMode::Plain);
    let api = client(server.base_url.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    TRACKED.with(|t| t.set(true));
    let base = HELD.load(Ordering::Relaxed);
    HELD_PEAK.store(base, Ordering::Relaxed);
    let peak = runtime.block_on(send_in_lanes(
        CHUNKS,
        UPLOAD_LANES,
        |index| Ok(vec![index as u8; FRAME]),
        |index, frame| {
            let api = &api;
            async move {
                api.upload_session_chunk_shared("session-1", index as u32, frame)
                    .await?;
                Ok(Duration::ZERO)
            }
        },
        |_| Ok(()),
    ));
    let held_peak = HELD_PEAK.load(Ordering::Relaxed) - base;
    TRACKED.with(|t| t.set(false));
    let peak = peak.expect("every chunk is held");
    drop(runtime);
    let requests = server.finish();
    let puts = requests.iter().filter(|r| r.method == "PUT").count();
    assert_eq!(puts, CHUNKS as usize, "every chunk reached the server once");
    assert!(peak.in_flight > 1, "the chunks went out in parallel: {peak:?}");
    // Headers, the connection pool and hyper's buffers: well under a frame.
    let slack = 256 * 1024;
    let budget = (UPLOAD_LANES + 1) * FRAME + slack;
    assert!(
        held_peak <= budget as isize,
        "the lanes held {held_peak} bytes at their peak, the budget is {budget}"
    );
}

// ── A throttled link: a chunk PUT that takes longer than the API's 30 s ──────────────────────────────────────

/// A server that takes `requests` chunk PUTs at once and reads each body slowly enough that it takes
/// `per_request`, then answers 200. Returns how many bodies it read whole.
fn throttled_chunk_server(requests: usize, per_request: Duration) -> (String, thread::JoinHandle<usize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let readers: Vec<_> = (0..requests)
            .map(|_| {
                let (mut stream, _) = listener.accept().unwrap();
                thread::spawn(move || {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        if stream.read(&mut byte).unwrap() == 0 {
                            return false;
                        }
                        head.push(byte[0]);
                    }
                    let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
                    let index: u32 = head
                        .split_whitespace()
                        .nth(1)
                        .and_then(|path| path.rsplit('/').next())
                        .and_then(|i| i.parse().ok())
                        .unwrap();
                    let length: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap();
                    let piece = 16 * 1024;
                    let pieces = length.div_ceil(piece) as u32;
                    let mut body = vec![0u8; piece];
                    let mut read = 0;
                    while read < length {
                        thread::sleep(per_request / pieces);
                        let want = piece.min(length - read);
                        match stream.read(&mut body[..want]) {
                            Ok(0) | Err(_) => return false,
                            Ok(n) => read += n,
                        }
                    }
                    let answer = format!(r#"{{"index":{index},"size":{length},"skipped":null}}"#);
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                        answer.len()
                    );
                    stream.write_all(response.as_bytes()).is_ok()
                })
            })
            .collect();
        readers
            .into_iter()
            .map(|r| r.join())
            .filter(|r| matches!(r, Ok(true)))
            .count()
    });
    (base_url, handle)
}

/// Four lanes share a slow uplink: each chunk PUT takes 45 s, past the API's 30 s. The PUT's time is sized to
/// its body, so every chunk lands and none times out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chunk_lanes_a_45_s_chunk_put_on_a_throttled_link_completes() {
    const FRAME: usize = 1024 * 1024;
    let (base_url, server) = throttled_chunk_server(UPLOAD_LANES, Duration::from_secs(45));
    let api = client(base_url);
    let started = std::time::Instant::now();
    let attempts = AtomicUsize::new(0);
    let peak = send_in_lanes(
        UPLOAD_LANES as u64,
        UPLOAD_LANES,
        |index| Ok(vec![index as u8; FRAME]),
        |index, frame| {
            let (api, attempts) = (&api, &attempts);
            async move {
                attempts.fetch_add(1, Ordering::SeqCst);
                api.upload_session_chunk_shared("session-1", index as u32, frame)
                    .await?;
                Ok(Duration::ZERO)
            }
        },
        |_| Ok(()),
    )
    .await
    .expect("every chunk lands on the slow link");
    let elapsed = started.elapsed();
    assert_eq!(server.join().unwrap(), UPLOAD_LANES, "the server read every body whole");
    assert_eq!(attempts.load(Ordering::SeqCst), UPLOAD_LANES, "no chunk was sent twice");
    assert_eq!(peak.in_flight, UPLOAD_LANES, "four lanes at once");
    assert!(
        elapsed > Duration::from_secs(crate::link_health::API_REQUEST_TIMEOUT_SECS + 5),
        "the link was slower than the API's timeout: {elapsed:?}"
    );
}

/// A real timeout from `reqwest`: a server that accepts and never answers.
async fn a_timed_out_request() -> anyhow::Error {
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", silent.local_addr().unwrap());
    let error = reqwest::Client::builder()
        .timeout(Duration::from_millis(200))
        .build()
        .unwrap()
        .get(url)
        .send()
        .await
        .expect_err("nobody answers");
    drop(silent);
    assert!(error.is_timeout());
    anyhow::Error::new(error)
}

/// A request given up because its line stood still counts as one that ran out of time; the same kind of error of a local
/// operation does not.
#[test]
fn a_piece_whose_line_stood_still_is_sent_again() {
    use crate::engine_bridge::chunk_lanes::{lane_retryable, lane_timed_out};
    use std::io::{Error, ErrorKind};
    let stalled = anyhow::Error::from(Error::new(ErrorKind::TimedOut, crate::api_client::LineStalled));
    assert!(lane_retryable(&stalled));
    assert!(lane_timed_out(&stalled));
    let local = anyhow::Error::from(Error::from(ErrorKind::TimedOut));
    assert!(!lane_retryable(&local));
    assert!(!lane_timed_out(&local));
}

/// After a chunk times out it goes again, once, and the lanes come back as the next chunks land well within their time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chunk_lanes_a_timed_out_chunk_goes_again_and_the_lanes_come_back() {
    let active = AtomicUsize::new(0);
    let timed_out = AtomicBool::new(false);
    // (chunk, other sends running when it started, started after the timeout)
    let starts = Mutex::new(Vec::new());
    let mut acks: Vec<ChunkAcked> = Vec::new();
    send_in_lanes(
        24,
        UPLOAD_LANES,
        |index| Ok(vec![index as u8; 64]),
        |index, _frame| {
            let (active, timed_out, starts) = (&active, &timed_out, &starts);
            async move {
                let others = active.fetch_add(1, Ordering::SeqCst);
                starts
                    .lock()
                    .unwrap()
                    .push((index, others, timed_out.load(Ordering::SeqCst)));
                let first_of_1 = index == 1 && !timed_out.load(Ordering::SeqCst);
                let result = if first_of_1 {
                    let error = a_timed_out_request().await;
                    timed_out.store(true, Ordering::SeqCst);
                    Err(error)
                } else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    Ok(Duration::ZERO)
                };
                active.fetch_sub(1, Ordering::SeqCst);
                result
            }
        },
        |acked| {
            acks.push(acked);
            Ok(())
        },
    )
    .await
    .expect("the upload completes");
    let starts = starts.into_inner().unwrap();
    assert!(
        starts.iter().any(|&(_, others, after)| !after && others > 0),
        "four lanes before the timeout: {starts:?}"
    );
    assert!(
        starts
            .iter()
            .any(|&(_, others, after)| after && others + 1 == UPLOAD_LANES),
        "and four again after it: {starts:?}"
    );
    assert!(starts.iter().all(|&(_, others, _)| others < UPLOAD_LANES), "never more: {starts:?}");
    for index in 0..24 {
        let sent = starts.iter().filter(|s| s.0 == index).count();
        assert_eq!(sent, if index == 1 { 2 } else { 1 }, "chunk {index}: only the timed-out one goes twice");
    }
    assert_eq!(acks.last().map(|a| (a.committed, a.done)), Some((24, 24)));
}

/// A wait that `send` owes is taken after the ack is persisted: a cut during the wait loses no acknowledged chunk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chunk_lanes_the_pacing_wait_comes_after_the_ack_is_persisted() {
    const PAUSE: Duration = Duration::from_secs(1);
    let events = Mutex::new(Vec::<(&str, u64, std::time::Instant)>::new());
    send_in_lanes(
        3,
        1,
        |index| {
            events.lock().unwrap().push(("seal", index, std::time::Instant::now()));
            Ok(vec![0u8; 64])
        },
        |index, _frame| {
            let events = &events;
            async move {
                events.lock().unwrap().push(("sent", index, std::time::Instant::now()));
                Ok(PAUSE)
            }
        },
        |acked| {
            events
                .lock()
                .unwrap()
                .push(("acked", acked.index, std::time::Instant::now()));
            Ok(())
        },
    )
    .await
    .expect("every chunk is held");
    let events = events.into_inner().unwrap();
    let at = |kind: &str, index: u64| events.iter().find(|e| e.0 == kind && e.1 == index).unwrap().2;
    for index in 0..2 {
        assert!(
            at("acked", index) - at("sent", index) < PAUSE / 2,
            "chunk {index}'s ack is persisted before the wait"
        );
        assert!(
            at("seal", index + 1) - at("acked", index) >= PAUSE - Duration::from_millis(20),
            "the wait comes before the next chunk"
        );
    }
}

/// The upload limit is one count for every upload together, and a quiet time is no credit.
#[test]
fn two_uploads_share_one_limit() {
    const FRAME: usize = 1024 * 1024 + 28;
    let pace = UploadPace::new();
    let t0 = std::time::Instant::now();
    assert_eq!(pace.before(FRAME, 0, t0), Duration::ZERO, "no limit");
    assert_eq!(pace.before(FRAME, 1024, t0), Duration::ZERO, "the first goes at once");
    assert_eq!(pace.before(FRAME, 1024, t0), Duration::from_secs(1), "the other upload waits for it");
    assert_eq!(pace.before(FRAME, 1024, t0), Duration::from_secs(2));
    assert_eq!(pace.before(FRAME, 0, t0), Duration::ZERO, "no limit: no wait, whatever is counted");
    let later = t0 + Duration::from_secs(60);
    assert_eq!(pace.before(FRAME, 1024, later), Duration::ZERO, "all of it is paid for");
    assert_eq!(pace.before(FRAME, 1024, later), Duration::from_secs(1), "the quiet time is no credit");
}

/// An upload that goes on: what the server has is neither sealed nor sent, and counts in the record.
#[tokio::test]
async fn the_pieces_the_server_has_are_not_sent_again() {
    for (held, left) in [(vec![0, 2, 5], vec![1, 3, 4]), ((0..6).collect(), Vec::new())] {
        let mut sealed = Vec::new();
        let sent = Mutex::new(Vec::new());
        let mut acks: Vec<ChunkAcked> = Vec::new();
        send_rest_in_lanes(
            6,
            UPLOAD_LANES,
            held.into_iter().collect(),
            |index| {
                sealed.push(index);
                Ok(vec![0u8; 64])
            },
            |index, _frame| {
                sent.lock().unwrap().push(index);
                async move { Ok(Duration::ZERO) }
            },
            |acked| {
                acks.push(acked);
                Ok(())
            },
        )
        .await
        .expect("every chunk is held");
        let mut sent = sent.into_inner().unwrap();
        sent.sort_unstable();
        assert_eq!(sealed, left);
        assert_eq!(sent, left);
        let whole = if left.is_empty() { None } else { Some((6, 6)) };
        assert_eq!(acks.last().map(|a| (a.committed, a.done)), whole);
    }
}
