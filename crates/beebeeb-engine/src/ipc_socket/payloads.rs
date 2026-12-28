//! `payloads` items split out of `ipc_socket.rs`.

use super::*;

pub fn file_entry_payload_for_db(
    db: &crate::state_db::StateDb,
    entry: &crate::state_db::FileEntry,
    parent_identifier: &str,
) -> FileProviderItemPayload {
    // Spec §5.3: the row and the queue come from ONE read, so the predicate never
    // sees a row from before a landing beside a queue from after it.
    let read = db.item_presentation(&entry.file_id);
    file_entry_payload_from_read(db, entry, parent_identifier, read, None, None, None, None, None)
}

/// mac-261: the payload of a row a listing read together with its presentation, child count and parent
/// status (`StateDb::fp_container_rows`), so building it takes no further lock for a row outside Backups.
pub(super) fn file_entry_payload_from_listed(
    db: &crate::state_db::StateDb,
    row: &crate::state_db::fp_listing::FpListedRow,
    parent_identifier: &str,
    tree: &crate::backup_protect::BackupsTree,
    shared: super::shared_items::SharedView,
) -> FileProviderItemPayload {
    file_entry_payload_from_read(
        db,
        &row.entry,
        parent_identifier,
        Ok(Some(row.presentation.clone())),
        row.child_count,
        Some(row.parent_trashing),
        Some(tree),
        Some(shared),
        Some(row.send_trouble),
    )
}

