//! Chunk format v2 on the upload path: what a retry does with a persisted session, the sealed name
//! a new version publishes at `complete`, and the check that the server holds that name before the
//! upload counts as done.
//!
//! Owns: the resume rule, the completion name and its publication, for the sync-root upload and the
//! backup's uploads alike. Must not: seal or open anything itself (core's `ChunkEncryptor` and
//! `ContentRecord` do) or decide to retry (the queue does).
//!
//! Core's rules this follows (its `CLAUDE.md`, "Never break"): every new version is written as v2
//! and its metadata MUST carry the version commitment; a v2 writer never continues an old session
//! (`resume_policy` continues only v1 onto v1, and this core writes no v1); a replacement's counter
//! is above both the record's and this device's high-water mark.
//! Tests: `engine_bridge/tests/format_v2.rs`.

use super::*;
use crate::api_client::SealedFor;
use crate::content_record::ContentRecord;
use crate::state_db::PlaceOfNew;
use beebeeb_core::chunk_stream::{ChunkEncryptor, ExpectedChunkFormat};
use beebeeb_core::kdf::FileKey;

/// What a retry does with the upload session an earlier attempt persisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ResumeStep {
    /// The server holds every chunk and `complete` may already have been sent: send `complete`
    /// (again), and nothing else. Abandoning here could delete a version that just became valid.
    CompleteOnly,
    /// Anything else: abandon the session on the server and upload from chunk 0 in a fresh one.
    /// A new writer has a new version id, so its frames never join the frames of an old stream,
    /// whether those are v1 (a session an older build opened) or v2. A large upload whose plan is on disk
    /// goes on with the same writer's version instead (`upload_goes_on`).
    Restart,
}

/// The resume rule. `same_payload`: the retry is for the bytes the session was opened for.
pub(super) fn resume_step(same_payload: bool, acked_chunks: i64, chunk_count: i64) -> ResumeStep {
    if same_payload && chunk_count > 0 && acked_chunks == chunk_count {
        ResumeStep::CompleteOnly
    } else {
        ResumeStep::Restart
    }
}

/// The counter a new version's commitment follows: the higher of the record's and the one this
/// device remembers (core: "above both the served record's and the store's high-water mark").
pub(super) fn previous_counter(record: Option<u64>, remembered: Option<u64>) -> Option<u64> {
    match (record, remembered) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

/// The sealed name a NEW version publishes, once its writer sealed frame 0.
///
/// `record` is the item's current record (`ContentRecord::UNRECORDED` for a create). A create
/// records the format its content was written in; a replacement keeps the file's pin (v2 is never
/// recorded on a file with v1 history) and follows its counter. A file keeps its day; one without takes
/// `taken_ms`, the day of the new content.
// The seal inputs are independent values from different owners; a struct would only rename them.
#[allow(clippy::too_many_arguments)]
pub(super) fn seal_completion_name(
    db: &StateDb,
    file_id: &str,
    writer: &ChunkEncryptor,
    name_key: &FileKey,
    record: ContentRecord,
    is_create: bool,
    name: &str,
    mime: Option<&str>,
    taken_ms: Option<i64>,
) -> Result<String, EngineError> {
    let pin = if is_create {
        ExpectedChunkFormat::recorded_for(writer.format())
    } else {
        record.format
    };
    let counter = previous_counter(
        record.version.map(|version| version.counter),
        db.highest_file_version(file_id)?,
    );
    let version = writer.version_commitment_after(counter)?;
    Ok(ContentRecord::pin_only(pin)
        .or_day(record.taken_ms.or(taken_ms))
        .seal_name_for_version(name_key, name, mime, version)?)
}

/// The day the photo or video at `path` was taken, for the name its upload seals; anything else has none. What Photos
/// shows by its name counts too, whatever its type: camera RAW has none in core's table. `path` is the file the upload
/// reads from, which is on this disk: a placeholder is never opened for this.
pub(super) fn taken_ms_of(path: &Path, name: &str, mime: Option<&str>) -> Option<i64> {
    let kind = mime.or_else(|| beebeeb_core::media::guess_mime_type(name));
    if !beebeeb_core::media::is_media(kind) && !crate::drive_v2::model::is_photo_or_video(name) {
        return None;
    }
    beebeeb_core::taken_day::of_file(path, name)
}

/// The plaintext name and MIME type a completion name seals: what the queued sealed name holds
/// under the item's key, else (a create whose id was minted at init, so the queued name was sealed
/// for another id) the op's display name and content type.
pub(super) fn completion_plain_name(
    name_key: &FileKey,
    queued_name_encrypted: &str,
    display_name: Option<String>,
    content_type: Option<&str>,
) -> Result<(String, Option<String>), EngineError> {
    if let Ok(opened) = beebeeb_core::encrypt::decrypt_file_metadata_with_key(name_key, queued_name_encrypted) {
        return Ok((opened.name, opened.mime_type));
    }
    let name = display_name.ok_or_else(|| anyhow::anyhow!("upload operation has no name to seal at completion"))?;
    let mime = content_type
        .map(str::to_string)
        .or_else(|| beebeeb_core::media::guess_mime_type(&name).map(str::to_string));
    Ok((name, mime))
}

/// A name sealed when its op was queued, as it is SENT: sealed again on `current` when the item's
/// record moved on since (an upload of the same item completed in between, here or on another
/// device, so the queued name carries the previous version's commitment and publishing it would
/// make the new version unreadable). A name that already carries the current record, and one this
/// device cannot open under the item's key (a request row's, a blocked row's), is sent as queued.
/// A day in the queued name stays when the current record has none.
pub(super) fn reseal_queued_name(key: &FileKey, current: ContentRecord, queued: &str) -> String {
    let Ok(opened) = beebeeb_core::encrypt::decrypt_file_metadata_with_key(key, queued) else {
        return queued.to_string();
    };
    let current = current.or_day(opened.taken_ms);
    if ContentRecord::of(&opened) == current {
        return queued.to_string();
    }
    current
        .seal_name(key, &opened.name, opened.mime_type.as_deref())
        .unwrap_or_else(|_| queued.to_string())
}

/// What is done about the file's name once `complete` answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PublishStep {
    /// The server holds this upload's commitment under this name: remember it, send nothing.
    Held(String),
    /// The server holds no commitment for this upload: publish this name as a metadata update.
    Write(String),
    /// The file's current content is no longer this upload's (a newer version, or the row is
    /// gone): nothing is written and nothing remembered.
    Superseded,
}

