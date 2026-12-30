//! `finder_create` — the `EngineBridge` impl for Finder/File Provider creates and their reads (hydrate, thumbnails), split out of `engine_bridge.rs`.

use super::*;

/// W286: hashes the plain bytes as `write_hydrated_from_reader` takes them, so the place's record names what was
/// written without reading it again.
struct HashingReader<R> {
    inner: R,
    hasher: sha2::Sha256,
    bytes: u64,
}

impl<R: std::io::Read> HashingReader<R> {
    fn new(inner: R) -> Self {
        use sha2::Digest;
        Self {
            inner,
            hasher: sha2::Sha256::new(),
            bytes: 0,
        }
    }

    fn finish(self) -> (String, u64) {
        use sha2::Digest;
        (format!("{:x}", self.hasher.finalize()), self.bytes)
    }
}

impl<R: std::io::Read> std::io::Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use sha2::Digest;
        let n = self.inner.read(buf)?;
        self.hasher.update(&buf[..n]);
        self.bytes += n as u64;
        Ok(n)
    }
}

impl EngineBridge {
    /// mac-258: one line per File Provider create the engine queued, so a Finder create that never
    /// reached the engine shows by its absence (mac-255 had none to look for). The kind only: no
    /// name and no id. An ignored create (`ignored_names.rs`) queued nothing and logs nothing.
    /// The IPC create calls it with the engine's answer; the create paths themselves are pinned
    /// (`refusals_3`).
    pub fn log_finder_create_queued(outcome: &FinderWriteOutcome, kind: &'static str) {
        if matches!(outcome, FinderWriteOutcome::Queued { ignored: false, .. }) {
            tracing::info!(kind = %kind, "finder create: queued");
        }
    }

    pub fn queue_finder_create(&self, target: FinderWriteTarget) -> anyhow::Result<FinderWriteOutcome> {
        self.queue_finder_create_from(target, None)
    }

    /// [`Self::queue_finder_create`], reading a file's contents from
    /// `contents` when given: a file the caller already opened and checked
    /// (the macOS handed-over copy, see `ipc_socket::open_staged_contents`).
    /// `target.contents_path` is then only the journal's label for it, and is
    /// never opened.
    pub fn queue_finder_create_from(
        &self,
        target: FinderWriteTarget,
        contents: Option<&std::fs::File>,
    ) -> anyhow::Result<FinderWriteOutcome> {
        let Some(start) = self.start_finder_create(&target)? else {
            return Ok(ignored_finder_item(&target.filename));
        };
        let members = self.for_members(target.parent_id.as_deref(), target.rel_path.as_deref());
        match target.kind {
            FinderWriteItemKind::Folder => {
                let FinderCreateStart {
                    parent_contract,
                    file_id,
                    rel_path,
                } = start;
                let metadata = self.new_item_init_name(&file_id, &target.filename, None)?;
                // Spec §7.2 (final review): an extension's create names its folder by parent
                // only, so the row takes the full relative path under that parent, as every
                // Finder writer does. A caller's own relative path (the watcher's) is kept.
                let row_path = match &target.rel_path {
                    Some(_) => rel_path.clone(),
                    None => self
                        .db
                        .relative_path_under(target.parent_id.as_deref(), &target.filename)?,
                };
                // Write the local folder row + contract synchronously, the same
                // way the File branch writes its `Uploading` row, so a nested
                // child dispatched later in the SAME scan resolves this folder as
                // its parent (`resolve_parent_id_for` reads `files.item_kind`)
                // without waiting for a server `/sync` round-trip. `Local` =
                // present on disk, server CreateFolder op pending in the queue.
                // Spec §7.2 (final review): the row and its parent in one transaction, so no
                // listing sees the new folder without its parent.
                let entry = FileEntry {
                    file_id: file_id.clone(),
                    path: row_path,
                    status: FileStatus::Local,
                    size_bytes: 0,
                    modified_at: now_secs(),
                    content_hash: None,
                    remote_updated_at: 0,
                    // Not persisted by upsert_file; the contract update owns these.
                    parent_id: None,
                    item_kind: ItemKind::Folder,
                };
                let mut payload = serde_json::json!({
                    "operation": Op::CreateFolder.as_str(),
                    "name_encrypted": metadata,
                });
                apply_shared_context(&mut payload, parent_contract.as_ref());
                let owed = self.owe_member_keys(&members, &file_id, crate::owner_keys::publish::Added::Made);
                let mut outcome = self
                    .enqueue_finder_operation(
                        OperationKind::CreateFolder,
                        Some(file_id),
                        target.parent_id.clone(),
                        Some(rel_path),
                        payload,
                        None,
                        None,
                        None,
                        // The row, its contract (`Folder`, under its parent) and the op in one transaction, so a
                        // nested child dispatched later still resolves this folder as its parent, and a refused
                        // create leaves no row.
                        crate::state_db::QueuedRow::New {
                            entry: &entry,
                            parent_id: target.parent_id.as_deref(),
                        },
                    )
                    .map_err(land_error_to_anyhow)?;
                say_it_is_owed(owed, &mut outcome);
                Ok(outcome)
            }
            FinderWriteItemKind::File => {
                let PreparedFinderCreate {
                    file_id,
                    rel_path,
                    staged,
                    staged_path,
                    row,
                    payload,
                    ..
                } = self.prepare_finder_create(&target, contents, start)?;
                let owed = self.owe_member_keys(&members, &file_id, crate::owner_keys::publish::Added::Made);
                let mut outcome = self
                    .enqueue_finder_operation(
                        OperationKind::UploadVersion,
                        Some(file_id),
                        target.parent_id.clone(),
                        // target_path = the FULL relative key, so
                        // defer_local_upload_finalization joins sync_root + this
                        // and finds the nested file on disk to re-stamp it in-sync.
                        Some(rel_path),
                        payload,
                        Some(staged_path),
                        None,
                        None,
                        // Spec §7.2 (final review): the row and its parent in one transaction, as the
                        // landing will write them, so no listing sees a new nested file without its
                        // parent while it is queued; and with the op (audit L4).
                        crate::state_db::QueuedRow::New {
                            entry: &row,
                            parent_id: target.parent_id.as_deref(),
                        },
                    )
                    .map_err(land_error_to_anyhow)?;
                staged.retain();
                say_it_is_owed(owed, &mut outcome);
                Ok(outcome)
            }
        }
    }

