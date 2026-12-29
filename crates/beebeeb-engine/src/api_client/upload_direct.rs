//! The calls that send one part of a file straight to storage (direct S3 transfer v1, upload
//! direction): ask for a grant, PUT the frame to the presigned link, commit it.
//!
//! The DECISIONS (what an answer means, when to ask for a new link, when to wait for a held
//! commit, when the session cannot finish direct) live in `beebeeb_core::direct_transfer`. This
//! file only makes the requests and reports what it saw. Nothing here carries a URL or a token
//! out: a storage PUT is a status number, the link never prints, and API errors are scrubbed.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use beebeeb_core::direct_transfer as dt;
use bytes::Bytes;
use reqwest::Client;

use super::*;

const STORAGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Why a part did not go straight to storage.
#[derive(Debug)]
pub enum DirectUploadFailed {
    /// The session cannot finish direct: this part, and the file from now on, goes over the API.
    /// `DirectHealth::gave_up(Direction::Upload)` is noted for the account.
    GaveUp,
    /// A failure the API path meets too: a session that is gone, a full account, no connection.
    /// The text never holds a URL or a token.
    Failed(anyhow::Error),
}

impl std::fmt::Display for DirectUploadFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DirectUploadFailed::GaveUp => f.write_str("this upload cannot go straight to storage"),
            DirectUploadFailed::Failed(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for DirectUploadFailed {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            DirectUploadFailed::GaveUp => None,
            DirectUploadFailed::Failed(error) => Some(error.as_ref()),
        }
    }
}

type HealthKey = (String, [u8; 32]);

fn health_registry() -> &'static Mutex<HashMap<HealthKey, dt::DirectHealth>> {
    static REGISTRY: OnceLock<Mutex<HashMap<HealthKey, dt::DirectHealth>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The account's health record keyed like the rate pause: the API base and a digest of the token,
/// never the token itself.
fn health_key(base_url: &str, token: &str) -> HealthKey {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"beebeeb-engine/direct-health/v1\0");
    hasher.update(token.as_bytes());
    let digest: [u8; 32] = hasher.finalize().into();
    (base_url.trim_end_matches('/').to_string(), digest)
}

/// Does the upload direction still go straight to storage for this account? `false` after a
/// give-up within the trust period.
pub(super) fn upload_may_start(base_url: &str, token: &str) -> bool {
    let now = super::direct::now_ms();
    let registry = health_registry().lock().unwrap_or_else(|e| e.into_inner());
    registry
        .get(&health_key(base_url, token))
        .map_or(true, |health| health.may_start(dt::Direction::Upload, now))
}

/// Note that the upload direction gave up for this account (`DirectHealth::gave_up`).
pub(super) fn note_upload_gave_up(base_url: &str, token: &str) {
    let now = super::direct::now_ms();
    let mut registry = health_registry().lock().unwrap_or_else(|e| e.into_inner());
    registry
        .entry(health_key(base_url, token))
        .or_insert_with(dt::DirectHealth::new)
        .gave_up(dt::Direction::Upload, now);
}

/// Does the discovery offer direct uploads with every bucket it names allowed? This client keeps
/// no storage allowlist of its own, so the discovery's pairs are checked against themselves with
/// `dt::pairs_allowed`, which also refuses a discovery that names no bucket at all.
pub(super) fn upload_offered(discovery: &dt::Discovery) -> bool {
    discovery.offers_upload()
        && dt::pairs_allowed(discovery, dt::Direction::Upload, &discovery.storage_buckets)
}

/// The client for presigned upload links: no default headers, no cookie store, never follows a
/// redirect, and refuses plain http unless the API itself is on loopback http. It has no read
/// timeout of its own: a PUT's total time is `storage_timeout` of its length, and the body's own
/// stall watch ends a silent line. `None` if it cannot be built: the caller then uses the API
/// rather than a less restricted client.
fn build_upload_storage_client(api_base: &str) -> Option<Client> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .https_only(!super::direct::is_loopback_http(api_base))
        .connect_timeout(STORAGE_CONNECT_TIMEOUT)
        .build()
        .ok()
}