/// This upload's commitment (the record of `sent`) on the plaintext name `onto` carries, so a
/// rename the server already holds is kept, and so is its day (ours when it has none). `sent` itself when `onto` does not open under the key.
fn commitment_carried_onto(name_key: &FileKey, sent: &str, onto: &str) -> String {
    use beebeeb_core::encrypt::decrypt_file_metadata_with_key;
    let (Ok(ours), Ok(theirs)) = (
        decrypt_file_metadata_with_key(name_key, sent),
        decrypt_file_metadata_with_key(name_key, onto),
    ) else {
        return sent.to_string();
    };
    let ours = ContentRecord {
        taken_ms: theirs.taken_ms,
        ..ContentRecord::of(&ours)
    }
    .or_day(ours.taken_ms);
    ours.seal_name(name_key, &theirs.name, theirs.mime_type.as_deref())
        .unwrap_or_else(|_| sent.to_string())
}

/// The stored completion name `sent` of an edit that did not rename its file, on the name `served` the server has for the
/// file now, or with the day it has there and not here. `None`: neither differs, or it does not open under the key, and `sent` goes as it is stored.
fn stored_name_onto_served(name_key: &FileKey, sent: &str, served: &str) -> Option<String> {
    use beebeeb_core::encrypt::decrypt_file_metadata_with_key;
    let ours = decrypt_file_metadata_with_key(name_key, sent).ok()?;
    let theirs = decrypt_file_metadata_with_key(name_key, served).ok()?;
    let day_only_there = ours.taken_ms.is_none() && theirs.taken_ms.is_some();
    (ours.name != theirs.name || day_only_there).then(|| commitment_carried_onto(name_key, sent, served))
}

/// A FRESH `complete` answer names the row as that transaction left it. The name this upload sent:
/// the server published it. Any other: the server ignored the completion name, and the row's
/// content is this upload's as of that answer, so its commitment is written onto the name the
/// server named.
pub(super) fn after_fresh_complete(name_key: &FileKey, sent: &str, answered: &str) -> PublishStep {
    if answered == sent {
        PublishStep::Held(sent.to_string())
    } else {
        PublishStep::Write(commitment_carried_onto(name_key, sent, answered))
    }
}

