//! `finder_edit` — the `EngineBridge` impl for Finder/File Provider modify, rename and delete writes, split out of `engine_bridge.rs`.

use super::*;

/// The op metadata key that says the staged copy is a sealed Office save, and its value.
pub(crate) const STAGED_SEAL_KEY: &str = "staged_seal";
pub(crate) const STAGED_SEAL_OFFICE: &str = "office-v1";
/// What core's recovery-snapshot seal adds to the plaintext (header 22, nonce 12, tag 16).
pub(crate) const SEAL_OVERHEAD: u64 = 50;

/// An Office save to stage sealed: the plaintext package and its kind (1 docx, 2 xlsx, 3 pptx).
pub(crate) struct SealedOffice<'a> {
    pub bytes: &'a [u8],
    pub kind: u8,
}

/// The staged copy of an Office save is a sealed blob (see [`STAGED_SEAL_KEY`]).
pub(crate) fn is_sealed_office(metadata: &serde_json::Value) -> bool {
    metadata[STAGED_SEAL_KEY].as_str() == Some(STAGED_SEAL_OFFICE)
}

/// The metadata of a sealed copy whose own change is not in the queue any more.
pub(crate) fn sealed_office_metadata() -> serde_json::Value {
    serde_json::json!({ STAGED_SEAL_KEY: STAGED_SEAL_OFFICE })
}

/// The most one read of a content hash asks for: a file of any size is hashed in steps of this, never read whole.
pub(crate) const STREAM_HASH_CHUNK: usize = 1024 * 1024;

/// The metadata key of the SHA-256 of the staged copy a modify uploads; the landing records it as the agreed content.
pub(crate) const CONTENT_SHA256_KEY: &str = "content_sha256";

/// SHA-256 (hex) of everything `reader` yields, read in steps of [`STREAM_HASH_CHUNK`].
pub(crate) fn sha256_streamed<R: std::io::Read>(reader: &mut R) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; STREAM_HASH_CHUNK];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// The hash of the modify's new bytes: the open file the system handed over (from its start, and left at its start),
/// else the file at `path`.
fn hash_modify_contents(path: &str, opened: Option<&std::fs::File>) -> std::io::Result<String> {
    use std::io::{Seek, SeekFrom};
    match opened {
        Some(file) => {
            let mut file = file;
            file.seek(SeekFrom::Start(0))?;
            let hash = sha256_streamed(&mut file);
            file.seek(SeekFrom::Start(0))?;
            hash
        }
        None => sha256_streamed(&mut std::fs::File::open(path)?),
    }
}

/// Spec §7.2 (final review): a move is a change of parent, read against the row, so a move to the top level (no parent)
/// is a move too, and a rename in a folder is a rename. With no row, a parent means a move, as before.
fn kind_of(row: Option<&FileEntry>, target: &FinderWriteTarget) -> OperationKind {
    let moved = match row {
        Some(row) => row.parent_id != target.parent_id,
        None => target.parent_id.is_some(),
    };
    if moved { OperationKind::MoveFile } else { OperationKind::RenameFile }
}

impl EngineBridge {
    /// Whether a File Provider content modify carries the bytes the file already has: nothing to send (dm-214; RC38: a
    /// reimport rewrote kept files, the system called modify, and each got a new server version with no edit).
    /// The file's agreed content is its recorded hash at the current version; with none recorded it is unknown, and the
    /// modify uploads (dm-237: the cached copy is unversioned, so a restore of pre-edit bytes matched it and was never
    /// sent). A modify that also carries a new name or parent is a rename or move and is never skipped. Any doubt (a
    /// queued write of the file, a row that is not plainly `local`, a read that fails) is `false`: upload.
    fn modify_changes_nothing(
        &self,
        file_id: &str,
        target: &FinderWriteTarget,
        contents_path: &str,
        opened: Option<&std::fs::File>,
    ) -> bool {
        // The item's own contract: `start_finder_modify` hands one back for a shared item only.
        let Ok(Some(contract)) = self.db.get_file_contract_state(file_id) else {
            return false;
        };
        if contract.item_kind != ItemKind::File {
            return false;
        }
        if self.db.has_finder_write(file_id).unwrap_or(true) || self.db.sync_folder_upload_queued(file_id).unwrap_or(true)
        {
            return false;
        }
        let Ok(Some(row)) = self.db.get_file(file_id) else {
            return false;
        };
        if row.status != FileStatus::Local {
            return false;
        }
        // Same name and same parent (the row's or its contract's: live rows may leave `parent_id` empty), else the
        // modify renames or moves the file and must be sent.
        let path = row.path.trim_matches('/');
        let leaf = path.rsplit_once('/').map_or(path, |(_, leaf)| leaf);
        let same_parent = target.parent_id == row.parent_id || target.parent_id == contract.parent_id;
        if target.filename != leaf || !same_parent {
            return false;
        }
        let Some(hash) = contract.local_hash.as_ref() else {
            return false;
        };
        if contract.local_base_version != contract.current_version {
            return false;
        }
        match hash_modify_contents(contents_path, opened) {
            Ok(new_hash) => &new_hash == hash,
            Err(_) => false,
        }
    }

    /// [`Self::queue_file_provider_create_from`] reading the contents by path.
    #[cfg(any(test, feature = "test-support"))]
    pub fn queue_file_provider_create(&self, target: FinderWriteTarget) -> anyhow::Result<FpWrite> {
        self.queue_file_provider_create_from(target, None)
    }

    pub fn queue_finder_modify(&self, target: FinderWriteTarget) -> anyhow::Result<FinderWriteOutcome> {
        self.queue_finder_modify_from(target, None)
    }

