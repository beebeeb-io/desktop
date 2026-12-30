//! HTTP client for the Beebeeb API, used by the desktop sync daemon.
//!
//! Wraps `reqwest::Client` with the bits the daemon actually needs:
//! `list_files` for the periodic sync sweep, `download_chunk` for the
//! cloud-only → local materialisation path, `upload_chunk` for local →
//! cloud propagation, plus the per-file URL helper.
//!
//! Master key + session token are owned by the client so call sites
//! don't have to thread them through every method. Both arrive via
//! `apply_session` (the browser-login handoff).
//!
//! Spec: `docs/superpowers/plans/2026-05-07-desktop-sync-client.md`
//! Phase 1 Task 2.
//!
//! ## Why a fresh client (vs reusing the CLI crate)
//!
//! The CLI's `repos/cli/src/api.rs` is great prior art but lives in a
//! separate crate that pulls in clap, indicatif, dirs::config_dir, and
//! a config-file loader the daemon doesn't want. Easier to lift just
//! the HTTP primitives than to refactor the CLI into a library.
//!
//! ## Layout
//!
//! `client` owns the `ApiClient` value and the request core (construction, the
//! URLs, the bounded 429 retry, the status mapping); `auth`, `files`, `shares`,
//! `search` and `upload` add the request methods their domain names; `error`
//! the typed failure; `ids` the typed ids; `types` the wire DTOs; `headers` the
//! writer-provenance headers and 429 retry policy; `tests/` the unit tests,
//! split by area. This file re-exports the surface `api_client.rs` had before
//! the split.
use reqwest::Client;
use reqwest::header::{HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use urlencoding::encode;
use zeroize::Zeroize;

mod direct;
// LD-0105 W2: the range session's transport (`beebeeb_transfer::DirectIo`).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub mod range_io;
pub use direct::{
    BodyBytes, BodyCap, ChunkApiError, ChunkOverLimit, ChunkUnreachable, GrantReply, OnBody, fetch_from_storage, now_ms,
    storage_timeout,
};
mod headers;
use headers::*;
pub(crate) use headers::CLIENT_VERSION_HEADER_VALUE;
pub use headers::{SealedFor, provenance_headers};
// #335 review P2-1: a plain-http API base on this computer never goes through a proxy.
mod proxy;
pub use proxy::api_base_client_builder;

mod error;
pub use error::{ApiResult, ErrorChain};
pub use error::{DesktopApiError, Listing};

mod ids;
pub use ids::{FileId, FolderId, InviteId, SharedFolderId, UploadSessionId, VersionId};

mod types;
use types::*;
pub use types::{
    AccountRefused, CreatedSession, DesktopUploadInitRequest, DesktopUploadInitResponse, HeartbeatBody, InitConflict,
    InitConflictClass, ListFilesScope, MAX_SEARCH_SHARD_BLOB_BYTES, MoveConflict, MoveConflictRefused, ParentChange,
    ParentTrashed, ProtectedFolderRefused, RegisteredDevice, SearchShardRef, SharedWriteUnsupported, SyncOp, SyncOps,
    SyncSnapshot, UploadChunkResponse, UploadRefusalCode,
    UploadRefused, classify_init_conflict,
};
/// Tests only: the engine's tests provoke and pin the server's two 409 init messages by name.
#[cfg(any(test, feature = "test-support"))]
pub use types::{IN_PROGRESS_MESSAGE, STALE_BASE_MESSAGE};
pub use types::{UpgradeRequired, custody_unavailable, upgrade_required};

mod client;
pub use client::ApiClient;
mod auth;
pub use auth::{TrialOfferAnswer, TrialStartAnswer};
// LD-0113: the Backups root endpoints.
mod backups;
// Folder digests v1: `GET /api/v1/folder-digests`.
mod digests;
pub use digests::DigestsAnswer;
mod files;
pub(crate) mod live;
mod search;
mod shares;
pub use shares::FolderKeysError;
mod tracking;
pub use tracking::{MyActivity, MyActivityEvent};
mod two_factor;
pub use two_factor::TwoFactorStatus;
mod previews;
mod pins;
pub use pins::{MAX_PINS, pinned_ids_of};
mod sent_body;
#[cfg(test)]
pub(crate) use sent_body::LineStalled;
pub(crate) use sent_body::{Sending, line_stalled};
mod upload;
mod upload_direct;
pub use upload_direct::DirectUploadFailed;
pub use previews::{PreviewPutError, preview_retry_wait};

#[cfg(any(test, feature = "test-support"))]
mod region_set_fixture {
    use super::{ApiResult, DesktopApiError};
    use crate::account_dto::SetPreferredRegionResponse;
    use serde_json::Value;
    use std::collections::{HashMap, VecDeque};
    #[cfg(test)]
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(super) struct RegionRequest {
        pub method: String,
        pub path: String,
        pub authorization: Option<String>,
        pub body: String,
    }

    #[derive(Debug, Clone)]
    struct RegionFixtureResponse {
        status_line: String,
        body: Value,
    }

    #[derive(Debug)]
    struct RegionFixture {
        responses: VecDeque<RegionFixtureResponse>,
        requests: Vec<RegionRequest>,
    }

    #[cfg(test)]
    pub(super) struct RegionFixtureHandle {
        id: String,
        pub base_url: String,
    }

    #[cfg(test)]
    static FIXTURE_ID: AtomicUsize = AtomicUsize::new(1);
    static FIXTURES: OnceLock<Mutex<HashMap<String, Arc<Mutex<RegionFixture>>>>> = OnceLock::new();

    #[cfg(test)]
    impl RegionFixtureHandle {
        pub fn start(responses: Vec<(String, Value)>) -> Self {
            let id = format!("set-region-fixture-{}", FIXTURE_ID.fetch_add(1, Ordering::Relaxed));
            let fixture = RegionFixture {
                responses: responses
                    .into_iter()
                    .map(|(status_line, body)| RegionFixtureResponse { status_line, body })
                    .collect(),
                requests: Vec::new(),
            };
            registry()
                .lock()
                .unwrap()
                .insert(id.clone(), Arc::new(Mutex::new(fixture)));
            Self {
                base_url: format!("fixture://{id}"),
                id,
            }
        }

        pub fn finish(self) -> Vec<RegionRequest> {
            let fixture = registry()
                .lock()
                .unwrap()
                .remove(&self.id)
                .expect("region fixture should still be registered");
            fixture.lock().unwrap().requests.clone()
        }
    }

    /// Answer a `set_preferred_region` call from a fixture, or `None` when the
    /// client is not pointed at one (every real build).
    pub(super) fn try_handle(
        base_url: &str,
        token: &str,
        body: &Value,
    ) -> ApiResult<Option<SetPreferredRegionResponse>> {
        let Some(id) = base_url.strip_prefix("fixture://") else {
            return Ok(None);
        };
        let fixture = registry()
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or_else(|| panic!("region fixture {id} missing"));
        let mut fixture = fixture.lock().unwrap();
        fixture.requests.push(RegionRequest {
            method: "PUT".to_string(),
            path: "/api/v1/me/region".to_string(),
            authorization: Some(format!("Bearer {token}")),
            body: body.to_string(),
        });

        let response = fixture
            .responses
            .pop_front()
            .expect("region fixture has no response left");
        if !response.status_line.starts_with('2') {
            let snippet: String = response.body.to_string().chars().take(300).collect();
            let code = response
                .status_line
                .split_whitespace()
                .next()
                .and_then(|code| code.parse::<u16>().ok())
                .expect("the fixture's status line starts with a status code");
            return Err(DesktopApiError::HttpStatus {
                status: reqwest::StatusCode::from_u16(code).expect("a known status code"),
                snippet,
                retry_after_secs: None,
            });
        }

        Ok(Some(
            serde_json::from_value(response.body).expect("a SetPreferredRegionResponse body"),
        ))
    }

    fn registry() -> &'static Mutex<HashMap<String, Arc<Mutex<RegionFixture>>>> {
        FIXTURES.get_or_init(|| Mutex::new(HashMap::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use region_set_fixture::RegionFixtureHandle as RegionMockServer;
    use std::future::Future;

    fn run_async<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    // ── link monitor (task 1683 slice 2) ─────────────────────────────────────────
    //
    // `send_with_retry` is the one path every engine request that is retried on 429
    // goes through (`sync_ops`, `sync_snapshot`, `list_files`, every typed GET). It
    // must record what happened to the request, because `sync_tick` swallows a failed
    // `/sync/ops` and returns `Ok`.

    /// Serve ONE request on loopback with the given raw HTTP response (or hang up
    /// without answering when `None`), then stop. Returns the base URL.
    fn one_shot_server(raw_response: Option<&'static str>) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let _ = stream.read(&mut buf);
                if let Some(raw) = raw_response {
                    let _ = stream.write_all(raw.as_bytes());
                }
            }
        });
        url
    }

    fn link_client(base: String) -> ApiClient {
        ApiClient::new(base, "tok".into(), [0u8; 32])
    }

    mod bearer;
    mod bulk_body;
    mod errors;
    mod ids;
    mod link;
    mod live;
    mod pins;
    mod provenance;
    mod proxy;
    mod region;
    mod retry;
    mod sent_body;
    mod serialization;
    mod upload;
    mod upload_direct;
    mod urls;
}
