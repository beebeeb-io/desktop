//! The API calls of direct S3 transfers v1 (task 2173): discovery, download grants and the pinned
//! per-chunk fallback route, plus the HTTP client that fetches presigned storage links.
//!
//! The DECISIONS (what an answer means, which links may be followed, when to renew or fall back)
//! live in `beebeeb_core::direct_transfer`, shared with every other client. This file only makes
//! the requests and reports what it saw. Nothing here carries a URL out: a storage error is a
//! status number, and API errors are run through `dt::scrub`.

use std::time::Duration;

use beebeeb_core::direct_transfer as dt;
use reqwest::Client;
use urlencoding::encode;

use super::{ApiClient, FileId};

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(15);
const STORAGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// A storage GET that receives nothing for this long has stalled (a half-open connection): it fails,
/// and the planner renews or falls back, instead of the head chunk holding up the file and with it the
/// queue. The API's per-chunk route has the same 30 s.
const STORAGE_READ_TIMEOUT: Duration = Duration::from_secs(crate::link_health::API_REQUEST_TIMEOUT_SECS);
/// The slowest link a storage GET's total time allows for: 128 KiB/s (about 1 Mbit/s).
const MIN_STORAGE_BYTES_PER_SEC: u64 = 128 * 1024;
/// An API error body worth reading: the error objects are tiny.
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// The total time one storage GET of `length` bytes may take: a minute, plus the time the slowest
/// allowed link needs for the body (chunks are up to 256 MiB, so no single constant fits).
pub fn storage_timeout(length: u64) -> Duration {
    Duration::from_secs(60).saturating_add(Duration::from_secs(length / MIN_STORAGE_BYTES_PER_SEC))
}

/// How hard the pinned per-chunk route is tried before the chunk, and with it the file, goes to the
/// API path (the CLI's rule). Grants and this route share the per-user rate limiter server-side, and a
/// download that fell back to it fetches four chunks at a time, so one 429 must not cost the transfer.
#[derive(Clone, Copy)]
pub struct PinnedRetry {
    /// Attempts in all, the first one included.
    pub attempts: u32,
    /// The most the retries may wait in total; a wait that would pass it ends them.
    pub budget: Duration,
    /// The wait before the second attempt when the server named none; it doubles each time.
    pub base: Duration,
}

/// The budget covers the longest wait a server may ask for once (`classify::MAX_RETRY_AFTER`, 120 s) plus a margin:
/// the API's own 429 says `Retry-After: 60` (server `rate_limit::too_many_requests`), so a 60 s budget gave up after any
/// earlier wait plus one of them and restarted the whole file.
const PINNED_RETRY: PinnedRetry = PinnedRetry {
    attempts: 4,
    budget: Duration::from_secs(180),
    base: Duration::from_secs(1),
};

/// [`PINNED_RETRY`] for a request that may take the time its length needs ([`ApiClient::download_chunk_pinned_by_length`]).
const BY_LENGTH_RETRY: PinnedRetry = PinnedRetry {
    attempts: 2,
    ..PINNED_RETRY
};

/// How long to wait before attempt `attempt + 1`, after `waited` so far; `None`: give up. `asked` is the wait the
/// server named (Retry-After), else the base doubles per attempt.
pub fn retry_wait(retry: PinnedRetry, attempt: u32, waited: Duration, asked: Option<Duration>) -> Option<Duration> {
    let wait = asked.unwrap_or_else(|| {
        retry
            .base
            .saturating_mul(2u32.saturating_pow(attempt.saturating_sub(1)))
    });
    (attempt < retry.attempts && waited.saturating_add(wait) <= retry.budget).then_some(wait)
}

/// One attempt of the pinned route that did not give the chunk.
enum PinnedFailure {
    /// Not worth another try: an authorization answer, a gone version, a refusal that will repeat.
    Final(ChunkApiError),
    /// Could be gone in a moment: a 429, a 5xx, a held file, a network blip. `wait` is what the
    /// server asked for, if it did. `answered`: the server answered this try (a status), as opposed to no
    /// connection or one that broke.
    Again {
        wait: Option<Duration>,
        message: String,
        answered: bool,
    },
}

