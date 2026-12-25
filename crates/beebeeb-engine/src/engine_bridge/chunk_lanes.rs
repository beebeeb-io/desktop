//! Chunk lanes: the chunk PUTs of one upload session, up to [`UPLOAD_LANES`] at a time.
//!
//! Owns: the order chunks are sealed in (one after another, from the one writer), how many are in flight,
//! the in-order record of what the server holds, and the retry of one chunk by its own lane. Must not: plan
//! chunks (`plan_chunks`), seal frames (core's writer) or choose the session (`upload`, `backup_upload`).
//!
//! - Byte budget: a chunk is sealed only when a lane is free, so at most `lanes` sealed buffers are in flight
//!   and one more is being sealed: within (`lanes` + 1) × the frame size.
//! - In-order record: `committed` is the length of the unbroken run of acknowledged chunks from 0. A cut
//!   resumes from what the server holds and never across a gap.
//! - The account-wide pause: every send goes through `ApiClient::send_paced`, which waits on the shared
//!   `RatePause`; a lane whose chunk was refused with a 429 sends it again only after that pause.
//! - A transient failure (no answer, 502/503/504, a 429 that is not a policy refusal) is sent again by its own
//!   lane, at most [`LANE_RETRIES`] times. Anything else is fatal: the other lanes are dropped (their requests
//!   cancelled), the error is returned and the session stays as recorded.
//! - A timed-out chunk says the lanes overrun the uplink: the upload drops to one lane for the rest of its
//!   chunks, and the timed-out chunks are sent again one at a time, in order, once the others in flight are done.
//! - The frame is one shared buffer (`Bytes`): every attempt sends it as the body without a copy.
//! - The upload limit is one count for every upload together ([`pace_upload`]): `send` waits for its turn before the
//!   chunk goes out, when the chunks before it are acknowledged and on disk.
//! - A wait that `send` returns is taken after the ack is persisted.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;

use futures_util::stream::{FuturesUnordered, StreamExt};

use super::EngineError;

/// Chunks in flight at once for one upload.
pub(super) const UPLOAD_LANES: usize = 4;
/// Retries of one chunk by its lane after a transient failure.
pub(super) const LANE_RETRIES: u32 = 3;
/// The wait before a lane's first retry; doubled for each next one.
const LANE_RETRY_BASE: Duration = Duration::from_millis(200);

/// What a lane reports once a chunk is acknowledged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ChunkAcked {
    /// The acknowledged chunk.
    pub(super) index: u64,
    /// Its frame's length (what was sent).
    pub(super) frame_len: usize,
    /// Chunks acknowledged so far, in any order.
    pub(super) done: u64,
    /// The unbroken run of acknowledged chunks from 0: what a resume may rely on.
    pub(super) committed: u64,
}

/// What the lanes held at their peak (for the budget's test).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct LanePeak {
    pub(super) in_flight: usize,
    /// The sealed frames held at once (in flight or waiting to be sent again).
    pub(super) in_flight_bytes: usize,
}

/// Lanes for an upload: one when an upload limit is set (one chunk of it waits for its turn at a time), else
/// [`UPLOAD_LANES`].
pub(super) fn lanes_for(upload_kbps_limit: u64) -> usize {
    if upload_kbps_limit > 0 { 1 } else { UPLOAD_LANES }
}

/// The upload limit as one count: the wait before a chunk is what every chunk before it, of any upload, still costs.
/// Time that passed unused is no credit: after a quiet time the first chunk goes at once and the next one waits.
pub(super) struct UploadPace {
    /// The moment every chunk counted so far is paid for.
    paid_until: std::sync::Mutex<Option<Instant>>,
}

impl UploadPace {
    pub(super) const fn new() -> Self {
        UploadPace {
            paid_until: std::sync::Mutex::new(None),
        }
    }