    /// What every Finder create checks first, and the ids it gets. `None`: the name is
    /// one that is never sent (`ignored_names.rs`).
    fn start_finder_create(&self, target: &FinderWriteTarget) -> Result<Option<FinderCreateStart>, EngineError> {
        // refuse a brand-new
        // enqueue once this engine has been asked to stop. Both the Windows
        // upload watcher (`watcher::spawn`'s debounce/scan loops) and the
        // macOS/Linux File Provider extension (via `ipc_socket::handle_connection`'s
        // `QueueFinderCreate` dispatch) call this directly, so this single
        // check covers "the watcher" on every platform without needing a
        // separate flag check duplicated in each caller.
        if self.is_stopping() {
            return Err(anyhow::anyhow!("engine is stopping; refusing to enqueue a new local write").into());
        }
        if is_ignored_finder_name(&target.filename) {
            return Ok(None);
        }

        let parent_contract = self.ensure_shared_parent_allows_write(target.parent_id.as_deref())?;
        // Honour a caller-supplied id (task 0811 folder scaffolding writes the
        // local row under a known id and needs the server CreateFolder to reuse
        // it — the server accepts a client `folder_id`). The file path and the
        // legacy IPC always pass `None`, getting a fresh id from core's minter
        // (L13: the class tag is minted with the id, never a bare uuid).
        let file_id = match target.file_id.clone() {
            Some(id) => id,
            None => self.new_item_id_in(target.parent_id.as_deref())?,
        };
        // Full server-relative key for this item: the FULL nested path when the
        // caller supplied one (`docs/a.txt`), else the leaf filename (top-level /
        // legacy IPC). This is stored as the row's `path` AND threaded as the
        // upload's `target_path`, so filter-3, finalize, and delete all key off
        // the same path. `clone` because `filename` is still needed for the
        // server `name` (always the leaf).
        let rel_path = target.rel_path.clone().unwrap_or_else(|| target.filename.clone());
        Ok(Some(FinderCreateStart {
            parent_contract,
            file_id,
            rel_path,
        }))
    }

    /// A Finder file create, staged and described: the daemon's own copy of the bytes,
    /// the row it inserts and the upload's metadata. Shared by both create entry points.
    fn prepare_finder_create(
        &self,
        target: &FinderWriteTarget,
        contents: Option<&std::fs::File>,
        start: FinderCreateStart,
    ) -> Result<PreparedFinderCreate, EngineError> {
        let FinderCreateStart {
            parent_contract,
            file_id,
            rel_path,
        } = start;
        let contents_path = target
            .contents_path
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Finder create file callback did not include contents"))?;
        let staged = stage_finder_contents(
            &self.db,
            self.finder_staging_root()?,
            Path::new(contents_path),
            contents,
        )?;
        let staged_path = staged.path().to_string();
        let size_bytes = std::fs::metadata(&staged_path).map(|m| m.len() as i64).unwrap_or(0);
        let mime = target
            .content_type
            .as_deref()
            .or_else(|| beebeeb_core::media::guess_mime_type(&target.filename));
        let name_encrypted = self.new_item_init_name(&file_id, &target.filename, mime)?;
        let row = FileEntry {
            file_id: file_id.clone(),
            // FULL relative key (e.g. `docs/a.txt`), so a nested file's
            // row is found by `get_file_by_path(full_key)` immediately —
            // not keyed by the leaf, which classify_local_path's filter-3
            // would miss for a nested file → spurious re-upload.
            path: rel_path.clone(),
            status: FileStatus::Uploading,
            size_bytes,
            modified_at: now_secs(),
            content_hash: None,
            remote_updated_at: 0,
            // Not persisted by upsert_file; contract owns these.
            parent_id: None,
            item_kind: ItemKind::File,
        };
        let mut payload = serde_json::json!({
            "operation": Op::CreateFile.as_str(),
            "name_encrypted": name_encrypted,
            "content_type": target.content_type,
            "uploaded_by": "authenticated_desktop_user",
        });
        apply_shared_context(&mut payload, parent_contract.as_ref());
        Ok(PreparedFinderCreate {
            file_id,
            rel_path,
            staged,
            staged_path,
            size_bytes,
            row,
            payload,
        })
    }