/// Unix milliseconds: the clock the planner and the discovery cache are given.
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// The answer to a grant request.
pub enum GrantReply {
    Window(dt::DownloadGrantResponse),
    /// A 2xx whose body is not the contract's JSON.
    Malformed,
    /// Anything but a window: the classifier's verdict on the answer.
    Failed(dt::Outcome),
}

/// Why the pinned per-chunk API route did not give a chunk.
#[derive(Debug)]
pub enum ChunkApiError {
    /// 409: the pinned version is gone.
    Restart,
    /// 401/403 or a real (JSON) not-found: do not retry, do not fall back.
    Terminal(u16),
    /// Anything else (network, 5xx, wrong length). The text never holds a URL.
    Failed(String),
    /// [`Self::Failed`], when the last try got no whole answer: the server was not reached, or the connection
    /// broke while the body was read. A caller that names the failure for a person reads "can't reach" from it;
    /// every other caller treats it as `Failed`. The text never holds a URL.
    Unreachable(String),
}

/// The typed cause of [`ChunkApiError::Unreachable`] in an error chain. Its text is the route's own message.
#[derive(Debug)]
pub struct ChunkUnreachable(pub String);

impl std::fmt::Display for ChunkUnreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ChunkUnreachable {}

/// The most bytes of a chunk body a caller holds ([`ApiClient::download_chunk_capped`]), by how the body
/// begins. A chunk is binary, or (an old one) a JSON envelope that writes every byte as a number: the envelope
/// is several times its content on the wire, and only a body that begins as one gets that room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BodyCap {
    /// For a body that does not begin as a JSON object.
    pub raw: u64,
    /// For a body that begins with `{`.
    pub enveloped: u64,
}

impl BodyCap {
    /// The cap for a body whose first byte is `first` (`None`: an empty body so far).
    pub fn of(self, first: Option<u8>) -> u64 {
        if first == Some(b'{') { self.enveloped } else { self.raw }
    }
}

/// A chunk body passed the length its caller holds ([`ApiClient::download_chunk_capped`]). Nothing of it is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkOverLimit;

impl std::fmt::Display for ChunkOverLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a chunk is longer than its caller holds in memory")
    }
}

impl std::error::Error for ChunkOverLimit {}

/// Read a body incrementally, giving up (`None`) when it passes `max` bytes.
async fn read_capped(resp: &mut reqwest::Response, max: usize) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(piece) = resp.chunk().await.ok()? {
        if body.len() + piece.len() > max {
            return None;
        }
        body.extend_from_slice(&piece);
    }
    Some(body)
}

enum Exact {
    Body(Vec<u8>),
    WrongLength,
    Broken,
}

/// One report about a chunk body's bytes (LD-0105 S0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyBytes {
    /// This many more bytes of the body arrived: one report per read.
    Read(u64),
    /// The body that reported this many bytes is not used (it broke off, or is not the length it
    /// must be). They kept the fetch alive, but they are not progress (lead decision 2026-11-06).
    Discarded(u64),
}

/// Where a chunk body's bytes are reported as they arrive, one call per read (LD-0105 S0): a Cloud
/// Files fetch must show Windows real progress at least every 10 s, and a chunk on a slow link can
/// take longer than Windows' 60 s limit, so counting only finished chunks is not enough. A body that
/// fails after some reads reports [`BodyBytes::Discarded`] with the sum of its reads.
pub type OnBody<'a> = &'a (dyn Fn(BodyBytes) + Sync);

/// Read a body that must be exactly `expected` bytes, never more than that into memory, reporting
/// each piece to `on_body` as it arrives. One that brings nothing for [`STORAGE_READ_TIMEOUT`] is broken.
async fn read_exact_len(resp: &mut reqwest::Response, expected: u64, on_body: OnBody<'_>) -> Exact {
    let mut body = Vec::new();
    let failed = |body: &Vec<u8>, why: Exact| {
        if !body.is_empty() {
            on_body(BodyBytes::Discarded(body.len() as u64));
        }
        why
    };
    loop {
        let Ok(read) = tokio::time::timeout(STORAGE_READ_TIMEOUT, resp.chunk()).await else {
            return failed(&body, Exact::Broken);
        };
        match read {
            Ok(Some(piece)) => {
                if body.len() as u64 + piece.len() as u64 > expected {
                    return failed(&body, Exact::WrongLength);
                }
                on_body(BodyBytes::Read(piece.len() as u64));
                body.extend_from_slice(&piece);
            }
            Ok(None) => break,
            Err(_) => return failed(&body, Exact::Broken),
        }
    }
    if body.len() as u64 == expected {
        Exact::Body(body)
    } else {
        failed(&body, Exact::WrongLength)
    }
}