    /// A chunk whose frame is `frame_len` bytes is about to be sent at `now` under a limit of `kbps` (0: none): how
    /// long it waits first. It is counted by its plaintext, 1 KB = 1024 bytes.
    pub(super) fn before(&self, frame_len: usize, kbps: u64, now: Instant) -> Duration {
        if kbps == 0 {
            return Duration::ZERO;
        }
        let cost = Duration::from_secs_f64(frame_len.saturating_sub(28) as f64 / (kbps as f64 * 1024.0));
        let mut paid = self
            .paid_until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let start = paid.map_or(now, |at| at.max(now));
        *paid = Some(start + cost);
        start - now
    }
}

/// Wait until a chunk of `frame_len` bytes may be sent under the limit (0: none). One count for every upload of the
/// program together; a chunk that is sent again is counted again.
pub(super) async fn pace_upload(frame_len: usize, kbps: u64) {
    static PACE: UploadPace = UploadPace::new();
    let wait = PACE.before(frame_len, kbps, Instant::now());
    if !wait.is_zero() {
        tokio::time::sleep(wait).await;
    }
}

/// Whether a failed chunk PUT is sent again by its lane.
pub(super) fn lane_retryable(error: &anyhow::Error) -> bool {
    use crate::api_client::DesktopApiError;
    let transient_status = |status: u16| matches!(status, 429 | 502..=504);
    for cause in error.chain() {
        if let Some(api) = cause.downcast_ref::<DesktopApiError>() {
            return match api {
                // No answer (refused, reset, timed out, cut mid-body): the chunk PUT names its index, so sending it
                // again is safe.
                DesktopApiError::Transport(e) => transport_retryable(e),
                DesktopApiError::HttpStatus { status, snippet, .. } if status.as_u16() == 429 => {
                    // A policy refusal (a long wait or a ban) is the account's state, not a moment's.
                    let banned = serde_json::from_str::<serde_json::Value>(snippet)
                        .is_ok_and(|value| value["error"] == "banned");
                    !banned && crate::api_client::ApiClient::rate_limited_wait(api).is_none_or(|secs| secs <= 60)
                }
                DesktopApiError::HttpStatus { status, .. } => transient_status(status.as_u16()),
                DesktopApiError::UploadRefused(refused) => refused.status().is_some_and(transient_status),
                _ => false,
            };
        }
        if let Some(e) = cause.downcast_ref::<reqwest::Error>() {
            return transport_retryable(e);
        }
    }
    false
}

/// Whether a failed chunk PUT ran out of time: the lanes overran the link, so fewer must share it.
pub(super) fn lane_timed_out(error: &anyhow::Error) -> bool {
    use crate::api_client::DesktopApiError;
    error.chain().any(|cause| {
        cause
            .downcast_ref::<DesktopApiError>()
            .is_some_and(|api| matches!(api, DesktopApiError::Transport(e) if e.is_timeout()))
            || cause
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_timeout)
    })
}

/// A `reqwest` failure a lane sends again: a 429 or a 502/503/504 answer, or no answer at all. A request
/// that could not be built is not.
fn transport_retryable(e: &reqwest::Error) -> bool {
    match e.status() {
        Some(status) => matches!(status.as_u16(), 429 | 502..=504),
        None => !e.is_builder(),
    }
}

/// How a lane's chunk ended.
enum LaneEnd {
    /// The server holds it; `pause` is the wait `send` owes before the next chunk.
    Acked { index: u64, len: usize, pause: Duration },
    /// It timed out: send it again on the one lane left.
    TimedOut { index: u64, frame: Bytes, attempt: u32 },
}

