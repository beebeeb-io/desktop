//! The file half of the API: listings, the sync read endpoints, metadata and
//! the file lifecycle (versions, trash, restore, permanent delete), plus the
//! per-file blob reads.
//!
//! Owns: the requests that name a file id, and the paging cap that turns a bad
//! cursor loop into an error instead of unbounded memory. Must not: build a URL
//! (see `client`), define a wire type (see `types`), or decide what a refusal
//! means (see `error`). Tests: `api_client/tests/`.

use super::*;

/// The `Retry-After` of a response in whole seconds: delta-seconds, or an HTTP date as the time from `now`
/// (a date already past is 0). `None` when absent or unreadable.
fn retry_after_of(headers: &reqwest::header::HeaderMap, now: chrono::DateTime<chrono::Utc>) -> Option<u64> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(secs) = value.parse::<u64>() {
        return Some(secs);
    }
    let at = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    Some(u64::try_from((at.with_timezone(&chrono::Utc) - now).num_seconds()).unwrap_or(0))
}

/// The `files` array of a listing answer: a missing or non-array field is an error, never an empty folder.
pub(super) fn files_of(body: &serde_json::Value) -> Result<Vec<serde_json::Value>, DesktopApiError> {
    body["files"].as_array().cloned().ok_or(DesktopApiError::InvalidListResponse)
}

impl ApiClient {
    /// `GET /api/v1/files[?parent_id=...]` — returns the children of a
    /// folder (or the root if `parent_id` is `None`). Each entry is a
    /// raw JSON object; the daemon decodes the encrypted name with
    /// `master_key` locally.
    pub async fn list_files(&self, parent_id: Option<&str>) -> anyhow::Result<Vec<serde_json::Value>> {
        let url = match parent_id {
            Some(id) => self.list_files_url(ListFilesScope {
                parent_id: Some(FolderId::new(id)),
                shared_folder_id: None,
                trashed: None,
                cursor: None,
            }),
            None => self.list_files_url(ListFilesScope::default()),
        };
        // Route through `send_with_retry` so a transient 429 waits out the
        // client's shared pause (`Retry-After`, or the doubling floor) and is
        // sent again instead of erroring immediately — the hot-path full-tree re-walk would
        // otherwise self-saturate the per-IP rate limit. The closure rebuilds
        // the full request (with the same query params baked into `url`) each
        // attempt so retries re-send identically; the auth header is added
        // inside `send_with_retry`, so it must NOT be added here.
        let resp = self.send_with_retry(|| self.client.get(&url)).await?;
        let body: serde_json::Value = resp.json().await?;
        Ok(files_of(&body)?)
    }

    /// `GET /api/v1/sync/snapshot` — the ENTIRE non-trashed tree + the latest
    /// op `seq_id`, in ONE request. The bootstrap for the delta engine (task
    /// 0789): the runner calls this once when the local cursor is unset/0, then
    /// switches to [`Self::sync_ops`] for incremental catch-up. Routes through
    /// `get_typed_bulk`, so a transient 429 waits out the client's shared pause
    /// (`Retry-After`, or the doubling floor) and is sent again instead of erroring immediately.
    pub async fn sync_snapshot(&self) -> anyhow::Result<crate::api_client::SyncSnapshot> {
        Ok(self.get_typed_bulk("/api/v1/sync/snapshot").await?)
    }

    /// [`Self::sync_snapshot`] for the backup pass: the same request with `X-Beebeeb-Origin: backup` (spec Amendment 8).
    pub async fn sync_snapshot_for_backup(&self) -> anyhow::Result<crate::api_client::SyncSnapshot> {
        let timeout = std::time::Duration::from_secs(crate::link_health::API_REQUEST_TIMEOUT_SECS);
        Ok(self
            .get_typed_bulk_headers("/api/v1/sync/snapshot", timeout, true)
            .await?)
    }

