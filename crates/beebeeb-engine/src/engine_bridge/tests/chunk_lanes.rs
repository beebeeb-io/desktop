//! Chunk lanes (`engine_bridge/chunk_lanes.rs`): a gap in the committed chunks would complete a file with a
//! chunk missing, so a failed chunk is sent again by its own lane and the record only grows in order.

use super::uploads_3::{ResumableUploadMock, ResumeMockMode};
use super::*;
use crate::engine_bridge::chunk_lanes::{ChunkAcked, UPLOAD_LANES, send_in_lanes};
use std::sync::atomic::AtomicU32;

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
                client.upload_session_chunk("session-1", index as u32, &frame).await?;
                Ok(())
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
                    }));
                }
                api.upload_session_chunk("session-1", index as u32, &frame).await?;
                Ok(())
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
