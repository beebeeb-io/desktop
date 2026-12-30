//! `upload` — the `EngineBridge` impl for the upload path: version upload, landing and the upload session, split out of `engine_bridge.rs`.

use super::*;

/// The ops that gave direct transfer up earlier in this run: their new sessions go over the API. In memory
/// only: after a restart an op may be tried with direct transfer again.
fn gave_up_direct() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static GAVE_UP: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    GAVE_UP.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

fn note_direct_gave_up(op_id: &str) {
    gave_up_direct()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(op_id.to_string());
}

fn direct_gave_up(op_id: &str) -> bool {
    gave_up_direct()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(op_id)
}

/// A direct session gave up part-way through its file (`DirectUploadFailed::GaveUp`). The lanes never retry
/// it: the session is abandoned and the same attempt opens a new one that goes over the API.
#[derive(Debug)]
struct DirectGaveUp;

impl std::fmt::Display for DirectGaveUp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("this upload cannot go straight to storage")
    }
}

impl std::error::Error for DirectGaveUp {}

impl EngineBridge {
    /// Upload one op's staged bytes. `claim` is the runner's claim of the op; every
    /// queue write the upload makes is guarded by it (spec §8.7 S4). `None` is Keep
    /// Mine's inline run, outside the queue: its writes stay unguarded. The `release` of
    /// the returned `OpDone` is, on macOS, the staged payload, which the caller unlinks
    /// once the op is gone.
    pub(super) async fn upload_version(
        &self,
        op: &PendingOperation,
        claim: Option<&ClaimedOp>,
        sync_root: &Path,
        post_complete_errors: &mut Vec<String>,
    ) -> Result<OpDone, EngineError> {
        // LD-0113: a backup op never takes the sync-root upload: no `files` row, no landing, no staged-copy cleanup,
        // no finalization. `execute_operation` sends it to `upload_backup`; this refusal keeps every other caller out.
        if claim.is_some_and(|claim| claim.origin == crate::state_db::OpOrigin::Backup) {
            return Err(anyhow::anyhow!("a backup op never takes the sync-root upload path").into());
        }
        let local_file_id = op
            .file_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("upload operation missing file_id"))?;
        // L13: a request row's content lives under the anonymous uploader's `C`
        // and is read-only. An edit is saved as a NEW owner item under a fresh
        // id; the row itself is never re-sealed (P1-1).
        if self.is_request_row(local_file_id) {
            return self.replan_request_edit_as_new_item(local_file_id, op, sync_root).await;
        }
        // An item from a share: its key first, so a change that cannot be sealed yet leaves its row as it is.
        let metadata = operation_metadata(op)?;
        let is_create = is_create_file_operation(&metadata);
        let shared = if is_create {
            // A new item in somebody else's folder is sent under a foreign-class id with this member's key, and its key is
            // written into the share right before it is complete. A move of its row since it was queued is followed first.
            let completed = self
                .db
                .get_upload_resume(&op.op_id)?
                .is_some_and(|session| session.completed_version.is_some());
            if !completed {
                self.wait_for_new_in_share(op).await?;
            }
            match self.create_in_share_material(op, &metadata, local_file_id).await {
                Ok(material) => material,
                // A finished upload whose share is gone here: its landing needs no share material.
                Err(_) if completed => None,
                Err(error) => return Err(error),
            }
        } else {
            self.shared_material_of(op, local_file_id).await?
        };
        let previous_status = self.db.get_file(local_file_id)?.map(|entry| entry.status);
        // Write-keyed: a File Provider write (spec §9.1–§9.2). Keep Mine (`claim: None`) and
        // Windows and watcher uploads keep today's status handling.
        let finder_write = claim.and_then(|c| c.write.as_ref()).is_some();
        // §9.1 (m-8): an item in the trash never looks writable. A Finder write's attempt
        // leaves a `Trashing` row in the trash; its `init` meets the server's refusal and retries.
        // 0.9.3: nor does one deleted here before its upload was sent.
        if finder_write || self.db.has_pending_trash(local_file_id)? {
            self.db.set_uploading_unless_trashing(local_file_id)?;
        } else {
            self.db.set_status(local_file_id, FileStatus::Uploading)?;
        }