    /// The File Provider create (spec §8.8: minting is keyed on the IPC entries, never on
    /// the shared `queue_finder_*`, which the watcher and the upload driver call too).
    /// One accept transaction inserts the row, mints the write token and queues the
    /// upload (spec §8.7 S1.1). A folder carries no content and gets no token.
    #[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-support"))), allow(dead_code))]
    pub fn queue_file_provider_create_from(
        &self,
        target: FinderWriteTarget,
        contents: Option<&std::fs::File>,
    ) -> anyhow::Result<FpWrite> {
        if target.kind == FinderWriteItemKind::Folder {
            return self.queue_finder_create_from(target, contents).map(FpWrite::plain);
        }
        self.queue_file_provider_create_retiring(target, contents, None)
            .map_err(land_error_to_anyhow)?
            .map(|(write, _)| write)
            .ok_or_else(|| anyhow::anyhow!("a create that retires no parked write is never refused as moved"))
    }

    /// Task 2190 ("Keep both", review-169 #3): [`Self::queue_file_provider_create_from`], taking the
    /// place of the parked write `retire` names in the SAME transaction. `Ok(None)`: that write is no
    /// longer decidable at the version shown, nothing was queued, and the copy staged for the create
    /// is removed with its guard. With `retire`, the second value is the parked write's staged copy,
    /// released in the journal, for the caller to unlink. A file only: a folder create goes through
    /// [`Self::queue_file_provider_create_from`], and "Keep both" copies a file.
    pub(super) fn queue_file_provider_create_retiring(
        &self,
        target: FinderWriteTarget,
        contents: Option<&std::fs::File>,
        retire: Option<crate::state_db::RetireParked<'_>>,
    ) -> Result<Option<(FpWrite, Option<String>)>, EngineError> {
        let Some(start) = self.start_finder_create(&target)? else {
            return Ok(Some((FpWrite::plain(ignored_finder_item(&target.filename)), None)));
        };
        let mut prepared = self.prepare_finder_create(&target, contents, start)?;
        let members = self.for_members(target.parent_id.as_deref(), target.rel_path.as_deref());
        if retire.is_none() {
            wait_for_an_unfinished_file(&target.filename, &mut prepared.payload);
        }
        let op_id = uuid::Uuid::new_v4().to_string();
        let metadata_json = serde_json::to_string(&prepared.payload)?;
        let backup_source_key = crate::known_folder::backup_source_key_for_this_device(&prepared.rel_path);
        let owed = self.owe_member_keys(&members, &prepared.file_id, crate::owner_keys::publish::Added::Made);
        self.seam("accept:before_tx");
        let (accepted, replaced) = self.db.accept_finder_write_superseding(
            &crate::state_db::FinderAccept {
                retire_parked: retire,
                op_id: &op_id,
                file_id: &prepared.file_id,
                kind: crate::state_db::FinderAcceptKind::Create { row: &prepared.row },
                parent_id: target.parent_id.as_deref(),
                // The FULL relative key, as the Finder create queues it.
                target_path: Some(&prepared.rel_path),
                metadata_json: &metadata_json,
                payload_path: &prepared.staged_path,
                size_bytes: prepared.size_bytes,
                modified_at: prepared.row.modified_at,
                backup_source_key: backup_source_key.as_deref(),
                now: now_secs(),
            },
            &|entry, contract| legacy_item_identifiers(entry, contract).to_vec(),
            &crate::write_token::ChainAfter::Any,
            Some(&self.superseded()),
        )?;
        self.unlink_released(&replaced);
        let (token, released) = match accepted {
            crate::state_db::AcceptOutcome::Queued { token, .. } => (token, None),
            crate::state_db::AcceptOutcome::QueuedRetiring { token, released } => (token, released),
            crate::state_db::AcceptOutcome::ParkedAtOnce { token, reason } => {
                log_parked(&op_id, Some(&prepared.file_id), reason);
                (token, None)
            }
            crate::state_db::AcceptOutcome::ParkedMoved => return Ok(None),
            crate::state_db::AcceptOutcome::UnknownItem => {
                return Err(anyhow::anyhow!("a create always inserts its row").into());
            }
            crate::state_db::AcceptOutcome::InTrash => {
                return Err(anyhow::anyhow!("a create is never refused as in the trash").into());
            }
            crate::state_db::AcceptOutcome::BehindAnotherWrite => {
                return Err(anyhow::anyhow!("a create follows no queued write").into());
            }
            crate::state_db::AcceptOutcome::CopyGone => return Err(anyhow::Error::new(StagedCopyGone).into()),
            crate::state_db::AcceptOutcome::AcceptsClosed => return Err(anyhow::Error::new(AcceptsClosed).into()),
        };
        prepared.staged.retain();
        super::operations::note_new_contents(&prepared.file_id, now_secs());
        // L15/A14b: a create under a shared folder stays owner-only.
        let notice = self.owner_only_notice(Some(&prepared.file_id), target.parent_id.as_deref());
        let mut outcome = FinderWriteOutcome::Queued {
            op_id,
            file_id: Some(prepared.file_id),
            kind: OperationKind::UploadVersion,
            ignored: false,
            message: notice.unwrap_or("queued for encrypted sync").to_string(),
        };
        say_it_is_owed(owed, &mut outcome);
        Ok(Some((
            FpWrite {
                outcome,
                token: Some(token),
                present_as: None,
            },
            released,
        )))
    }

