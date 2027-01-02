//! The calls that send one part of a file straight to storage (direct S3 transfer v1, upload
//! direction): ask for a grant, PUT the frame to the presigned link, commit it.
//!
//! The DECISIONS (what an answer means, when to ask for a new link, when to wait for a held
//! commit, when the session cannot finish direct) live in `beebeeb_core::direct_transfer`. This
//! file only makes the requests and reports what it saw. Nothing here carries a URL or a token
//! out: a storage PUT is a status number, the link never prints, and API errors go without their address.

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
    /// A failure the API path meets too: a session that is gone, a full account, no connection, a line that
    /// stopped taking the part. Typed as the chunk route's own errors are, so the callers read it the same way. The
    /// text never holds a URL or a token.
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
        .is_none_or(|health| health.may_start(dt::Direction::Upload, now))
}

/// Note that the upload direction gave up for this account (`DirectHealth::gave_up`).
pub(super) fn note_upload_gave_up(base_url: &str, token: &str) {
    let now = super::direct::now_ms();
    let mut registry = health_registry().lock().unwrap_or_else(|e| e.into_inner());
    registry
        .entry(health_key(base_url, token))
        .or_default()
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
/// Beside it the typed error of an answer that is no success, as the chunk route gives it, without the address.
async fn api_answer(
    sent: ApiResult<reqwest::Response>,
    max: usize,
) -> (dt::ApiAnswer, Vec<u8>, Option<DesktopApiError>) {
    match sent {
        Ok(resp) => {
            let status_error = resp.error_for_status_ref().err();
            let (answer, body) = super::direct::answer_of(resp, max).await;
            let refused = status_error.map(|status_error| {
                DesktopApiError::UploadRefused(UploadRefused {
                    code: answer.error_code().and_then(UploadRefusalCode::from_code),
                    file_changed: false,
                    status_error: status_error.without_url(),
                })
            });
            (answer, body, refused)
        }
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
            let body = snippet.clone().into_bytes();
            let refused = DesktopApiError::HttpStatus {
                status,
                snippet,
                retry_after_secs,
            };
            (answer, body, Some(refused))
        }
        Err(DesktopApiError::Transport(error)) => (
            dt::ApiAnswer::no_answer(),
            Vec::new(),
            Some(DesktopApiError::Transport(error.without_url())),
        ),
        Err(error) => (dt::ApiAnswer::no_answer(), Vec::new(), Some(error)),
    }
}

/// Whether the API path would be told the same at once: the account may not upload (a full one, one behind on its
/// bill), or it is refused for a while.
fn refuses_the_account(error: &DesktopApiError) -> bool {
    ApiClient::is_refused_for_now(error)
        || matches!(error, DesktopApiError::UploadRefused(refused) if refused.code.is_some())
}

/// Whether there is no connection to the API. A request that ran out of time after it connected is not that.
fn has_no_connection(error: &DesktopApiError) -> bool {
    matches!(error, DesktopApiError::Transport(e) if e.status().is_none()
        && !e.is_builder()
        && (e.is_connect() || !e.is_timeout()))
}

/// How a storage PUT ended.
enum PutEnd {
    /// The HTTP status; 0 when there was no answer.
    Status(u16),
    /// The line did not take the part in its time, or stood still.
    OutOfTime,
}

/// PUT `frame` to `link`: the exact content type the link names, the exact length of `frame`, the
/// time `storage_timeout` allows, telling `told` what leaves. A line that takes nothing for a
/// minute ends it.
async fn put_part(
    storage: &Client,
    link: &dt::UploadLink,
    frame: Bytes,
    told: Option<Arc<dyn super::Sending>>,
) -> PutEnd {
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
            Ok(resp) => PutEnd::Status(resp.status().as_u16()),
            Err(error) if error.is_timeout() && !error.is_connect() => PutEnd::OutOfTime,
            Err(_) => PutEnd::Status(0),
        },
        () = moved.stalls() => PutEnd::OutOfTime,
    }
}

impl ApiClient {
    /// The client for presigned upload links, or `None` when it could not be built.
    fn upload_storage_client(&self) -> Option<&Client> {
        self.upload_storage_client
            .get_or_init(|| build_upload_storage_client(&self.base_url))
            .as_ref()
    }