/// Turn a finished response into what the classifier needs, reading at most `max` body bytes.
pub(super) async fn answer_of(mut resp: reqwest::Response, max: usize) -> (dt::ApiAnswer, Vec<u8>) {
    let status = resp.status().as_u16();
    let header = |name: &str| {
        resp.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let content_type = header("content-type");
    let retry_after = header("retry-after");
    let body = read_capped(&mut resp, max).await.unwrap_or_default();
    let answer = dt::ApiAnswer::from_parts(status, content_type.as_deref(), &body, retry_after.as_deref());
    (answer, body)
}

/// Is `api_base` loopback http (local development)? The storage client then allows plain http,
/// the same switch `dt::check_storage_url` uses.
pub(super) fn is_loopback_http(api_base: &str) -> bool {
    reqwest::Url::parse(api_base)
        .map(|u| u.scheme() == "http" && matches!(u.host_str(), Some("127.0.0.1" | "localhost")))
        .unwrap_or(false)
}

/// The client for presigned storage links (R1.11). It is NOT [`ApiClient`]'s `client`: that one
/// sends `X-Beebeeb-*` headers on every request, and a storage host must learn nothing about the
/// account or the client. This one has no default headers, no cookie store, never follows a
/// redirect, and refuses plain http unless the API itself is on loopback http. `None` if it cannot
/// be built: the caller then stays on the API rather than use a less restricted client.
pub(super) fn build_storage_client(api_base: &str) -> Option<Client> {
    build_storage_client_with(api_base, STORAGE_READ_TIMEOUT)
}

/// [`build_storage_client`] with another idle timeout (tests). The total time of a GET is set per
/// request by [`storage_timeout`], from the chunk's length.
fn build_storage_client_with(api_base: &str, read_timeout: Duration) -> Option<Client> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .https_only(!is_loopback_http(api_base))
        .connect_timeout(STORAGE_CONNECT_TIMEOUT)
        .read_timeout(read_timeout)
        .build()
        .ok()
}

/// Fetch one chunk from its presigned link: `200` with a `Content-Length` equal to the grant's
/// `length`, nothing else. The error is at most a status (0: no HTTP answer): reqwest's error
/// text holds the URL, so it never leaves this function. The body is read piece by piece and each
/// piece is reported to `on_body` as it arrives (LD-0105 S0), never only once the chunk is whole.
pub async fn fetch_from_storage(client: &Client, grant: &dt::ChunkGrant, on_body: OnBody<'_>) -> Result<Vec<u8>, u16> {
    let mut resp = client
        .get(&grant.url)
        .timeout(storage_timeout(grant.length))
        .send()
        .await
        .map_err(|_| 0u16)?;
    let status = resp.status().as_u16();
    if status != 200 || resp.content_length() != Some(grant.length) {
        return Err(status);
    }
    // The HTTP stack frames the body by that Content-Length: a short body is a read error, a longer
    // one never reaches us (and `read_exact_len` refuses one all the same). The grant's length was
    // checked against the version's geometry by the planner, so memory is bounded by one chunk.
    match read_exact_len(&mut resp, grant.length, on_body).await {
        Exact::Body(body) => Ok(body),
        Exact::WrongLength | Exact::Broken => Err(0),
    }
}

impl ApiClient {
    /// The API origin this client talks to (the authority check needs it).
    pub fn api_base(&self) -> &str {
        &self.base_url
    }

    /// The storage-link client, or `None` when it could not be built.
    pub fn storage_client(&self) -> Option<&Client> {
        self.storage_client
            .get_or_init(|| build_storage_client(&self.base_url))
            .as_ref()
    }