/// The answer of an API call that went through `send_paced`: a 429 comes back as an error, and is
/// handed to the classifier with the status and body it named, so the core policy decides the wait.
async fn api_answer(sent: ApiResult<reqwest::Response>, max: usize) -> (dt::ApiAnswer, Vec<u8>) {
    match sent {
        Ok(resp) => super::direct::answer_of(resp, max).await,
        Err(DesktopApiError::HttpStatus {
            status,
            snippet,
            retry_after_secs,
        }) => {
            let retry_after = retry_after_secs.map(|secs| secs.to_string());
            let answer = dt::ApiAnswer::from_parts(
                status.as_u16(),
                Some("application/json"),
                snippet.as_bytes(),
                retry_after.as_deref(),
            );
            (answer, snippet.into_bytes())
        }
        Err(_) => (dt::ApiAnswer::no_answer(), Vec::new()),
    }
}

/// PUT `frame` to `link`: the exact content type the link names, the exact length of `frame`, the
/// time `storage_timeout` allows, telling `told` what leaves. A line that takes nothing for a
/// minute ends it. Returns the HTTP status, or 0 when there was no answer.
async fn put_part(
    storage: &Client,
    link: &dt::UploadLink,
    frame: Bytes,
    told: Option<Arc<dyn super::Sending>>,
) -> u16 {
    let timeout = super::direct::storage_timeout(frame.len() as u64);
    let moved = super::sent_body::Moved::new(told);
    let _over = super::sent_body::OverAtEnd(moved.clone());
    let request = storage
        .put(link.url.as_str())
        .timeout(timeout)
        .header("Content-Type", link.content_type())
        .body(moved.body(frame));
    tokio::select! {
        resp = request.send() => match resp {
            Ok(resp) => resp.status().as_u16(),
            Err(_) => 0,
        },
        () = moved.stalls() => 0,
    }
}