/// A repeated `complete` (the first answer was lost) says nothing about the row, so the row as it is
/// now decides. Its current object version is another one than this session's, or its name carries
/// another upload's commitment under a counter that is not below this one's: superseded. Its name
/// carries this upload's version id (under any name: a rename since is kept): held. Otherwise the
/// server took no commitment for this upload: write it onto the row's current name.
pub(super) fn after_repeated_complete(
    name_key: &FileKey,
    sent: &str,
    session_object_version_id: &str,
    row: &serde_json::Value,
) -> PublishStep {
    use beebeeb_core::encrypt::decrypt_file_metadata_with_key;
    if row["download_version"]["object_version_id"]
        .as_str()
        .is_some_and(|current| current != session_object_version_id)
    {
        return PublishStep::Superseded;
    }
    let Some(served) = row["name_encrypted"].as_str() else {
        return PublishStep::Write(sent.to_string());
    };
    if served == sent {
        return PublishStep::Held(sent.to_string());
    }
    let ours = decrypt_file_metadata_with_key(name_key, sent)
        .ok()
        .and_then(|opened| opened.version);
    let theirs = decrypt_file_metadata_with_key(name_key, served)
        .ok()
        .and_then(|opened| opened.version);
    match (ours, theirs) {
        (Some(ours), Some(theirs)) if theirs.version_id == ours.version_id => PublishStep::Held(served.to_string()),
        (Some(ours), Some(theirs)) if theirs.counter >= ours.counter => PublishStep::Superseded,
        _ => PublishStep::Write(commitment_carried_onto(name_key, sent, served)),
    }
}

/// The fresh current metadata a version restore publishes, as core's client builds it
/// (`beebeeb-client` `restore_version`): the restored version's own id under a counter above every
/// one this device can see. `Ok(None)`: no version of the file is protected, so the restore sends no
/// body, as before. An unprotected version is never restored over a protected file: its content
/// would have no commitment to open against.
pub(super) fn restore_metadata(
    key: &FileKey,
    current_name_encrypted: &str,
    versions: &serde_json::Value,
    version_id: &str,
    remembered: Option<u64>,
) -> Result<Option<(String, u64)>, EngineError> {
    use beebeeb_core::chunk_stream::VersionCommitment;
    use beebeeb_core::encrypt::decrypt_file_metadata_with_key;

    let current = decrypt_file_metadata_with_key(key, current_name_encrypted)?;
    let listed = versions["versions"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("the version listing has no versions"))?;
    let mut highest = previous_counter(current.version.map(|version| version.counter), remembered);
    let mut restored = None;
    let mut found = false;
    for version in listed {
        let sealed = version["version_metadata_encrypted"].as_str();
        let opened = sealed
            .map(|sealed| decrypt_file_metadata_with_key(key, sealed))
            .transpose()?;
        if let Some(counter) = opened.as_ref().and_then(|opened| opened.version).map(|v| v.counter) {
            highest = previous_counter(highest, Some(counter));
        }
        if version["id"].as_str() == Some(version_id) {
            found = true;
            restored = opened;
        }
    }
    if !found {
        return Err(anyhow::anyhow!("the version to restore is not in the file's version listing").into());
    }
    match restored.and_then(|opened| opened.version.map(|version| (opened, version))) {
        Some((restored, restored_version)) => {
            let counter = highest
                .unwrap_or(restored_version.counter)
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("version counter overflow"))?;
            let commitment = VersionCommitment::new(restored_version.version_id, counter)?;
            let sealed = ContentRecord::pin_only(restored.chunk_format)
                .or_day(current.taken_ms.or(restored.taken_ms))
                .seal_name_for_version(key, &current.name, current.mime_type.as_deref(), commitment)?;
            Ok(Some((sealed, counter)))
        }
        None if current.version.is_none() && remembered.is_none() => Ok(None),
        None => Err(anyhow::anyhow!("a version without a commitment is not restored over a protected file").into()),
    }
}

/// Whether a restore request went out before its error ([`EngineBridge::restore_version_staged`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestoreSent {
    /// The error came before the request was sent: the server was asked nothing that changes a version.
    No,
    /// The error is the restore call's own: the server may or may not have made it.
    Yes,
}

/// A change that is not sent now: the key of its item is not on this device yet. It stays queued with its bytes, is
/// listed as not sent, and is asked again on the queue's backoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ItemKeyNotHere;

impl std::fmt::Display for ItemKeyNotHere {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::state_db::WAITS_FOR_ITEM_KEY)
    }
}

impl std::error::Error for ItemKeyNotHere {}

/// Whether `error` says that a change cannot be sealed for its item's owner yet: the item's key is not here, or the
/// server took it for one that is sealed with another key (an item this PC does not know as somebody else's yet). Nothing
/// was changed and the person's rights are what they were, so it waits: never paused, parked, put back or given up.
pub(super) fn waits_for_its_items_key(error: &anyhow::Error) -> bool {
    engine_cause::<ItemKeyNotHere>(error).is_some()
        || engine_cause::<crate::api_client::SharedWriteUnsupported>(error).is_some()
}

pub(super) fn item_key_not_here() -> EngineError {
    anyhow::Error::new(ItemKeyNotHere).into()
}