    /// Does this server offer direct downloads right now? Asks the discovery route lazily and
    /// remembers the answer (R1.6). `None` means "use the API for this file", for any reason: an
    /// old server, a node without the route, a network failure, a server that offers nothing.
    /// An authorization answer (401/403) is not handled here: the API path that follows meets it
    /// on its own request.
    pub async fn direct_download_offer(&self) -> Option<dt::Discovery> {
        if self.token.is_empty() {
            return None;
        }
        let mut cache = self.direct_discovery.lock().await;
        match cache.lookup(now_ms()) {
            dt::Lookup::Cached(discovery) => discovery.offers_download().then_some(discovery),
            dt::Lookup::UseApi => None,
            dt::Lookup::Fetch => {
                let (outcome, discovery, _) = self.fetch_discovery().await;
                cache.record(&outcome, discovery.clone(), now_ms());
                discovery.filter(dt::Discovery::offers_download)
            }
        }
    }

    /// Does this server offer direct uploads right now? Keeps the discovery in the same cache as
    /// [`Self::direct_download_offer`]. `None` means "send the file over the API": an old server, a
    /// node without uploads, no allowed bucket, a network failure, or a give-up noted for uploads
    /// within the trust period.
    pub async fn direct_upload_offer(&self) -> Option<dt::Discovery> {
        if self.token.is_empty() {
            return None;
        }
        if !super::upload_direct::upload_may_start(&self.base_url, &self.token) {
            return None;
        }
        let mut cache = self.direct_discovery.lock().await;
        let offered = match cache.lookup(now_ms()) {
            dt::Lookup::Cached(discovery) => super::upload_direct::upload_offered(&discovery).then_some(discovery),
            dt::Lookup::UseApi => None,
            dt::Lookup::Fetch => {
                let (outcome, discovery, _) = self.fetch_discovery().await;
                cache.record(&outcome, discovery.clone(), now_ms());
                discovery.filter(super::upload_direct::upload_offered)
            }
        };
        if offered.is_some() {
            self.keep_upload_discovery(offered.clone());
        }
        offered
    }

    /// The discovery the links of a session that already goes straight to storage are checked against. Unlike
    /// [`Self::direct_upload_offer`] it does not ask whether a new file may start: another file that gave up ends no
    /// session. A server that does not answer the discovery now leaves the last one that offered uploads.
    pub(super) async fn upload_session_discovery(&self) -> Result<dt::Discovery, super::DirectUploadFailed> {
        let mut cache = self.direct_discovery.lock().await;
        let known = self
            .upload_discovery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let (discovery, status) = match cache.lookup(now_ms()) {
            dt::Lookup::Cached(discovery) => (Some(discovery), 200),
            dt::Lookup::UseApi if known.is_some() => (None, 0),
            dt::Lookup::UseApi | dt::Lookup::Fetch => {
                let (outcome, discovery, status) = self.fetch_discovery().await;
                cache.record(&outcome, discovery.clone(), now_ms());
                (discovery, status)
            }
        };
        match (discovery, known) {
            (Some(discovery), _) if super::upload_direct::upload_offered(&discovery) => {
                self.keep_upload_discovery(Some(discovery.clone()));
                Ok(discovery)
            }
            (Some(_), _) => {
                self.keep_upload_discovery(None);
                Err(super::DirectUploadFailed::GaveUp)
            }
            (None, Some(known)) => Ok(known),
            // Nothing to check a link against and no word from the server: the part is sent again later.
            (None, None) if matches!(status, 0 | 401 | 403 | 426 | 429 | 502..=504) => {
                Err(super::DirectUploadFailed::Failed(
                    super::DesktopApiError::HttpStatus {
                        status: reqwest::StatusCode::from_u16(status)
                            .unwrap_or(reqwest::StatusCode::SERVICE_UNAVAILABLE),
                        snippet: "the server does not say where files go now".to_string(),
                        retry_after_secs: None,
                    }
                    .into(),
                ))
            }
            (None, None) => Err(super::DirectUploadFailed::GaveUp),
        }
    }

    fn keep_upload_discovery(&self, discovery: Option<dt::Discovery>) {
        *self
            .upload_discovery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = discovery;
    }