    /// Note that a session of this account cannot finish direct: new files go over the API for a while.
    pub(crate) fn note_direct_upload_gave_up(&self) {
        note_upload_gave_up(&self.base_url, &self.token);
    }

    /// Send one part (`index`) of upload session `session` straight to storage: grant, PUT, commit.
    /// Every failure goes through core's `UploadChunkState`: wait, a new link, the commit again, or
    /// the file over the API. `GaveUp` means the session cannot finish direct; `Failed` is a
    /// failure the API path would meet too. Neither text carries a URL or a token. A PUT that ran out of
    /// time is not tried again here: the caller's lanes then share the line with fewer.
    pub(crate) async fn upload_part_direct(
        &self,
        session: &str,
        index: u32,
        frame: Bytes,
        _whose: SealedFor,
        told: Option<Arc<dyn super::Sending>>,
    ) -> Result<UploadChunkResponse, DirectUploadFailed> {
        let size = frame.len() as u64;
        let discovery = match self.upload_session_discovery().await {
            Ok(discovery) => discovery,
            Err(DirectUploadFailed::GaveUp) => {
                note_upload_gave_up(&self.base_url, &self.token);
                tracing::debug!(chunk = index, "direct upload: no offer, the file goes over the API");
                return Err(DirectUploadFailed::GaveUp);
            }
            Err(failed) => return Err(failed),
        };
        let Some(storage) = self.upload_storage_client() else {
            note_upload_gave_up(&self.base_url, &self.token);
            tracing::debug!(chunk = index, "direct upload: no storage client, the file goes over the API");
            return Err(DirectUploadFailed::GaveUp);
        };
        let mut state = dt::UploadChunkState::with_seed(dt::UploadChunkPolicy::default(), rand::random());
        let mut call = dt::Call::UploadGrant;
        loop {
            // What the API answered to the call that failed, as the chunk route would have said it.
            let refused: Option<DesktopApiError>;
            let failure = match call {
                dt::Call::UploadGrant => {
                    let url = self.url(&dt::upload_grant_path(session, index));
                    let request = dt::UploadGrantRequest { size };
                    let sent = self
                        .send_paced(&self.client, || self.client.post(&url).json(&request))
                        .await;
                    let (answer, body, error) = api_answer(sent, dt::wire::MAX_UPLOAD_BODY_BYTES).await;
                    refused = error;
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
                                    let status = match put_part(storage, &link, frame.clone(), told.clone()).await {
                                        PutEnd::Status(status) => status,
                                        PutEnd::OutOfTime => {
                                            tracing::debug!(chunk = index, "direct upload: the PUT ran out of time");
                                            return Err(DirectUploadFailed::Failed(
                                                std::io::Error::new(
                                                    std::io::ErrorKind::TimedOut,
                                                    super::sent_body::LineStalled,
                                                )
                                                .into(),
                                            ));
                                        }
                                    };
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
                    let (answer, body, error) = api_answer(sent, dt::wire::MAX_UPLOAD_BODY_BYTES).await;
                    refused = error;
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
            let refused = match refused {
                Some(error) if refuses_the_account(&error) => {
                    tracing::debug!(chunk = index, "direct upload: the account is refused");
                    return Err(DirectUploadFailed::Failed(error.into()));
                }
                refused => refused,
            };
            match (state.failed(&failure), refused) {
                (dt::UploadNext::Retry { after, call: next }, _) => {
                    if !after.is_zero() {
                        tokio::time::sleep(after).await;
                    }
                    call = next;
                }
                (dt::UploadNext::UseApi, Some(error)) if has_no_connection(&error) => {
                    tracing::debug!(chunk = index, "direct upload: no connection");
                    return Err(DirectUploadFailed::Failed(error.into()));
                }
                (dt::UploadNext::UseApi, _) => {
                    note_upload_gave_up(&self.base_url, &self.token);
                    tracing::debug!(chunk = index, "direct upload: giving up, the file goes over the API");
                    return Err(DirectUploadFailed::GaveUp);
                }
                (dt::UploadNext::Terminal(terminal), refused) => {
                    tracing::debug!(chunk = index, status = terminal.status, "direct upload: terminal answer");
                    let error = match refused {
                        Some(error) => anyhow::Error::new(error),
                        None => anyhow::anyhow!("upload part {index} refused: HTTP {}", terminal.status),
                    };
                    return Err(DirectUploadFailed::Failed(error));
                }
            }
        }
    }
}