/// The key and record a new item of `id` takes: an owned key record when one is here, this member's derived key for a
/// foreign-class id (a new item in somebody else's folder, or one moved into an own folder since), else the own item's.
pub(super) fn new_item_material_any(
    db: &crate::state_db::StateDb,
    master: &[u8; 32],
    id: &str,
) -> Result<(FileKey, ContentRecord), EngineError> {
    if matches!(beebeeb_core::item_id::item_class(id), Ok(beebeeb_core::item_id::ItemClass::Foreign)) {
        if db.get_owned_key_record(id)?.is_some() {
            return owned_key_and_record(db, master, id);
        }
        return Ok((file_key_for(master, id), ContentRecord::UNRECORDED));
    }
    new_item_material(db, master, id)
}

/// What a change of an item from a share is sealed with: the item's key from the share, and the record and sealed name
/// of its current version. The name opens under the key. Its owner has that key, so a call that sends what this sealed
/// says so ([`sealed_for`]).
pub(super) struct SharedMaterial {
    pub(super) key: FileKey,
    pub(super) record: ContentRecord,
    pub(super) name: String,
    /// The folder the server has the item in. `None`: it says none.
    pub(super) parent_id: Option<String>,
    /// Set for a new item: the foreign-class id it is sent under, and the share its key goes into.
    pub(super) new_item: Option<NewItemInShare>,
}

/// A new item this member sends into somebody else's folder: its id, and the share invite whose folder keys take its
/// key right before `complete` (a folder: after it exists).
pub(super) struct NewItemInShare {
    pub(super) id: String,
    pub(super) share_id: String,
    /// 1 file, 2 folder (the wrap's kind).
    pub(super) kind: u8,
}

/// What the calls of a change declare: a write into somebody else's item only for one sealed with the key of its share.
pub(super) fn sealed_for(shared: Option<&SharedMaterial>) -> SealedFor {
    if shared.is_some() { SealedFor::ItsOwner } else { SealedFor::ThisAccount }
}

impl SharedMaterial {
    /// The item's new `name`, on its current record and in the type its sealed name carries. A name that only stands
    /// in for one this device could not read yet is not a new name: the item keeps the one it has.
    pub(super) fn seal_new_name(&self, name: &str) -> Result<String, EngineError> {
        if is_placeholder_name(name) || is_opening_name(name) {
            return Ok(self.name.clone());
        }
        let current = beebeeb_core::encrypt::decrypt_file_metadata_with_key(&self.key, &self.name)?;
        let mime = current
            .mime_type
            .map(|current| beebeeb_core::media::guess_mime_type(name).map_or(current, str::to_string));
        Ok(self.record.seal_name(&self.key, name, mime.as_deref())?)
    }

    /// Whether the item is called `name` now.
    pub(super) fn is_called(&self, name: &str) -> bool {
        decrypt_shared_name_with_key(&self.key, &self.name).is_some_and(|current| current == name)
    }

    /// Whether `sealed` opens under the item's key.
    pub(super) fn opens(&self, sealed: &str) -> bool {
        beebeeb_core::encrypt::decrypt_file_metadata_with_key(&self.key, sealed).is_ok()
    }
}

impl EngineBridge {
    /// What a change of `id` is sealed with when the item is from a share (`None`: an own item). Asked before anything
    /// is sent; without the item's key it is [`ItemKeyNotHere`].
    pub(super) async fn shared_material_of(
        &self,
        op: &PendingOperation,
        id: &str,
    ) -> Result<Option<SharedMaterial>, EngineError> {
        if is_shared_item(&self.db, id)? {
            return self.shared_row_material(&self.api, id).await.map(Some);
        }
        // Queued for an item of a share whose row is not here (any more): not an own item.
        if super::parent_trashed::is_shared(op) {
            return Err(item_key_not_here());
        }
        Ok(None)
    }