    /// `GET /api/v1/sync/ops?since={seq_id}` — every op with `seq_id > since`,
    /// oldest-first. The steady-state delta call: ONE request/tick replaces the
    /// old `1 + folders` full-tree re-walk. Same 429 backoff as `sync_snapshot`.
    pub async fn sync_ops(&self, since: i64) -> anyhow::Result<crate::api_client::SyncOps> {
        Ok(self.get_typed(&format!("/api/v1/sync/ops?since={since}")).await?)
    }

    /// `GET /api/v1/files/:id` — single-file metadata. Used by
    /// `EngineBridge::hydrate_file` to learn how many chunks to fetch
    /// and to recover the encrypted name when the local mirror entry
    /// is sparse (e.g. fresh placeholder).
    pub async fn get_file(&self, file_id: &str) -> anyhow::Result<serde_json::Value> {
        // Through `send_with_retry`: bounded 429/5xx backoff, and the answer (a 401 included) reaches the link
        // monitor. The session token is one opaque server session with no refresh route, so a 401 here means the
        // session itself ended.
        let url = self.file_url(FileId::new(file_id));
        let resp = self.send_with_retry(|| self.client.get(&url)).await?;
        Ok(resp.json().await?)
    }

    /// `GET /api/v1/files/:id/chunks/:idx` — returns the raw encrypted
    /// chunk bytes. Decryption is the caller's job (`beebeeb_core`). Each piece of the body is
    /// reported to `on_body` as it arrives (LD-0105 S0), not once the chunk is whole.
    pub async fn download_chunk(
        &self,
        file_id: &str,
        chunk_idx: u32,
        on_body: super::OnBody<'_>,
    ) -> anyhow::Result<Vec<u8>> {
        self.download_chunk_within(file_id, chunk_idx, None, on_body).await
    }

    /// [`Self::download_chunk`], holding at most `max_len` bytes of the body ([`super::BodyCap`]: by how the
    /// body begins): a body that passes it is given up while it streams ([`super::ChunkOverLimit`]; what
    /// arrived is reported as discarded), never read whole first. For a caller that holds the file in memory
    /// and has no manifest to bound a chunk by (a file whose metadata names no version).
    pub async fn download_chunk_capped(
        &self,
        file_id: &str,
        chunk_idx: u32,
        max_len: super::BodyCap,
        on_body: super::OnBody<'_>,
    ) -> anyhow::Result<Vec<u8>> {
        self.download_chunk_within(file_id, chunk_idx, Some(max_len), on_body)
            .await
    }

    async fn download_chunk_within(
        &self,
        file_id: &str,
        chunk_idx: u32,
        max_len: Option<super::BodyCap>,
        on_body: super::OnBody<'_>,
    ) -> anyhow::Result<Vec<u8>> {
        let url = self.chunk_url(FileId::new(file_id), chunk_idx);
        let mut resp = self
            .send_paced(&self.client, || self.client.get(&url))
            .await?
            .error_for_status()?;
        // Sized from the length the server states, capped: a wrong header costs a reallocation, never
        // a large allocation up front.
        const RESERVE_AT_MOST: u64 = 64 << 20;
        let mut body = Vec::with_capacity(resp.content_length().unwrap_or(0).min(RESERVE_AT_MOST) as usize);
        loop {
            match resp.chunk().await {
                Ok(Some(piece)) => {
                    // Which cap holds is told by the body's first byte, before anything of it is kept.
                    let first = body.first().or(piece.first()).copied();
                    if max_len.is_some_and(|max| body.len() as u64 + piece.len() as u64 > max.of(first)) {
                        if !body.is_empty() {
                            on_body(super::BodyBytes::Discarded(body.len() as u64));
                        }
                        return Err(anyhow::Error::new(super::ChunkOverLimit));
                    }
                    on_body(super::BodyBytes::Read(piece.len() as u64));
                    body.extend_from_slice(&piece);
                }
                Ok(None) => return Ok(body),
                Err(e) => {
                    // The bytes that arrived kept the fetch alive; the chunk is not used.
                    if !body.is_empty() {
                        on_body(super::BodyBytes::Discarded(body.len() as u64));
                    }
                    return Err(e.into());
                }
            }
        }
    }