    /// A create with `.deletionConflicted` (spec §7.2, I-1): the system could not apply our
    /// delete of the template's item because the person edited it. Resolved through the alias
    /// (P→S), or a live row with the template's id, it is a content modify of that row,
    /// replied under the provider's identifier, S (`REPL.h:438-443`), so the system's reuse
    /// rule replaces item S on disk with the edited file. Otherwise an ordinary create.
    #[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-support"))), allow(dead_code))]
    pub fn queue_file_provider_deletion_conflicted_create(
        &self,
        target: FinderWriteTarget,
        template_identifier: Option<String>,
        template_content_version: Option<String>,
        contents: Option<&std::fs::File>,
    ) -> anyhow::Result<FpWrite> {
        let resolved = match template_identifier.as_deref() {
            Some(id) => match self.db.get_file(id)? {
                Some(row) => Some(row),
                None => match self.db.resolve_alias(id)? {
                    Some(server_id) => {
                        log_alias_resolved("deletion_conflicted_create", id, &server_id);
                        self.db.get_file(&server_id)?
                    }
                    None => None,
                },
            },
            None => None,
        };
        match resolved {
            // A content modify of S. Only a file has content to modify.
            Some(row)
                if row.status != FileStatus::Trashing
                    && row.item_kind == ItemKind::File
                    && target.kind == FinderWriteItemKind::File =>
            {
                self.queue_file_provider_modify_from(
                    FinderWriteTarget {
                        file_id: Some(row.file_id),
                        parent_id: target.parent_id,
                        filename: target.filename,
                        rel_path: None,
                        kind: FinderWriteItemKind::File,
                        contents_path: target.contents_path,
                        content_type: target.content_type,
                        base_version_identifier: template_content_version,
                    },
                    contents,
                )
            }
            // No alias and no row (a file deleted elsewhere: the edit becomes a new file), or a
            // row going to the trash (the edit must not follow it there): an ordinary create.
            _ => self.queue_file_provider_create_from(target, contents),
        }
    }

    /// §7.2: the id a request under `id` acts on, and the id its reply is presented under. A
    /// live row with `id` is acted on as is; otherwise an alias sends a provisional id to the
    /// server id its create landed as, presented under `id`. An id with neither is returned
    /// as is, for the caller to refuse or to let fail.
    #[cfg_attr(not(any(unix, any(test, feature = "test-support"))), allow(dead_code))]
    pub fn resolve_provisional(&self, id: &str, request: &'static str) -> anyhow::Result<(String, Option<String>)> {
        if self.db.get_file(id)?.is_some() {
            return Ok((id.to_string(), None));
        }
        match self.db.resolve_alias(id)? {
            Some(server_id) => {
                log_alias_resolved(request, id, &server_id);
                Ok((server_id, Some(id.to_string())))
            }
            None => Ok((id.to_string(), None)),
        }
    }

