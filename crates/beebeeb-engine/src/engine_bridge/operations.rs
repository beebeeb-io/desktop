//! `operations` — the `EngineBridge` impl for the operation queue: feed, restore and enqueue helpers, split out of `engine_bridge.rs`.

use super::*;

/// How long a change made here rests before a queue step is asked for it, in seconds: what comes right after it (the name
/// of a new folder, a file a program puts aside and deletes again) is then folded into what was not sent.
const RESTS_SECS: i64 = 2;
/// How often a queue step is asked for the contents of one file, in seconds. What is saved in between goes with the next
/// tick, so a program that saves every few seconds does not make a version each time.
const SAVED_AGAIN_SECS: i64 = 30;
/// The files whose last save is remembered for it, at most.
const SAVED_KEPT: usize = 1_000;

/// The changes made here that no queue step was asked for yet. In memory only: the ticks send them as well.
#[derive(Default)]
struct NewChanges {
    /// When each may be sent (unix seconds).
    due: std::collections::BTreeSet<i64>,
    /// When a step was last asked for the contents of a file, by its id.
    saved: HashMap<String, i64>,
}

static NEW_CHANGES: std::sync::LazyLock<std::sync::Mutex<NewChanges>> = std::sync::LazyLock::new(Default::default);

/// A change made here is being queued: the runner sends it once it rested, not at its next tick.
fn note_new_change(op: &PendingOperation) {
    if op.kind == OperationKind::UploadVersion
        && let Some(file_id) = &op.file_id
    {
        return note_new_contents(file_id, op.next_retry_at);
    }
    // A rename in the sync folder on Windows waits for what a safe save still does (`queue_local_rename_guarded`).
    let is_a_place = matches!(op.kind, OperationKind::RenameFile | OperationKind::MoveFile);
    let rests = if cfg!(target_os = "windows") && is_a_place { RENAME_SETTLE_SECS + 1 } else { RESTS_SECS };
    let mut new = NEW_CHANGES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    new.due.insert(op.next_retry_at.max(now_secs()) + rests);
}

/// [`note_new_change`] for the contents of the file `file_id`, due at `due_at`. A file made or saved in Finder on a Mac is
/// queued without an op of its own here (`StateDb::accept_finder_write`), and is told by this alone.
pub(super) fn note_new_contents(file_id: &str, due_at: i64) {
    let now = now_secs();
    let mut new = NEW_CHANGES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if new.saved.get(file_id).is_some_and(|at| (now - *at).abs() < SAVED_AGAIN_SECS) {
        return;
    }
    // Let go of now and then only: a large folder that is copied in comes here for each of its files.
    if new.saved.len() >= SAVED_KEPT {
        new.saved.retain(|_, at| (now - *at).abs() < SAVED_AGAIN_SECS);
        if new.saved.len() >= SAVED_KEPT {
            new.saved.clear();
        }
    }
    new.saved.insert(file_id.to_string(), now);
    new.due.insert(due_at.max(now) + RESTS_SECS);
}

/// Whether a change made here may be sent since this was last asked. The runner's look every second (`runner/soon.rs`).
pub(crate) fn new_change_is_due(now: i64) -> bool {
    let mut new = NEW_CHANGES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let later = new.due.split_off(&(now + 1));
    !std::mem::replace(&mut new.due, later).is_empty()
}

/// The ops that CREATE an item of this device's own: only these owe the
/// owner-only copy. A version, rename or move of an existing item does not.
fn creates_an_item(kind: &OperationKind, metadata: &serde_json::Value) -> bool {
    match kind {
        OperationKind::CreateFolder => true,
        OperationKind::UploadVersion | OperationKind::UploadFile => is_create_file_operation(metadata),
        _ => false,
    }
}

impl EngineBridge {
    #[cfg(any(test, feature = "test-support"))]
    pub fn version_conflict_feed(&self) -> anyhow::Result<Vec<VersionConflictEntry>> {
        version_conflict_feed_from_db(self.db.as_ref())
    }