    /// [`Self::queue_finder_modify`], reading new contents from `contents`
    /// when given; see [`Self::queue_finder_create_from`].
    pub fn queue_finder_modify_from(
        &self,
        target: FinderWriteTarget,
        contents: Option<&std::fs::File>,
    ) -> anyhow::Result<FinderWriteOutcome> {
        let Some((file_id, item_contract)) =
            self.start_finder_modify(&target, crate::backup_protect::DriveGuard::Check)?
        else {
            return Ok(ignored_finder_item(&target.filename));
        };

        if let Some(contents_path) = target.contents_path.as_deref() {
            let PreparedFinderModify {
                staged,
                staged_path,
                size_bytes,
                modified_at,
                mut payload,
            } = self.prepare_finder_modify(&target, contents_path, contents, &file_id, item_contract.as_ref(), None, false)?;
            // Decided from the row BEFORE this write changes it.
            let current_row = self.db.get_file(&file_id)?;
            let current_contract = self.db.get_file_contract_state(&file_id)?;
            let base_version = modify_base_version(
                target.base_version_identifier.as_deref(),
                current_row.as_ref().zip(current_contract.as_ref()),
            );
            // Audit S12: what the edit does to the file's name and folder. The sync folder's own edit (it carries the
            // path on disk) does nothing to them, whatever that path says: a rename is an op of its own. A caller that
            // names the file says so by a name or a parent that is not the row's.
            let row = current_row.as_ref().filter(|_| target.rel_path.is_none());
            let moved = row.is_some_and(|row| row.parent_id != target.parent_id);
            payload["name_changed"] =
                row.is_some_and(|row| display_name_for_path(&row.path) != target.filename).into();
            payload["parent_changed"] = moved.into();
            if let Some(vacated) = row.filter(|_| moved).and_then(|row| row.parent_id.as_deref()) {
                payload["vacated_parent_id"] = vacated.into();
            }
            // A landing writes an op's target path to the row: a sync-folder edit (task 1640)
            // names the file's full relative path, so a nested file stays in its folder.
            let target_path = target.rel_path.unwrap_or(target.filename);
            let outcome = self
                .enqueue_finder_operation(
                    OperationKind::UploadVersion,
                    Some(file_id.clone()),
                    target.parent_id,
                    Some(target_path),
                    payload,
                    Some(staged_path),
                    base_version,
                    item_contract
                        .as_ref()
                        .and_then(|contract| contract.current_object_version_id.clone()),
                    // The system keeps the bytes it handed over and is not asked to
                    // fetch them back, so the item in the reply must describe them:
                    // the row takes the staged copy's size and modification time. The
                    // content version is untouched until the upload lands.
                    crate::state_db::QueuedRow::Written {
                        file_id: &file_id,
                        size_bytes,
                        modified_at,
                    },
                )
                .map_err(land_error_to_anyhow)?;
            staged.retain();
            Ok(outcome)
        } else {
            self.queue_finder_metadata(target, file_id, item_contract)
        }
    }

    /// A modify without contents: the item's new name or folder.
    fn queue_finder_metadata(
        &self,
        target: FinderWriteTarget,
        file_id: String,
        item_contract: Option<FileContractState>,
    ) -> anyhow::Result<FinderWriteOutcome> {
        let (kind, payload) = self.metadata_update_payload(&file_id, &target, item_contract.as_ref(), true)?;
        let moved = self.move_for_members(&kind, &file_id, target.parent_id.as_deref(), None);
        self.owe_members_a_moved_item(moved, &file_id);
        let outcome = self
            .enqueue_finder_operation(
                kind,
                Some(file_id.clone()),
                target.parent_id,
                Some(target.filename),
                payload,
                None,
                None,
                item_contract
                    .as_ref()
                    .and_then(|contract| contract.current_object_version_id.clone()),
                crate::state_db::QueuedRow::Unchanged,
            )
            .map_err(land_error_to_anyhow)?;
        Ok(outcome)
    }

    /// A move of `file_id` to the folder `parent`, before it is queued: the shared folders it goes into and the folder it
    /// comes from. `None`: a rename, or into no shared folder. `place` as [`Self::for_members`] takes it.
    fn move_for_members(
        &self,
        kind: &OperationKind,
        file_id: &str,
        parent: Option<&str>,
        place: Option<&str>,
    ) -> Option<(crate::owner_keys::publish::ForMembers, Option<String>)> {
        if *kind != OperationKind::MoveFile {
            return None;
        }
        let to = self.for_members(parent, place);
        if to.is_empty() {
            return None;
        }
        let from = self.db.get_file(file_id).ok().flatten().and_then(|row| row.parent_id);
        Some((to, from))
    }

    /// The move is about to be queued: the keys of the item, and of all in it, are owed to those members.
    fn owe_members_a_moved_item(
        &self,
        moved: Option<(crate::owner_keys::publish::ForMembers, Option<String>)>,
        file_id: &str,
    ) {
        if let Some((to, from)) = moved {
            let from = from.as_deref();
            self.owe_member_keys(&to, file_id, crate::owner_keys::publish::Added::Moved { from });
        }
    }

    /// A metadata-only modify's kind and payload: a move is a change of parent, read against
    /// the row BEFORE the op changes it. `with_name`: `false` for a change that sends no name, which is then not sealed.
    fn metadata_update_payload(
        &self,
        file_id: &str,
        target: &FinderWriteTarget,
        item_contract: Option<&crate::state_db::FileContractState>,
        with_name: bool,
    ) -> Result<(OperationKind, serde_json::Value), EngineError> {
        // An item from a share: the name is sealed when it is sent, with the item's key from the share.
        let name_encrypted = match item_contract {
            Some(_) => None,
            None if !with_name => None,
            None => Some(owned_metadata_for_rename(
                &self.db,
                self.api.master_key(),
                file_id,
                &target.filename,
                target.content_type.as_deref(),
            )?),
        };
        let kind = kind_of(self.db.get_file(file_id)?.as_ref(), target);
        let mut payload = serde_json::json!({
            "operation": Op::MetadataUpdate.as_str(),
            "name_encrypted": name_encrypted,
            "base_version_identifier": target.base_version_identifier,
        });
        apply_shared_context(&mut payload, item_contract);
        Ok((kind, payload))
    }