    /// `GET /api/v1/files/:id/thumbnail/{variant}` — returns the raw *encrypted*
    /// thumbnail blob for the given variant (`small`/`medium`/`large`).
    ///
    /// The body is the same `nonce(12) || AES-256-GCM(ciphertext+tag)` envelope
    /// the web/mobile/CLI clients uploaded at file-upload time (a poster frame
    /// for video, a downscaled still for images). Decryption with the per-file
    /// key is the caller's job (see `EngineBridge::fetch_thumbnail_to_memory`).
    ///
    /// A non-2xx (a `404`: no thumbnail for this file / variant) surfaces as an `Err` carrying
    /// [`DesktopApiError::HttpStatus`]: the status and, for a 429, the `Retry-After` (seconds or HTTP date);
    /// the caller treats any other error as "no thumbnail" and lets Explorer fall back to the file-type icon.
    pub async fn download_thumbnail(&self, file_id: &str, variant: &str) -> anyhow::Result<Vec<u8>> {
        // Waits out a running shared 429 pause first, but is sent once, not through `send_paced`: a 429 here must
        // reach the preview fill with its wait (it backs off on its own), not be retried inside this call.
        self.rate_pause.wait().await;
        let resp = self
            .client
            .get(self.thumbnail_url(FileId::new(file_id), variant))
            .header("Authorization", format!("Bearer {}", self.token))
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let retry_after_secs = retry_after_of(resp.headers(), chrono::Utc::now());
            let snippet: String = resp.text().await.unwrap_or_default().chars().take(300).collect();
            return Err(DesktopApiError::HttpStatus {
                status,
                snippet,
                retry_after_secs,
            }
            .into());
        }
        Ok(resp.bytes().await?.to_vec())
    }

    /// Every trashed row (`GET /api/v1/files?trashed=true`, every page) as one list: [`Self::trashed_pages`], kept
    /// until the last page is in.
    pub async fn list_trashed_files_all(&self) -> anyhow::Result<Vec<serde_json::Value>> {
        let mut out = Vec::new();
        self.trashed_pages(|page, _| out.extend(page)).await?;
        Ok(out)
    }

    /// Every trashed row, a page of at most 500 at a time: `each` gets the rows of a page, and whether more follow. The
    /// cap ends a cursor that goes round.
    pub async fn trashed_pages(&self, mut each: impl FnMut(Vec<serde_json::Value>, bool)) -> anyhow::Result<()> {
        const HARD_CAP: usize = 500_000;
        let mut seen = 0usize;
        let mut cursor: Option<String> = None;
        loop {
            let url = self.list_files_url(ListFilesScope {
                parent_id: None,
                shared_folder_id: None,
                trashed: Some(true),
                cursor: cursor.as_deref(),
            });
            let url = format!("{url}&limit=500");
            let resp = self.send_with_retry(|| self.client.get(&url)).await?;
            let body: serde_json::Value = resp.json().await?;
            // An answer without a list is an error, never an empty Trash.
            let files = files_of(&body)?;
            seen += files.len();
            if seen > HARD_CAP {
                return Err(DesktopApiError::ListingTooLarge {
                    listing: Listing::Trashed,
                    cap: HARD_CAP,
                }
                .into());
            }
            cursor = body["next_cursor"].as_str().map(str::to_string);
            each(files, cursor.is_some());
            if cursor.is_none() {
                return Ok(());
            }
        }
    }

    /// `GET /api/v1/files/count` — how many items are in the account's Trash (`trashed_files`), counted by the
    /// server: the same set the flat Trash listing returns, without listing or decrypting any of it. A body
    /// without the number is an error (never a made-up zero).
    pub async fn trashed_file_count(&self) -> anyhow::Result<u64> {
        let resp = self
            .send_with_retry(|| self.client.get(self.url("/api/v1/files/count")))
            .await?;
        let body: serde_json::Value = resp.json().await?;
        body["trashed_files"]
            .as_u64()
            .ok_or_else(|| DesktopApiError::InvalidCountResponse.into())
    }

    pub async fn list_versions(&self, file_id: &str) -> anyhow::Result<serde_json::Value> {
        let url = self.versions_url(FileId::new(file_id));
        let resp = self
            .send_paced(&self.client, || self.client.get(&url))
            .await?
            .error_for_status()?;
        Ok(resp.json().await?)
    }

    /// `POST /api/v1/files/{id}/versions/{version}/restore`. `sealed_name` is the fresh current metadata a
    /// restore of a version-protected file publishes (the restored version's id under a counter above every
    /// one seen); `None` restores a file no version of which is protected, with no body, as before.
    pub async fn restore_version(
        &self,
        file_id: &str,
        version_id: &str,
        sealed_name: Option<&str>,
    ) -> anyhow::Result<serde_json::Value> {
        let url = self.version_restore_url(FileId::new(file_id), VersionId::new(version_id));
        let body = sealed_name.map(|name| {
            serde_json::json!({
                "name_encrypted": name,
                "version_metadata_encrypted": name,
            })
        });
        let resp = self
            .send_paced(&self.client, || {
                let request = self.client.post(&url);
                match &body {
                    Some(body) => request.json(body),
                    None => request,
                }
            })
            .await?
            .error_for_status()?;
        Ok(resp.json().await?)
    }

    /// LD-0113: a 409 `protected_folder` is a [`ProtectedFolderRefused`] (the Backups root).
    pub async fn trash_file(&self, file_id: &str, whose: SealedFor) -> anyhow::Result<serde_json::Value> {
        let url = self.file_url(FileId::new(file_id));
        let resp = self
            .send_paced(&self.client, || declare_trash(self.client.delete(&url), whose))
            .await?;
        let resp = typed_refusal_response(resp).await?;
        Ok(resp.json().await?)
    }

    /// [`ApiClient::trash_file`] without reading the answer: `Ok` is any 2xx, whatever its body says; a 409
    /// `protected_folder` is a [`ProtectedFolderRefused`] all the same. For a caller that only needs to know the
    /// move to Trash was made.
    pub async fn trash_file_sent(&self, file_id: &str, whose: SealedFor) -> anyhow::Result<()> {
        let url = self.file_url(FileId::new(file_id));
        let resp = self
            .send_paced(&self.client, || declare_trash(self.client.delete(&url), whose))
            .await?;
        typed_refusal_response(resp).await?;
        Ok(())
    }

    pub async fn restore_file(&self, file_id: &str) -> anyhow::Result<serde_json::Value> {
        let url = self.restore_file_url(FileId::new(file_id));
        let resp = self
            .send_paced(&self.client, || self.client.post(&url))
            .await?
            .error_for_status()?;
        Ok(resp.json().await?)
    }

    /// [`ApiClient::restore_file`] without reading the answer: `Ok` is any 2xx (200, or 202 for a group the server
    /// restores in batches), whatever its body says. For a caller that only needs to know the restore was taken.
    pub async fn restore_file_sent(&self, file_id: &str) -> anyhow::Result<()> {
        let url = self.restore_file_url(FileId::new(file_id));
        self.send_paced(&self.client, || self.client.post(&url))
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn permanent_delete_file(&self, file_id: &str, confirm_token: &str) -> anyhow::Result<()> {
        let url = self.permanent_file_url(FileId::new(file_id));
        self.send_paced(&self.client, || {
            self.client.delete(&url).header("X-Confirm-Token", confirm_token)
        })
        .await?
        .error_for_status()?;
        Ok(())
    }

    /// Delete many trashed items for good with ONE confirmation token (`POST /api/v1/files/permanent`, at most 500
    /// ids). The answer is per item: what was deleted and the folders Beebeeb kept, each with its reason; a refusal
    /// of the whole call is in [`BulkPurged::error`], never an `Err` (that is only a transport failure).
    pub async fn bulk_permanent_delete(
        &self,
        ids: &[String],
        confirm_token: &str,
    ) -> anyhow::Result<crate::app::trash_bulk_api::BulkPurged> {
        let url = self.url("/api/v1/files/permanent");
        let body = serde_json::json!({ "ids": ids });
        let sent = self
            .send_paced(&self.client, || {
                self.client
                    .post(&url)
                    .header("X-Confirm-Token", confirm_token)
                    .json(&body)
            })
            .await;
        let resp = match sent {
            Ok(resp) => resp,
            // The 429 (sent once, never replayed) stays an answer of the call, with the wait its body names.
            Err(DesktopApiError::HttpStatus { status, snippet, .. })
                if status == reqwest::StatusCode::TOO_MANY_REQUESTS =>
            {
                let answer = beebeeb_core::auth_flow::HttpResponse::from_text(
                    status.as_u16(),
                    &snippet,
                    super::client::body_retry_after(&snippet),
                );
                return Ok(crate::app::trash_bulk_api::parse_answer(&answer));
            }
            Err(error) => return Err(error.into()),
        };
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let text = resp.text().await.unwrap_or_default();
        let answer = beebeeb_core::auth_flow::HttpResponse::from_text(status, &text, retry_after);
        Ok(crate::app::trash_bulk_api::parse_answer(&answer))
    }

    /// [`Self::update_metadata_for`] of an item of this account.
    pub async fn update_metadata(
        &self,
        file_id: &str,
        name_encrypted: Option<&str>,
        parent: ParentChange<'_>,
    ) -> anyhow::Result<serde_json::Value> {
        self.update_metadata_for(file_id, name_encrypted, parent, SealedFor::ThisAccount)
            .await
    }

    /// `PATCH /api/v1/files/{id}`: a new name, a new parent, or both. `whose`: with which key `name_encrypted` is sealed.
    pub async fn update_metadata_for(
        &self,
        file_id: &str,
        name_encrypted: Option<&str>,
        parent: ParentChange<'_>,
        whose: SealedFor,
    ) -> anyhow::Result<serde_json::Value> {
        let body = metadata_update_body(name_encrypted, parent);
        let url = self.file_url(FileId::new(file_id));
        let resp = self
            .send_paced(&self.client, || {
                self.client
                    .patch(&url)
                    .header(CAPABILITIES_HEADER_NAME, whose.write_capabilities())
                    .json(&body)
            })
            .await?;
        // LD-0113: a rename or move of the Backups root is a [`ProtectedFolderRefused`].
        let resp = typed_refusal_response(resp).await?;
        Ok(resp.json().await?)
    }

    pub async fn create_folder(
        &self,
        name_encrypted: &str,
        parent_id: Option<&str>,
        folder_id: Option<&str>,
    ) -> anyhow::Result<serde_json::Value> {
        self.create_folder_for(name_encrypted, parent_id, folder_id, SealedFor::ThisAccount)
            .await
    }

    /// `POST /api/v1/files/folder`: a new folder. `whose`: with which key `name_encrypted` is sealed (a folder made in
    /// somebody else's folder declares `shared-write-v1`).
    pub async fn create_folder_for(
        &self,
        name_encrypted: &str,
        parent_id: Option<&str>,
        folder_id: Option<&str>,
        whose: SealedFor,
    ) -> anyhow::Result<serde_json::Value> {
        let mut body = serde_json::json!({ "name_encrypted": name_encrypted });
        if let Some(parent_id) = parent_id {
            body["parent_id"] = serde_json::json!(parent_id);
        }
        if let Some(folder_id) = folder_id {
            body["folder_id"] = serde_json::json!(folder_id);
        }
        let url = self.url("/api/v1/files/folder");
        let resp = self
            .send_paced(&self.client, || {
                self.client
                    .post(&url)
                    .header(CAPABILITIES_HEADER_NAME, whose.write_capabilities())
                    .json(&body)
            })
            .await?;
        Ok(typed_refusal_response(resp).await?.json().await?)
    }
}

/// The DELETE of a move to the Trash, with what it declares for an item of `whose`.
fn declare_trash(request: reqwest::RequestBuilder, whose: SealedFor) -> reqwest::RequestBuilder {
    match whose.trash_capability() {
        Some(word) => request.header(CAPABILITIES_HEADER_NAME, word),
        None => request,
    }
}