    /// Asks the discovery route: what core makes of the answer, the discovery, and the HTTP status (0: no answer).
    async fn fetch_discovery(&self) -> (dt::Outcome, Option<dt::Discovery>, u16) {
        // The capabilities header is NOT sent here: only grant requests carry it.
        let sent = self
            .client
            .get(self.url(dt::DISCOVERY_PATH))
            .header("Authorization", format!("Bearer {}", self.token))
            .timeout(DISCOVERY_TIMEOUT)
            .send()
            .await;
        let (answer, body) = match sent {
            Ok(resp) => answer_of(resp, dt::wire::MAX_DISCOVERY_BYTES).await,
            Err(_) => (dt::ApiAnswer::no_answer(), Vec::new()),
        };
        let status = answer.status;
        match dt::classify(dt::Call::Discovery, &answer) {
            dt::Outcome::Proceed => match dt::Discovery::from_json(&body) {
                Ok(discovery) => (dt::Outcome::Proceed, Some(discovery), status),
                Err(_) => (dt::Outcome::UseApiNow, None, status),
            },
            other => (other, None, status),
        }
    }

    /// `POST /api/v1/files/{id}/download-grants` with the capability header (this call only).
    pub async fn download_grants(&self, file_id: &str, request: &dt::DownloadGrantRequest) -> GrantReply {
        let sent = self
            .client
            .post(self.url(&dt::download_grants_path(&encode(file_id))))
            .header("Authorization", format!("Bearer {}", self.token))
            .header(dt::CAPABILITIES_HEADER, dt::CAP_OBJECT_DOWNLOAD_V1)
            .json(request)
            .send()
            .await;
        let (answer, body) = match sent {
            Ok(resp) => answer_of(resp, dt::wire::MAX_GRANT_BODY_BYTES).await,
            Err(_) => (dt::ApiAnswer::no_answer(), Vec::new()),
        };
        match dt::classify(dt::Call::DownloadGrant, &answer) {
            dt::Outcome::Proceed => match dt::DownloadGrantResponse::from_json(&body) {
                Ok(window) => GrantReply::Window(window),
                Err(_) => GrantReply::Malformed,
            },
            other => GrantReply::Failed(other),
        }
    }

    /// `GET /api/v1/files/{id}/chunks/{index}?object_version_id=<pinned>`: one chunk of the pinned
    /// version through the API, the fallback for a chunk storage could not give and the re-fetch
    /// of one that did not authenticate. `expected_len` is the stored length the grant manifest
    /// states for this chunk. A transient failure (429, 5xx, a held file, a network blip) is retried
    /// a few times, honouring `Retry-After`; only when that is spent does the caller give the file
    /// to the API path.
    pub async fn download_chunk_pinned(
        &self,
        file_id: &str,
        index: u32,
        version: &str,
        expected_len: u64,
        on_body: OnBody<'_>,
    ) -> Result<Vec<u8>, ChunkApiError> {
        self.download_chunk_pinned_with(PINNED_RETRY, file_id, index, version, expected_len, on_body)
            .await
    }

    pub async fn download_chunk_pinned_with(
        &self,
        retry: PinnedRetry,
        file_id: &str,
        index: u32,
        version: &str,
        expected_len: u64,
        on_body: OnBody<'_>,
    ) -> Result<Vec<u8>, ChunkApiError> {
        self.download_chunk_pinned_within(retry, None, file_id, index, version, expected_len, on_body)
            .await
    }

    /// [`Self::download_chunk_pinned`], but each try may take the time a storage GET of this length has
    /// ([`storage_timeout`]), not the 30 s of every other request: a large chunk needs more than that on a slow line.
    /// A line that goes silent still fails it.
    pub async fn download_chunk_pinned_by_length(
        &self,
        file_id: &str,
        index: u32,
        version: &str,
        expected_len: u64,
    ) -> Result<Vec<u8>, ChunkApiError> {
        let within = Some(storage_timeout(expected_len));
        self.download_chunk_pinned_within(BY_LENGTH_RETRY, within, file_id, index, version, expected_len, &|_| {})
            .await
    }