    /// §7.4: a fetch of an item whose held write is queued is served from that write's
    /// staged bytes, the bytes its token names, and never reaches the server; otherwise
    /// from the server, as before. A write that has parked with its copy gone is the one
    /// exception: nothing local can serve it, so the server's version is fetched.
    #[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-support"))), allow(dead_code))]
    pub async fn serve_hydrate(
        &self,
        id: &str,
        dest: &Path,
        allowed_roots: &[&Path],
        progress: Option<&HydrateProgressFn>,
    ) -> anyhow::Result<HydrateSource> {
        if !hydrate_dest_is_allowed(dest, allowed_roots) {
            return Err(anyhow::anyhow!("hydrate destination is not within an allowed root"));
        }
        let (file_id, _) = self.resolve_provisional(id, "hydrate")?;
        // A copy that is gone at the open is decided once more. If the landing unlinked it, the
        // write is no longer queued and the server has its bytes (§7.4, 4b). A write that is
        // still queued is never fetched from the server, which holds only the previous version:
        // with its copy missing, the fetch fails (`QueuedCopyMissing`), and the system retries.
        // A write that has parked never leaves the queue by itself and
        // its copy cannot come back, so that retry would never end. Its fetch goes to the
        // server for the current version, and the item keeps the parked status (§9.1).
        let mut copy_missing = false;
        for _ in 0..2 {
            let Some((op_id, write_id, path, parked, sealed)) = self.db.queue_fetch_source(&file_id)? else {
                copy_missing = false;
                break;
            };
            self.seam("hydrate:before_open");
            let mut staged_file = match std::fs::File::open(&path) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && parked => {
                    copy_missing = false;
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    copy_missing = true;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            // W286: a sealed Office save is opened in memory and the place gets its plain document, as every other
            // file there; plaintext lives only in memory until the write and at `dest` after it. If the copy does
            // not open (a lock, a wrong hash) the error goes back and the system asks again: never the sealed bytes.
            let (hash, bytes, hashed) = if sealed {
                drop(staged_file);
                let Some(op) = self.db.get_operation(&op_id)? else {
                    // The write left the queue while the fetch was being decided: ask again, the server has it.
                    copy_missing = false;
                    break;
                };
                let staged_hash = self.db.staged_payload_hash(&path)?;
                let plain = self.open_sealed_office(&op, Path::new(&path), staged_hash.as_deref())?;
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut reader = HashingReader::new(std::io::Cursor::new(&plain[..]));
                let bytes = write_hydrated_from_reader(dest, allowed_roots, &mut reader)?;
                let (hash, hashed) = reader.finish();
                (hash, bytes, hashed)
            } else {
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut reader = HashingReader::new(&mut staged_file);
                let bytes = write_hydrated_from_reader(dest, allowed_roots, &mut reader)?;
                let (hash, hashed) = reader.finish();
                (hash, bytes, hashed)
            };
            // W286: the bytes are at `dest`: one place_writes record for the file with this write id and the SHA-256
            // and size hashed while writing, so the landing finds its copy was the place's.
            let fetched = crate::state_db::PlaceWrite {
                file_id: file_id.clone(),
                write_id: write_id.clone(),
                hash,
                payload_path: path.clone(),
                size_bytes: i64::try_from(hashed).unwrap_or(i64::MAX),
                modified_at: now_secs(),
            };
            self.db.record_place_write_fetched(&fetched)?;
            // Recorded as the server path records it, so the sign-out sweep finds a
            // copy written outside the hydrate cache.
            self.record_hydrated_destination(&file_id, dest)?;
            if let Some(progress) = progress {
                progress(bytes, bytes);
            }
            log_hydrate_served(&file_id, HydrateSource::Queue);
            return Ok(HydrateSource::Queue);
        }
        if copy_missing {
            return Err(anyhow::Error::new(QueuedCopyMissing));
        }
        // Dm-71: one download in flight per file. A fetch that starts while another of the same file runs (the
        // system's own fetch of a kept file, and Finder opening it meanwhile) waits for that one, says its progress
        // and copies its finished file: it asks the server for nothing.
        let lead = loop {
            match FinderFetch::join(&self.db, &file_id) {
                FinderFetch::Lead(lead) => break lead,
                FinderFetch::Follow(follow) => {
                    let so_far = || self.transfers.get(&file_id).map(|t| (t.done, t.total));
                    // The leader failed or its caller went away: start over (as the next leader, or behind one).
                    let Some((copy, done)) = follow.wait(so_far, progress).await else {
                        continue;
                    };
                    // Gone since it was handed over: start over.
                    let Ok(mut held) = std::fs::File::open(&copy) else {
                        continue;
                    };
                    if let Some(parent) = dest.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    let bytes = write_hydrated_from_reader(dest, allowed_roots, &mut held)?;
                    drop(done);
                    if let Some(progress) = progress {
                        progress(bytes, bytes);
                    }
                    log_hydrate_served(&file_id, HydrateSource::Copy);
                    return Ok(HydrateSource::Copy);
                }
            }
        };
        // Dm-68: a copy of the current version's bytes this device already holds (a file the engine fetched into the
        // state folder: before dm-71 every kept file on a Mac, still a kept file's new version) serves the system's
        // fetch, so nothing is downloaded a second time. Anything else (no copy, another version, bytes that differ)
        // goes to the server.
        if let Some(copy) = self.current_copy_on_this_device(&file_id, dest) {
            // Gone since it was looked at: the server has it.
            if let Ok(mut held) = std::fs::File::open(&copy) {
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let bytes = write_hydrated_from_reader(dest, allowed_roots, &mut held)?;
                if let Some(progress) = progress {
                    progress(bytes, bytes);
                }
                lead.hand_over(dest).await;
                log_hydrate_served(&file_id, HydrateSource::Copy);
                return Ok(HydrateSource::Copy);
            }
        }
        // The one download. Its progress goes to the caller and (inside the hydrate) to the transfer board, which the
        // Available offline row and a fetch waiting behind this one read; its end makes the row `Local`.
        self.hydrate_for_finder(&file_id, dest, allowed_roots, progress).await?;
        lead.hand_over(dest).await;
        log_hydrate_served(&file_id, HydrateSource::Server);
        Ok(HydrateSource::Server)
    }

    /// Dm-68: the copy of `file_id` this device holds outside the system's own (where a hydrate recorded it,
    /// `record_hydrated_destination`), when it is exactly the current version's content: the row is `Local`, the
    /// agreed content is recorded for the current version, and the bytes there hash to it. `None` for anything less
    /// (and for `dest` itself): never a guess, the server is asked then.
    #[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-support"))), allow(dead_code))]
    fn current_copy_on_this_device(&self, file_id: &str, dest: &Path) -> Option<PathBuf> {
        let entry = self.db.get_file(file_id).ok().flatten()?;
        if entry.status != FileStatus::Local || entry.is_dir() {
            return None;
        }
        let contract = self.db.get_file_contract_state(file_id).ok().flatten()?;
        let (copy, agreed) = (PathBuf::from(contract.cache_path?), contract.local_hash?);
        if contract.local_base_version != contract.current_version || copy == dest {
            return None;
        }
        if self.db.sync_folder_upload_queued(file_id).unwrap_or(true) {
            return None;
        }
        if !std::fs::symlink_metadata(&copy).is_ok_and(|meta| meta.is_file()) {
            return None;
        }
        (cached_sha256_file_hex(file_id, &copy).ok()? == agreed).then_some(copy)
    }

    /// A Finder thumbnail (spec §5.6, §7.2): through the alias, and never while the item's
    /// held write is queued, nor after its landing until that version's thumbnails are
    /// uploaded (the safe default: a per-item error, and nothing asked of the server).
    #[cfg_attr(not(any(unix, any(test, feature = "test-support"))), allow(dead_code))]
    pub async fn finder_thumbnail(&self, id: &str, variant: &str) -> anyhow::Result<Zeroizing<Vec<u8>>> {
        let (file_id, _) = self.resolve_provisional(id, "thumbnail")?;
        // The queue first, then the mark. A landing sets the mark before it commits the op's
        // removal and clears it only after the upload, so a request that finds the write no
        // longer queued finds the mark. Read the other way round, a landing between the two
        // reads served the previous version's thumbnail under the new token.
        let queued = self
            .db
            .item_presentation(&file_id)?
            .is_some_and(|presentation| presentation.held_write_queued);
        self.seam("thumbnail:between_reads");
        let marked = self.thumbnails_pending(&file_id);
        if queued || marked {
            return Err(anyhow::Error::new(ThumbnailNotYet));
        }
        self.fetch_thumbnail_to_memory(&file_id, variant).await
    }
}

/// A create whose key is owed to the members of a shared folder: the answer no longer says that only the owner can
/// open it.
fn say_it_is_owed(owed: bool, outcome: &mut FinderWriteOutcome) {
    if owed && let FinderWriteOutcome::Queued { message, .. } = outcome {
        *message = "queued for encrypted sync".to_string();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_db::{FileEntry, FileStatus, ItemKind, LandingInput, PlaceWrite, StateDb};

    const KEY: [u8; 32] = [171u8; 32];
    const FILE: &str = "44a1b0e4-52b5-4c8a-9d1e-1f2a3b4c5d6e";

    fn bridge() -> (tempfile::TempDir, EngineBridge) {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(StateDb::open(dir.path().join("state.db")).unwrap());
        let api = Arc::new(crate::api_client::ApiClient::new(
            "http://127.0.0.1:9".into(),
            "token".into(),
            KEY,
        ));
        (dir, EngineBridge::new(&crate::identity::TEST, db, api))
    }

    /// A row of a file whose version 1 is at the place, with `write_id` queued for its staged copy at `path`.
    fn seed_save(bridge: &EngineBridge, write_id: &str, path: &str, metadata: Option<serde_json::Value>) {
        bridge
            .db
            .upsert_file_with_contract(
                &FileEntry {
                    file_id: FILE.into(),
                    path: "notes.txt".into(),
                    status: FileStatus::Local,
                    size_bytes: 10,
                    modified_at: 1_700_000_000,
                    content_hash: None,
                    remote_updated_at: 1,
                    parent_id: None,
                    item_kind: ItemKind::File,
                },
                |contract| {
                    contract.current_version = 1;
                    contract.local_base_version = 1;
                    contract.local_hash = Some("agreed-v1".into());
                    contract.item_kind = ItemKind::File;
                },
            )
            .unwrap();
        let metadata_sql = match metadata.map(|value| value.to_string()) {
            Some(raw) => format!("'{raw}'"),
            None => "NULL".to_string(),
        };
        bridge
            .db
            .test_execute(&format!(
                "UPDATE files SET held_write_id = '{write_id}' WHERE file_id = '{FILE}';"
            ))
            .unwrap();
        bridge
            .db
            .test_execute(&format!(
                "INSERT INTO operation_queue (op_id, kind, file_id, write_id, payload_path, metadata_json) \
                 VALUES ('op-1', 'upload_version', '{FILE}', '{write_id}', '{path}', {metadata_sql})"
            ))
            .unwrap();
    }

    fn land(bridge: &EngineBridge, write_id: &str, produced_version: i64) -> crate::state_db::LandingOutcome {
        let input = LandingInput {
            op_id: "op-1",
            claim_id: None,
            write_id: Some(write_id),
            local_file_id: FILE,
            server_file_id: FILE,
            target_path: Some("notes.txt"),
            parent_id: None,
            landed_base: Some(1),
            produced_version,
            produced_object_version_id: "obj-v2",
            size_bytes: 10,
            content_type: Some("text/plain"),
            mime_type: None,
            completed_payload: Some("unused"),
            completed_payload_hash: None,
            // As a macOS Finder save that the system did not hand over: the landing learns the place only from the
            // record the fetch wrote.
            place_written: false,
            finalization: None,
            now: 1_700_000_100,
        };
        let rekey = |op: &crate::state_db::PendingOperation,
                     _: &str|
         -> std::result::Result<Option<String>, crate::state_db::StateDbError> {
            Ok(op.metadata_json.clone())
        };
        bridge.db.apply_landing(&input, &rekey).unwrap().expect("the op lands")
    }

    /// A stored zip of one small entry, so the bytes at the place open as a zip: local header, central directory, end
    /// of central directory.
    fn zip_of(name: &[u8], body: &[u8]) -> Vec<u8> {
        let mut z = Vec::new();
        let crc: u32 = {
            let mut c = 0xFFFF_FFFFu32;
            for &b in body {
                c ^= b as u32;
                for _ in 0..8 {
                    c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
                }
            }
            !c
        };
        let n = name.len() as u16;
        let len = body.len() as u32;
        z.extend_from_slice(b"PK\x03\x04\x14\x00\x00\x00\x08\x00\x00\x00\x00\x00");
        z.extend_from_slice(&crc.to_le_bytes());
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(name);
        z.extend_from_slice(body);
        let cd_offset = z.len() as u32;
        z.extend_from_slice(b"PK\x01\x02\x14\x00\x14\x00\x00\x00\x08\x00\x00\x00\x00\x00");
        z.extend_from_slice(&crc.to_le_bytes());
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(&cd_offset.to_le_bytes());
        z.extend_from_slice(name);
        let cd_size = (z.len() as u32) - cd_offset;
        z.extend_from_slice(b"PK\x05\x06\x00\x00\x00\x00");
        z.extend_from_slice(&1u16.to_le_bytes());
        z.extend_from_slice(&1u16.to_le_bytes());
        z.extend_from_slice(&cd_size.to_le_bytes());
        z.extend_from_slice(&cd_offset.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z
    }

    /// W286: a waiting text save is fetched from its staged copy, the place's record names what was written, and the
    /// landing knows the place held that save: the row is not behind.
    #[tokio::test]
    async fn a_waiting_text_save_is_fetched_and_its_landing_leaves_the_row_not_behind() {
        let (dir, bridge) = bridge();
        let staged = dir.path().join("staged-text");
        std::fs::write(&staged, b"queued text").unwrap();
        seed_save(&bridge, "w1", &staged.to_string_lossy(), None);
        let dest = dir.path().join("place").join("notes.txt");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        assert_eq!(
            bridge.serve_hydrate(FILE, &dest, &[dir.path()], None).await.unwrap(),
            HydrateSource::Queue
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"queued text");
        let write = bridge.db.place_write(FILE).unwrap().unwrap();
        assert_eq!(write.write_id, "w1");
        assert_eq!(write.hash, crate::engine_bridge::sha256_hex(b"queued text"));
        assert_eq!(write.size_bytes, 11);
        assert!(bridge.db.list_dead_place_writes().unwrap().is_empty(), "its op is queued");
        let outcome = land(&bridge, "w1", 2);
        assert!(outcome.place_held_the_write);
        assert_eq!(bridge.db.place_write(FILE).unwrap(), None, "the landing took the record");
        let contract = bridge.db.get_file_contract_state(FILE).unwrap().unwrap();
        assert_eq!(contract.local_base_version, 2, "the place is the version that landed");
        assert_eq!(
            contract.local_hash.as_deref(),
            Some(crate::engine_bridge::sha256_hex(b"queued text").as_str())
        );
    }

    /// W286: a sealed Office save is fetched as the plain document (a zip at the place), its landing knows the copy,
    /// and the record holds the plain hash, never the sealed bytes.
    #[tokio::test]
    async fn a_waiting_sealed_office_save_is_fetched_as_the_plain_zip_it_is() {
        let plain = zip_of(b"word/document.xml", b"<w:document/>");
        assert!(plain.starts_with(b"PK\x03\x04"));

        let (dir, bridge) = bridge();
        let sealed = beebeeb_core::local_seal::seal_recovery_snapshot(
            &beebeeb_core::kdf::MasterKey::from_bytes(KEY),
            FILE,
            &beebeeb_core::local_seal::SnapshotMeta {
                base_version: 1,
                saved_at: 1_700_000_000,
                kind: 1,
            },
            &plain,
        )
        .unwrap();
        assert_ne!(sealed, plain);
        let staged = dir.path().join("staged-sealed");
        std::fs::write(&staged, &sealed).unwrap();
        bridge
            .db
            .track_staged_payload(&staged.to_string_lossy(), None, false)
            .unwrap();
        bridge
            .db
            .set_staged_payload_hash(&staged.to_string_lossy(), &crate::engine_bridge::sha256_hex(&sealed))
            .unwrap();
        seed_save(
            &bridge,
            "w1",
            &staged.to_string_lossy(),
            Some(serde_json::json!({"staged_seal": "office-v1"})),
        );
        let dest = dir.path().join("place").join("notes.docx");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        assert_eq!(
            bridge.serve_hydrate(FILE, &dest, &[dir.path()], None).await.unwrap(),
            HydrateSource::Queue
        );
        let at_place = std::fs::read(&dest).unwrap();
        assert_eq!(at_place, plain, "the place holds the plain document, not the sealed copy");
        assert!(at_place.starts_with(b"PK\x03\x04"), "a zip that opens");
        assert!(at_place.windows(4).any(|w| w == b"PK\x01\x02"));
        assert!(at_place.windows(4).any(|w| w == b"PK\x05\x06"));
        let write = bridge.db.place_write(FILE).unwrap().unwrap();
        assert_eq!(
            write.hash,
            crate::engine_bridge::sha256_hex(&plain),
            "the plain document's hash"
        );
        assert_eq!(write.size_bytes, plain.len() as i64);
        let outcome = land(&bridge, "w1", 2);
        assert!(outcome.place_held_the_write);
        let contract = bridge.db.get_file_contract_state(FILE).unwrap().unwrap();
        assert_eq!(contract.local_base_version, 2);
        assert_eq!(
            contract.local_hash.as_deref(),
            Some(crate::engine_bridge::sha256_hex(&plain).as_str())
        );
    }

    /// W286: a sealed copy that does not open (a wrong hash) goes back as an error and nothing is written to the
    /// place: the system asks again, and the sealed bytes never arrive there.
    #[tokio::test]
    async fn a_sealed_copy_that_does_not_open_leaves_the_place_untouched() {
        let (dir, bridge) = bridge();
        let sealed = b"not a recovery snapshot".to_vec();
        let staged = dir.path().join("staged-bad");
        std::fs::write(&staged, &sealed).unwrap();
        bridge
            .db
            .set_staged_payload_hash(&staged.to_string_lossy(), &crate::engine_bridge::sha256_hex(&sealed))
            .unwrap();
        seed_save(
            &bridge,
            "w1",
            &staged.to_string_lossy(),
            Some(serde_json::json!({"staged_seal": "office-v1"})),
        );
        let dest = dir.path().join("place").join("notes.docx");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        let result = bridge.serve_hydrate(FILE, &dest, &[dir.path()], None).await;
        assert!(result.is_err());
        assert!(!dest.exists(), "never the sealed bytes");
        assert_eq!(bridge.db.place_write(FILE).unwrap(), None, "no record before bytes are there");
    }

    /// W286: a second save between the fetch and the landing leaves the row behind, as now: the place's record names
    /// the later write, so the earlier landing does not take it as the place's bytes.
    #[tokio::test]
    async fn a_second_save_between_the_fetch_and_the_landing_leaves_the_row_behind() {
        let (dir, bridge) = bridge();
        let staged = dir.path().join("staged-text");
        std::fs::write(&staged, b"first save").unwrap();
        seed_save(&bridge, "w1", &staged.to_string_lossy(), None);
        let dest = dir.path().join("place").join("notes.txt");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        bridge.serve_hydrate(FILE, &dest, &[dir.path()], None).await.unwrap();
        // A later save replaced the place's record before w1's landing.
        assert!(
            bridge
                .db
                .record_place_write_fetched(&PlaceWrite {
                    file_id: FILE.into(),
                    write_id: "w2".into(),
                    hash: crate::engine_bridge::sha256_hex(b"second save"),
                    payload_path: staged.to_string_lossy().into_owned(),
                    size_bytes: 11,
                    modified_at: 1_700_000_050,
                })
                .unwrap()
        );
        let outcome = land(&bridge, "w1", 2);
        assert!(!outcome.place_held_the_write);
        let contract = bridge.db.get_file_contract_state(FILE).unwrap().unwrap();
        assert_eq!(contract.local_base_version, 1, "the place stays at its own version: behind");
        assert_eq!(
            bridge.db.place_write(FILE).unwrap().unwrap().write_id,
            "w2",
            "the later save's record stays"
        );
    }
}