    /// 0.9.4, on a Mac since 0.9.6: a move that leaves the name of its item (`row`, before the move) as it is. It is sent
    /// without one: the item may have been renamed elsewhere, which this device did not hear yet, and the old name would
    /// undo that for everyone. An item that is shared, someone else's, or goes into or out of a shared folder is sent with
    /// its name, as before.
    fn changes_the_folder_only(
        &self,
        kind: &OperationKind,
        target: &FinderWriteTarget,
        row: Option<&FileEntry>,
        item_contract: Option<&FileContractState>,
    ) -> bool {
        if *kind != OperationKind::MoveFile || item_contract.is_some() {
            return false;
        }
        row.is_some_and(|row| {
            // Read from the text: on Windows a `Path` takes the start of a name like `x: 1.txt` for a drive.
            row.path.trim_matches('/').rsplit('/').next() == Some(target.filename.as_str())
                && matches!(beebeeb_core::item_id::is_foreign_item_id(&row.file_id), Ok(false))
                && self.shared_folder_root_of(row.parent_id.as_deref()).is_none()
                && self.shared_folder_root_of(target.parent_id.as_deref()).is_none()
        })
    }

    /// Task 2204 S0.1: a Windows rename or move of a tracked file or (0.9.4) folder, queued with its row moved to
    /// `new_path` in the same transaction (`StateDb::enqueue_local_rename`). The op is marked
    /// `local_rename`, which holds the row against stale landings and pulls until it is sent.
    /// The checked entry point (`DriveGuard::Check`); the Windows watcher calls
    /// [`Self::queue_local_rename_decided`].
    #[cfg_attr(not(any(test, feature = "test-support")), allow(dead_code))]
    pub fn queue_local_rename(&self, target: FinderWriteTarget, new_path: &str) -> anyhow::Result<FinderWriteOutcome> {
        self.queue_local_rename_guarded(target, new_path, None, None, crate::backup_protect::DriveGuard::Check)
    }

    /// [`Self::queue_local_rename`] for the Windows watcher, which applied the drive rule itself.
    /// `was_at`: where the entry was, for an item whose entry was not at its row's place; `entry_at`: where it is now,
    /// when that is not `new_path`. Both as a line has it: the folder and the name in it, or no folder and the whole path.
    pub fn queue_local_rename_decided(
        &self,
        target: FinderWriteTarget,
        new_path: &str,
        was_at: Option<&(Option<String>, String)>,
        entry_at: Option<&(Option<String>, String)>,
    ) -> anyhow::Result<FinderWriteOutcome> {
        let decided = crate::backup_protect::DriveGuard::Decided;
        self.queue_local_rename_guarded(target, new_path, was_at, entry_at, decided)
    }

    fn queue_local_rename_guarded(
        &self,
        target: FinderWriteTarget,
        new_path: &str,
        was_at: Option<&(Option<String>, String)>,
        entry_at: Option<&(Option<String>, String)>,
        guard: crate::backup_protect::DriveGuard,
    ) -> anyhow::Result<FinderWriteOutcome> {
        let Some((file_id, item_contract)) = self.start_finder_modify(&target, guard)? else {
            return Ok(ignored_finder_item(&target.filename));
        };
        let row = self.db.get_file(&file_id)?;
        let kind = kind_of(row.as_ref(), &target);
        // Known before the name is sealed: a move that keeps the name needs none, so an item whose name can't be given
        // here moves too.
        let folder_only = self.changes_the_folder_only(&kind, &target, row.as_ref(), item_contract.as_ref());
        let (kind, mut payload) =
            self.metadata_update_payload(&file_id, &target, item_contract.as_ref(), !folder_only)?;
        payload["local_rename"] = serde_json::Value::Bool(true);
        if folder_only {
            payload["name_changed"] = false.into();
            payload["name_encrypted"] = serde_json::Value::Null;
        }
        // S0.4: where the file was, so a safe save can fold back onto it.
        payload["vacated_path"] = row.as_ref().map(|row| row.path.clone()).into();
        payload["vacated_parent_id"] = row.and_then(|row| row.parent_id).into();
        // 0.9.4: and where its entry was, when that was not the row's place.
        if let Some((folder, name)) = was_at {
            payload["vacated_line"] = serde_json::json!({ "parent_id": folder, "name": name });
        }
        let moved = self.move_for_members(&kind, &file_id, target.parent_id.as_deref(), Some(new_path));
        let mut op = self.finder_operation(
            kind.clone(),
            Some(file_id.clone()),
            target.parent_id.clone(),
            Some(target.filename.clone()),
            payload,
            None,
            None,
            item_contract.and_then(|contract| contract.current_object_version_id),
        )?;
        // S0.4: a safe save's rename, new file and delete arrive within this; until then the
        // rename is not sent, and a file at the vacated path waits.
        op.next_retry_at = now_secs() + RENAME_SETTLE_SECS;
        self.owe_members_a_moved_item(moved, &file_id);
        // L15/A14b: a rename or move of an existing item never claims the
        // owner-only copy (it may be foreign or already wrapped).
        match self
            .db
            .enqueue_local_rename(&op, &file_id, new_path, target.parent_id.as_deref(), entry_at)?
        {
            crate::state_db::FinderEnqueue::AcceptsClosed => Err(anyhow::Error::new(AcceptsClosed)),
            crate::state_db::FinderEnqueue::Queued => {
                Ok(FinderWriteOutcome::Queued {
                    op_id: op.op_id,
                    file_id: Some(file_id),
                    kind,
                    ignored: false,
                    message: "queued for encrypted sync".to_string(),
                })
            }
        }
    }