    /// `within`: how long one try may take in all. `None`: what the client gives every request.
    #[allow(clippy::too_many_arguments)]
    async fn download_chunk_pinned_within(
        &self,
        retry: PinnedRetry,
        within: Option<Duration>,
        file_id: &str,
        index: u32,
        version: &str,
        expected_len: u64,
        on_body: OnBody<'_>,
    ) -> Result<Vec<u8>, ChunkApiError> {
        let mut waited = Duration::ZERO;
        let mut attempt: u32 = 1;
        loop {
            let (asked, message, answered) = match self
                .pinned_attempt(within, file_id, index, version, expected_len, on_body)
                .await
            {
                Ok(bytes) => return Ok(bytes),
                Err(PinnedFailure::Final(e)) => return Err(e),
                Err(PinnedFailure::Again {
                    wait,
                    message,
                    answered,
                }) => (wait, message, answered),
            };
            let Some(wait) = retry_wait(retry, attempt, waited, asked) else {
                return Err(if answered {
                    ChunkApiError::Failed(message)
                } else {
                    ChunkApiError::Unreachable(message)
                });
            };
            tracing::debug!(chunk = index, attempt, %message, "pinned API route: trying again");
            tokio::time::sleep(wait).await;
            waited += wait;
            attempt += 1;
        }
    }