/// The one payload builder. The `known` arguments are what a listing already read; `None` reads them here.
#[allow(clippy::too_many_arguments)]
fn file_entry_payload_from_read(
    db: &crate::state_db::StateDb,
    entry: &crate::state_db::FileEntry,
    parent_identifier: &str,
    read: rusqlite::Result<Option<crate::state_db::ItemPresentation>>,
    known_child_count: Option<i64>,
    known_parent_trashing: Option<bool>,
    known_tree: Option<&crate::backup_protect::BackupsTree>,
    known_shared: Option<super::shared_items::SharedView>,
    known_trouble: Option<Option<crate::state_db::SendTrouble>>,
) -> FileProviderItemPayload {
    builder_seam();
    // §9.1: a Finder upload that has not parked keeps the item writable and not evictable
    // (ITEM.h:531-533). A Trashing row keeps its trash presentation (m-8).
    let shown;
    let entry = match &read {
        Ok(Some(p)) if p.unparked_finder_upload && entry.status != crate::state_db::FileStatus::Trashing => {
            shown = crate::state_db::FileEntry {
                status: crate::state_db::FileStatus::Uploading,
                ..entry.clone()
            };
            &shown
        }
        _ => entry,
    };
    if read.is_ok() {
        presentation_read_ok(&mut presentation_warned(), &entry.file_id);
    }
    // The contract, read again on its own when the read above failed.
    let mut read_alone = None;
    let mut payload = match &read {
        Ok(Some(p)) => file_entry_payload(entry, &p.contract, parent_identifier),
        Ok(None) => file_entry_payload_without_contract(entry, parent_identifier),
        Err(error) => {
            // A failed read (a SQLite error, or a held write without its base) is
            // presented as round 3 did, from the contract alone, with the capabilities
            // kept. When the row holds a write token, the numeric content version this
            // gives is not the one the system holds, so the system reads it as a content
            // change and fetches the item again (ITEM.h:93-95). That fetch is served from
            // the queued write's staged copy, or, once the write landed, from the server's
            // same bytes (spec §7.4): an extra fetch, never other bytes. The held columns
            // alone are not a fallback: without the queue they cannot tell a write that is
            // queued or landed here from one a remote change has replaced, and naming the
            // token for that one would hide the remote change. A fixed category only: the
            // error can carry a path (spec §11). Once per item and kind of failure per
            // interval, with how many were held back.
            let kind = crate::engine_bridge::error_category(error);
            let due = presentation_warn_due(
                &mut presentation_warned(),
                &entry.file_id,
                kind,
                std::time::Instant::now(),
            );
            if let Some(held_back) = due {
                tracing::warn!(
                    file_id = %entry.file_id,
                    category = "presentation_read_failed",
                    kind,
                    held_back,
                    "item presented from its contract alone"
                );
            }
            read_alone = db.get_file_contract_state(&entry.file_id).ok().flatten();
            match &read_alone {
                Some(contract) => file_entry_payload(entry, contract, parent_identifier),
                // Whose it is could not be read: its own folder, and nothing to change until it can.
                None => {
                    let folder = entry.parent_id.as_deref().unwrap_or(parent_identifier);
                    let mut payload = file_entry_payload_without_contract(entry, folder);
                    if super::shared_items::IN_FINDER {
                        payload.capabilities &= CAP_READ;
                    }
                    payload
                }
            }
        }
    };
    if let Ok(Some(p)) = &read {
        // Rule 1: the bytes the system holds keep the name their write was given,
        // while that write is queued or is what the server holds now.
        match crate::write_token::held_token(
            p.held.as_ref(),
            p.held_write_queued,
            p.contract.current_version,
            p.contract.current_object_version_id.as_deref(),
        ) {
            Some(token) => payload.content_version = Some(token),
            None => {
                // Housekeeping only; correctness comes from the predicate. Guarded by
                // the write this read saw, so a token set since is never cleared.
                if let Some(held) = &p.held {
                    let _ = db.clear_held_if(&entry.file_id, &held.write_id);
                }
            }
        }
    }
    // Task 1697: real dates + child count, stamped where the DB is at hand.
    // `modified_at` conflates "server updated_at" and "conflict detected at"
    // (see the FileEntry doc comment) but is the best mtime the daemon has.
    payload.modified_at = Some(entry.modified_at.max(entry.remote_updated_at));
    if payload.created_at.is_none() {
        payload.created_at = payload.modified_at;
    }
    if entry.is_dir() {
        payload.child_item_count = Some(match known_child_count {
            Some(count) => count,
            None => db.child_item_count(&entry.file_id).unwrap_or(0),
        });
    }
    // Task 1698 (trash ruling): a Trashing row that is TOP of trash (its
    // parent row is not itself Trashing) is presented under the SYSTEM trash
    // container, wherever it used to live. Children of a trashed folder keep
    // their real parent so the trash view mirrors the server trash's shape.
    if entry.status == crate::state_db::FileStatus::Trashing
        && !known_parent_trashing.unwrap_or_else(|| parent_row_is_trashing(db, entry))
    {
        payload.parent_identifier = FP_TRASH_APPLE.to_string();
        // The person may put it back: a move out of the Trash restores it. Not what somebody shared, which is in its
        // owner's Trash, and not what is in a folder in the Trash: that comes back with its folder. macOS moves a
        // folder only when the folder itself may be written, so this one may; what is in it stays read only.
        if matches!(&read, Ok(Some(p)) if p.contract.namespace == crate::state_db::Namespace::MyFiles) {
            payload.capabilities |= CAP_REPARENT;
            if entry.is_dir() {
                payload.capabilities |= CAP_WRITE;
            }
        }
    }
    // What the account never had can be deleted for good from here: nothing but this Mac has it, and an item there is no
    // room for would otherwise stay in the Trash.
    if entry.status == crate::state_db::FileStatus::Trashing
        && entry.remote_updated_at <= 0
        && matches!(&read, Ok(Some(p)) if p.contract.namespace == crate::state_db::Namespace::MyFiles
            && p.contract.current_version <= 0)
    {
        payload.capabilities |= CAP_DELETE;
    }
    // Without this right Finder deletes at once, with words that say so. A move to the Trash arrives as a move into the
    // Trash container.
    if entry.status != crate::state_db::FileStatus::Trashing
        && payload.capabilities & CAP_DELETE != 0
        && match &read {
            Ok(Some(p)) => p.contract.namespace == crate::state_db::Namespace::MyFiles,
            Ok(None) => true,
            Err(_) => false,
        }
    {
        payload.capabilities |= CAP_TRASH;
    }
    // A row outside every Backups tree is never protected: skip the per-row read of the roots.
    if known_tree.is_none_or(|tree| tree.below_root(&entry.path).is_some()) {
        crate::backup_protect::with_own_backups(|own| apply_protection(db, own, entry, &mut payload));
    }
    // A row that shows an older name than the server's is not moved: what it is called is not known here.
    if matches!(&read, Ok(Some(p)) if p.name_unreadable) {
        payload.capabilities &= !CAP_REPARENT;
    }
    // What somebody shared, and an own item called like their folder. After every right and before the suffixes below, which
    // look at the rights that are left. A failed read never gives a shared item more rights.
    let contract = match &read {
        Ok(Some(p)) => Some(&p.contract),
        _ => read_alone.as_ref(),
    };
    if let Some(contract) = contract {
        let view = known_shared.unwrap_or_else(|| super::shared_items::SharedView::read(db));
        super::shared_items::present(db, view, entry, contract, &mut payload);
    }
    // A file in the Trash is not on its way, whatever its queue says. Only a file whose bytes are here can be the only copy.
    let trouble = known_trouble
        .unwrap_or_else(|| db.send_trouble(&entry.file_id).unwrap_or(None))
        .filter(|_| !entry.is_dir() && entry.status != crate::state_db::FileStatus::Trashing)
        .filter(|trouble| {
            *trouble != crate::state_db::SendTrouble::OnlyHere || entry.status == crate::state_db::FileStatus::Local
        });
    if let Some(trouble) = trouble {
        payload.send_trouble = Some(trouble.word().to_string());
        // In front: the extension reads the status at the end.
        if let Some(version) = payload.metadata_version.as_mut() {
            version.insert_str(0, &format!("{}:", trouble.word()));
        }
    }
    // An earlier version listed these items without the right to be moved or put in the Trash. A suffix for each right
    // changes their metadata version once, so the system reads the item again; the content version is untouched, so
    // nothing is downloaded. The extension takes these suffixes off to read the status (`wasInTrash`).
    if let Some(version) = payload.metadata_version.as_mut() {
        if payload.capabilities & CAP_TRASH != 0 {
            version.push_str(TRASHABLE_VERSION_SUFFIX);
        }
        if entry.status == crate::state_db::FileStatus::Trashing && payload.capabilities & CAP_WRITE != 0 {
            version.push_str(TRASHED_FOLDER_VERSION_SUFFIX);
        }
    }
    if payload.capabilities & CAP_REPARENT != 0
        && let Some(version) = payload.metadata_version.as_mut()
    {
        version.push_str(MOVABLE_VERSION_SUFFIX);
    }
    payload
}