    /// The Files window's rename or move of an item on a Mac: the same op a Finder rename queues (the one the extension's
    /// `QueueFinderModify` makes), with the row moved to `new_path` (and a folder's descendants) in the transaction that
    /// queues it ([`StateDb::enqueue_app_rename`]). Checked as every Finder modify is (a read-only share, the Backups
    /// tree: [`DriveGuard::Check`]). `old_path` is the row's path as stored.
    #[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-support"))), allow(dead_code))]
    pub fn queue_app_rename(
        &self,
        target: FinderWriteTarget,
        old_path: &str,
        new_path: &str,
    ) -> anyhow::Result<FinderWriteOutcome> {
        let Some((file_id, item_contract)) =
            self.start_finder_modify(&target, crate::backup_protect::DriveGuard::Check)?
        else {
            return Ok(ignored_finder_item(&target.filename));
        };
        self.enqueue_placed(target, file_id, item_contract, old_path, new_path, true)
    }

    /// The op and the row's new place, for a change [`Self::queue_app_rename`] or `queue_finder_place` has checked.
    /// `sends_name`: a move that keeps the name does not send it, so a rename made elsewhere meanwhile stays.
    pub(super) fn enqueue_placed(
        &self,
        target: FinderWriteTarget,
        file_id: String,
        item_contract: Option<FileContractState>,
        old_path: &str,
        new_path: &str,
        sends_name: bool,
    ) -> anyhow::Result<FinderWriteOutcome> {
        let row = self.db.get_file(&file_id)?;
        let kind = kind_of(row.as_ref(), &target);
        // Known before the name is sealed: a move that keeps the name needs none, so an item whose name can't be given
        // here moves too.
        let folder_only = self.changes_the_folder_only(&kind, &target, row.as_ref(), item_contract.as_ref());
        let with_name = sends_name && !folder_only;
        let (kind, mut payload) =
            self.metadata_update_payload(&file_id, &target, item_contract.as_ref(), with_name)?;
        payload["local_rename"] = serde_json::Value::Bool(true);
        if !with_name {
            payload["name_changed"] = false.into();
            payload["name_encrypted"] = serde_json::Value::Null;
        }
        // Where the item was, as `queue_local_rename_guarded` records it: a move of a subtree with foreign items is
        // judged against its old parent when the op is sent (`owner_keys/moves.rs`).
        payload["vacated_path"] = row.as_ref().map(|row| row.path.clone()).into();
        let vacated_parent = row.and_then(|row| row.parent_id);
        // L15: said in the reply; the window's question about the folder says it after that.
        let moved = self.move_for_members(&kind, &file_id, target.parent_id.as_deref(), Some(new_path));
        let owner_only = if moved.is_some() {
            None
        } else {
            self.owner_only_move_notice(&file_id, vacated_parent.as_deref(), target.parent_id.as_deref())
        };
        if owner_only.is_some() {
            payload["owner_only"] = serde_json::Value::Bool(true);
            payload["owner_only_in"] = crate::owner_keys::owner_only_in(target.parent_id.as_deref(), &file_id);
        }
        payload["vacated_parent_id"] = vacated_parent.into();
        let op = self.finder_operation(
            kind.clone(),
            Some(file_id.clone()),
            target.parent_id.clone(),
            Some(target.filename.clone()),
            payload,
            None,
            None,
            item_contract.and_then(|contract| contract.current_object_version_id),
        )?;
        self.owe_members_a_moved_item(moved, &file_id);
        match self
            .db
            .enqueue_app_rename(&op, &file_id, old_path, new_path, target.parent_id.as_deref())?
        {
            crate::state_db::FinderEnqueue::AcceptsClosed => Err(anyhow::Error::new(AcceptsClosed)),
            crate::state_db::FinderEnqueue::Queued => {
                Ok(FinderWriteOutcome::Queued {
                    op_id: op.op_id,
                    file_id: Some(file_id),
                    kind,
                    ignored: false,
                    message: owner_only.unwrap_or("queued for encrypted sync").to_string(),
                })
            }
        }
    }

    /// [`Self::start_item_modify`] for a change the sync folder's watcher found or the Files window asks for. `None`:
    /// the name is one that is never sent (`ignored_names.rs`). The item on disk stays as it is. An edit under an
    /// unfinished name the item has already is sent; on a Mac a rename to one is too.
    fn start_finder_modify(
        &self,
        target: &FinderWriteTarget,
        guard: crate::backup_protect::DriveGuard,
    ) -> Result<Option<(String, Option<FileContractState>)>, EngineError> {
        let of_the_account = target.file_id.as_deref().is_some_and(|id| {
            matches!(self.db.get_file(id), Ok(Some(row)) if row.status != crate::state_db::FileStatus::Trashing)
        });
        let the_items_own = (cfg!(target_os = "macos") || target.contents_path.is_some() || of_the_account)
            && is_left_out_only_when_new(&target.filename);
        if !self.is_stopping() && is_ignored_finder_name(&target.filename) && !the_items_own {
            return Ok(None);
        }
        self.start_item_modify(target, guard).map(Some)
    }

    /// What every Finder modify checks first: the file id, and the item's contract when it is shared.
    fn start_item_modify(
        &self,
        target: &FinderWriteTarget,
        guard: crate::backup_protect::DriveGuard,
    ) -> Result<(String, Option<FileContractState>), EngineError> {
        // see `queue_finder_create`'s identical guard.
        if self.is_stopping() {
            return Err(anyhow::anyhow!("engine is stopping; refusing to enqueue a new local write").into());
        }
        let file_id = target
            .file_id
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Finder modify callback did not include a file id"))?;
        let moved = target.parent_id.is_some()
            && self.db.get_file(&file_id)?.is_some_and(|row| row.parent_id.is_some() && row.parent_id != target.parent_id);
        let item_contract = self.ensure_item_allows_shared_write(&file_id, if moved { "move" } else { "modify" })?;
        if guard == crate::backup_protect::DriveGuard::Check {
            self.refuse_protected_drive_change(&file_id, target, item_contract.as_ref())?;
        }
        Ok((file_id, item_contract))
    }