    /// The key of `id` from its share, as a read takes it, with the record and name the server holds now. The served
    /// name must open under that key. An item the share has no key for waits, also this account's own upload into the
    /// shared folder: for the server it is the folder owner's, who cannot open it as long as its key is not in the share.
    /// An item with a key record is this account's own, whatever its row says now: it takes no other key than its own.
    /// A blocked record that holds no key is only the trace of a move that was refused, and decides nothing.
    async fn shared_row_material(&self, api: &ApiClient, id: &str) -> Result<SharedMaterial, EngineError> {
        let contract = self.db.get_file_contract_state(id)?.ok_or_else(item_key_not_here)?;
        let key = match self.shared_item_key_in_pass(id, &contract).await {
            Ok(Some(key)) => key,
            Ok(None) => return Err(item_key_not_here()),
            Err(error) => {
                let error = land_error_to_anyhow(error);
                // A request that failed is the queue's to judge, as any other.
                if error_http_status(&error).is_some() || has_transport_cause(&error) {
                    return Err(error.into());
                }
                tracing::debug!(file_id = %id, "the item's key is not here yet");
                return Err(item_key_not_here());
            }
        };
        // Read last: what is sent is sealed on the record the server holds just before it.
        let row = api.get_file(id).await?;
        let served = row["name_encrypted"].as_str().ok_or_else(item_key_not_here)?;
        let holds_a_key = |record: crate::owner_keys::OwnedKeyRecord| {
            record.blocked_fingerprint.is_none() || record.owner_wrap.is_some() || record.pending_owner_wrap.is_some()
        };
        if self.db.get_owned_key_record(id)?.is_some_and(holds_a_key)
            && !owned_key_and_record(&self.db, self.api.master_key(), id)
                .is_ok_and(|(own, _)| own.as_bytes() == key.as_bytes())
        {
            return Err(item_key_not_here());
        }
        let opened =
            beebeeb_core::encrypt::decrypt_file_metadata_with_key(&key, served).map_err(|_| item_key_not_here())?;
        let record = ContentRecord::of(&opened);
        if let Some(version) = record.version {
            self.db.observe_file_version(id, version.counter, None)?;
        }
        let (key, record, name) = newest_material(&self.db, id, key, record, Some(served.to_string()))?;
        Ok(SharedMaterial {
            key,
            record,
            name: name.unwrap_or_else(|| served.to_string()),
            parent_id: row["parent_id"].as_str().filter(|id| !id.is_empty()).map(str::to_string),
            new_item: None,
        })
    }

    /// The material a new item in somebody else's folder is sent with: a foreign-class id (the one a persisted session
    /// already opened, the row's own when it is foreign, else a fresh one — an owner-class id an older version queued is
    /// replaced at init), this member's key derived from it, and the queued display name sealed under that key. `None`:
    /// the item is not in a share, or its row is in an own folder now.
    pub(super) async fn create_in_share_material(
        &self,
        op: &PendingOperation,
        metadata: &serde_json::Value,
        local_file_id: &str,
    ) -> Result<Option<SharedMaterial>, EngineError> {
        let (parent_id, folder) = match self.db.place_of_new(op.parent_id.as_deref())? {
            PlaceOfNew::Share(folder) => (op.parent_id.clone(), Some(folder)),
            PlaceOfNew::OwnDrive => (None, None),
            PlaceOfNew::Unknown => {
                let row = self.db.get_file(local_file_id)?;
                let row_parent = row.as_ref().and_then(|row| row.parent_id.clone());
                match self.db.place_of_new(row_parent.as_deref())? {
                    PlaceOfNew::Share(folder) => (row_parent, Some(folder)),
                    _ if super::parent_trashed::is_shared(op) => return Err(item_key_not_here()),
                    _ => (None, None),
                }
            }
        };
        let Some(folder) = folder else {
            return Ok(None);
        };
        let contract = self.db.get_file_contract_state(&folder)?.ok_or_else(item_key_not_here)?;
        let share_id = contract.share_id.as_deref().ok_or_else(item_key_not_here)?;
        let foreign = |id: &str| {
            matches!(beebeeb_core::item_id::item_class(id), Ok(beebeeb_core::item_id::ItemClass::Foreign))
        };
        let id = match self.db.get_upload_resume(&op.op_id)? {
            Some(session) if session.is_create && foreign(&session.server_file_id) => session.server_file_id,
            _ if foreign(local_file_id) => local_file_id.to_string(),
            _ => beebeeb_core::item_id::NewItemId::foreign(&beebeeb_core::kdf::MasterKey::from_bytes(
                *self.api.master_key(),
            ))?
            .as_str()
            .to_string(),
        };
        let key = file_key_for(self.api.master_key(), &id);
        let record = ContentRecord::UNRECORDED;
        let name = metadata_display_name(metadata, op).unwrap_or_else(|| id.clone());
        let content_type = metadata["content_type"].as_str().map(str::to_string);
        let sealed = record.seal_name(&key, &name, content_type.as_deref())?;
        Ok(Some(SharedMaterial {
            key,
            record,
            name: sealed,
            parent_id,
            new_item: Some(NewItemInShare {
                id,
                share_id: share_id.to_string(),
                kind: 1,
            }),
        }))
    }

    /// The sealed name a create's init carries under the key of `proposed_id`: the queued display name, sealed under
    /// the item's key (a foreign-class id has its member-derived key; an owned key record, if any, decides).
    pub(super) fn new_item_init_name(
        &self,
        proposed_id: &str,
        name: &str,
        content_type: Option<&str>,
    ) -> Result<String, EngineError> {
        let (key, record) = new_item_material_any(&self.db, self.api.master_key(), proposed_id)?;
        Ok(record.seal_name(&key, name, content_type)?)
    }