/// What the metadata version of an item the person may move ends in.
pub(super) const MOVABLE_VERSION_SUFFIX: &str = ":movable";

/// What the metadata version of an item the person may put in the Trash carries, before the one above.
pub(super) const TRASHABLE_VERSION_SUFFIX: &str = ":trashable";

/// The same for a folder at the top of the Trash, which may be moved out with all that is in it.
pub(super) const TRASHED_FOLDER_VERSION_SUFFIX: &str = ":whole";

/// LD-0113 §6.3, Amendment 6 ("Protect the whole tree"): every item at or under the Backups root loses
/// delete, trash, rename and move in Finder, and adding items (no New Folder, no drop into the tree),
/// and carries core's words for each, which the extension refuses with as a second line. Reading and
/// downloading stay. Their metadata version says so, so Finder reads the capabilities again when
/// protection starts or ends.
///
/// Amendment 7 (owner, 19:30): a protected item is read-only too: it loses `CAP_WRITE` and carries the
/// words for a content change. Amendment 8a (20:04): the root carries the "Read-only" badge.
pub(super) fn apply_protection(
    db: &crate::state_db::StateDb,
    own: &crate::backup_protect::OwnBackups,
    entry: &crate::state_db::FileEntry,
    payload: &mut FileProviderItemPayload,
) {
    use beebeeb_core::backup::Mutation;
    let [Some(delete), rename, moved, written] = crate::backup_protect::protected_reasons(
        db,
        own,
        &entry.path,
        [Mutation::Trash, Mutation::Rename, Mutation::Move, Mutation::Write],
    ) else {
        return;
    };
    payload.protected = true;
    payload.capabilities &= !(CAP_DELETE | CAP_TRASH | CAP_RENAME | CAP_REPARENT | CAP_ADD_SUBITEMS | CAP_WRITE);
    payload.protected_reason = Some(delete);
    payload.protected_rename_reason = rename;
    payload.protected_move_reason = moved;
    payload.protected_write_reason = written;
    payload.read_only_badge = crate::backup_protect::BackupsTree::read(db).position(&entry.path)
        == beebeeb_core::backup::BackupPosition::Root;
    if let Some(version) = payload.metadata_version.as_mut() {
        // `-ro` since Amendment 7: an item an Amendment 6 build listed changes version, so Finder re-reads it.
        version.push_str(":protected-ro");
    }
}