    /// LD-0113 (Amendment 6): a drive surface never queues a rename or move of an item in the Backups
    /// tree, nor a move into it; a content edit is queued as before (spec §6.2). Same name and the
    /// same parent (the row's or its contract's: live rows may leave `parent_id` empty) is a content
    /// edit; so is the same name with a parent this device does not know, which shows no change. A
    /// move is a different parent PATH.
    pub(super) fn refuse_protected_drive_change(
        &self,
        file_id: &str,
        target: &FinderWriteTarget,
        contract: Option<&FileContractState>,
    ) -> Result<(), EngineError> {
        let Some(row) = self.db.get_file(file_id)? else {
            return Ok(());
        };
        let path = row.path.trim_matches('/');
        let (parent_path, leaf) = path.rsplit_once('/').unwrap_or(("", path));
        let renamed = target.filename != leaf;
        let same_parent = target.parent_id == row.parent_id
            || contract.is_some_and(|contract| contract.parent_id == target.parent_id);
        let new_parent = if same_parent {
            Some(parent_path.to_string())
        } else {
            match target.parent_id.as_deref() {
                None => Some(String::new()),
                Some(parent_id) => self
                    .db
                    .get_file(parent_id)?
                    .map(|parent| parent.path.trim_matches('/').to_string()),
            }
        };
        if !renamed && new_parent.as_deref().is_none_or(|new_parent| new_parent == parent_path) {
            return Ok(());
        }
        let mutation = match new_parent.as_deref() {
            Some(new_parent) if new_parent != parent_path => beebeeb_core::backup::Mutation::Move,
            _ => beebeeb_core::backup::Mutation::Rename,
        };
        let new_path = new_parent.map(|new_parent| match new_parent.as_str() {
            "" => target.filename.clone(),
            new_parent => format!("{new_parent}/{}", target.filename),
        });
        let own = crate::backup_protect::own_backups();
        match crate::backup_protect::move_refusal(&self.db, &own, &row.path, mutation, new_path.as_deref()) {
            Some(message) => Err(anyhow::Error::new(crate::backup_protect::DriveChangeRefused { message }).into()),
            None => Ok(()),
        }
    }

    /// A Finder content modify, staged and described: the daemon's own copy of the new
    /// bytes, its size and time, and the upload's metadata. It reads and writes no row:
    /// each entry point decides the base itself. Shared by both modify entry points.
    #[allow(clippy::too_many_arguments)]
    fn prepare_finder_modify(
        &self,
        target: &FinderWriteTarget,
        contents_path: &str,
        contents: Option<&std::fs::File>,
        file_id: &str,
        item_contract: Option<&FileContractState>,
        sealed: Option<&SealedOffice<'_>>,
        record_hash: bool,
    ) -> Result<PreparedFinderModify, EngineError> {
        // A sealed Office save: the staging folder gets the account-bound recovery-snapshot seal of the package, never
        // the package. The seal is bound to the file id the op acts on, so the upload can open it after a restart.
        let sealed_file = match sealed {
            Some(office) => {
                use std::io::{Seek, Write};
                let meta = beebeeb_core::local_seal::SnapshotMeta {
                    base_version: target
                        .base_version_identifier
                        .as_deref()
                        .and_then(|b| b.parse::<i64>().ok())
                        .filter(|b| *b >= 0)
                        .unwrap_or(0),
                    saved_at: now_secs().max(0),
                    kind: office.kind,
                };
                let blob = beebeeb_core::local_seal::seal_recovery_snapshot(
                    &beebeeb_core::kdf::MasterKey::from_bytes(*self.api.master_key()),
                    file_id,
                    &meta,
                    office.bytes,
                )
                .map_err(|_| EngineError::from(anyhow::anyhow!("could not seal the staged save")))?;
                let mut file = tempfile::tempfile().map_err(|e| EngineError::from(anyhow::Error::from(e)))?;
                file.write_all(&blob)
                    .and_then(|()| file.flush())
                    .and_then(|()| file.seek(std::io::SeekFrom::Start(0)).map(|_| ()))
                    .map_err(|e| EngineError::from(anyhow::Error::from(e)))?;
                Some(file)
            }
            None => None,
        };
        let contents = sealed_file.as_ref().or(contents);
        let staged = stage_finder_contents(
            &self.db,
            self.finder_staging_root()?,
            Path::new(contents_path),
            contents,
        )?;
        let staged_path = staged.path().to_string();
        let staged_metadata = std::fs::metadata(&staged_path).ok();
        let size_bytes = staged_metadata.as_ref().map(|m| m.len() as i64).unwrap_or(0);
        let modified_at = staged_metadata
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or_else(now_secs);
        let mime = target
            .content_type
            .as_deref()
            .or_else(|| beebeeb_core::media::guess_mime_type(&target.filename));
        // An item from a share: sealed when it is sent, with the item's key from the share.
        let name_encrypted = match item_contract {
            Some(_) => None,
            None => Some(owned_metadata_for_name(&self.db, self.api.master_key(), file_id, &target.filename, mime)?),
        };
        let mut payload = serde_json::json!({
            "operation": Op::UploadVersion.as_str(),
            "name_encrypted": name_encrypted,
            "content_type": target.content_type,
            "size_bytes": if sealed.is_some() { (size_bytes as u64).saturating_sub(SEAL_OVERHEAD) as i64 } else { size_bytes },
            "base_version_identifier": target.base_version_identifier,
            "uploaded_by": "authenticated_desktop_user",
        });
        if sealed.is_some() {
            payload[STAGED_SEAL_KEY] = serde_json::json!(STAGED_SEAL_OFFICE);
        } else if record_hash && let Ok(hash) = staged.content_hash() {
            // The landing records it as the content this device agrees with the server on.
            payload[CONTENT_SHA256_KEY] = serde_json::json!(hash);
        }
        apply_shared_context(&mut payload, item_contract);
        Ok(PreparedFinderModify {
            staged,
            staged_path,
            size_bytes,
            modified_at,
            payload,
        })
    }

