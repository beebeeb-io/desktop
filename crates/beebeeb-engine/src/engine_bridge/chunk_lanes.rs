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

use std::future::Future;
use std::time::Duration;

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
    pub(super) in_flight_bytes: usize,
}

/// Lanes for an upload: one when a bandwidth limit is set (its pacing is per chunk), else [`UPLOAD_LANES`].
pub(super) fn lanes_for(upload_kbps_limit: u64) -> usize {
    if upload_kbps_limit > 0 { 1 } else { UPLOAD_LANES }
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
                DesktopApiError::HttpStatus { status, snippet } if status.as_u16() == 429 => {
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

/// A `reqwest` failure a lane sends again: a 429 or a 502/503/504 answer, or no answer at all. A request
/// that could not be built is not.
fn transport_retryable(e: &reqwest::Error) -> bool {
    match e.status() {
        Some(status) => matches!(status.as_u16(), 429 | 502..=504),
        None => !e.is_builder(),
    }
}

/// Send `chunk_count` chunks over up to `lanes` lanes.
///
/// `seal(index)` seals chunk `index` (called in order 0, 1, 2…, once each, only when a lane is free).
/// `send(index, frame)` sends one chunk once; a transient failure is sent again by the same lane.
/// `acked(report)` runs after each acknowledgement, before the next chunk is sealed: persist
/// `report.committed` there. Returns the peak the lanes held.
pub(super) async fn send_in_lanes<Seal, SendFn, SendFut, Acked>(
    chunk_count: u64,
    lanes: usize,
    mut seal: Seal,
    send: SendFn,
    mut acked: Acked,
) -> Result<LanePeak, EngineError>
where
    Seal: FnMut(u64) -> Result<Vec<u8>, EngineError>,
    SendFn: Fn(u64, std::sync::Arc<Vec<u8>>) -> SendFut,
    SendFut: Future<Output = anyhow::Result<()>>,
    Acked: FnMut(ChunkAcked) -> Result<(), EngineError>,
{
    let lanes = lanes.max(1);
    let mut in_flight = FuturesUnordered::new();
    let mut in_flight_bytes = 0usize;
    let mut peak = LanePeak::default();
    let mut next = 0u64;
    let mut done_set = std::collections::BTreeSet::new();
    let mut committed = 0u64;
    let send = &send;
    while next < chunk_count || !in_flight.is_empty() {
        while next < chunk_count && in_flight.len() < lanes {
            let index = next;
            let frame = std::sync::Arc::new(seal(index)?);
            next += 1;
            let len = frame.len();
            in_flight_bytes += len;
            in_flight.push(async move {
                let mut attempt = 0u32;
                loop {
                    match send(index, std::sync::Arc::clone(&frame)).await {
                        Ok(()) => return Ok((index, len)),
                        Err(e) if attempt < LANE_RETRIES && lane_retryable(&e) => {
                            tracing::debug!(
                                chunk = index,
                                attempt,
                                reason = super::error_category(e.as_ref()),
                                "upload: chunk sent again by its lane"
                            );
                            tokio::time::sleep(LANE_RETRY_BASE * 2u32.pow(attempt)).await;
                            attempt += 1;
                        }
                        Err(e) => return Err(e),
                    }
                }
            });
            peak.in_flight = peak.in_flight.max(in_flight.len());
            peak.in_flight_bytes = peak.in_flight_bytes.max(in_flight_bytes);
        }
        let Some(result) = in_flight.next().await else {
            break;
        };
        // A fatal error returns here: dropping `in_flight` cancels the other lanes, and the session keeps the
        // committed run recorded so far.
        let (index, len) = result.map_err(EngineError::from)?;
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
    }
    if committed != chunk_count {
        return Err(anyhow::anyhow!("an upload ended with {committed} of {chunk_count} chunks held").into());
    }
    Ok(peak)
}