        struct Rollback<'a> {
            db: &'a StateDb,
            id: LocalFileId<'a>,
            previous: Option<FileStatus>,
            finder_write: bool,
        }
        impl Drop for Rollback<'_> {
            fn drop(&mut self) {
                // §9.2: a Finder write's row stays `Uploading` while its op will retry; a park
                // sets `Error` in the park's own transaction (`settle_status_after_park_conn`).
                if self.finder_write {
                    return;
                }
                // A server-completed upload has already committed Local; don't
                // undo that if cancellation happens during thumbnail work.
                if self
                    .db
                    .get_file(self.id.as_str())
                    .ok()
                    .flatten()
                    .is_some_and(|r| r.status == FileStatus::Uploading)
                {
                    let status = if self.previous == Some(FileStatus::Conflict) {
                        FileStatus::Conflict
                    } else {
                        FileStatus::Error
                    };
                    let _ = self.db.set_status(self.id.as_str(), status);
                }
            }
        }
        // The row's key from here on is a local file id, not a bare string: the
        // upload and its rollback both address the same `files` row by it.
        let local_file_id = LocalFileId::new(local_file_id);
        let _rollback = Rollback {
            db: &self.db,
            id: local_file_id,
            previous: previous_status,
            finder_write,
        };
        self.do_upload_version(local_file_id, op, claim, sync_root, post_complete_errors, shared.as_ref())
            .await
    }

    async fn do_upload_version(
        &self,
        local_file_id: LocalFileId<'_>,
        op: &PendingOperation,
        claim: Option<&ClaimedOp>,
        #[cfg_attr(not(target_os = "windows"), allow(unused_variables))] sync_root: &Path,
        post_complete_errors: &mut Vec<String>,
        shared: Option<&SharedMaterial>,
    ) -> Result<OpDone, EngineError> {
        // §8.6 rules 4 and 6: a recorded completion lands without the network, before anything
        // else is checked, because it never parks, not even on a missing payload. Write-keyed:
        // a completion is recorded only for a File Provider write, so only one can be found
        // here; Windows and watcher uploads never take this shortcut.
        if claim.is_some_and(|claim| claim.write.is_some())
            && let Some(previous) = self.db.get_upload_resume(&op.op_id)?
            && let (Some(version), Some(object)) =
                (previous.completed_version, previous.completed_object_version_id.clone())
        {
            // The save's own content type, as the first attempt had it, and the server's
            // `mime_type` recorded with the completion, its fallback.
            let content_type = op
                .metadata_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                .and_then(|metadata| metadata["content_type"].as_str().map(str::to_string));
            // chunk format v2 adds one step before this landing. A
            // completion whose name the server was not yet seen to hold (the first attempt failed
            // between `complete` and that check) asks the server first, because a version whose
            // commitment is not in the file's name opens on no device. Once held it is remembered,
            // and this path is local again. The op still never parks and never uploads again.
            self.publish_after_complete(op, &previous, &serde_json::Value::Null, shared)
                .await?;
            return self
                .land(LandRequest {
                    local_file_id,
                    op,
                    claim,
                    server_file_id: ServerFileId::new(&previous.server_file_id),
                    produced: ProducedObject {
                        version_number: version,
                        object_version_id: VersionId::new(&object),
                    },
                    size_bytes: previous.payload_size as u64,
                    content_type,
                    mime_type: previous.completed_mime_type.clone(),
                    post_complete_errors,
                    sync_root,
                    shared,
                })
                .await;
        }
        let payload_path = op
            .payload_path
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("upload operation missing staged payload"))?;
        let payload_path = Path::new(payload_path);
        match std::fs::metadata(payload_path) {
            Ok(meta) if meta.is_file() => {}
            // The staged copy lives in the app's own container and cannot come back
            // (spec §8.4). Only a File Provider write parks on it.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && claim.and_then(|c| c.write.as_ref()).is_some() => {
                return Err(anyhow::Error::new(ParkNow(ParkReason::PayloadMissing)).into());
            }
            // An op without a write id keeps today's retry and today's text
            // (`test_process_due_operations_records_retry_for_upload_worker_handoff`), without
            // the path: `classify_operation_error` matches bare substrings such as `403`, so a
            // path would pause the op instead.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(anyhow::anyhow!("staged upload payload is missing").into());
            }
            // Every other read error (permission, I/O, not a regular file) retries as
            // today (spec §8.4), with a fixed text. Neither the path nor the I/O error
            // reaches `classify_operation_error`: it matches bare substrings such as
            // `403` and `permission`, and would pause the op instead.
            _ => return Err(anyhow::anyhow!("staged upload payload could not be read").into()),
        }

        let mut metadata = operation_metadata(op)?;
        // Audit S12: an edit that does not say it renamed or moved its file did not: the sync folder's edits (no write
        // id) never do, and those an older version queued do not say so. Never sent with the name and folder of queue
        // time: that would undo a rename or move made elsewhere, also back into a shared folder.
        if !is_create_file_operation(&metadata) && claim.is_none_or(|claim| claim.write.is_none()) {
            for field in ["name_changed", "parent_changed"] {
                if !metadata[field].is_boolean() {
                    metadata[field] = serde_json::Value::Bool(false);
                }
            }
        }
        // A new version of an item from a share keeps the name the item has.
        let name_encrypted = shared
            .map(|item| item.name.as_str())
            .or_else(|| metadata["name_encrypted"].as_str())
            .ok_or_else(|| anyhow::anyhow!("upload operation missing encrypted name"))?;
        let content_type = metadata["content_type"].as_str().map(str::to_string);
        // An empty (0-byte) file is a normal upload: the canonical plan for it is
        // ONE chunk carrying the AEAD of zero bytes (`plan_chunks(0, _)` →
        // `chunk_count == 1`), which the chunk loop below sends as a 28-byte
        // nonce + tag. Requires a server whose `/uploads/init` accepts
        // `file_size_bytes: 0`.
        let sealed_office = super::finder_edit::is_sealed_office(&metadata);
        // A sealed Office save: the staged file is core's snapshot blob, `plaintext + SEAL_OVERHEAD` bytes.
        let plaintext_size = if sealed_office {
            std::fs::metadata(payload_path)?
                .len()
                .checked_sub(super::finder_edit::SEAL_OVERHEAD)
                .ok_or_else(|| anyhow::anyhow!("staged upload payload could not be read"))?
        } else {
            std::fs::metadata(payload_path)?.len()
        };

        let is_create = is_create_file_operation(&metadata);
        let payload_path_str = payload_path.to_string_lossy().into_owned();
        let payload_mtime_ns = payload_mtime_ns(payload_path);

        // A persisted session and the retry (chunk format v2). The server holds every chunk and the
        // bytes are the same: `complete` is sent (again) and nothing else, so an answer lost on the
        // way never uploads the file twice. Anything else is abandoned and restarted from chunk 0 in
        // a fresh session: a new writer has a new version id, and its frames never join an older
        // stream's, v1 (a session a build before v2 opened) or v2 (`upload_v2::resume_step`). The exception is a large
        // upload whose plan is on disk: core's writer goes on with the same version (`upload_goes_on`).
        // W292: one attempt may open two sessions if a direct session gives up: the first is abandoned
        // before the second opens, so a file never has two sessions at the same time.
        'session: loop {
        super::upload_goes_on::forget_ended(self.identity, &self.db);
        let mut session: Option<UploadResume> = None;
        let mut going_on: Option<super::upload_goes_on::GoesOn> = None;
        // A fresh replacement's record and sealed name, as the server holds them (set at its init, below).
        let mut served: Option<(crate::content_record::ContentRecord, Option<String>)> = None;
        if let Some(previous) = self.db.get_upload_resume(&op.op_id)? {
            // A new item in somebody else's folder is sent under the foreign-class id of its share material (a session
            // opened under another id, e.g. an owner-class one an older version proposed, is not continued).
            let other_new_item_id = previous.is_create
                && shared
                    .and_then(|item| item.new_item.as_ref().map(|new_item| new_item.id != previous.server_file_id))
                    .unwrap_or(false);
            // A new item whose row was moved out of its share before it was sent is sent as an owner item; a session
            // opened under the foreign-class id of its share material is not continued.
            let foreign_own_item = previous.is_create
                && shared.is_none()
                && previous.completed_version.is_none()
                && matches!(
                    beebeeb_core::item_id::item_class(&previous.server_file_id),
                    Ok(beebeeb_core::item_id::ItemClass::Foreign)
                );
            if previous.is_create && (!previous.self_minted || other_new_item_id || foreign_own_item) {
                // SF-0001 (L13): an older version let the server mint a create's id.
                // Such a session can never be ours again, whatever its payload: it
                // is abandoned and this attempt starts a fresh, self-minted upload.
                tracing::info!(
                    op_id = %op.op_id,
                    file_id = %previous.server_file_id,
                    "upload: persisted create session was not self-minted — abandoning it and starting a fresh upload"
                );
                self.abandon_upload_session(&previous).await?;
            } else {
                let same_payload = previous.payload_path == payload_path_str
                    && previous.payload_size == plaintext_size as i64
                    && previous.payload_mtime_ns == payload_mtime_ns
                    && previous.chunk_size_bytes > 0
                    && previous.chunk_count > 0
                    && previous.acked_chunks >= 0
                    && previous.acked_chunks <= previous.chunk_count
                    // An item from a share: only a session that sealed with the item's key is completed again.
                    && match shared {
                        Some(item) => self
                            .db
                            .upload_completion_name(&op.op_id)?
                            .is_some_and(|sealed| item.opens(&sealed)),
                        None => true,
                    };
                match upload_v2::resume_step(same_payload, previous.acked_chunks, previous.chunk_count) {
                    upload_v2::ResumeStep::CompleteOnly => {
                        tracing::info!(
                            op_id = %op.op_id,
                            file_id = %previous.server_file_id,
                            chunk_count = previous.chunk_count,
                            "upload: the server holds every chunk of the persisted session — completing it"
                        );
                        session = Some(previous);
                    }
                    upload_v2::ResumeStep::Restart => {
                        // A session keeps its way: the parts of a direct one that are still missing go straight to
                        // storage, unless this op gave that way up.
                        let is_given_up = previous.direct && direct_gave_up(&op.op_id);
                        if same_payload
                            && shared.is_none()
                            && !is_given_up
                            && let Some(plan) = self.goes_on(&previous, &metadata, payload_path).await?
                        {
                            tracing::info!(
                                op_id = %op.op_id,
                                file_id = %previous.server_file_id,
                                held = plan.held().len(),
                                "upload: the persisted session is continued from what the server holds"
                            );
                            going_on = Some(plan);
                            session = Some(previous);
                        } else {
                            tracing::info!(
                                op_id = %op.op_id,
                                file_id = %previous.server_file_id,
                                same_payload,
                                "upload: the persisted session is not continued — abandoning it; this attempt uploads from the first chunk in a new one"
                            );
                            self.abandon_own_session(&previous).await?;
                        }
                    }
                }
            }
        }

        // Only a session resumed from its persisted row can have been reaped by the server (each
        // chunk renews a session's lease, so one opened in this attempt cannot be).
        let resumed = session.is_some();
        let session = match session {
            Some(session) => session,
            None => {
                let init_kind = if is_create {
                    InitKind::Create
                } else if claim.and_then(|claim| claim.write.as_ref()).is_some() {
                    InitKind::FinderReplace
                } else {
                    InitKind::Replace
                };
                guard_init_base(op.base_version, init_kind)?;
                // SF-0001 (L13): this device chooses the item id. A new item in somebody else's folder proposes the
                // foreign-class id of its share material; otherwise a create proposes its own id when that id is
                // canonical and mints a fresh one for a local-only id. A replace keeps the row's id.
                let proposed_id = match shared.and_then(|item| item.new_item.as_ref()) {
                    Some(new_item) => new_item.id.clone(),
                    None if is_create
                        && matches!(
                            beebeeb_core::item_id::item_class(local_file_id.as_str()),
                            Ok(beebeeb_core::item_id::ItemClass::Foreign)
                        ) =>
                    {
                        beebeeb_core::item_id::NewItemId::owner(&beebeeb_core::kdf::MasterKey::from_bytes(
                            *self.api.master_key(),
                        ))?
                        .as_str()
                        .to_string()
                    }
                    None if is_create && !is_canonical_item_id(local_file_id.as_str()) => uuid::Uuid::new_v4().to_string(),
                    None => local_file_id.as_str().to_string(),
                };
                // The name init carries. A create's is the row's name until `complete` publishes the
                // one with the version commitment: sealed for the id this init proposes (the queued
                // name was sealed for the local id). A replacement's is not stored by the server,
                // which keeps the file's name until `complete`; it wants the file's CURRENT sealed
                // name as the version metadata instead, when that version is protected.
                let init_name = if let Some(item) = shared.filter(|item| item.new_item.is_some()) {
                    item.name.clone()
                } else if is_create
                    && (proposed_id != local_file_id.as_str()
                        || matches!(beebeeb_core::item_id::item_class(&proposed_id), Ok(beebeeb_core::item_id::ItemClass::Foreign)))
                {
                    self.new_item_init_name(
                        &proposed_id,
                        metadata_display_name(&metadata, op).as_deref().unwrap_or(&proposed_id),
                        content_type.as_deref(),
                    )?
                } else {
                    name_encrypted.to_string()
                };
                let mut init_request = upload_init_request_for_operation(
                    &proposed_id,
                    &init_name,
                    content_type.clone(),
                    op.parent_id.clone(),
                    plaintext_size,
                    op.base_version,
                );
                super::chunk_lanes::plan_for_lanes(&mut init_request);
                if !is_create {
                    // From the row as the server holds it now, as core's client does: the counter
                    // of the new version must follow the SERVED one (`row_material` remembers it),
                    // and the server compares this name with the row's at `complete`.
                    let read = match shared {
                        Some(item) => Ok((item.record, Some(item.name.clone()))),
                        None => self
                            .row_material(&self.api, &proposed_id, true)
                            .await
                            .map(|(_, current, current_name)| (current, current_name)),
                    };
                    match read {
                        Ok((current, current_name)) => {
                            init_request.version_metadata_encrypted =
                                current_name.clone().filter(|_| current.version.is_some());
                            served = Some((current, current_name));
                        }
                        // The item's key is not on this device yet (an item added by someone else,
                        // before the adoption the metadata step below performs): there is no record
                        // to read now. The session body reads it once the key is there.
                        Err(_) if owned_material(&self.db, self.api.master_key(), &proposed_id).is_err() => {}
                        Err(error) => return Err(error),
                    }
                }
                // W292: a file of 64 MiB and more asks for direct transfer (straight to storage) at its init, when
                // the server offers it, it is not of a share, and this op did not give it up earlier in this run.
                // The server's answer decides the session's way, stored with the session: it never changes its way.
                let direct = super::meta::upload_asks_direct(
                    plaintext_size,
                    shared.is_some(),
                    direct_gave_up(&op.op_id),
                ) && self.api.direct_upload_offer().await.is_some();
                let upload = self
                    .api
                    .init_upload_for(&init_request, upload_v2::sealed_for(shared), direct)
                    .await?;
                if upload.chunk_size_bytes <= 0 || upload.chunk_count <= 0 {
                    return Err(anyhow::anyhow!("upload init returned invalid chunk plan").into());
                }
                // Before anything is persisted or sealed: an init that answers with
                // another id is not this device's item. Exact equality — a re-spelled
                // echo (upper case, trimming) is a different id.
                if upload.file_id != proposed_id {
                    return Err(anyhow::anyhow!(
                        "server_changed_item_id: the upload init answered with an id this device did not choose"
                    )
                    .into());
                }
                // An item that gets another id here is owed to the members of its shared folders under that one.
                if is_create && shared.is_none() && proposed_id != local_file_id.as_str() {
                    let place = self.db.get_file(local_file_id.as_str())?.map(|row| row.path);
                    let members = self.for_members(op.parent_id.as_deref(), place.as_deref());
                    self.owe_member_keys(&members, &proposed_id, crate::owner_keys::publish::Added::Made);
                }
                let direct = direct && upload.is_direct();
                let session = UploadResume {
                    op_id: op.op_id.clone(),
                    payload_path: payload_path_str.clone(),
                    payload_size: plaintext_size as i64,
                    payload_mtime_ns,
                    upload_session_id: upload.upload_session_id,
                    server_file_id: upload.file_id,
                    object_version_id: upload.object_version_id,
                    chunk_size_bytes: upload.chunk_size_bytes,
                    chunk_count: upload.chunk_count,
                    acked_chunks: 0,
                    metadata_applied: false,
                    // The op kind, not whether init carried an id: every init now does.
                    is_create,
                    // Every session this code opens sends an id it chose itself.
                    self_minted: true,
                    direct,
                    completed_version: None,
                    completed_object_version_id: None,
                    completed_mime_type: None,
                };
                // Persist BEFORE the next await: a cut anywhere after init must
                // leave the session discoverable by the retry.
                match claim {
                    Some(claim) => {
                        if !self.db.put_upload_resume_claimed(&session, &claim.claim_id)? {
                            log_queue_state_moved(&op.op_id, "resume");
                            return Err(anyhow::Error::new(QueueStateMoved).into());
                        }
                    }
                    // Keep Mine runs inline, outside the queue: no claim guards it.
                    None => self.db.put_upload_resume(&session)?,
                }
                session
            }
        };
        // SF-0001 (L13): whatever the session's origin (resumed or fresh), it must
        // target the item this op writes before any byte or name goes to the server.
        ensure_session_item_id(&session, local_file_id)?;

        let body = self
            .upload_session_body(
                local_file_id,
                op,
                &metadata,
                name_encrypted,
                content_type.clone(),
                payload_path,
                &session,
                served,
                shared,
                going_on,
            )
            .await;
        // Backlog 1648: a resumed session the server no longer knows (404, 410) may be one whose
        // `complete` committed and whose answer never arrived (lost on the way, or the process died
        // before it was recorded). The server is asked whether it holds this session's version before
        // anything is abandoned: when it does, that answer is landed, once, and nothing is sent again.
        // A lookup that fails leaves the session as it is, for the next attempt to ask again.
        let body = match body {
            Ok(completed) => Ok(completed),
            Err(error) => {
                let error = land_error_to_anyhow(error);
                // W292: a direct session gave up part-way. The op notes that it goes over the API, the session is
                // abandoned (its plan on disk is forgotten with it), and the same attempt opens a new session from
                // the first part. It counts as no failed try. A replacement's session is ended at the server too: a
                // file has one upload in flight.
                if engine_cause::<DirectGaveUp>(&error).is_some() {
                    tracing::info!(
                        op_id = %op.op_id,
                        file_id = %session.server_file_id,
                        "upload: direct transfer gave up — abandoning the session and sending the file over the API"
                    );
                    note_direct_gave_up(&op.op_id);
                    self.abandon_own_session(&session).await?;
                    continue 'session;
                }
                // A new item in somebody else's folder whose session the server ended: the key write is refused without
                // an HTTP status. A version that did commit still lands.
                let key_refused = shared.is_some_and(|item| item.new_item.is_some())
                    && engine_cause::<upload_v2::ItemKeyNotHere>(&error).is_some();
                if resumed
                    && (matches!(error_http_status(&error), Some(404 | 410)) || key_refused)
                    && !upload_file_changed(&error)
                {
                    match self
                        .api
                        .committed_upload(&session.server_file_id, &session.object_version_id)
                        .await?
                    {
                        Some(answer) => {
                            tracing::info!(
                                op_id = %op.op_id,
                                file_id = %session.server_file_id,
                                "upload: the session is gone and the server holds its version — landing it, nothing is uploaded again"
                            );
                            Ok(answer)
                        }
                        None => Err(error),
                    }
                } else {
                    Err(error)
                }
            }
        };
        return match body {
            Ok(completed) => {
                // §8.6.1: the version this upload produced, from the server's reply. An
                // idempotent repeat answers `already_completed` with neither field; its version
                // is then base + 1 (1 for a create), its object id the session's. An upload
                // without a base (Windows and the watcher) keeps the stored version + 1.
                let produced_version = match completed["version_number"].as_i64() {
                    Some(version) => version,
                    None if is_create => 1,
                    None => match op.base_version {
                        Some(base) => base.saturating_add(1),
                        None => self
                            .db
                            .get_file_contract_state(local_file_id.as_str())?
                            .map_or(0, |contract| contract.current_version)
                            .saturating_add(1),
                    },
                };
                let produced_object = completed["current_object_version_id"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| session.object_version_id.clone());
                let mime_type = completed["mime_type"].as_str().map(str::to_string);
                if let Some(claim) = claim
                    && claim.write.is_some() // write-keyed
                    && !self.db.record_completion_claimed(
                        &op.op_id,
                        &claim.claim_id,
                        produced_version,
                        &produced_object,
                        mime_type.as_deref(),
                    )?
                {
                    log_queue_state_moved(&op.op_id, "completion");
                    return Err(anyhow::Error::new(QueueStateMoved).into());
                }
                self.publish_after_complete(op, &session, &completed, shared).await?;
                let size = completed["size_bytes"].as_u64().unwrap_or(plaintext_size);
                ensure_session_item_id(&session, local_file_id)?;
                self.land(LandRequest {
                    local_file_id,
                    op,
                    claim,
                    server_file_id: ServerFileId::new(&session.server_file_id),
                    produced: ProducedObject {
                        version_number: produced_version,
                        object_version_id: VersionId::new(&produced_object),
                    },
                    size_bytes: size,
                    content_type,
                    mime_type,
                    post_complete_errors,
                    sync_root,
                    shared,
                })
                .await
            }
            Err(error) => {
                // The session checks and `SessionAbandoned` speak `anyhow`, as the API client
                // does; `land_error_to_anyhow` hands them the error itself, so a marker it
                // carries stays findable (done above, where a committed upload is looked for).
                if engine_cause::<crate::staged_payload::StagedCopyDamaged>(&error).is_some() {
                    self.abandon_own_session(&session).await?;
                    return Err(self.after_damaged_copy(op, claim, sync_root));
                }
                if upload_file_changed(&error) {
                    // `complete` refused the completion name: the file was renamed since this
                    // session's init. The session just answered, so it is this device's and live:
                    // it is abandoned, and the next attempt opens a fresh one from the row as it is
                    // now (the init reads the served name). A counted failure, like any refusal.
                    tracing::warn!(
                        op_id = %op.op_id,
                        file_id = %session.server_file_id,
                        "upload: the file was renamed while it was uploading — abandoning the session; the next attempt starts from the renamed row"
                    );
                    self.abandon_own_session(&session).await?;
                    return Err(error.into());
                }
                // A new item in somebody else's folder whose session the server ended (the key write is refused without
                // an HTTP status): abandoned here, and a resumed session is not a counted failure.
                let key_refused = shared.is_some_and(|item| item.new_item.is_some())
                    && engine_cause::<upload_v2::ItemKeyNotHere>(&error).is_some();
                if key_refused {
                    self.abandon_upload_session(&session).await?;
                    if resumed {
                        return Err(anyhow::Error::new(SessionAbandoned(anyhow::anyhow!(
                            "the upload session of a new item in a shared folder ended"
                        )))
                        .into());
                    }
                    return Err(error.into());
                }
                // The limit of the number of files is only met at the first chunk, so nothing of this new item is there:
                // its upload is ended, and the next attempt opens one. Any other refusal of the account keeps the
                // session, so a large file goes on where it was.
                if session.is_create
                    && shared.is_none()
                    && super::retry_rule::refusal_code(&error)
                        == Some(crate::api_client::UploadRefusalCode::ObjectBudgetExceeded)
                {
                    self.abandon_upload_session(&session).await?;
                    return Err(error.into());
                }
                // The server ended a session it does not take for this item (`SharedWriteUnsupported`), too.
                if upload_session_is_gone(&error)
                    || engine_cause::<crate::api_client::SharedWriteUnsupported>(&error).is_some()
                {
                    let status = error_http_status(&error);
                    // The status and a category only: the error's text carries the request URL
                    // with the session id (spec §11).
                    tracing::warn!(
                        op_id = %op.op_id,
                        file_id = %session.server_file_id,
                        status,
                        resumed,
                        reason = error_category(error.as_ref()),
                        "upload: server no longer accepts the upload session — abandoning it; the next attempt starts a fresh upload"
                    );
                    self.abandon_upload_session(&session).await?;
                    // §8.4: a resumed session the server reaped (404, 410) is not a counted
                    // failure: the next attempt starts a fresh upload. A 400, 404 or 410 at a
                    // session opened in this attempt, and a 400 at a resumed one, is counted, so a
                    // server that refuses every new session still parks the write.
                    if resumed && matches!(status, Some(404 | 410)) {
                        return Err(anyhow::Error::new(SessionAbandoned(error)).into());
                    }
                }
                Err(error.into())
            }
        };
        }
    }

    /// The landing (spec §8.6.2): one transaction (`StateDb::apply_landing`), then the work
    /// that follows its commit. Keep Mine passes `claim: None`: the landing removes nothing
    /// it does not own, and the caller unlinks the released copy. The error type is the
    /// bridge's own; `land_error_to_anyhow` hands it back at the call sites.
    async fn land(&self, request: LandRequest<'_>) -> Result<OpDone, EngineError> {
        let LandRequest {
            local_file_id,
            op,
            claim,
            server_file_id,
            produced,
            size_bytes,
            content_type,
            mime_type,
            post_complete_errors,
            sync_root,
            shared,
        } = request;
        self.seam("landing:after_complete");
        // LD-0113: every cleanup below acts on this path (the release, the Windows finalization journal,
        // `finish_completed_upload`'s unlink). A backup claim never gets here (`upload_version` refuses it); if one
        // did, it would carry no path to remove.
        let payload_path = match claim.map(|claim| claim.origin) {
            Some(crate::state_db::OpOrigin::Backup) => None,
            _ => op.payload_path.clone(),
        };
        // macOS only: `release` says only what the caller unlinks after the commit (S6).
        // Elsewhere `finish_completed_upload` unlinks the copy, as before.
        let release = if cfg!(target_os = "macos") {
            payload_path.clone()
        } else {
            None
        };
        // Windows: a create's finalization journal row, read from local state only, and
        // written in the landing's own transaction (the journal then owns the retry).
        #[cfg(target_os = "windows")]
        let finalization = match payload_path.as_deref() {
            Some(path) => {
                let write_keyed = claim.and_then(|c| c.write.as_ref()).is_some();
                self.defer_local_upload_finalization(op, write_keyed, server_file_id, sync_root, Path::new(path))?
            }
            None => None,
        };
        #[cfg(not(target_os = "windows"))]
        let finalization: Option<crate::state_db::UploadFinalization> = None;
        // §5.6: a Finder write's thumbnails are uploaded after the landing commits, and the
        // commit takes the op off the queue. From just before it to the end of that upload the
        // server holds only the previous version's thumbnail, which the system would cache under
        // the token: `finder_thumbnail` refuses meanwhile. Keyed on a minted write (macOS).
        let marks_thumbnails = claim.and_then(|c| c.write.as_ref()).is_some() && payload_path.is_some();
        if marks_thumbnails {
            self.set_thumbnails_pending(server_file_id.as_str(), ThumbnailWait::Waiting);
        }
        // Task 1640: a sync-folder upload (no write id) records what it sent as the content this
        // device now agrees with the server on. A Finder write's copy is not read again.
        // A sealed Office save is not hashed from its staged blob (that is not the content that was sent).
        let op_metadata = op
            .metadata_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
        let sealed_office = op_metadata.as_ref().is_some_and(super::finder_edit::is_sealed_office);
        // A Finder write: the hash of its staged copy, taken when it was queued (dm-214), so the next modify of the
        // same bytes is recognised without reading the copy again.
        let staged_hash = op_metadata
            .as_ref()
            .and_then(|metadata| metadata[super::finder_edit::CONTENT_SHA256_KEY].as_str())
            .map(str::to_string);
        // Only the system's own hand-over carries that hash.
        let handed_over = staged_hash.is_some();
        let completed_payload_hash = match (claim.and_then(|c| c.write.as_ref()), payload_path.as_deref()) {
            (None, Some(_)) if sealed_office => None,
            // M13: the hash the copy was staged with, which the upload compared; read again only without one.
            (None, Some(path)) => match self
                .db
                .staged_payload_hash(path)
                .ok()
                .flatten()
                .map_or_else(|| sha256_file_hex(Path::new(path)), Ok)
            {
                Ok(hash) => Some(hash),
                Err(e) => {
                    tracing::warn!(
                        op_id = %op.op_id,
                        error = %e,
                        "landing: could not hash the copy that was sent; the file keeps its previous agreed content"
                    );
                    None
                }
            },
            // dm-214: a File Provider write whose bytes are the file's place (macOS): the hash of the copy it sent,
            // taken when it was queued, is the agreed content at the version it produces.
            (Some(_), Some(_)) if !sealed_office && landing_wrote_the_place(true, handed_over) => staged_hash,
            _ => None,
        };
        let master_key = self.api.master_key();
        // The item's key and CURRENT record (the completed upload's commitment included): a queued
        // successor's name is sealed again with them.
        let is_create = op_metadata.as_ref().is_some_and(is_create_file_operation);
        let landing_material = self.upload_material(shared, is_create, server_file_id.as_str())?;
        let landed = self.db.apply_landing(
            &crate::state_db::LandingInput {
                op_id: &op.op_id,
                claim_id: claim.map(|c| c.claim_id.as_str()),
                write_id: claim.and_then(|c| c.write.as_ref()).map(|w| w.write_id.as_str()),
                local_file_id: local_file_id.as_str(),
                server_file_id: server_file_id.as_str(),
                target_path: op.target_path.as_deref(),
                parent_id: op.parent_id.as_deref(),
                landed_base: op.base_version,
                produced_version: produced.version_number,
                produced_object_version_id: produced.object_version_id.as_str(),
                size_bytes: i64::try_from(size_bytes).unwrap_or(i64::MAX),
                content_type: content_type.as_deref(),
                mime_type: mime_type.as_deref(),
                // Always the op's payload path, whatever `release` is.
                completed_payload: payload_path.as_deref(),
                completed_payload_hash: completed_payload_hash.as_deref(),
                place_written: landing_wrote_the_place(claim.and_then(|c| c.write.as_ref()).is_some(), handed_over),
                finalization: finalization.as_ref(),
                now: now_secs(),
            },
            &|queued, server_id| {
                metadata_rekeyed_with_material(
                    master_key,
                    queued,
                    server_id,
                    (server_id == server_file_id.as_str()).then_some((&landing_material.0, landing_material.1)),
                )
                .map_err(land_error_to_anyhow)
            },
        );
        // Nothing landed: the op is still queued, and the refusal is the queue's again.
        let landed = match landed {
            Ok(Some(landed)) => landed,
            Ok(None) => {
                if marks_thumbnails {
                    self.set_thumbnails_pending(server_file_id.as_str(), ThumbnailWait::Settled);
                }
                log_queue_state_moved(&op.op_id, "landing");
                return Err(QueueStateMoved.into());
            }
            Err(e) => {
                if marks_thumbnails {
                    self.set_thumbnails_pending(server_file_id.as_str(), ThumbnailWait::Settled);
                }
                return Err(e.into());
            }
        };
        for (successor, reason) in &landed.parked_successors {
            log_parked(successor, Some(server_file_id.as_str()), *reason);
        }
        // A new item in somebody else's folder: after the row was re-keyed to the server id, it is written down as an
        // item of the share (a delete or rename right after it was sent is not sent undeclared).
        if shared.is_some_and(|item| item.new_item.is_some()) {
            self.mark_new_in_share(server_file_id.as_str(), op.parent_id.as_deref())?;
        }
        // Drive-complete win-04 (Windows): the copy in the sync folder is settled with this landing, not at a later
        // tick. A new version of a file this PC already had: when its place holds the bytes that landed (it held
        // the save, or the upload was sent from it) they are marked in sync, and a file a program replaced becomes
        // the row's placeholder again; when it does not (a save made in the app whose place could not be taken) the
        // place is brought to the version now. Off the async workers (it hashes the copy); never a backup's source.
        #[cfg(target_os = "windows")]
        if op.kind == OperationKind::UploadVersion
            && !matches!(claim.map(|claim| claim.origin), Some(crate::state_db::OpOrigin::Backup))
        {
            let write_keyed = claim.and_then(|c| c.write.as_ref()).is_some();
            let place_holds_it = landed.place_held_the_write || !write_keyed;
            // The time and size of a copy made from the file in the sync folder are the file's. Read here: the copy
            // goes below.
            let sent = payload_path
                .as_deref()
                .filter(|_| !write_keyed)
                .and_then(|copy| crate::windows_cf::poison::content_key(Path::new(copy)));
            let (db, root, file_id) = (
                self.db.clone(),
                sync_root.to_path_buf(),
                server_file_id.as_str().to_string(),
            );
            tokio::task::spawn_blocking(move || {
                crate::windows_cf::own_save::after_landing(&db, &root, &file_id, place_holds_it, sent)
            });
        }
        self.record_transfer_done(
            crate::transfer_progress::Direction::Up,
            server_file_id.as_str(),
            size_bytes,
        );
        if let Some(path) = payload_path.as_deref() {
            // Task 1700: post-complete thumbnail work never fails the upload, but its
            // failure is surfaced on the outcome so a red run names the real error.
            let (file_key, record) = self.upload_material(shared, is_create, server_file_id.as_str())?;
            match self
                .finish_completed_upload(
                    op,
                    server_file_id,
                    Path::new(path),
                    // No thumbnail is cut from a sealed blob, nor for an item from a share (its owner's to send).
                    if sealed_office || shared.is_some() { None } else { content_type },
                    (&file_key, record.format),
                    sync_root,
                )
                .await
            {
                Ok(()) => {
                    if marks_thumbnails {
                        self.set_thumbnails_pending(server_file_id.as_str(), ThumbnailWait::Settled);
                    }
                }
                // The refusal stays: the server still holds the previous version's thumbnail.
                Err(e) => {
                    // A category only: the error's text can carry the request URL (spec §11).
                    tracing::warn!(
                        file_id = %server_file_id,
                        reason = error_category(&e),
                        "upload-time thumbnail generation/upload skipped"
                    );
                    post_complete_errors.push(format!("{}: {e}", op.op_id));
                }
            }
        }
        Ok(if claim.is_some() {
            OpDone::Removed { release }
        } else {
            OpDone::Remove { release }
        })
    }

    /// The plan of `session`'s upload, when it can go on: the server still has the session (asking renews its hour), and
    /// the copy is the one the pieces were sealed from. A session without its completion name stopped right after its first
    /// piece was sealed: it starts over. So does one whose record says that nothing is acknowledged: the queue sets it
    /// back to 0 when the session was opened for a folder or a name the file does not have any more (`local_moves`,
    /// `conn`, `parent_trashed`). No
    /// answer from the server is an error: the next attempt asks again.
    async fn goes_on(
        &self,
        session: &UploadResume,
        metadata: &serde_json::Value,
        payload: &Path,
    ) -> Result<Option<super::upload_goes_on::GoesOn>, EngineError> {
        if session.acked_chunks == 0
            || super::finder_edit::is_sealed_office(metadata)
            || self.db.upload_completion_name(&session.op_id)?.is_none()
        {
            return Ok(None);
        }
        let Some(dir) = super::upload_goes_on::folder(self.identity, &session.op_id).filter(|dir| dir.is_dir()) else {
            return Ok(None);
        };
        if !self.api.upload_session_is_live(&session.upload_session_id).await? {
            return Ok(None);
        }
        let staged_hash = self.db.staged_payload_hash(&payload.to_string_lossy())?;
        let (session, payload) = (session.clone(), payload.to_path_buf());
        Ok(tokio::task::spawn_blocking(move || {
            super::upload_goes_on::restore(dir, &session, &payload, staged_hash.as_deref())
        })
        .await
        .ok()
        .flatten())
    }

    /// Everything between init and a successful `complete`: the post-init
    /// metadata PATCH and the chunk PUTs from the acknowledged watermark on.
    /// Every step's success is persisted before the next await so a cut
    /// resumes exactly where the server's acknowledgements stop. `going_on`: the plan of a session that is continued.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn upload_session_body(
        &self,
        local_file_id: LocalFileId<'_>,
        op: &PendingOperation,
        metadata: &serde_json::Value,
        name_encrypted: &str,
        content_type: Option<String>,
        payload_path: &Path,
        session: &UploadResume,
        served: Option<(crate::content_record::ContentRecord, Option<String>)>,
        shared: Option<&SharedMaterial>,
        mut going_on: Option<super::upload_goes_on::GoesOn>,
    ) -> Result<serde_json::Value, EngineError> {
        // SF-0001 (L13): never seal a name or send a chunk under an id this device
        // did not choose, even when the session was read back from disk.
        ensure_session_item_id(session, local_file_id)?;
        let started = std::time::Instant::now();
        // Everything below is sealed with this material, so every call says so.
        let whose = upload_v2::sealed_for(shared);
        let server_file_id = session.server_file_id.clone();
        if !session.metadata_applied {
            // The move this upload carries (never the name: `complete` publishes the name together
            // with the new version's commitment, and the server refuses a completion name for a file
            // renamed since init).
            // A19 (P2-7): an upload whose metadata step moves the item out of a
            // shared folder takes the same adoption guard as a queued move.
            // P2-3: only a recorded move with a recorded source is one. A
            // watcher/legacy save sends its parent without claiming a move, and
            // a follow-on save or a rehome carries the source it copied
            // (state_db::landing, state_db::conn).
            let sent = async {
                let parent_change = upload_parent_change(op, metadata);
                // An item of somebody else's share is never adopted.
                if shared.is_none()
                    && metadata["parent_changed"].as_bool() == Some(true)
                    && let Some(from_parent) = metadata["vacated_parent_id"].as_str()
                {
                    // P1-2: the row is already at the destination here, so the DB
                    // parent is never the source; only the op's recorded vacated
                    // parent can name it (moves.rs).
                    self.adopt_foreign_subtree(&server_file_id, Some(from_parent), op.parent_id.as_deref())
                        .await?;
                }
                if parent_change != crate::api_client::ParentChange::Unchanged {
                    self.api
                        .update_metadata_for(&server_file_id, None, parent_change, whose)
                        .await?;
                }
                anyhow::Ok(())
            }
            .await;
            #[cfg(target_os = "macos")]
            let sent = self.without_a_refused_move(op, metadata, sent)?;
            sent?;
            self.db.set_upload_resume_metadata_applied(&op.op_id)?;
        }

        let (file_key, local_record) = self.upload_material(shared, session.is_create, &server_file_id)?;
        // A replacement writes under the pin and above the counter of the record the server holds
        // (read at this session's init); a create has only the local one.
        let (record, served_name) = match served {
            Some((record, name)) => (record, Some(name)),
            None => (local_record, None),
        };
        // The name is sealed under the item's own key; the writer takes the other copy.
        let name_key = beebeeb_core::kdf::FileKey::from_bytes(*file_key.as_bytes());

        let chunk_size = session.chunk_size_bytes as usize;
        let chunk_count = session.chunk_count as u64;
        if chunk_size == 0 || chunk_count == 0 {
            return Err(anyhow::anyhow!("upload init returned invalid chunk plan").into());
        }
        let payload_total = u64::try_from(session.payload_size).unwrap_or(0);
        // LD-0105 U1: named by the file's vault path (else the op's), never failing the upload.
        let path = self
            .db
            .get_file(local_file_id.as_str())
            .ok()
            .flatten()
            .map(|entry| entry.path)
            .or_else(|| op.target_path.clone())
            .unwrap_or_default();
        // Task 1683 slice 2: per-file bytes for the popover. Keyed by the LOCAL file
        // id (the `files` row the activity list reads).
        let progress = self.transfers.begin_named(
            local_file_id.as_str(),
            &path,
            crate::transfer_progress::Direction::Up,
            payload_total,
        );

        // The server holds every chunk (`upload_v2::resume_step`): `complete` again, with the name
        // this session stored before its first chunk. A session with no stored name was opened by a
        // build that wrote v1: its frames are v1 and its name is the row's, so it completes bare.
        let acked = session.acked_chunks.max(0) as u64;
        let completion_name = if acked == chunk_count {
            progress.update(payload_total);
            self.stored_completion_name(op, metadata, session, &name_key, shared).await?
        } else {
            // A v2 writer never continues a stream it did not start: this session is a fresh one, or core's plan of it
            // is here and the writer goes on with the same version. That holds for both ways a session is sent.
            let resuming = going_on.is_some();
            if acked != 0 && !resuming {
                return Err(anyhow::anyhow!("an upload never continues a persisted session").into());
            }
            // A sealed Office save is opened here, as it is read: the plaintext lives in memory only, never on disk.
            // M13: the copy's bytes are compared with the hash they were staged with, as they are read, so a large copy
            // is not read twice and what is compared is what is sent. The last chunk is held back until they agree:
            // the server never holds all of a damaged copy, nor does a session that is only completed after a restart.
            let staged_hash = self.db.staged_payload_hash(&payload_path.to_string_lossy())?;
            let mut check = None;
            let sealed_office = super::finder_edit::is_sealed_office(metadata);
            let mut writer = if let Some(plan) = &going_on {
                // The whole copy was compared when the plan was read (`upload_goes_on::restore`).
                plan.writer(file_key)?
            } else {
                let source: Box<dyn std::io::Read + Send> = if sealed_office {
                    let plain = self.open_sealed_office(op, payload_path, staged_hash.as_deref())?;
                    if plain.len() as u64 != session.payload_size as u64 {
                        return Err(anyhow::anyhow!("staged upload payload could not be read").into());
                    }
                    Box::new(std::io::Cursor::new(plain))
                } else {
                    let file = std::fs::File::open(payload_path)?;
                    check = staged_hash.clone().map(crate::staged_payload::CopyCheck::new);
                    match &check {
                        Some(check) => Box::new(check.read(file)),
                        None => Box::new(file),
                    }
                };
                beebeeb_core::chunk_stream::ChunkEncryptor::from_reader_with_file_key(
                    file_key,
                    &server_file_id,
                    session.payload_size as u64,
                    chunk_size as u64,
                    source,
                )?
                .with_recorded_pin(record.format)?
            };
            if !resuming
                && !sealed_office
                && shared.is_none()
                && writer.format() == beebeeb_core::chunk_stream::ChunkFormat::V2
            {
                going_on = super::upload_goes_on::folder(self.identity, &op.op_id).and_then(|dir| {
                    super::upload_goes_on::start(dir, session, payload_path, staged_hash.as_deref())
                });
            }
            let held = going_on.as_ref().map(|plan| plan.held()).unwrap_or_default();
            if resuming {
                // After a power cut the row can be behind the plan, and `complete` is never sent while the row says
                // that pieces are missing.
                let unbroken = (0..chunk_count).take_while(|index| held.contains(index)).count();
                self.db.set_upload_resume_acked(&op.op_id, unbroken as i64)?;
            }
            let previous_counter = upload_v2::previous_counter(
                record.version.map(|version| version.counter),
                self.db.highest_file_version(&server_file_id)?,
            );
            // Locked only inside the two closures below, never over an await.
            let plan = std::sync::Mutex::new(going_on);
            let held_bytes =
                crate::transfer_progress::uploaded_bytes(held.len() as u64, chunk_size as u64, payload_total);
            progress.update(held_bytes);
            let on_the_way =
                crate::transfer_progress::OnTheWay::new(self.transfers.clone(), local_file_id.as_str(), payload_total);
            on_the_way.landed(held_bytes);
            let way = &on_the_way;
            // Rate-limit ceiling: read once per file, not per chunk (config is on
            // disk but the file is fast to parse; at most one read per upload op).
            let upload_kbps_limit = crate::config::DesktopConfig::load_for(self.identity)
                .map(|c| c.upload_kbps_limit)
                .unwrap_or(0);

            // Audit S12: an edit that did not rename the file publishes the name the server has now, not the one of
            // queue time. Read at this session's init (not again when no name was readable then), else here; a rename
            // after init makes `complete` refuse, and the next attempt reads it again.
            // One that goes on has its name already.
            let current_name = if resuming || session.is_create || metadata["name_changed"].as_bool() != Some(false) {
                None
            } else if let Some(read_at_init) = served_name {
                read_at_init
            } else {
                self.row_material(&self.api, &server_file_id, true).await?.2
            };
            let name_to_publish = current_name.as_deref().unwrap_or(name_encrypted);

            let mut completion_name = if resuming {
                let stored = self.stored_completion_name(op, metadata, session, &name_key, shared).await?;
                if stored.is_none() {
                    return Err(anyhow::anyhow!("an upload never continues a persisted session").into());
                }
                stored
            } else {
                None
            };
            let upload_session_id = session.upload_session_id.as_str();
            let op_id = op.op_id.as_str();
            // How often a direct part ran out of time, by its number. Its lane sends it again beside fewer others; a
            // part that used as many links as one part gets sends the file over the API.
            let late_parts = std::sync::Mutex::new(std::collections::BTreeMap::<u64, u32>::new());
            let late_parts = &late_parts;
            // Up to four chunks in flight (`chunk_lanes`); each acknowledgement is persisted, in order, before
            // the next chunk is sealed.
            super::chunk_lanes::send_rest_in_lanes(
                chunk_count,
                super::chunk_lanes::lanes_for(upload_kbps_limit),
                held,
                |chunk_index| {
                    let mut plan = plan.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    let frame = match plan.as_mut() {
                        Some(plan) => plan.frame(chunk_index, &mut writer, previous_counter)?,
                        None => {
                            writer
                                .next_chunk()?
                                .ok_or_else(|| anyhow::anyhow!("staged upload ended early"))?
                                .data
                        }
                    };
                    if chunk_index + 1 == chunk_count
                        && let Some(check) = &check
                    {
                        check.verify().map_err(anyhow::Error::new)?;
                    }
                    if chunk_index == 0 && !resuming {
                        // Frame 0 is sealed, so the version id exists: seal the name `complete` will
                        // publish and store it BEFORE the first chunk is sent. From here on a retry
                        // that finds every chunk acknowledged can complete without the writer.
                        let (name, mime) = upload_v2::completion_plain_name(
                            &name_key,
                            name_to_publish,
                            metadata_display_name(metadata, op),
                            content_type.as_deref(),
                        )?;
                        // A sealed copy is no photo, and its plaintext is not on the disk.
                        let taken_ms = if sealed_office {
                            None
                        } else {
                            upload_v2::taken_ms_of(payload_path, &name, mime.as_deref())
                        };
                        let sealed = upload_v2::seal_completion_name(
                            &self.db,
                            &server_file_id,
                            &writer,
                            &name_key,
                            record,
                            session.is_create,
                            &name,
                            mime.as_deref(),
                            taken_ms,
                        )?;
                        self.db.set_upload_completion_name(op_id, &sealed)?;
                        completion_name = Some(sealed);
                    }
                    Ok(frame)
                },
                |chunk_index, frame| async move {
                    // One count for every upload together; the chunks before this one are acknowledged and on disk.
                    super::chunk_lanes::pace_upload(frame.len(), upload_kbps_limit).await;
                    if session.direct {
                        match self
                            .api
                            .upload_part_direct(
                                upload_session_id,
                                chunk_index as u32,
                                frame,
                                whose,
                                Some(way.clone()),
                            )
                            .await
                        {
                            Ok(_) => Ok(Duration::ZERO),
                            Err(crate::api_client::DirectUploadFailed::GaveUp) => {
                                Err(anyhow::Error::new(DirectGaveUp))
                            }
                            Err(crate::api_client::DirectUploadFailed::Failed(error)) => {
                                let is_spent = crate::api_client::line_stalled(&error) && {
                                    let mut late =
                                        late_parts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                                    let times = late.entry(chunk_index).or_default();
                                    *times += 1;
                                    *times >= beebeeb_core::direct_transfer::MAX_GRANTS_PER_CHUNK
                                };
                                if is_spent {
                                    self.api.note_direct_upload_gave_up();
                                    return Err(anyhow::Error::new(DirectGaveUp));
                                }
                                Err(error)
                            }
                        }
                    } else {
                        self.api
                            .upload_session_chunk_told(
                                upload_session_id,
                                chunk_index as u32,
                                frame,
                                whose,
                                Some(way.clone()),
                            )
                            .await?;
                        Ok(Duration::ZERO)
                    }
                },
                |acked| {
                    self.db.set_upload_resume_acked(op_id, acked.committed as i64)?;
                    if let Some(plan) = plan
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .as_mut()
                    {
                        plan.landed(acked.index);
                    }
                    let bytes =
                        crate::transfer_progress::uploaded_bytes(acked.done, chunk_size as u64, payload_total);
                    on_the_way.landed(bytes);
                    progress.update(bytes);
                    // P1 — wire-byte counter: count plaintext bytes (the user-data rate).
                    self.wire
                        .upload_bytes
                        .fetch_add(acked.frame_len.saturating_sub(28) as u64, Ordering::Relaxed);
                    Ok(())
                },
            )
            .await?;
            writer.finish()?;
            completion_name
        };

        // A new item in somebody else's folder: its key goes into the share right before `complete` (the row exists
        // since init; the write is idempotent, so a repeated attempt writes it again). No operation is done without it.
        if let Some((item, new_item)) = shared.and_then(|item| {
            item.new_item
                .as_ref()
                .map(|new_item| (item, new_item))
        }) {
            self.write_item_key_in_share(&new_item.share_id, &new_item.id, new_item.kind, &item.key).await?;
        }
        let completed = self
            .api
            .complete_upload_session_for(&session.upload_session_id, completion_name.as_deref(), whose)
            .await
            .map_err(EngineError::from)?;
        if session.direct {
            // W292: one line per direct file at its end, none per part.
            tracing::info!(
                op_id = %op.op_id,
                parts = chunk_count,
                megabytes = payload_total as f64 / (1024.0 * 1024.0),
                seconds = started.elapsed().as_secs_f64(),
                "upload: direct file finished"
            );
        }
        if let Some(dir) = super::upload_goes_on::folder(self.identity, &op.op_id) {
            super::upload_goes_on::forget(&dir);
        }
        progress.finish();
        Ok(completed)
    }

    /// The step between `complete` and the landing: the server must hold this upload's commitment in
    /// the file's name (`publish_completion_name`), or the new version's content opens nowhere. Run
    /// only AFTER a File Provider write's completion is recorded, and never through the handling of
    /// a dead session: `complete` has answered, so nothing here may abandon or restart the upload.
    /// A failure fails the attempt; the retry comes back here (by `complete` again, or from the
    /// recorded completion) until the name is held. A session with no stored completion name (one a
    /// build before chunk format v2 opened) has nothing to publish.
    async fn publish_after_complete(
        &self,
        op: &PendingOperation,
        session: &UploadResume,
        answer: &serde_json::Value,
        shared: Option<&SharedMaterial>,
    ) -> Result<(), EngineError> {
        let Some(sent) = self.db.upload_completion_name(&op.op_id)? else {
            return Ok(());
        };
        // The durable marker: this device already saw the server hold exactly this name.
        if self.db.published_name(&session.server_file_id)?.as_deref() == Some(sent.as_str()) {
            return Ok(());
        }
        // A name that is not under the item's key is never written over the one the server holds.
        if shared.is_some_and(|item| !item.opens(&sent)) {
            return Ok(());
        }
        let (name_key, _) = self.upload_material(shared, session.is_create, &session.server_file_id)?;
        self.publish_completion_name(
            &self.api,
            &session.server_file_id,
            (&name_key, upload_v2::sealed_for(shared)),
            &sent,
            &session.object_version_id,
            answer,
        )
        .await
    }

    /// Post-`complete` best-effort work: thumbnails, staged-payload cleanup and
    /// (Windows) placeholder conversion. Never fails the upload — but the
    /// thumbnail outcome is RETURNED (task 1700) instead of being swallowed
    /// into a `tracing::warn!` that no test subscriber captures, so callers
    /// can surface it for diagnostics. Cleanup and Windows finalization stay
    /// warn-only inside.
    async fn finish_completed_upload(
        &self,
        #[cfg_attr(not(target_os = "windows"), allow(unused_variables))] op: &PendingOperation,
        server_file_id: ServerFileId<'_>,
        payload_path: &Path,
        thumbnail_content_type: Option<String>,
        (file_key, pin): (
            &beebeeb_core::kdf::FileKey,
            beebeeb_core::chunk_stream::ExpectedChunkFormat,
        ),
        #[cfg_attr(not(target_os = "windows"), allow(unused_variables))] sync_root: &Path,
    ) -> Result<(), EngineError> {
        let thumbnails = self
            .upload_thumbnails_for_plaintext_media(
                server_file_id,
                payload_path,
                thumbnail_content_type.as_deref(),
                file_key,
                pin,
            )
            .await;

        #[cfg(target_os = "windows")]
        {
            crate::windows_cf::upload_finalization::retry(&self.db, sync_root);
            // A failed stamp or unlink retains its durable completed proof.
            match self.db.upload_finalizations() {
                Ok(rows) if rows.iter().any(|row| row.op_id == op.op_id) => return thumbnails,
                Err(e) => {
                    tracing::warn!(error = %e, "cannot inspect finalization journal");
                    return thumbnails;
                }
                _ => {}
            }
        }
        // On macOS the caller releases the payload once the op's removal has
        // committed (spec §8.7 S6).
        #[cfg(not(target_os = "macos"))]
        crate::staged_payload::remove_or_log(&self.db, payload_path);
        thumbnails
    }

    /// The request row's display name as core resolves it: the name key is the
    /// derived convention first, else `C` (§15). P3-6: a name that is not a
    /// safe single path component never names the copy. Falls back to the
    /// stored record's name when the canonical row cannot be read.
    async fn request_row_display_name(&self, request_id: &str) -> String {
        // The common path: the stored record's name opens under the derived
        // convention, so no network call is made.
        if let Ok(crate::owner_keys::StoredName::Name(name)) =
            crate::owner_keys::stored_name(&self.db, request_id, self.api.master_key())
            && crate::owner_keys::safe_display_name(&name)
        {
            return name;
        }
        if let Ok(row) = self.api.get_file(request_id).await
            && let Ok(keys) = self.request_row_keys(&row).await
            && crate::owner_keys::safe_display_name(&keys.name.name)
        {
            return keys.name.name;
        }
        "edited file".to_string()
    }

    /// L13/P1-1: a content edit of a 2236 request row is saved as a NEW owner
    /// item under a fresh id (its derived key), never written over the row,
    /// whose bytes are sealed under the anonymous uploader's `C`. The edited
    /// bytes are copied to a sibling path and queued as a normal create, which
    /// mints and seals under its own id. The request row is left untouched.
    async fn replan_request_edit_as_new_item(
        &self,
        request_id: &str,
        op: &PendingOperation,
        sync_root: &Path,
    ) -> Result<OpDone, EngineError> {
        let entry = self
            .db
            .get_file(request_id)?
            .ok_or_else(|| anyhow::anyhow!("request row missing from state"))?;
        // P3-8: the copy's name must come from core's resolved request-row keys:
        // `stored_name` runs the derived convention only and returns None for a
        // name sealed under `C`, which would name every un-renamed row
        // "edited file".
        let current = self.request_row_display_name(request_id).await;
        let leaf = edited_sibling_name(&current, 1);
        let mut rel = sibling_path(&entry.path, &leaf);
        let source = match op.payload_path.as_deref().map(Path::new).filter(|path| path.is_file()) {
            Some(staged) => staged.to_path_buf(),
            None => {
                // Task 2407 (core 2404): the row's own file only, never a different one its name reaches (a Windows
                // 8.3 short name), whose bytes would be copied and uploaded.
                let source = try_entry_place(&self.db, sync_root, request_id, &entry.path)?;
                crate::name_alias::refuse_conflict_below(sync_root, &source)?;
                self.refuse_another_items(&source, request_id)?;
                source
            }
        };
        // M13: a damaged staged copy never becomes a file of its own.
        if let Some(staged) = self.db.staged_payload_hash(&source.to_string_lossy())?
            && sha256_file_hex(&source)? != staged
        {
            return Err(anyhow::Error::new(ParkNow(ParkReason::PayloadDamaged)).into());
        }
        let mut wanted: Option<String> = None;
        // P3-8 (data loss): a free DB row is not enough. A file on disk that the
        // scan has not seen yet must never be overwritten by the copy.
        for n in 2.. {
            let candidate = local_file_path_under_sync_root(sync_root, &self.db.disk_path_at(&rel)?)?;
            // P3-7: `exists()` follows a symlink, so a dangling link at the
            // candidate looked free and the copy was written through it. Only a
            // path with no name at all on disk is free; anything present —
            // including a link — is skipped, and an unreadable parent fails
            // closed rather than being called free.
            let free =
                std::fs::symlink_metadata(&candidate).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
            if self.db.get_file_by_path(&rel).ok().flatten().is_none() && free {
                break;
            }
            // The request row keeps the version it has, so its edit is found again at a later start: one that has its copy
            // already gets no second one.
            if std::fs::symlink_metadata(&candidate).is_ok_and(|meta| meta.is_file()) {
                if wanted.is_none() {
                    wanted = Some(sha256_file_hex(&source)?);
                }
                if wanted.as_deref().is_some_and(|wanted| self.is_a_copy_of(&rel, &candidate, wanted)) {
                    tracing::info!(op_id = %op.op_id, "an edit of a request file has its copy already; no other is made");
                    return Ok(OpDone::Remove { release: None });
                }
            }
            rel = sibling_path(&entry.path, &edited_sibling_name(&current, n));
        }
        let dest = local_file_path_under_sync_root(sync_root, &self.db.disk_path_at(&rel)?)?;
        // Task 2407 (core 2404): the copy goes beside the request row, never into a different folder that a folder's
        // name reaches (a Windows 8.3 short name). It is written to an exclusive temp sibling, then published without
        // replacing anything that appeared at its name meanwhile (core's `TempSibling`).
        crate::name_alias::refuse_conflict_below(sync_root, &dest)?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Zero-knowledge: core's errors here name the file; a conflict travels as `NameConflict`, the rest by kind.
        let nameless = |error: std::io::Error| match error.kind() {
            std::io::ErrorKind::AlreadyExists => {
                std::io::Error::new(std::io::ErrorKind::AlreadyExists, crate::name_alias::NameConflict)
            }
            kind => std::io::Error::from(kind),
        };
        let (temp, mut copy) = beebeeb_core::path_safety::TempSibling::create(&dest).map_err(nameless)?;
        std::io::copy(&mut std::fs::File::open(&source)?, &mut copy)?;
        drop(copy);
        temp.publish().map_err(nameless)?;
        let content_type = op
            .metadata_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .and_then(|metadata| metadata["content_type"].as_str().map(str::to_string));
        let copy = self.queue_finder_create(FinderWriteTarget {
            file_id: None,
            parent_id: entry.parent_id.clone(),
            filename: rel.rsplit('/').next().unwrap_or(&leaf).to_string(),
            rel_path: Some(rel),
            kind: crate::engine_bridge::FinderWriteItemKind::File,
            contents_path: Some(dest.to_string_lossy().into_owned()),
            content_type,
            base_version_identifier: None,
        })?;
        self.owe_no_member_key(&copy);
        // The edited bytes now belong to the queued create; the original op is
        // done and the request row keeps its server row and version.
        Ok(OpDone::Remove { release: None })
    }

    /// Whether the file at `place`, the item at `rel`, has the content `wanted`. One that is only online is not fetched for
    /// it: what was last here of it says so.
    pub(super) fn is_a_copy_of(&self, rel: &str, place: &Path, wanted: &str) -> bool {
        #[cfg(target_os = "windows")]
        if !crate::windows_cf::placeholders::fully_on_disk(place) {
            let known = self.db.get_file_by_path(rel).ok().flatten().and_then(|row| {
                let agreed = self.db.get_file_contract_state(&row.file_id).ok().flatten().and_then(|item| item.local_hash);
                agreed.or_else(|| self.db.fetched_content(&row.file_id).ok().flatten().and_then(|(_, hash)| hash))
            });
            return known.as_deref() == Some(wanted);
        }
        #[cfg(not(target_os = "windows"))]
        let _ = rel;
        sha256_file_hex(place).is_ok_and(|hash| hash == wanted)
    }

    /// Give up on a persisted upload session (payload changed, session gone,
    /// not self-minted, or the op exhausted its retries). For a CREATE the
    /// server row holds no completed content and is only a broken
    /// `is_uploading` duplicate, so its upload is abandoned — never trashed:
    /// it is this client's own row, not something the user deleted
    /// (best-effort: the server's stale-upload sweep still reaps it after 7
    /// days if this fails). A REPLACE targets the user's existing file and its
    /// session is only dropped locally. The resume row is dropped so the next
    /// attempt starts a fresh session, except when the server gave no answer to
    /// the abandon of a create: then the row stays, and the next attempt ends or
    /// continues that upload.
    /// Abandon a session this attempt will not continue, so the fresh init is not refused as "in
    /// progress" for the rest of the old session's lease (an hour by default). The server's abandon
    /// is keyed by FILE, not by session: for a replacement it would discard whatever upload of the
    /// file is in flight, which may be another device's once this session was reaped. So a
    /// replacement's is sent only when the server just answered that THIS session is live (a file
    /// has one upload in flight). A create's row is this device's own. A session for somebody else's item ends with
    /// that question itself (`upload_session_is_live`).
    pub(super) async fn abandon_own_session(&self, session: &UploadResume) -> Result<(), EngineError> {
        // A liveness question that got no answer fails the attempt and keeps the row for the next.
        if !session.is_create && self.api.upload_session_is_live(&session.upload_session_id).await? {
            match self.api.abandon_upload(&session.server_file_id).await {
                Ok(()) => tracing::info!(
                    op_id = %session.op_id,
                    file_id = %session.server_file_id,
                    "upload: abandoned this device's live replacement session"
                ),
                Err(e) => tracing::warn!(
                    op_id = %session.op_id,
                    file_id = %session.server_file_id,
                    reason = error_category(e.as_ref()),
                    "upload: could not abandon the live replacement session; the new init waits for its lease"
                ),
            }
        }
        self.abandon_upload_session(session).await
    }

    async fn abandon_upload_session(&self, session: &UploadResume) -> Result<(), EngineError> {
        if session.is_create {
            if matches!(beebeeb_core::item_id::item_class(&session.server_file_id), Ok(beebeeb_core::item_id::ItemClass::Foreign)) {
                // Only the owner may abandon a create in somebody else's folder: the heartbeat without the capability
                // is how this member gives it up. Its answer decides nothing here.
                let _ = self.api.upload_session_is_live(&session.upload_session_id).await;
            } else {
                match self.api.abandon_upload(&session.server_file_id).await {
                    Ok(()) => tracing::info!(
                        op_id = %session.op_id,
                        file_id = %session.server_file_id,
                        "upload: abandoned the in-progress server row of an abandoned create"
                    ),
                    Err(e) if error_http_status(&e).is_none() => {
                        tracing::warn!(
                            op_id = %session.op_id,
                            file_id = %session.server_file_id,
                            error = %e,
                            "upload: could not abandon the in-progress server row; it is ended at the next try"
                        );
                        return Err(e.into());
                    }
                    Err(e) => tracing::warn!(
                        op_id = %session.op_id,
                        file_id = %session.server_file_id,
                        error = %e,
                        "upload: could not abandon the in-progress server row; the server's stale-upload sweep reaps it"
                    ),
                }
            }
        }
        if let Some(dir) = super::upload_goes_on::folder(self.identity, &session.op_id) {
            super::upload_goes_on::forget(&dir);
        }
        self.db.clear_upload_resume(&session.op_id)?;
        Ok(())
    }

    /// Called when an upload op has exhausted its retries: nothing will ever
    /// resume its session, so abandon it now instead of leaving the orphan
    /// visible for the server's 7-day stale-upload window.
    pub(super) async fn abandon_upload_after_give_up(&self, op: &PendingOperation) {
        if !matches!(op.kind, OperationKind::UploadVersion | OperationKind::UploadFile) {
            return;
        }
        // LD-0113: a backup op's session lives in its own table.
        match self.db.backup_upload_resume(&op.op_id) {
            Ok(Some(session)) => {
                if let Err(e) = self.abandon_backup_session(&session).await {
                    tracing::warn!(op_id = %op.op_id, error = %e, "backup: failed to abandon given-up session");
                }
                return;
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(op_id = %op.op_id, error = %e, "backup: failed to read resume state"),
        }
        match self.db.get_upload_resume(&op.op_id) {
            Ok(Some(session)) => {
                if let Err(e) = self.abandon_upload_session(&session).await {
                    tracing::warn!(op_id = %op.op_id, error = %e, "upload: failed to abandon given-up session");
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(op_id = %op.op_id, error = %e, "upload: failed to read resume state"),
        }
    }

    /// A sealed Office save's staged blob, opened under the account key and bound to the op's file id. A blob that
    /// does not open (damaged, another account's) is a retry with a fixed text: nothing is dropped from the queue.
    pub(super) fn open_sealed_office(
        &self,
        op: &PendingOperation,
        payload_path: &Path,
        staged_hash: Option<&str>,
    ) -> Result<zeroize::Zeroizing<Vec<u8>>, EngineError> {
        let unreadable = || anyhow::anyhow!("staged upload payload could not be read");
        let file_id = op.file_id.as_deref().ok_or_else(unreadable)?;
        let sealed = std::fs::read(payload_path).map_err(|_| unreadable())?;
        // M13: the blob as it lies there, before a byte of it is sent.
        if staged_hash.is_some_and(|staged| sha256_hex(&sealed) != staged) {
            return Err(anyhow::Error::new(crate::staged_payload::StagedCopyDamaged).into());
        }
        let (_, plain) = beebeeb_core::local_seal::open_recovery_snapshot(
            &beebeeb_core::kdf::MasterKey::from_bytes(*self.api.master_key()),
            file_id,
            &sealed,
        )
        .map_err(|_| unreadable())?;
        Ok(plain)
    }

    pub(super) async fn upload_thumbnails_for_plaintext_media(
        &self,
        server_file_id: ServerFileId<'_>,
        payload_path: &Path,
        mime_type: Option<&str>,
        file_key: &beebeeb_core::kdf::FileKey,
        pin: beebeeb_core::chunk_stream::ExpectedChunkFormat,
    ) -> Result<(), EngineError> {
        let uploads = prepare_thumbnail_uploads_with_pin(payload_path, mime_type, file_key, pin)?;
        send_thumbnails(&self.api, server_file_id.as_str(), &uploads).await
    }

    /// The journal row that defers a create's native stamping past the landing, or `None`
    /// when there is nothing on disk to stamp. The landing writes it in its own transaction,
    /// before any cancellable post-completion work, so the op is never gone without it.
    #[cfg(target_os = "windows")]
    fn defer_local_upload_finalization(
        &self,
        op: &PendingOperation,
        write_keyed: bool,
        server_file_id: ServerFileId<'_>,
        sync_root: &Path,
        payload_path: &Path,
    ) -> Result<Option<crate::state_db::UploadFinalization>, EngineError> {
        let is_create = op
            .metadata_json
            .as_deref()
            .and_then(|m| serde_json::from_str::<serde_json::Value>(m).ok())
            .is_some_and(|m| m["operation"].as_str() == Some("create_file"));
        if !is_create {
            return Ok(None);
        }
        let Some(queued_path) = op.target_path.as_deref() else {
            return Ok(None);
        };
        // Task 2204 S0.2 (review-128 F4): renamed since it was queued, or its folder was, the file is where its row
        // says (or still waits to be moved there); the landing writes the journal there too.
        let place_now = match op.file_id.as_deref().filter(|_| !write_keyed) {
            Some(id) => match self.db.get_file(id)?.filter(|row| !row.path.is_empty()) {
                Some(row) => Some(self.db.disk_path_of(id, &row.path)?),
                None => None,
            },
            None => None,
        };
        let target_path = place_now.as_deref().unwrap_or(queued_path);
        // Task 2413: the server has the file already, so a path with no place here is no error (it would send it again).
        if !local_file_path_under_sync_root(sync_root, target_path).is_ok_and(|on_disk| on_disk.is_file()) {
            return Ok(None);
        }
        Ok(Some(crate::state_db::UploadFinalization {
            op_id: op.op_id.clone(),
            local_file_id: op.file_id.as_deref().unwrap_or(server_file_id.as_str()).to_string(),
            server_file_id: server_file_id.as_str().to_string(),
            target_path: target_path.to_string(),
            payload_path: payload_path.to_string_lossy().into_owned(),
            stamped: false,
            review: None,
        }))
    }
}

/// The thumbnails of one file, side by side: each is one small request, and the file's lane waits for the last of them.
/// One that could not be taken at that moment goes out once more ([`send_picture`]).
/// One that is refused leaves the others alone; the error names each that failed.
pub(super) async fn send_thumbnails(
    api: &ApiClient,
    server_file_id: &str,
    uploads: &[PreparedThumbnailUpload],
) -> Result<(), EngineError> {
    let answers = futures_util::future::join_all(uploads.iter().map(|upload| async move {
        send_picture(api, server_file_id, upload.variant.label(), &upload.encrypted, || true)
            .await
            .map_err(|e| format!("upload {} thumbnail: {e}", upload.variant.label()))
    }))
    .await;
    let failed: Vec<String> = answers.into_iter().filter_map(Result::err).collect();
    if failed.is_empty() {
        return Ok(());
    }
    Err(anyhow::anyhow!("{}", failed.join("; ")).into())
}

/// The leaf of the save-as-new item a request row's edit becomes: the row's
/// own name, marked as an edited copy. `n` makes a second copy distinct.
pub(super) fn edited_sibling_name(name: &str, n: u32) -> String {
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() && !extension.is_empty() => (stem, Some(extension)),
        _ => (name, None),
    };
    let suffix = if n <= 1 {
        " (edited)".to_string()
    } else {
        format!(" (edited {n})")
    };
    let marked = match extension {
        Some(extension) => format!("{stem}{suffix}.{extension}"),
        None => format!("{stem}{suffix}"),
    };
    // A file request can be for a name that is never sent when new (`.part`, `.tmp`, `.crdownload`, `~`, `~$…`): the
    // edited copy is a new file, so its name must be one that is sent.
    if !crate::engine_bridge::is_ignored_finder_name(&marked) {
        return marked;
    }
    let plain = format!("{name}{suffix}");
    if !crate::engine_bridge::is_ignored_finder_name(&plain) {
        return plain;
    }
    format!("{suffix} {name}").trim_start().to_string()
}

/// `leaf` beside the row at `path`: the same parent directory, a new name.
pub(super) fn sibling_path(path: &str, leaf: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() => format!("{dir}/{leaf}"),
        _ => leaf.to_string(),
    }
}

/// Task 2523 (F2): whether a landing's bytes are the copy in the file's place. A sync-folder upload (no write id) sent
/// that copy. On a Mac a write the system handed over is the system's own copy too. The app's own save is uploaded from a
/// staged copy on every system: the copy in the file's place is not rewritten by it.
pub(super) fn landing_wrote_the_place(write_keyed: bool, handed_over: bool) -> bool {
    landing_wrote_the_place_on(cfg!(target_os = "macos"), write_keyed, handed_over)
}

fn landing_wrote_the_place_on(mac: bool, write_keyed: bool, handed_over: bool) -> bool {
    !write_keyed || (mac && handed_over)
}

#[cfg(test)]
mod place_tests {
    use super::landing_wrote_the_place_on;

    #[test]
    fn only_a_handed_over_write_is_the_copy_in_its_place() {
        for mac in [false, true] {
            for handed_over in [false, true] {
                assert!(
                    landing_wrote_the_place_on(mac, false, handed_over),
                    "a sync-folder upload sent the copy in its place"
                );
                assert_eq!(
                    landing_wrote_the_place_on(mac, true, handed_over),
                    mac && handed_over,
                    "mac {mac}, handed over {handed_over}"
                );
            }
        }
    }
}