    /// The File Provider modify (spec §8.8; see [`Self::queue_file_provider_create_from`]).
    /// New contents go through one accept transaction that maps the system's base
    /// through the write token (spec §6.1) and queues the upload. A rename or move
    /// carries no content and gets no token.
    ///
    /// The id is resolved first (spec §7.2): a provisional id whose create has landed acts
    /// on the server file, and the reply is presented under the provisional id. An id with
    /// no row and no alias is refused with [`UnknownItem`] before anything is staged, for a
    /// content and a metadata modify alike (§7.3). The item's name is never a reason to leave
    /// the change out: the system reads an answer without an item as "delete it on disk".
    #[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-support"))), allow(dead_code))]
    pub fn queue_file_provider_modify_from(
        &self,
        target: FinderWriteTarget,
        contents: Option<&std::fs::File>,
    ) -> anyhow::Result<FpWrite> {
        self.queue_modify_staging(target, contents, None, true)
    }

    /// [`Self::queue_file_provider_modify_from`] for an Office save: the staged copy is sealed (core's account-bound
    /// recovery-snapshot seal), and the upload of the op opens it as it reads. Needs a target with contents.
    pub(crate) fn queue_office_modify_sealed(
        &self,
        target: FinderWriteTarget,
        office: &SealedOffice<'_>,
    ) -> anyhow::Result<FpWrite> {
        anyhow::ensure!(target.contents_path.is_some(), "a sealed save carries contents");
        self.queue_modify_staging(target, None, Some(office), false)
    }

    /// The viewer-edit save's queueing: `held` is the bytes in a file; `seal_kind` `Some` stages `bytes` sealed instead.
    pub(crate) fn queue_modify_for_save(
        &self,
        target: FinderWriteTarget,
        held: Option<&std::fs::File>,
        bytes: &[u8],
        seal_kind: Option<u8>,
    ) -> anyhow::Result<FpWrite> {
        match seal_kind {
            Some(kind) => self.queue_office_modify_sealed(target, &SealedOffice { bytes, kind }),
            None => self.queue_modify_staging(target, held, None, false),
        }
    }