    /// The key and current record an upload of `id` seals with: the share's for an item from a share, the new item's
    /// own for a create, else the own item's.
    pub(super) fn upload_material(
        &self,
        shared: Option<&SharedMaterial>,
        is_create: bool,
        id: &str,
    ) -> Result<(FileKey, ContentRecord), EngineError> {
        match shared {
            Some(item) => {
                let key = FileKey::from_bytes(*item.key.as_bytes());
                newest_material(&self.db, id, key, item.record, None).map(|(key, record, _)| (key, record))
            }
            None if is_create => new_item_material_any(&self.db, self.api.master_key(), id),
            None => owned_key_and_record(&self.db, self.api.master_key(), id),
        }
    }

    /// `POST .../versions/{version}/restore` for `file_id`, with the fresh metadata a protected file
    /// needs ([`restore_metadata`]). The server publishes that name in the transaction that makes the
    /// restored version current, and nothing is sent after it, as in core's client: each restore
    /// mints a version, so a request that could fail after it must never make the queue restore again.
    pub(super) async fn restore_version_checked(
        &self,
        file_id: &str,
        version_id: &str,
    ) -> Result<serde_json::Value, EngineError> {
        self.restore_version_staged(file_id, version_id)
            .await
            .map_err(|(_, error)| error)
    }

    /// [`Self::restore_version_checked`], with each error saying whether the restore request was sent: an error
    /// before `restore_version` is [`RestoreSent::No`] (nothing was asked of the server that could change it), an
    /// error OF that call is [`RestoreSent::Yes`] (the request went out; a gateway's 502 or a dropped connection can
    /// follow a restore that was made). A host that restores for a person asks this form.
    pub(crate) async fn restore_version_staged(
        &self,
        file_id: &str,
        version_id: &str,
    ) -> Result<serde_json::Value, (RestoreSent, EngineError)> {
        let before = |error: EngineError| (RestoreSent::No, error);
        let (key, _, _) = owned_material(&self.db, self.api.master_key(), file_id).map_err(before)?;
        let row = self.api.get_file(file_id).await.map_err(|e| before(e.into()))?;
        let current_name = row["name_encrypted"]
            .as_str()
            .ok_or_else(|| before(anyhow::anyhow!("the file row carries no sealed name").into()))?;
        let versions = self.api.list_versions(file_id).await.map_err(|e| before(e.into()))?;
        let sealed = restore_metadata(
            &key,
            current_name,
            &versions,
            version_id,
            self.db.highest_file_version(file_id).map_err(|e| before(e.into()))?,
        )
        .map_err(before)?;
        let response = self
            .api
            .restore_version(file_id, version_id, sealed.as_ref().map(|(name, _)| name.as_str()))
            .await
            .map_err(|e| (RestoreSent::Yes, e.into()))?;
        if let Some((_, counter)) = sealed {
            // The counter is spent whatever follows. A failure to remember it is logged, never an
            // error: the restore is done, and an error here would run it again.
            if let Err(e) = self.db.observe_file_version(file_id, counter, None) {
                tracing::warn!(file_id = %file_id, error = %e, "restore: the version counter was not remembered");
            }
        }
        Ok(response)
    }

    /// The name a session whose every chunk the server holds is completed with: the one stored before its first chunk. An
    /// edit that did not rename its file takes the name the server has now: a session of an older version stored the
    /// name of queue time, which may be from before a rename made elsewhere.
    pub(super) async fn stored_completion_name(
        &self,
        op: &PendingOperation,
        metadata: &serde_json::Value,
        session: &UploadResume,
        name_key: &FileKey,
        shared: Option<&SharedMaterial>,
    ) -> Result<Option<String>, EngineError> {
        let Some(sent) = self.db.upload_completion_name(&op.op_id)? else {
            return Ok(None);
        };
        if session.is_create || metadata["name_changed"].as_bool() != Some(false) {
            return Ok(Some(sent));
        }
        let served = match shared {
            Some(item) => Some(item.name.clone()),
            None => self.row_material(&self.api, &session.server_file_id, true).await?.2,
        };
        let Some(name) = served.and_then(|served| stored_name_onto_served(name_key, &sent, &served)) else {
            return Ok(Some(sent));
        };
        // Stored before it is sent, as the first one was: what follows `complete` compares with it.
        self.db.set_upload_completion_name(&op.op_id, &name)?;
        Ok(Some(name))
    }