pub(super) fn file_entry_payload(
    entry: &crate::state_db::FileEntry,
    contract: &crate::state_db::FileContractState,
    fallback_parent_identifier: &str,
) -> FileProviderItemPayload {
    // Decided here and nowhere else: the parent is also in the metadata version, which is the same on every way to Finder.
    let parent_identifier = contract.parent_id.as_deref().unwrap_or(match contract.namespace {
        crate::state_db::Namespace::SharedWithMe if super::shared_items::IN_FINDER => NAMESPACE_SHARED_WITH_ME,
        _ => fallback_parent_identifier,
    });
    let kind = match contract.item_kind {
        crate::state_db::ItemKind::Folder => "folder",
        crate::state_db::ItemKind::File => "file",
    };
    let mut capabilities = capabilities_for_status(&entry.status);
    if contract.permission_bits != 0 {
        capabilities = 0;
        if contract.permission_bits & crate::state_db::PERMISSION_READ != 0 {
            capabilities |= CAP_READ;
        }
        if contract.permission_bits & crate::state_db::PERMISSION_WRITE != 0
            && matches!(
                entry.status,
                crate::state_db::FileStatus::Local
                    | crate::state_db::FileStatus::Uploading
                    | crate::state_db::FileStatus::Conflict
                    | crate::state_db::FileStatus::CloudOnly
            )
        {
            capabilities |= CAP_WRITE | CAP_RENAME | CAP_DELETE;
            // A drag into another folder moves, as in any folder; without this bit Finder makes a copy. Files and
            // folders, on this Mac or online only. Not while two versions wait for the person's choice (the choice
            // acts on the item where it is), and not an item of someone else's share.
            if entry.status != crate::state_db::FileStatus::Conflict
                && contract.namespace == crate::state_db::Namespace::MyFiles
            {
                capabilities |= CAP_REPARENT;
            }
        }
    }
    // The contract branch zeroes `capabilities` above, so the folder
    // add-subitems grant is re-applied here, after the permission rebuild
    // (task 1694).
    let capabilities = with_folder_add_subitems(kind, &entry.status, capabilities);

    // Task 1697: version split. contentVersion changes only when the content
    // identity changes (server version + content hash when present);
    // metadataVersion tracks mtime/size/parent/name so a rename no longer
    // forces a content re-download. Both identifiers lead with the server
    // version and never with `remote_updated_at`: the extension sends the
    // content version back as the base of its next write.
    let content_version =
        crate::engine_bridge::item_content_version(contract.current_version, entry.content_hash.as_deref());
    let pinned = matches!(contract.effective_pin_state(), crate::state_db::PinState::Pinned);
    let metadata_version = format!(
        "{}:{}:{}:{}:{}{}",
        entry.modified_at,
        entry.size_bytes,
        parent_identifier,
        filename_from_path(&entry.path),
        entry.status.as_str(),
        // The system takes an item's new content policy only with a new version. An item that is not kept keeps the
        // version it had.
        if pinned { ":kept" } else { "" }
    );

    FileProviderItemPayload {
        identifier: entry.file_id.clone(),
        parent_identifier: parent_identifier.to_string(),
        filename: filename_from_path(&entry.path),
        kind: kind.to_string(),
        size_bytes: entry.size_bytes,
        content_type: contract.content_type.clone(),
        status: file_status_string(&entry.status).to_string(),
        capabilities,
        version_identifier: Some(crate::engine_bridge::item_version_identifier(
            contract.current_version,
            entry.modified_at,
            entry.size_bytes,
        )),
        // Dates/child count are stamped by `file_entry_payload_for_db`, where
        // the DB handle is available.
        created_at: None,
        modified_at: None,
        child_item_count: None,
        content_version: Some(content_version),
        metadata_version: Some(metadata_version),
        pinned,
        // L12: the mark comes from the id's class, never from a server field.
        added_by_someone_else: beebeeb_core::item_id::is_foreign_item_id(&entry.file_id).unwrap_or(false),
        // Stamped by `file_entry_payload_for_db`, where the DB is at hand.
        send_trouble: None,
        // `shared_items::present` says it, where the DB is at hand.
        from_a_share: false,
        known_sha256: None,
        // LD-0113: `file_entry_payload_for_db` decides protection, where the DB is at hand.
        protected: false,
        protected_reason: None,
        protected_rename_reason: None,
        protected_move_reason: None,
        protected_write_reason: None,
        read_only_badge: false,
    }
}