    fn queue_modify_staging(
        &self,
        mut target: FinderWriteTarget,
        contents: Option<&std::fs::File>,
        sealed: Option<&SealedOffice<'_>>,
        skip_same_content: bool,
    ) -> anyhow::Result<FpWrite> {
        let mut present_as = None;
        if let Some(requested_id) = target.file_id.clone() {
            let (file_id, presented) = self.resolve_provisional(&requested_id, "modify")?;
            if self.db.get_file(&file_id)?.is_none() {
                return Err(anyhow::Error::new(UnknownItem { requested_id }));
            }
            target.file_id = Some(file_id);
            present_as = presented;
        }
        let Some(contents_path) = target.contents_path.clone() else {
            return self.queue_finder_place(target, present_as);
        };
        let (file_id, item_contract) =
            self.start_item_modify(&target, crate::backup_protect::DriveGuard::Check)?;
        // A folder that takes no items does not cost the edit: the file stays where it is, and the reply says so.
        // The bytes are read and copied without the turn: a file of many gigabytes would hold up every other rename and
        // save. The place is looked at again after it.
        let asked_parent = target.parent_id.take();
        let (parent_id, turn) = self.place_of_save(&file_id, asked_parent.clone())?;
        target.parent_id = parent_id;
        // What the save itself leaves as it is: the folder, the name.
        let (keeps_folder, keeps_name) = self.db.get_file(&file_id)?.map_or((false, false), |row| {
            (row.parent_id == asked_parent, display_name_for_path(&row.path) == target.filename)
        });
        drop(turn);
        if skip_same_content
            && sealed.is_none()
            && self.modify_changes_nothing(&file_id, &target, &contents_path, contents)
        {
            // Answered as done: the reply reads the item back from its row, which is the version the system holds.
            tracing::info!(file_id = %file_id, "modify carries the file's own bytes; nothing queued");
            return Ok(FpWrite {
                outcome: FinderWriteOutcome::Queued {
                    op_id: "unchanged".to_string(),
                    file_id: Some(file_id),
                    kind: OperationKind::UploadVersion,
                    ignored: false,
                    message: "unchanged content; nothing to upload".to_string(),
                },
                token: None,
                present_as,
            });
        }
        let mut prepared =
            self.prepare_finder_modify(&target, &contents_path, contents, &file_id, item_contract.as_ref(), sealed, skip_same_content)?;
        self.seam("modify:copied");
        let (parent_id, _turn) = self.place_of_save(&file_id, asked_parent)?;
        target.parent_id = parent_id;
        let row = self.db.get_file(&file_id)?;
        // Renamed or moved while the bytes were copied: a save that does neither itself follows the file.
        if let Some(row) = row.as_ref() {
            if keeps_folder {
                target.parent_id.clone_from(&row.parent_id);
            }
            let name = display_name_for_path(&row.path);
            if keeps_name && name != target.filename {
                target.filename = name;
                if item_contract.is_none() {
                    let mime = target
                        .content_type
                        .as_deref()
                        .or_else(|| beebeeb_core::media::guess_mime_type(&target.filename));
                    let sealed_name =
                        owned_metadata_for_name(&self.db, self.api.master_key(), &file_id, &target.filename, mime)?;
                    prepared.payload["name_encrypted"] = sealed_name.into();
                }
            }
        }
        let from_parent = row.as_ref().and_then(|row| row.parent_id.clone());
        let moved = if from_parent.as_deref() != target.parent_id.as_deref() {
            let to = self.for_members(target.parent_id.as_deref(), None);
            (!to.is_empty()).then(|| (to, from_parent.clone()))
        } else {
            None
        };
        let owner_only = if moved.is_some() {
            None
        } else {
            row.and_then(|row| self.owner_only_move_notice(&file_id, row.parent_id.as_deref(), target.parent_id.as_deref()))
        };
        if owner_only.is_some() {
            prepared.payload["owner_only"] = serde_json::Value::Bool(true);
            prepared.payload["owner_only_in"] = crate::owner_keys::owner_only_in(target.parent_id.as_deref(), &file_id);
        }
        // The system's own hand-over; a save made in the app is a whole one and is sent at once.
        if skip_same_content {
            wait_for_an_unfinished_file(&target.filename, &mut prepared.payload);
        } else {
            // Saved in this app's own editor: a later open tells it from a save another program made (`viewer_staged`).
            prepared.payload["made_in_app"] = serde_json::Value::Bool(true);
        }
        let op_id = uuid::Uuid::new_v4().to_string();
        let metadata_json = serde_json::to_string(&prepared.payload)?;
        let backup_source_key = crate::known_folder::backup_source_key_for_this_device(&target.filename);
        self.owe_members_a_moved_item(moved, &file_id);
        self.seam("accept:before_tx");
        let (accepted, replaced) = self.db.accept_finder_write_superseding(
            &crate::state_db::FinderAccept {
                retire_parked: None,
                op_id: &op_id,
                file_id: &file_id,
                kind: crate::state_db::FinderAcceptKind::Modify {
                    incoming_base: target.base_version_identifier.as_deref(),
                },
                parent_id: target.parent_id.as_deref(),
                target_path: Some(&target.filename),
                metadata_json: &metadata_json,
                payload_path: &prepared.staged_path,
                size_bytes: prepared.size_bytes,
                modified_at: prepared.modified_at,
                backup_source_key: backup_source_key.as_deref(),
                now: now_secs(),
            },
            &|entry, contract| legacy_item_identifiers(entry, contract).to_vec(),
            &self.chain_after,
            Some(&self.superseded()),
        )?;
        self.unlink_released(&replaced);
        let token = match accepted {
            crate::state_db::AcceptOutcome::Queued { token, .. } => token,
            crate::state_db::AcceptOutcome::ParkedAtOnce { token, reason } => {
                log_parked(&op_id, Some(&file_id), reason);
                token
            }
            // The row went between the check above and the accept: refused the same way
            // (§7.3). The staged copy is dropped with `prepared`; nothing was queued. The
            // request named the provisional id it is presented under, else this one.
            crate::state_db::AcceptOutcome::UnknownItem => {
                return Err(anyhow::Error::new(UnknownItem {
                    requested_id: present_as.unwrap_or(file_id),
                }));
            }
            crate::state_db::AcceptOutcome::CopyGone => return Err(anyhow::Error::new(StagedCopyGone)),
            crate::state_db::AcceptOutcome::AcceptsClosed => return Err(anyhow::Error::new(AcceptsClosed)),
            // §7.2: refused; the staged copy is dropped with `prepared`, and nothing was queued.
            crate::state_db::AcceptOutcome::InTrash => return Err(anyhow::Error::new(ItemInTrash)),
            // Delta 3 of desktop#432: after a queued write it may not follow; nothing was queued.
            crate::state_db::AcceptOutcome::BehindAnotherWrite => {
                return Err(anyhow::Error::new(BehindAnotherWrite));
            }
            // A modify retires no parked write (task 2190's "Keep both" is a create).
            crate::state_db::AcceptOutcome::ParkedMoved | crate::state_db::AcceptOutcome::QueuedRetiring { .. } => {
                return Err(anyhow::anyhow!("a modify retires no parked write"));
            }
        };
        prepared.staged.retain();
        super::operations::note_new_contents(&file_id, now_secs());
        // L15/A14b: a version of an existing item never claims the owner-only
        // copy — the item may be foreign or already wrapped. A move into a
        // shared folder does, for an item of the person's own.
        Ok(FpWrite {
            outcome: FinderWriteOutcome::Queued {
                op_id,
                file_id: Some(file_id),
                kind: OperationKind::UploadVersion,
                ignored: false,
                message: owner_only.unwrap_or("queued for encrypted sync").to_string(),
            },
            token: Some(token),
            present_as,
        })
    }

    /// [`Self::queue_file_provider_modify_from`] reading the contents by path.
    #[cfg(any(test, feature = "test-support"))]
    pub fn queue_file_provider_modify(&self, target: FinderWriteTarget) -> anyhow::Result<FpWrite> {
        self.queue_file_provider_modify_from(target, None)
    }

    pub fn queue_finder_delete(
        &self,
        file_id: &str,
        base_version_identifier: Option<String>,
    ) -> anyhow::Result<FinderWriteOutcome> {
        self.queue_finder_delete_guarded(
            file_id,
            base_version_identifier,
            crate::backup_protect::DriveGuard::Check,
            false,
        )
    }

    /// [`Self::queue_finder_delete`] of an item that is deleted for good in Finder, out of the Trash. Only then does a file the account never had go with its last copy (`drop_never_sent_conn`).
    pub fn queue_finder_delete_for_good(
        &self,
        file_id: &str,
        base_version_identifier: Option<String>,
    ) -> anyhow::Result<FinderWriteOutcome> {
        self.queue_finder_delete_guarded(
            file_id,
            base_version_identifier,
            crate::backup_protect::DriveGuard::Check,
            true,
        )
    }