    /// After `complete` answered: make sure the server holds this upload's commitment in the file's
    /// name, then remember it ([`after_fresh_complete`], [`after_repeated_complete`]). A server
    /// that publishes the completion name answers with it, and nothing is sent. A fresh answer that
    /// names another name is a server that ignored it (`BB_VERSION_METADATA` off): the commitment
    /// goes onto that name as a metadata update. A repeat (`already_completed`, which names
    /// nothing) is decided from the row as it is NOW: another upload or a restore may have followed,
    /// and this upload's name is never written over a newer one. `whose`: for whom `name_key` seals, as the upload declared it.
    pub(super) async fn publish_completion_name(
        &self,
        api: &ApiClient,
        file_id: &str,
        (name_key, whose): (&FileKey, SealedFor),
        sent: &str,
        session_object_version_id: &str,
        answer: &serde_json::Value,
    ) -> Result<(), EngineError> {
        let fresh = answer["already_completed"].as_bool() != Some(true);
        let step = match answer["name_encrypted"].as_str() {
            Some(answered) if fresh => after_fresh_complete(name_key, sent, answered),
            _ => match api.get_file(file_id).await {
                Ok(row) => after_repeated_complete(name_key, sent, session_object_version_id, &row),
                // The row is gone (trashed and erased, or removed elsewhere): nothing to publish.
                Err(error) if matches!(error_http_status(&error), Some(404 | 410)) => PublishStep::Superseded,
                Err(error) => return Err(error.into()),
            },
        };
        match step {
            PublishStep::Held(name) => self.remember_published_name(file_id, name_key, &name),
            PublishStep::Write(name) => {
                api.update_metadata_for(file_id, Some(&name), crate::api_client::ParentChange::Unchanged, whose)
                    .await?;
                self.remember_published_name(file_id, name_key, &name)
            }
            PublishStep::Superseded => Ok(()),
        }
    }

    /// The key and CURRENT record of `id`, read from the server's row through `api`, as core's
    /// client takes a replacement's from the served metadata: another device may have published a
    /// newer version than this one has seen, and a new version or a re-sealed name built on the
    /// local record alone would reuse a counter or carry a commitment that is no longer current
    /// (the content would then open nowhere). The served name must open under the item's own key;
    /// the third value is the current sealed name. Of this device's record and the served one the
    /// higher counter wins (what this device published may be newer than a row read just before
    /// its completion landed). The served counter is remembered.
    ///
    /// With `local_when_unreadable`, a read the server refuses with 403, 404 or 410 (the row is gone,
    /// or is not this account's to read) and a served name that does not open under this device's key (a request
    /// row's, a blocked row's) give the local record. Without a key record here such a name makes one, when it opens
    /// under another key of this account's; else the item's key is not known ([`ItemKeyNotHere`]).
    pub(super) async fn row_material(
        &self,
        api: &ApiClient,
        id: &str,
        local_when_unreadable: bool,
    ) -> Result<(FileKey, ContentRecord, Option<String>), EngineError> {
        if is_shared_item(&self.db, id)? {
            let item = self.shared_row_material(api, id).await?;
            return Ok((item.key, item.record, Some(item.name)));
        }
        let (mut key, mut local, mut local_name) = owned_material(&self.db, self.api.master_key(), id)?;
        let row = match api.get_file(id).await {
            Ok(row) => row,
            // The row is gone, or is not this account's to read: the local record. Any other failure
            // of the read (a timeout, a rate limit) fails the attempt: a write built on a stale record
            // is worse than a retry.
            Err(error) if local_when_unreadable && matches!(error_http_status(&error), Some(403 | 404 | 410)) => {
                return Ok((key, local, local_name));
            }
            Err(error) => return Err(error.into()),
        };
        if local_when_unreadable
            && let Some(served) = row["name_encrypted"].as_str().filter(|served| served.starts_with('{'))
            && beebeeb_core::encrypt::decrypt_file_metadata_with_key(&key, served).is_err()
            && self.db.get_owned_key_record(id)?.is_none()
        {
            // The row says which of the item's keys its name is under, and the key record made from it is what everything
            // else about the item reads from now on.
            if !crate::owner_keys::own_name_opens(self.api.master_key(), id, &row) {
                return Err(item_key_not_here());
            }
            self.prepare_owned_rows(std::slice::from_ref(&row)).await?;
            (key, local, local_name) = owned_material(&self.db, self.api.master_key(), id)?;
            if beebeeb_core::encrypt::decrypt_file_metadata_with_key(&key, served).is_err() {
                return Err(item_key_not_here());
            }
        }
        // A folder has no content and so no record to carry.
        if row["is_folder"].as_bool() == Some(true) {
            return Ok((key, local, local_name));
        }
        let opened = row["name_encrypted"].as_str().map(|served| {
            (
                served,
                beebeeb_core::encrypt::decrypt_file_metadata_with_key(&key, served),
            )
        });
        let (served, opened) = match opened {
            Some((served, Ok(opened))) => (served, opened),
            _ if local_when_unreadable => return Ok((key, local, local_name)),
            Some((_, Err(error))) => return Err(error.into()),
            None => return Err(anyhow::anyhow!("the row carries no sealed name").into()),
        };
        let served_record = ContentRecord::of(&opened);
        if let Some(version) = served_record.version {
            self.db.observe_file_version(id, version.counter, None)?;
        }
        let local_is_newer = match (local.version, served_record.version) {
            (Some(local), Some(served)) => local.counter > served.counter,
            (Some(_), None) => true,
            _ => false,
        };
        if local_is_newer {
            return Ok((key, local.or_day(served_record.taken_ms), local_name));
        }
        Ok((key, served_record, Some(served.to_string())))
    }