    async fn pinned_attempt(
        &self,
        within: Option<Duration>,
        file_id: &str,
        index: u32,
        version: &str,
        expected_len: u64,
        on_body: OnBody<'_>,
    ) -> Result<Vec<u8>, PinnedFailure> {
        let mut request = self
            .client
            .get(self.chunk_url(FileId::new(file_id), index))
            .query(&[("object_version_id", version)])
            .header("Authorization", format!("Bearer {}", self.token));
        if let Some(within) = within {
            request = request.timeout(within);
        }
        // The client's own limit covers the wait for an answer; a longer one does not.
        let answer_within = within.map_or(Duration::MAX, |_| STORAGE_READ_TIMEOUT);
        let resp = tokio::time::timeout(answer_within, request.send())
            .await
            .map_err(|_| PinnedFailure::Again {
                wait: None,
                message: format!("chunk {index} through the API: no answer in time"),
                answered: false,
            })?
            .map_err(|e| PinnedFailure::Again {
                wait: None,
                message: dt::scrub(&e.without_url().to_string()),
                answered: false,
            })?;
        let status = resp.status();
        if !status.is_success() {
            let (answer, _) = answer_of(resp, MAX_ERROR_BODY_BYTES).await;
            let failed = format!("chunk {index} through the API failed ({})", status.as_u16());
            // On this route a 409 means the pinned version is gone. The server's body is the sentence
            // "download version unavailable; restart download from fresh metadata" (task 1643), not
            // the grant route's `version_unavailable`, so the status decides. Only "another operation
            // holds the file" is a wait.
            if answer.status == 409
                && !matches!(answer.error_code(), Some("replace_in_progress" | "commit_in_progress"))
            {
                return Err(PinnedFailure::Final(ChunkApiError::Restart));
            }
            // Otherwise the grant's questions: authorization is final, "held" and rate limits wait, a
            // server hiccup is tried again.
            return Err(match dt::classify(dt::Call::DownloadGrant, &answer) {
                dt::Outcome::Terminal(t) => PinnedFailure::Final(ChunkApiError::Terminal(t.status)),
                dt::Outcome::Restart => PinnedFailure::Final(ChunkApiError::Restart),
                dt::Outcome::Backoff(wait) => PinnedFailure::Again {
                    wait: Some(wait),
                    message: failed,
                    answered: true,
                },
                dt::Outcome::UseApiNow => PinnedFailure::Again {
                    wait: None,
                    message: failed,
                    answered: true,
                },
                _ => PinnedFailure::Final(ChunkApiError::Failed(failed)),
            });
        }
        // The body must be exactly the manifest's length: read at most that much, and check it.
        let mut resp = resp;
        match read_exact_len(&mut resp, expected_len, on_body).await {
            Exact::Body(bytes) => Ok(bytes),
            Exact::WrongLength => Err(PinnedFailure::Final(ChunkApiError::Failed(format!(
                "chunk {index} through the API is not the length its version's manifest states"
            )))),
            Exact::Broken => Err(PinnedFailure::Again {
                wait: None,
                message: format!("chunk {index} through the API: the connection broke while reading"),
                answered: false,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::{PinnedRetry, build_storage_client, build_storage_client_with, fetch_from_storage, storage_timeout};
    use crate::api_client::ApiClient;
    use crate::direct_download::test_support::{Mock, Reply, Seen};

    #[test]
    fn a_storage_get_may_take_a_minute_plus_the_slowest_link_for_its_length() {
        assert_eq!(storage_timeout(0), Duration::from_secs(60));
        assert_eq!(
            storage_timeout(4 * 1024 * 1024),
            Duration::from_secs(60 + 32),
            "a 4 MiB chunk"
        );
        assert_eq!(
            storage_timeout(256 * 1024 * 1024),
            Duration::from_secs(60 + 2048),
            "a 256 MiB chunk"
        );
        assert_eq!(
            storage_timeout(u64::MAX),
            Duration::from_secs(60 + u64::MAX / (128 * 1024))
        );
    }

    #[tokio::test]
    async fn a_storage_connection_that_goes_silent_fails_at_the_idle_timeout() {
        // Headers and part of the body, then nothing: a half-open connection.
        let storage = Mock::start(Arc::new(|_: &Seen| {
            Reply::bytes(vec![7; 64 * 1024]).stalling(1024, Duration::from_secs(8))
        }));
        let client = build_storage_client_with(&storage.base, Duration::from_millis(300)).expect("client");
        let grant = beebeeb_core::direct_transfer::ChunkGrant {
            index: 0,
            method: "GET".into(),
            url: format!("{}/b/k", storage.base),
            length: 64 * 1024,
            expires_at: "2026-10-25T00:00:00Z".into(),
        };
        let started = Instant::now();
        assert_eq!(
            fetch_from_storage(&client, &grant, &|_| {}).await,
            Err(0),
            "a failed fetch, no status"
        );
        let took = started.elapsed();
        assert!(
            took < Duration::from_secs(4),
            "the idle timeout ended it, not the server's 8 s silence: {took:?}"
        );
    }

    #[test]
    fn the_api_s_own_429_is_waited_out_even_after_an_earlier_wait() {
        use super::{PINNED_RETRY, retry_wait};
        use beebeeb_core::direct_transfer as dt;
        // The server's real answer (rate_limit::too_many_requests): this body, Retry-After: 60.
        let body =
            br#"{"error":"rate_limited","message":"Too many requests. Try again in 60 seconds.","retry_after":60}"#;
        let answer = dt::ApiAnswer::from_parts(429, Some("application/json"), body, Some("60"));
        let dt::Outcome::Backoff(asked) = dt::classify(dt::Call::DownloadGrant, &answer) else {
            panic!("a 429 is a backoff")
        };
        assert_eq!(asked, Duration::from_secs(60));
        // A first 429: wait 60 s.
        assert_eq!(retry_wait(PINNED_RETRY, 1, Duration::ZERO, Some(asked)), Some(asked));
        // A 503 first (1 s), then the 429: still waited out, not a give-up that restarts the whole file.
        assert_eq!(
            retry_wait(PINNED_RETRY, 2, Duration::from_secs(1), Some(asked)),
            Some(asked)
        );
        // Two 429s in a row: the second is waited out too.
        assert_eq!(retry_wait(PINNED_RETRY, 2, asked, Some(asked)), Some(asked));
        // The longest wait a server can ask for once (MAX_RETRY_AFTER) fits on its own.
        assert_eq!(
            retry_wait(PINNED_RETRY, 1, Duration::ZERO, Some(Duration::from_secs(120))),
            Some(Duration::from_secs(120))
        );
        // Still bounded: a fourth attempt is never made, and a wait past the budget ends it.
        assert_eq!(
            retry_wait(PINNED_RETRY, 4, Duration::ZERO, Some(Duration::from_secs(1))),
            None
        );
        assert_eq!(retry_wait(PINNED_RETRY, 2, Duration::from_secs(150), Some(asked)), None);
    }

    #[tokio::test]
    async fn the_pinned_route_gives_up_after_its_attempts() {
        let api = Mock::start(Arc::new(|_: &Seen| {
            Reply::json(503, serde_json::json!({"error": "busy"}))
        }));
        let client = ApiClient::new(api.base.clone(), "token".into(), [0; 32]);
        let fast = PinnedRetry {
            attempts: 4,
            budget: Duration::from_secs(60),
            base: Duration::from_millis(10),
        };
        let got = client
            .download_chunk_pinned_with(fast, "f", 0, "11111111-2222-4333-8444-555555555555", 38, &|_| {})
            .await;
        assert!(matches!(got, Err(super::ChunkApiError::Failed(_))), "{got:?}");
        assert_eq!(api.seen().len(), 4, "four attempts, then the caller's fallback");
        // A budget too small for the next wait ends the retries at once.
        let api = Mock::start(Arc::new(|_: &Seen| {
            Reply::json(503, serde_json::json!({"error": "busy"}))
        }));
        let client = ApiClient::new(api.base.clone(), "token".into(), [0; 32]);
        let tight = PinnedRetry {
            budget: Duration::from_millis(5),
            ..fast
        };
        let _ = client
            .download_chunk_pinned_with(tight, "f", 0, "11111111-2222-4333-8444-555555555555", 38, &|_| {})
            .await;
        assert_eq!(api.seen().len(), 1);
    }

    #[tokio::test]
    async fn ld0105_s0_both_api_chunk_routes_report_each_piece_of_the_body_as_it_arrives() {
        // LD-0105 S0, the API route alike: a chunk trickled in 6 pieces 400 ms apart must be reported
        // piece by piece, the first report long before the body ends. Counted once per finished chunk
        // (the mutant), there is one report, at the end.
        use crate::direct_download::test_support::{ApiScript, Pair};
        use std::collections::VecDeque;
        use std::sync::Mutex;
        const FILE: &str = "0b9f3c2e-7d41-4a8e-9c55-2173d0000105";
        let pair = Pair::start([5; 32], FILE, 6 * 1024, 6 * 1024);
        let frame_len = pair.knobs().version.frames[0].len();
        let version = pair.knobs().version.id.clone();
        let client = ApiClient::new(pair.api.base.clone(), "token".into(), [5; 32]);
        for pinned in [true, false] {
            pair.knobs().api_chunks.insert(
                0,
                VecDeque::from([ApiScript::Trickle(frame_len.div_ceil(6), Duration::from_millis(400))]),
            );
            let seen: Mutex<Vec<(Instant, u64)>> = Mutex::new(Vec::new());
            use super::BodyBytes;
            let on_body = |b: BodyBytes| match b {
                BodyBytes::Read(n) => seen.lock().unwrap().push((Instant::now(), n)),
                BodyBytes::Discarded(n) => panic!("pinned={pinned}: a whole body discarded {n} bytes"),
            };
            let started = Instant::now();
            let body = if pinned {
                client
                    .download_chunk_pinned(FILE, 0, &version, frame_len as u64, &on_body)
                    .await
                    .expect("pinned chunk")
            } else {
                client.download_chunk(FILE, 0, &on_body).await.expect("legacy chunk")
            };
            let ended = Instant::now();
            assert_eq!(
                body,
                pair.knobs().version.frames[0],
                "pinned={pinned}: the frame itself"
            );
            let seen = seen.into_inner().unwrap();
            assert_eq!(
                seen.iter().map(|(_, n)| n).sum::<u64>(),
                frame_len as u64,
                "pinned={pinned}: every byte once"
            );
            assert!(
                seen.len() >= 4,
                "pinned={pinned}: reported per read, got {} report(s)",
                seen.len()
            );
            let first = seen[0].0.duration_since(started);
            assert!(
                ended.duration_since(started) - first >= Duration::from_millis(1200),
                "pinned={pinned}: the first piece was reported {first:?} in, the body ended {:?} in",
                ended.duration_since(started)
            );
        }
    }

    #[tokio::test]
    async fn the_storage_client_is_https_only_unless_the_api_is_loopback_http() {
        // A production API: a plain-http storage link is refused before any connection.
        let client = build_storage_client("https://api.beebeeb.test").expect("client");
        let err = client.get("http://storage.test/b/k").send().await.unwrap_err();
        assert!(err.is_builder(), "plain http must be refused up front, got: {err}");
        // Development against a loopback http API: http reaches the connector (port 9 refuses it).
        for api in ["http://127.0.0.1:3001", "http://localhost:3001"] {
            let dev = build_storage_client(api).expect("client");
            let err = dev.get("http://127.0.0.1:9/b/k").send().await.unwrap_err();
            assert!(!err.is_builder(), "{api}: http must reach the connector, got: {err}");
        }
        // A look-alike is not loopback.
        let fake = build_storage_client("http://localhost.evil.test:3001").expect("client");
        let err = fake.get("http://127.0.0.1:9/b/k").send().await.unwrap_err();
        assert!(err.is_builder(), "a look-alike API base must not enable plain http");
    }
}