    /// [`Self::queue_finder_delete`] for the Windows watcher, which applied the drive rule itself. It queues the trash
    /// and marks the row, with everything in it, in one transaction: the watcher marks nothing itself.
    pub(crate) fn queue_finder_delete_decided(&self, file_id: &str) -> anyhow::Result<FinderWriteOutcome> {
        // The watcher saw it leave the disk: no Trash of the system's holds it for this account.
        let for_good = cfg!(target_os = "macos");
        self.queue_finder_delete_guarded(file_id, None, crate::backup_protect::DriveGuard::Decided, for_good)
    }

    fn queue_finder_delete_guarded(
        &self,
        file_id: &str,
        base_version_identifier: Option<String>,
        guard: crate::backup_protect::DriveGuard,
        for_good: bool,
    ) -> anyhow::Result<FinderWriteOutcome> {
        // see `queue_finder_create`'s identical guard.
        if self.is_stopping() {
            return Err(anyhow::anyhow!("engine is stopping; refusing to enqueue a new local write"));
        }
        // §7.2 (m-6): a provisional id whose create landed reaches the server file only when
        // the delete's base is that file's held token, the token the create's reply named.
        // Any other base keeps the unknown-item answer below: the system's own resolution of
        // the swap is undocumented, and a delete that does not name our bytes must never
        // trash the person's file.
        if let Some(server_id) = self.db.resolve_alias(file_id)? {
            let held = self
                .db
                .item_presentation(&server_id)?
                .and_then(|presentation| presentation.held)
                .map(|held| held.token());
            if held.is_some() && held == base_version_identifier {
                log_alias_resolved("delete", file_id, &server_id);
                return self.queue_finder_delete_guarded(&server_id, base_version_identifier, guard, for_good);
            }
            log_alias_delete_kept(file_id, &server_id);
            return Ok(FinderWriteOutcome::Ignored {
                message: "the item is already gone from Beebeeb".to_string(),
            });
        }
        // an UNKNOWN item is an idempotent success
        // ("unknown items report success") — the item may have been deleted
        // remotely already, or the replica converged past it. Queueing a
        // doomed server call would retry a guaranteed 404 for hours.
        let item_contract = match self.ensure_item_allows_shared_write(file_id, "delete")? {
            contract if contract.is_none() && self.db.get_file(file_id)?.is_none() => {
                // The id is the request's, from the wire (spec §11 M5).
                let (file_id, id_kind) = wire_id_fields(file_id);
                tracing::info!(file_id, id_kind, "finder delete: unknown item — idempotent success");
                return Ok(FinderWriteOutcome::Ignored {
                    message: "the item is already gone from Beebeeb".to_string(),
                });
            }
            contract => contract,
        };
        // LD-0113 (Amendment 6): a drive surface never queues a trash of an item in the Backups tree.
        if guard == crate::backup_protect::DriveGuard::Check
            && let Some(row) = self.db.get_file(file_id)?
            && let Some(message) = crate::backup_protect::protected_reason(
                &self.db,
                &crate::backup_protect::own_backups(),
                &row.path,
                beebeeb_core::backup::Mutation::Trash,
            )
        {
            return Err(anyhow::Error::new(crate::backup_protect::DriveChangeRefused { message }));
        }
        // Deleted for good with its folder: a file the account never had gets a delete that says so too. Else it goes up at
        // the top level once the account lets go of the folder.
        if for_good && cfg!(target_os = "macos") {
            for inside in self.db.never_sent_inside(file_id)? {
                self.queue_finder_delete_guarded(&inside, None, guard, true)?;
            }
        }
        // A Mac: it is in the Trash already (the system asks again when an answer was lost, or the Trash is emptied). The
        // first delete stays the only one: it alone knows what was in the Trash in a folder before it.
        if cfg!(target_os = "macos")
            && matches!(self.db.get_file(file_id)?, Some(row) if row.status == FileStatus::Trashing)
            && !(for_good && self.db.unsent_trash_is_for_good(file_id, now_secs())?)
        {
            return Ok(FinderWriteOutcome::Ignored {
                message: "the item is in the Trash already".to_string(),
            });
        }
        let mut payload = serde_json::json!({
            "operation": Op::Trash.as_str(),
            "base_version_identifier": base_version_identifier,
        });
        if for_good {
            payload[crate::state_db::FOR_GOOD_KEY] = serde_json::Value::Bool(true);
        }
        apply_shared_context(&mut payload, item_contract.as_ref());
        // The row is `Trashing` in the transaction that queues the trash (audit L4), so
        // the change feed immediately presents the item under the trash
        // container (trash step 2) while the server trash converges, and a
        // failed enqueue leaves the row untouched (nothing hidden without a
        // queued op). What is in a folder goes along: from then on Finder copies
        // out of the Trash and moves nothing, as the server takes it with the folder.
        let row = crate::state_db::QueuedRow::TrashedWithContents { file_id };
        let queued = self
            .enqueue_finder_operation(
                OperationKind::TrashFile,
                Some(file_id.to_string()),
                None,
                None,
                payload,
                None,
                parse_base_version_number(base_version_identifier.as_deref()),
                item_contract
                    .as_ref()
                    .and_then(|contract| contract.current_object_version_id.clone()),
                row,
            )
            .map_err(land_error_to_anyhow)?;
        // Finder reads what is in the folder again now, not at the next tick, which may wait for a connection.
        #[cfg(any(target_os = "macos", test))]
        if matches!(self.db.get_file(file_id), Ok(Some(row)) if row.is_dir()) {
            crate::file_provider_port::tell_finder(crate::file_provider_port::FinderTell {
                working_set: true,
                ids: vec![file_id.to_string()],
                containers: Vec::new(),
            });
        }
        Ok(queued)
    }
}