    /// [`Self::row_material`] of a row the backup wrote, through the backup client, as every
    /// request of the pass. The backup's rows are not in the sync tree, so this device holds no key
    /// record of them: a row that is gone or does not authenticate is an error, never a guess.
    pub(super) async fn backup_row_material(
        &self,
        id: &str,
    ) -> Result<(FileKey, ContentRecord, Option<String>), EngineError> {
        self.row_material(self.backup_api(), id, false).await
    }

    /// A name sealed when its op was queued, as it is SENT ([`queued_name_for_sending`]), on the
    /// item's record as the server holds it now ([`Self::row_material`]).
    pub(crate) async fn queued_name_on_the_served_record(&self, id: &str, queued: &str) -> Result<String, EngineError> {
        // A request row has its own key for a new name and no content of this account's (`owned_metadata_for_rename`).
        if let Some(record) = self.db.get_owned_key_record(id)?
            && record.request_row
            && record.blocked_fingerprint.is_none()
        {
            let master = beebeeb_core::kdf::MasterKey::from_bytes(*self.api.master_key());
            let (key, pin) = crate::owner_keys::rename_material(&master, id, &record)?;
            let current = self.served_request_record(id, &key).await?;
            return Ok(reseal_queued_name(&key, current.unwrap_or(ContentRecord::pin_only(pin)), queued));
        }
        let (key, current, _) = self.row_material(&self.api, id, true).await?;
        // Queued before the item had a key record here, under the key its id gives: sealed again under the item's own.
        if beebeeb_core::encrypt::decrypt_file_metadata_with_key(&key, queued).is_err()
            && let Ok((derived, ..)) = own_derived_material(self.api.master_key(), id)
            && let Ok(opened) = beebeeb_core::encrypt::decrypt_file_metadata_with_key(&derived, queued)
        {
            let current = current.or_day(opened.taken_ms);
            return Ok(current.seal_name(&key, &opened.name, opened.mime_type.as_deref())?);
        }
        Ok(reseal_queued_name(&key, current, queued))
    }

    /// What the name the server has for the request row `id` says about its content and its day. `key` opens a name this
    /// account sealed; the uploader's own name opens through core's request keys. `None`: the row is gone, or its name
    /// opens with neither here; the pin this device keeps then stands.
    async fn served_request_record(&self, id: &str, key: &FileKey) -> Result<Option<ContentRecord>, EngineError> {
        let row = match self.api.get_file(id).await {
            Ok(row) => row,
            Err(error) if matches!(error_http_status(&error), Some(403 | 404 | 410)) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if let Some(served) = row["name_encrypted"].as_str()
            && let Ok(opened) = beebeeb_core::encrypt::decrypt_file_metadata_with_key(key, served)
        {
            return Ok(Some(ContentRecord::of(&opened)));
        }
        match self.request_row_keys(&row).await {
            Ok(found) => Ok(Some(ContentRecord::of(&found.name))),
            Err(error) if matches!(error_http_status(&error), Some(403 | 404 | 410)) => Ok(None),
            // A request that failed is the queue's to judge, as any other.
            Err(error) if error_http_status(&error).is_some() || has_transport_cause(&error) => Err(error.into()),
            Err(_) => Ok(None),
        }
    }

    /// The server holds `sealed` as `file_id`'s name: remember its counter and the name itself
    /// (`file_version_counters`), so this device's next re-seal or replacement of the item carries
    /// this version's commitment before a sync pass serves the row (`owned_material`).
    pub(super) fn remember_published_name(
        &self,
        file_id: &str,
        name_key: &FileKey,
        sealed: &str,
    ) -> Result<(), EngineError> {
        let opened = beebeeb_core::encrypt::decrypt_file_metadata_with_key(name_key, sealed)?;
        if let Some(version) = opened.version {
            self.db.observe_file_version(file_id, version.counter, Some(sealed))?;
        }
        Ok(())
    }
}
