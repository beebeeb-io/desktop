//! Chunk lanes: the chunk PUTs of one upload session, up to [`UPLOAD_LANES`] at a time.
//!
//! Owns: the order chunks are sealed in (one after another, from the one writer), how many are in flight,
//! the in-order record of what the server holds, the largest piece ([`plan_for_lanes`]) and the retry of one chunk by
//! its own lane. Must not: seal frames (core's writer) or choose the session (`upload`, `backup_upload`).
//!
//! - Byte budget: a chunk is sealed only when a lane is free, so at most `lanes` sealed buffers are in flight
//!   and one more is being sealed: within (`lanes` + 1) × the frame size.
//! - In-order record: `committed` is the length of the unbroken run of acknowledged chunks from 0. A cut
//!   resumes from what the server holds and never across a gap.
//! - The account-wide pause: every send goes through `ApiClient::send_paced`, which waits on the shared
//!   `RatePause`; a lane whose chunk was refused with a 429 sends it again only after that pause.
//! - A transient failure (no answer, 502/503/504, a 429 that is not a policy refusal) is sent again by its own
//!   lane, at most [`LANE_RETRIES`] times; once the server holds a chunk of this upload, for [`LANE_PATIENCE`]. An
//!   upload that is given up starts over at its first byte, unless its plan is on disk (`upload_goes_on`), so a line
//!   that was gone for a while costs the wait and not what was sent before it. Anything else is fatal: the other lanes
//!   are dropped (their requests cancelled), the error is returned and the session stays as recorded.
//! - A timed-out chunk says the lanes overrun the uplink: the upload drops to one lane, and the timed-out chunks are
//!   sent again one at a time, in order, once the others in flight are done. Every chunk that then lands well within
//!   its time ([`has_room`]) gives a lane back.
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
/// Retries of one chunk by its lane after a transient failure, while the server holds nothing of the upload yet.
pub(super) const LANE_RETRIES: u32 = 3;
/// The wait before a lane's first retry; doubled for each next one, up to [`LANE_RETRY_MAX`].
const LANE_RETRY_BASE: Duration = Duration::from_millis(200);
/// The longest wait between two tries of one chunk.
const LANE_RETRY_MAX: Duration = Duration::from_secs(10);
/// How long after its first failure a chunk is still sent again once the server holds one of this upload: well within
/// the hour the server keeps an upload nobody sends to.
const LANE_PATIENCE: Duration = if cfg!(any(test, feature = "test-support")) {
    Duration::from_secs(2)
} else {
    Duration::from_secs(45 * 60)
};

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