impl ApiClient {
    /// Send one part (`index`) of upload session `session` straight to storage: grant, PUT, commit.
    /// Every failure goes through core's `UploadChunkState`: wait, a new link, the commit again, or
    /// the file over the API. `GaveUp` means the session cannot finish direct; `Failed` is a
    /// failure the API path would meet too. Neither text carries a URL or a token.
    pub async fn upload_part_direct(
        &self,
        session: &str,
        index: u32,
        frame: Bytes,
        _whose: SealedFor,
        told: Option<Arc<dyn super::Sending>>,
    ) -> Result<UploadChunkResponse, DirectUploadFailed> {
        let size = frame.len() as u64;
        let Some(discovery) = self.direct_upload_offer().await else {
            note_upload_gave_up(&self.base_url, &self.token);
            tracing::debug!(chunk = index, "direct upload: no offer, the file goes over the API");
            return Err(DirectUploadFailed::GaveUp);
        };
        let Some(storage) = build_upload_storage_client(self.api_base()) else {
            note_upload_gave_up(&self.base_url, &self.token);
            tracing::debug!(chunk = index, "direct upload: no storage client, the file goes over the API");
            return Err(DirectUploadFailed::GaveUp);
        };
        let mut state = dt::UploadChunkState::with_seed(dt::UploadChunkPolicy::default(), rand::random());
        let mut call = dt::Call::UploadGrant;
        loop {
            let failure = match call {
                dt::Call::UploadGrant => {
                    let url = self.url(&dt::upload_grant_path(session, index));
                    let request = dt::UploadGrantRequest { size };
                    let sent = self
                        .send_paced(&self.client, || self.client.post(&url).json(&request))
                        .await;
                    let (answer, body) = api_answer(sent, dt::wire::MAX_UPLOAD_BODY_BYTES).await;
                    match dt::classify(dt::Call::UploadGrant, &answer) {
                        dt::Outcome::Proceed => {
                            match dt::UploadGrant::from_answer(&body, index, &discovery, self.api_base()) {
                                Ok(dt::UploadGrant::Skipped) => {
                                    tracing::debug!(chunk = index, "direct upload: the part is there already");
                                    return Ok(UploadChunkResponse {
                                        index,
                                        size: size as i64,
                                        skipped: Some(true),
                                    });
                                }
                                Ok(dt::UploadGrant::Link(link)) => {
                                    state.link_issued();
                                    let status = put_part(&storage, &link, frame.clone(), told.clone()).await;
                                    if dt::put_stored(status) {
                                        tracing::debug!(chunk = index, status, "direct upload: stored, committing");
                                        call = dt::Call::UploadCommit;
                                        continue;
                                    }
                                    tracing::debug!(chunk = index, status, "direct upload: the storage PUT failed");
                                    dt::UploadFailure::Put { status }
                                }
                                Err(violation) => {
                                    tracing::debug!(
                                        chunk = index,
                                        refusal = %violation.code(),
                                        "direct upload: the link refused"
                                    );
                                    dt::UploadFailure::Grant(dt::Outcome::ApiForThisFile)
                                }
                            }
                        }
                        other => {
                            tracing::debug!(
                                chunk = index,
                                outcome = other.kind(),
                                "direct upload: the grant did not proceed"
                            );
                            dt::UploadFailure::Grant(other)
                        }
                    }
                }
                dt::Call::UploadCommit => {
                    let url = self.url(&dt::upload_commit_path(session, index));
                    let request = dt::UploadCommitRequest { size };
                    let sent = self
                        .send_paced(&self.client, || self.client.post(&url).json(&request))
                        .await;
                    let (answer, body) = api_answer(sent, dt::wire::MAX_UPLOAD_BODY_BYTES).await;
                    match dt::classify(dt::Call::UploadCommit, &answer) {
                        dt::Outcome::Proceed => match dt::UploadCommitted::from_answer(&body, index, size) {
                            Ok(committed) => {
                                tracing::debug!(chunk = index, "direct upload: the part is committed");
                                return Ok(UploadChunkResponse {
                                    index,
                                    size: size as i64,
                                    skipped: committed.skipped.then_some(true),
                                });
                            }
                            Err(violation) => {
                                tracing::debug!(
                                    chunk = index,
                                    refusal = %violation.code(),
                                    "direct upload: the commit answer refused"
                                );
                                dt::UploadFailure::Commit(dt::Outcome::ApiForThisFile)
                            }
                        },
                        other => {
                            tracing::debug!(
                                chunk = index,
                                outcome = other.kind(),
                                "direct upload: the commit did not proceed"
                            );
                            dt::UploadFailure::Commit(other)
                        }
                    }
                }
                other => {
                    tracing::debug!(chunk = index, call = other.code(), "direct upload: unexpected call");
                    return Err(DirectUploadFailed::GaveUp);
                }
            };
            match state.failed(&failure) {
                dt::UploadNext::Retry { after, call: next } => {
                    if !after.is_zero() {
                        tokio::time::sleep(after).await;
                    }
                    call = next;
                }
                dt::UploadNext::UseApi => {
                    note_upload_gave_up(&self.base_url, &self.token);
                    tracing::debug!(chunk = index, "direct upload: giving up, the file goes over the API");
                    return Err(DirectUploadFailed::GaveUp);
                }
                dt::UploadNext::Terminal(terminal) => {
                    let message = dt::scrub(&format!(
                        "upload part {index} refused: HTTP {} ({})",
                        terminal.status,
                        terminal.error.as_deref().unwrap_or("no error code")
                    ));
                    tracing::debug!(chunk = index, status = terminal.status, "direct upload: terminal answer");
                    return Err(DirectUploadFailed::Failed(anyhow::anyhow!("{message}")));
                }
            }
        }
    }
}