/// Send `chunk_count` chunks over up to `lanes` lanes.
///
/// `seal(index)` seals chunk `index` (called in order 0, 1, 2…, once each, only when a lane is free).
/// `send(index, frame)` sends one chunk once and returns the wait it owes after it (zero for none);
/// a transient failure is sent again. `acked(report)` runs after each acknowledgement, before the owed wait and
/// before the next chunk is sealed: persist `report.committed` there. Returns the peak the lanes held.
pub(super) async fn send_in_lanes<Seal, SendFn, SendFut, Acked>(
    chunk_count: u64,
    lanes: usize,
    mut seal: Seal,
    send: SendFn,
    mut acked: Acked,
) -> Result<LanePeak, EngineError>
where
    Seal: FnMut(u64) -> Result<Vec<u8>, EngineError>,
    SendFn: Fn(u64, Bytes) -> SendFut,
    SendFut: Future<Output = anyhow::Result<Duration>>,
    Acked: FnMut(ChunkAcked) -> Result<(), EngineError>,
{
    let mut lanes = lanes.max(1);
    // Set by a lane whose chunk timed out; read before any new send. Declared before the lanes that borrow it.
    let timed_out = AtomicBool::new(false);
    let mut in_flight = FuturesUnordered::new();
    let mut in_flight_bytes = 0usize;
    let mut peak = LanePeak::default();
    let mut next = 0u64;
    let mut done_set = BTreeSet::new();
    let mut committed = 0u64;
    // Timed-out chunks waiting for the one lane, by index, with the attempts they have had.
    let mut resend: BTreeMap<u64, (Bytes, u32)> = BTreeMap::new();
    let send = &send;
    let timed_out_flag = &timed_out;
    let lane = move |index: u64, frame: Bytes, first_attempt: u32| async move {
        let len = frame.len();
        let mut attempt = first_attempt;
        loop {
            // `Bytes::clone` shares the buffer: an attempt holds no copy of the frame.
            match send(index, frame.clone()).await {
                Ok(pause) => return Ok(LaneEnd::Acked { index, len, pause }),
                Err(e) if attempt < LANE_RETRIES && lane_retryable(&e) => {
                    tracing::debug!(
                        chunk = index,
                        attempt,
                        reason = super::error_category(e.as_ref()),
                        "upload: chunk sent again by its lane"
                    );
                    attempt += 1;
                    if lane_timed_out(&e) {
                        timed_out_flag.store(true, Ordering::Relaxed);
                        return Ok(LaneEnd::TimedOut { index, frame, attempt });
                    }
                    tokio::time::sleep(LANE_RETRY_BASE * 2u32.pow(attempt - 1)).await;
                }
                Err(e) => return Err(e),
            }
        }
    };
    while next < chunk_count || !in_flight.is_empty() || !resend.is_empty() {
        if timed_out.load(Ordering::Relaxed) && lanes > 1 {
            tracing::debug!(lanes, "upload: a chunk timed out, the rest goes over one lane");
            lanes = 1;
        }
        // The timed-out chunks first, in order; then new ones.
        while in_flight.len() < lanes {
            // A timed-out chunk's frame is still counted as held (it never left the budget).
            let (index, frame, attempt) = if let Some((index, (frame, attempt))) = resend.pop_first() {
                (index, frame, attempt)
            } else if next < chunk_count {
                let index = next;
                next += 1;
                let frame = Bytes::from(seal(index)?);
                in_flight_bytes += frame.len();
                (index, frame, 0)
            } else {
                break;
            };
            in_flight.push(lane(index, frame, attempt));
            peak.in_flight = peak.in_flight.max(in_flight.len());
            peak.in_flight_bytes = peak.in_flight_bytes.max(in_flight_bytes);
        }
        let Some(result) = in_flight.next().await else {
            break;
        };
        // A fatal error returns here: dropping `in_flight` cancels the other lanes, and the session keeps the
        // committed run recorded so far.
        let (index, len, pause) = match result.map_err(EngineError::from)? {
            LaneEnd::Acked { index, len, pause } => (index, len, pause),
            LaneEnd::TimedOut { index, frame, attempt } => {
                resend.insert(index, (frame, attempt));
                continue;
            }
        };
        in_flight_bytes -= len;
        done_set.insert(index);
        while done_set.remove(&committed) {
            committed += 1;
        }
        let done = committed + done_set.len() as u64;
        acked(ChunkAcked {
            index,
            frame_len: len,
            done,
            committed,
        })?;
        // The owed wait comes after the ack is on disk: a cut during it loses no acknowledged chunk.
        if !pause.is_zero() {
            tokio::time::sleep(pause).await;
        }
    }
    if committed != chunk_count {
        return Err(anyhow::anyhow!("an upload ended with {committed} of {chunk_count} chunks held").into());
    }
    Ok(peak)
}