/// The pieces an upload is sent in: core's plan with no piece above 32 MiB, as the web app sends them. The lanes hold
/// one each, one more is being sealed and one read; of the plan's own 128 MiB that was most of a gigabyte for one large
/// file, a progress that stood still for minutes, and as much to fetch for the first second of a film.
pub(super) fn plan_for_lanes(request: &mut crate::api_client::DesktopUploadInitRequest) {
    let plan =
        beebeeb_types::plan_chunks_concurrent(request.file_size_bytes, beebeeb_types::ChunkProfile::Desktop, 8);
    request.chunk_size_bytes = Some(plan.chunk_size_bytes);
    request.chunk_count = Some(plan.chunk_count);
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

/// Whether a failed chunk PUT is sent again by its lane. One whose line stood still is.
pub(super) fn lane_retryable(error: &anyhow::Error) -> bool {
    use crate::api_client::DesktopApiError;
    if crate::api_client::line_stalled(error) {
        return true;
    }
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

/// Whether a failed chunk PUT ran out of time, or its line stood still: the lanes overran the link, so fewer must
/// share it.
pub(super) fn lane_timed_out(error: &anyhow::Error) -> bool {
    use crate::api_client::DesktopApiError;
    if crate::api_client::line_stalled(error) {
        return true;
    }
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

/// Whether a chunk of `len` bytes that took `took` leaves room for one more lane: beside another one it takes at most
/// twice as long, half the time it is given.
fn has_room(len: usize, took: Duration) -> bool {
    took < crate::api_client::storage_timeout(len as u64) / 4
}

/// The failed tries of one chunk.
#[derive(Clone, Copy, Default)]
struct Tried {
    times: u32,
    /// When the first of them failed.
    since: Option<Instant>,
}

impl Tried {
    /// Whether a chunk that failed once more is sent again; `held`: the server holds a chunk of this upload.
    fn again(&self, held: bool) -> bool {
        self.times < LANE_RETRIES || (held && self.since.is_some_and(|at| at.elapsed() < LANE_PATIENCE))
    }

    fn failed(&mut self) {
        self.times = self.times.saturating_add(1);
        self.since.get_or_insert_with(Instant::now);
    }

    /// The wait before the next try.
    fn wait(&self) -> Duration {
        LANE_RETRY_BASE
            .saturating_mul(2u32.saturating_pow(self.times.saturating_sub(1)))
            .min(LANE_RETRY_MAX)
    }
}

/// How a lane's chunk ended.
enum LaneEnd {
    /// The server holds it, after a send of `took`; `pause` is the wait `send` owes before the next chunk.
    Acked {
        index: u64,
        len: usize,
        pause: Duration,
        took: Duration,
    },
    /// It timed out: send it again on the one lane left.
    TimedOut { index: u64, frame: Bytes, tried: Tried },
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
    seal: Seal,
    send: SendFn,
    acked: Acked,
) -> Result<LanePeak, EngineError>
where
    Seal: FnMut(u64) -> Result<Vec<u8>, EngineError>,
    SendFn: Fn(u64, Bytes) -> SendFut,
    SendFut: Future<Output = anyhow::Result<Duration>>,
    Acked: FnMut(ChunkAcked) -> Result<(), EngineError>,
{
    send_rest_in_lanes(chunk_count, lanes, BTreeSet::new(), seal, send, acked).await
}

/// [`send_in_lanes`] for an upload that goes on: the chunks in `held_before` are at the server already, so they are
/// neither sealed nor sent, and count in every report. `seal` is still called in rising order, once for each other chunk.
pub(super) async fn send_rest_in_lanes<Seal, SendFn, SendFut, Acked>(
    chunk_count: u64,
    lanes: usize,
    held_before: BTreeSet<u64>,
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
    let all_lanes = lanes.max(1);
    let mut lanes = all_lanes;
    // Set by a lane whose chunk timed out; read before any new send. Declared before the lanes that borrow it.
    let timed_out = AtomicBool::new(false);
    // Whether the server holds a chunk of this upload.
    let held = AtomicBool::new(!held_before.is_empty());
    let mut in_flight = FuturesUnordered::new();
    let mut in_flight_bytes = 0usize;
    let mut peak = LanePeak::default();
    let mut done_set = held_before;
    let mut committed = 0u64;
    while done_set.remove(&committed) {
        committed += 1;
    }
    // The next chunk to seal: never one the server holds.
    let mut next = committed;
    while done_set.contains(&next) {
        next += 1;
    }
    // Timed-out chunks waiting for the one lane, by index, with the tries they have had.
    let mut resend: BTreeMap<u64, (Bytes, Tried)> = BTreeMap::new();
    let send = &send;
    let timed_out_flag = &timed_out;
    let held_flag = &held;
    let lane = move |index: u64, frame: Bytes, tried: Tried| async move {
        let len = frame.len();
        let mut tried = tried;
        loop {
            let started = Instant::now();
            // `Bytes::clone` shares the buffer: an attempt holds no copy of the frame.
            match send(index, frame.clone()).await {
                Ok(pause) => {
                    let took = started.elapsed();
                    return Ok(LaneEnd::Acked { index, len, pause, took });
                }
                Err(e) if tried.again(held_flag.load(Ordering::Relaxed)) && lane_retryable(&e) => {
                    tracing::debug!(
                        chunk = index,
                        attempt = tried.times,
                        reason = super::error_category(e.as_ref()),
                        "upload: chunk sent again by its lane"
                    );
                    tried.failed();
                    if lane_timed_out(&e) {
                        timed_out_flag.store(true, Ordering::Relaxed);
                        return Ok(LaneEnd::TimedOut { index, frame, tried });
                    }
                    tokio::time::sleep(tried.wait()).await;
                }
                Err(e) => return Err(e),
            }
        }
    };
    while next < chunk_count || !in_flight.is_empty() || !resend.is_empty() {
        if timed_out.swap(false, Ordering::Relaxed) && lanes > 1 {
            tracing::debug!(lanes, "upload: a chunk timed out, the next ones go over one lane");
            lanes = 1;
        }
        // The timed-out chunks first, in order; then new ones.
        while in_flight.len() < lanes {
            // A timed-out chunk's frame is still counted as held (it never left the budget).
            let (index, frame, tried) = if let Some((index, (frame, tried))) = resend.pop_first() {
                (index, frame, tried)
            } else if next < chunk_count {
                let index = next;
                next += 1;
                while done_set.contains(&next) {
                    next += 1;
                }
                let frame = Bytes::from(seal(index)?);
                in_flight_bytes += frame.len();
                (index, frame, Tried::default())
            } else {
                break;
            };
            in_flight.push(lane(index, frame, tried));
            peak.in_flight = peak.in_flight.max(in_flight.len());
            peak.in_flight_bytes = peak.in_flight_bytes.max(in_flight_bytes);
        }
        let Some(result) = in_flight.next().await else {
            break;
        };
        // A fatal error returns here: dropping `in_flight` cancels the other lanes, and the session keeps the
        // committed run recorded so far.
        let (index, len, pause, took) = match result.map_err(EngineError::from)? {
            LaneEnd::Acked { index, len, pause, took } => (index, len, pause, took),
            LaneEnd::TimedOut { index, frame, tried } => {
                resend.insert(index, (frame, tried));
                continue;
            }
        };
        held.store(true, Ordering::Relaxed);
        if lanes < all_lanes && has_room(len, took) {
            lanes += 1;
        }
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