pub(super) fn file_entry_payload_without_contract(
    entry: &crate::state_db::FileEntry,
    parent_identifier: &str,
) -> FileProviderItemPayload {
    let status = file_status_string(&entry.status);
    // Kind is derivable WITHOUT a contract: `FileEntry.item_kind` is read
    // from the `files.item_kind` column by the SELECT mappers (written only
    // by `set_file_contract_state`). It used to be hardcoded to "file",
    // which mis-reported folders AND lost them the folder add-subitems
    // grant (task 1694).
    let kind = match entry.item_kind {
        crate::state_db::ItemKind::Folder => "folder",
        crate::state_db::ItemKind::File => "file",
    };
    let capabilities = with_folder_add_subitems(kind, &entry.status, capabilities_for_status(&entry.status));

    // Task 1697: version split without a contract. With no contract there is
    // no known server version, so both identifiers lead with 0, which the
    // write path reads as "no base" (`parse_base_version_number` ignores 0).
    // The row's wall-clock stamp is not a version and is never used as one.
    let content_version = crate::engine_bridge::item_content_version(0, None);
    let metadata_version = format!(
        "{}:{}:{}:{}:{}",
        entry.modified_at,
        entry.size_bytes,
        parent_identifier,
        filename_from_path(&entry.path),
        status
    );

    FileProviderItemPayload {
        identifier: entry.file_id.clone(),
        parent_identifier: parent_identifier.to_string(),
        filename: filename_from_path(&entry.path),
        kind: kind.to_string(),
        size_bytes: entry.size_bytes,
        content_type: None,
        status: status.to_string(),
        capabilities,
        version_identifier: Some(crate::engine_bridge::item_version_identifier(
            0,
            entry.modified_at,
            entry.size_bytes,
        )),
        created_at: None,
        modified_at: None,
        child_item_count: None,
        content_version: Some(content_version),
        metadata_version: Some(metadata_version),
        // No contract = no pin state to resolve (fail-safe: unpinned).
        pinned: false,
        // L12: the mark comes from the id's class, never from a server field.
        added_by_someone_else: beebeeb_core::item_id::is_foreign_item_id(&entry.file_id).unwrap_or(false),
        // Stamped by `file_entry_payload_for_db`, where the DB is at hand.
        send_trouble: None,
        // `shared_items::present` says it, where the DB is at hand.
        from_a_share: false,
        known_sha256: None,
        // LD-0113: `file_entry_payload_for_db` decides protection, where the DB is at hand.
        protected: false,
        protected_reason: None,
        protected_rename_reason: None,
        protected_move_reason: None,
        protected_write_reason: None,
        read_only_badge: false,
    }
}

pub(super) fn capabilities_for_status(status: &crate::state_db::FileStatus) -> u32 {
    match status {
        // `Trashing` (an item in the Trash) gets no write/rename/delete caps; it is
        // grouped with the other read-only terminal states. One at the top of the
        // Trash may be moved out: `file_entry_payload_from_read` adds that.
        crate::state_db::FileStatus::CloudOnly
        | crate::state_db::FileStatus::Downloading
        | crate::state_db::FileStatus::Error
        | crate::state_db::FileStatus::Trashing => CAP_READ,
        crate::state_db::FileStatus::Conflict => CAP_READ | CAP_RENAME,
        // Live items may be reparented (drag-move).
        crate::state_db::FileStatus::Local | crate::state_db::FileStatus::Uploading => {
            CAP_READ | CAP_WRITE | CAP_RENAME | CAP_DELETE | CAP_REPARENT
        }
    }
}

pub(super) fn file_status_string(status: &crate::state_db::FileStatus) -> &'static str {
    match status {
        crate::state_db::FileStatus::CloudOnly => "cloud_only",
        crate::state_db::FileStatus::Downloading => "downloading",
        crate::state_db::FileStatus::Local => "local",
        crate::state_db::FileStatus::Uploading => "uploading",
        crate::state_db::FileStatus::Conflict => "conflict",
        crate::state_db::FileStatus::Error => "error",
        crate::state_db::FileStatus::Trashing => "trashing",
    }
}

/// Whether the row at `path` has a file name at all. A row whose server name never decrypted has an empty path;
/// Finder is never given such an item: the File Provider framework ends the extension's process on an item with an
/// empty file name (`__FILEPROVIDER_BAD_ITEM_MISSING_FILENAME__`), failing every call in flight.
pub(super) fn has_file_name(path: &str) -> bool {
    !filename_from_path(path).is_empty()
}

pub(super) fn filename_from_path(path: &str) -> String {
    let trimmed = path.trim_matches('/');
    trimmed
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}