    pub fn queue_restore_version(
        &self,
        file_id: &str,
        version_id: &str,
        last_error: Option<String>,
    ) -> anyhow::Result<PendingOperation> {
        let now = now_secs();
        let op = PendingOperation {
            op_id: uuid::Uuid::new_v4().to_string(),
            kind: OperationKind::RestoreVersion,
            file_id: Some(file_id.to_string()),
            parent_id: None,
            target_path: None,
            metadata_json: Some(
                serde_json::json!({
                    "operation": Op::RestoreVersion.as_str(),
                    "version_id": version_id,
                })
                .to_string(),
            ),
            payload_path: None,
            base_version: None,
            base_object_version_id: Some(version_id.to_string()),
            attempts: 0,
            max_attempts: 25,
            next_retry_at: now,
            last_error,
            backup_source_key: None,
            created_at: now,
            updated_at: now,
        };
        self.db.enqueue_operation(&op)?;
        Ok(op)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn enqueue_finder_operation(
        &self,
        kind: OperationKind,
        file_id: Option<String>,
        parent_id: Option<String>,
        target_path: Option<String>,
        metadata: serde_json::Value,
        payload_path: Option<String>,
        base_version: Option<i64>,
        base_object_version_id: Option<String>,
        row: crate::state_db::QueuedRow<'_>,
    ) -> Result<FinderWriteOutcome, EngineError> {
        // L15/A14b: a CREATE of this device's own item in a shared folder stays
        // owner-only. A version/rename/move of an existing item must not claim
        // it: that item may be foreign or already wrapped.
        let owner_only = creates_an_item(&kind, &metadata)
            .then(|| self.owner_only_notice(file_id.as_deref(), parent_id.as_deref()))
            .flatten();
        let mut op = self.finder_operation(
            kind.clone(),
            file_id.clone(),
            parent_id,
            target_path,
            metadata,
            payload_path,
            base_version,
            base_object_version_id,
        )?;
        // One that cannot be read waits as a shared one: the longer of the two. So does a new item made here in a shared
        // folder, whose row is an own one (`release_held_trashes` tells them apart in the same way).
        let shared = op.kind == OperationKind::TrashFile
            && op
                .file_id
                .as_deref()
                .is_some_and(|id| is_shared_item(&self.db, id).unwrap_or(true) || self.is_in_a_share(id).unwrap_or(true));
        self.trash_hold.hold(&mut op, shared);
        let op_id = op.op_id.clone();
        // Spec 2026-10-10 §5.2 step 6: the sign-out's fence is read in the transaction that queues the op, and a
        // what the change does to its row is written in it too.
        match self.db.enqueue_finder_change(&op, row)? {
            crate::state_db::FinderEnqueue::AcceptsClosed => Err(anyhow::Error::new(AcceptsClosed).into()),
            crate::state_db::FinderEnqueue::Queued => {
                if op.kind == OperationKind::TrashFile {
                    note_new_change(&op);
                }
                Ok(FinderWriteOutcome::Queued {
                    op_id,
                    file_id,
                    kind,
                    ignored: false,
                    // L15/A14b: an owner write into a shared folder says it stays
                    // owner-only instead of the plain queue copy.
                    message: owner_only.unwrap_or("queued for encrypted sync").to_string(),
                })
            }
        }
    }

    /// The op a Finder or sync-folder write queues (`enqueue_finder_operation`'s first half).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn finder_operation(
        &self,
        kind: OperationKind,
        file_id: Option<String>,
        parent_id: Option<String>,
        target_path: Option<String>,
        metadata: serde_json::Value,
        payload_path: Option<String>,
        base_version: Option<i64>,
        base_object_version_id: Option<String>,
    ) -> Result<PendingOperation, EngineError> {
        let op_id = uuid::Uuid::new_v4().to_string();
        let now = now_secs();
        // Task 0811: tag known-folder backup ops with their origin key (derived
        // from the server-relative path the upload threads as `target_path`), so
        // disabling that folder can purge exactly its queued ops. `None` for any
        // normal user upload — those are never purged by a folder disable. The
        // `_this_device` form pins segment 2 to THIS machine's sanitized device
        // name (the only value the mirror writes), so a user's own
        // `Backup/<other>/<CatalogName>/…` file is never mis-tagged + wrongly
        // purged .
        let backup_source_key = target_path
            .as_deref()
            .and_then(crate::known_folder::backup_source_key_for_this_device);
        let op = PendingOperation {
            op_id: op_id.clone(),
            kind: kind.clone(),
            file_id: file_id.clone(),
            parent_id,
            target_path,
            metadata_json: Some(serde_json::to_string(&metadata)?),
            payload_path,
            base_version,
            base_object_version_id,
            attempts: 0,
            max_attempts: 25,
            next_retry_at: now,
            last_error: Some("queued from Finder; upload worker not yet attached".to_string()),
            backup_source_key,
            created_at: now,
            updated_at: now,
        };
        // A delete can still be made to wait by whoever queues it (`enqueue_finder_operation`).
        if op.kind != OperationKind::TrashFile {
            note_new_change(&op);
        }
        Ok(op)
    }

    pub(super) fn enqueue_pin_tree_operation(
        &self,
        file_id: &str,
        toggle: PinToggle,
        now: i64,
    ) -> Result<(), EngineError> {
        let op = PendingOperation {
            op_id: uuid::Uuid::new_v4().to_string(),
            kind: OperationKind::PinTree,
            file_id: Some(file_id.to_string()),
            parent_id: None,
            target_path: None,
            metadata_json: Some(
                serde_json::json!({
                    "operation": Op::PinTree.as_str(),
                    "pinned": toggle.is_pin(),
                })
                .to_string(),
            ),
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts: 0,
            max_attempts: 25,
            next_retry_at: now,
            last_error: Some("queued recursive pin state; hydration worker not yet attached".to_string()),
            backup_source_key: None,
            created_at: now,
            updated_at: now,
        };
        self.db.enqueue_operation(&op)?;
        Ok(())
    }

    #[cfg(not(target_os = "windows"))]
    /// `reason`: `recursive_pin` (a pin), or task 2523's `newer_version` (a copy behind the current version).
    pub(super) fn enqueue_hydrate_operation(
        &self,
        entry: &FileEntry,
        now: i64,
        reason: &'static str,
    ) -> Result<(), EngineError> {
        let op = PendingOperation {
            op_id: uuid::Uuid::new_v4().to_string(),
            kind: OperationKind::HydrateFile,
            file_id: Some(entry.file_id.clone()),
            parent_id: None,
            target_path: Some(entry.path.clone()),
            metadata_json: Some(
                serde_json::json!({
                    "operation": Op::HydrateFile.as_str(),
                    "reason": reason,
                })
                .to_string(),
            ),
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts: 0,
            max_attempts: 25,
            next_retry_at: now,
            last_error: Some("queued content hydration; transfer worker not yet attached".to_string()),
            backup_source_key: None,
            created_at: now,
            updated_at: now,
        };
        self.db.enqueue_operation(&op)?;
        Ok(())
    }
}
