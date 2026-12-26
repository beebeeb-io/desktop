//! `meta_2` items split out of `engine_bridge.rs`.

use super::*;

/// The identifiers a build before the server-version-led format reported for
/// this row: the content version and the full version identifier, both led by
/// `max(current_version, remote_updated_at)`. Used only to recognise them.
pub(super) fn legacy_item_identifiers(entry: &FileEntry, contract: &FileContractState) -> [String; 2] {
    let leading = contract.current_version.max(entry.remote_updated_at);
    [
        item_content_version(leading, entry.content_hash.as_deref()),
        item_version_identifier(leading, entry.modified_at, entry.size_bytes),
    ]
}

pub use crate::write_token::parse_base_version_number;

pub(super) fn operation_metadata(op: &PendingOperation) -> Result<serde_json::Value, EngineError> {
    Ok(op
        .metadata_json
        .as_deref()
        .map(serde_json::from_str::<serde_json::Value>)
        .transpose()?
        .unwrap_or_else(|| serde_json::json!({})))
}

pub fn shared_roots_from_invite_response(body: &serde_json::Value) -> Vec<SharedRootMapping> {
    body.get("invites")
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
        .filter_map(shared_root_from_invite)
        .collect()
}

pub(super) fn shared_invite_id_matches(invite: &serde_json::Value, share_id: &str) -> bool {
    string_field(invite, &["id", "invite_id"]).as_deref() == Some(share_id)
}

pub(super) fn shared_root_from_invite(invite: &serde_json::Value) -> Option<SharedRootMapping> {
    let claimed = match invite.get("status").and_then(|value| value.as_str()) {
        Some("approved") => false,
        Some("claimed") => true,
        _ => return None,
    };

    let invite_id = string_field(invite, &["id", "invite_id"])?;
    let file_id = string_field(invite, &["file_id"])?;
    let is_folder = invite
        .get("is_folder_share")
        .and_then(|value| value.as_bool())
        .or_else(|| invite.get("is_folder").and_then(|value| value.as_bool()))
        .unwrap_or(false);
    let item_kind = if is_folder { ItemKind::Folder } else { ItemKind::File };
    let display_name = if claimed {
        shared_claimed_name(&item_kind)
    } else {
        shared_placeholder_name(&item_kind)
    }
    .to_string();
    let content_type = string_field(invite, &["mime_type", "content_type"]);
    let size_bytes = invite.get("size_bytes").and_then(|value| value.as_i64()).unwrap_or(0);
    let mut permission_bits = PERMISSION_READ;
    if invite
        .get("can_reshare")
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
    {
        permission_bits |= PERMISSION_SHARE;
    }
    if shared_invite_allows_write(invite) {
        permission_bits |= PERMISSION_WRITE;
    }

    Some(SharedRootMapping {
        invite_id,
        file_id,
        display_name,
        is_folder,
        size_bytes,
        content_type,
        owner_email: string_field(invite, &["sender_email", "owner_email", "shared_by"]),
        sender_public_key: string_field(invite, &["sender_public_key", "owner_public_key"]),
        encrypted_file_key: string_field(invite, &["encrypted_file_key", "wrapped_file_key"]),
        encrypted_folder_key: string_field(invite, &["encrypted_folder_key"]),
        file_name_encrypted: string_field(invite, &["file_name_encrypted", "name_encrypted"]),
        permission_bits,
        approved_at: invite
            .get("approved_at")
            .and_then(|value| value.as_str())
            .and_then(parse_rfc3339_secs),
        claimed,
    })
}

pub(super) fn shared_invite_allows_write(invite: &serde_json::Value) -> bool {
    if ["can_write", "can_edit", "editable"]
        .iter()
        .any(|key| invite.get(*key).and_then(|value| value.as_bool()).unwrap_or(false))
    {
        return true;
    }
    ["permission", "capability", "permissions", "role", "access"]
        .iter()
        .filter_map(|key| invite.get(*key).and_then(|value| value.as_str()))
        .any(|value| {
            matches!(
                value.to_ascii_lowercase().as_str(),
                "write" | "edit" | "editable" | "editor" | "admin" | "owner"
            )
        })
}

pub(super) fn decode_x25519_public_key(label: &str, value: &str) -> Result<[u8; 32], EngineError> {
    let bytes = decode_standard_b64(label, value)?;
    if bytes.len() != 32 {
        return Err(anyhow::anyhow!("{label} must be 32 bytes, got {}", bytes.len()).into());
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

pub(super) fn derive_recipient_share_key(
    recipient_master_key: &[u8; 32],
    sender_public_key_b64: &str,
    file_id: &str,
) -> Result<Zeroizing<[u8; 32]>, EngineError> {
    let master_key = beebeeb_core::kdf::MasterKey::from_bytes(*recipient_master_key);
    let recipient_private = beebeeb_core::opaque::derive_x25519_private(&master_key);
    let sender_public = decode_x25519_public_key("sender_public_key", sender_public_key_b64)?;
    let shared_secret = beebeeb_core::opaque::x25519_shared_secret(&recipient_private, &sender_public)
        .map_err(|e| anyhow::anyhow!("derive X25519 shared secret: {e}"))?;
    Ok(beebeeb_core::opaque::derive_share_key(
        &shared_secret,
        file_id.as_bytes(),
    ))
}

pub(super) fn unwrap_key_frame(
    wrap_key: &[u8; 32],
    encrypted_key_b64: &str,
    label: &str,
) -> Result<Zeroizing<[u8; 32]>, EngineError> {
    let raw = decode_standard_b64(label, encrypted_key_b64)?;
    let frame_key = beebeeb_core::kdf::FileKey::from_bytes(*wrap_key);
    let plaintext = Zeroizing::new(
        beebeeb_core::encrypt::decrypt_chunk_raw(&frame_key, &raw)
            .map_err(|_| anyhow::anyhow!("{label} decrypt failed"))?,
    );
    if plaintext.len() != 32 {
        let len = plaintext.len();
        return Err(anyhow::anyhow!("{label} decrypted key must be 32 bytes, got {len}").into());
    }
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&plaintext);
    Ok(out)
}

pub(super) fn unwrap_direct_shared_file_key(
    recipient_master_key: &[u8; 32],
    sender_public_key_b64: &str,
    file_id: &str,
    encrypted_file_key_b64: &str,
) -> Result<beebeeb_core::kdf::FileKey, EngineError> {
    let share_key = derive_recipient_share_key(recipient_master_key, sender_public_key_b64, file_id)?;
    let file_key = unwrap_key_frame(&share_key, encrypted_file_key_b64, "encrypted_file_key")?;
    Ok(beebeeb_core::kdf::FileKey::from_bytes(*file_key))
}

pub(super) fn unwrap_folder_share_key(
    recipient_master_key: &[u8; 32],
    sender_public_key_b64: &str,
    folder_id: &str,
    encrypted_folder_key_b64: &str,
) -> Result<Zeroizing<[u8; 32]>, EngineError> {
    let share_key = derive_recipient_share_key(recipient_master_key, sender_public_key_b64, folder_id)?;
    unwrap_key_frame(&share_key, encrypted_folder_key_b64, "encrypted_folder_key")
}

pub(super) fn encrypted_file_key_from_folder_keys_response<'a>(
    folder_keys_response: &'a serde_json::Value,
    file_id: &str,
) -> Option<&'a str> {
    folder_keys_response
        .get("keys")
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
        .find(|entry| entry.get("file_id").and_then(|value| value.as_str()) == Some(file_id))
        .and_then(|entry| entry.get("encrypted_file_key").and_then(|value| value.as_str()))
}

/// Which way a folder's child key is unwrapped: under the folder's custody (the owner L6
/// envelope) or with the invite's own wrap. The kind, not a bare flag, at every call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyCustody {
    Custody,
    Invite,
}

impl KeyCustody {
    /// The folder-keys record's `desktop_has_custody` says which wrap this device holds.
    pub(super) fn from_folder_keys(folder_keys: &serde_json::Value) -> Self {
        if folder_keys["desktop_has_custody"].as_bool() == Some(true) {
            KeyCustody::Custody
        } else {
            KeyCustody::Invite
        }
    }

    pub(super) fn is_custody(self) -> bool {
        matches!(self, KeyCustody::Custody)
    }
}

pub(super) fn unwrap_folder_child_for_format(
    folder: &[u8; 32],
    root: &str,
    id: &str,
    kind: u8,
    wrap: &str,
    custody: KeyCustody,
) -> Result<beebeeb_core::kdf::FileKey, EngineError> {
    if custody.is_custody() {
        let frame = base64::engine::general_purpose::STANDARD.decode(wrap)?;
        Ok(beebeeb_sync::key_resolution::unwrap_child_key(
            &beebeeb_core::kdf::FileKey::from_bytes(*folder),
            root,
            id,
            kind,
            &frame,
        )?)
    } else {
        unwrap_child_file_key(folder, wrap)
    }
}

pub(super) fn unwrap_child_file_key(
    folder_key: &[u8; 32],
    encrypted_file_key_b64: &str,
) -> Result<beebeeb_core::kdf::FileKey, EngineError> {
    #[cfg(any(test, feature = "test-support"))]
    LEGACY_CHILD_READS.with(|n| n.set(n.get() + 1));
    let file_key = unwrap_key_frame(folder_key, encrypted_file_key_b64, "encrypted_file_key")?;
    Ok(beebeeb_core::kdf::FileKey::from_bytes(*file_key))
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn unwrap_folder_share_file_key(
    recipient_master_key: &[u8; 32],
    sender_public_key_b64: &str,
    folder_id: &str,
    encrypted_folder_key_b64: &str,
    file_id: &str,
    folder_keys_response: &serde_json::Value,
) -> Result<beebeeb_core::kdf::FileKey, EngineError> {
    let folder_key = unwrap_folder_share_key(
        recipient_master_key,
        sender_public_key_b64,
        folder_id,
        encrypted_folder_key_b64,
    )?;
    let encrypted_file_key = encrypted_file_key_from_folder_keys_response(folder_keys_response, file_id)
        .ok_or_else(|| anyhow::anyhow!("folder share is missing encrypted_file_key for {file_id}"))?;
    unwrap_child_file_key(&folder_key, encrypted_file_key)
}

pub(super) fn folder_keys_map(folder_keys_response: &serde_json::Value) -> HashMap<String, String> {
    folder_keys_response
        .get("keys")
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            Some((
                entry.get("file_id")?.as_str()?.to_string(),
                entry.get("encrypted_file_key")?.as_str()?.to_string(),
            ))
        })
        .collect()
}

pub(super) fn item_kind_from_metadata(f: &serde_json::Value) -> ItemKind {
    if f["is_folder"].as_bool().unwrap_or(false)
        || f["kind"].as_str() == Some("folder")
        || f["type"].as_str() == Some("folder")
    {
        ItemKind::Folder
    } else {
        ItemKind::File
    }
}

/// The name of an accepted share whose sealed key has not arrived (w24).
pub(super) fn shared_claimed_name(item_kind: &ItemKind) -> &'static str {
    match item_kind {
        ItemKind::Folder => "Opening shared folder…",
        ItemKind::File => "Opening shared file…",
    }
}

pub(super) fn shared_placeholder_name(item_kind: &ItemKind) -> &'static str {
    match item_kind {
        ItemKind::Folder => "Encrypted folder",
        ItemKind::File => "Encrypted file",
    }
}

/// Whether `name` is `plain`, alone or with the end of an item's id as [`crate::shared_container::beside`] writes it.
fn is_or_beside(name: &str, plain: &str) -> bool {
    name.strip_prefix(plain).is_some_and(|rest| {
        rest.is_empty()
            || rest
                .strip_prefix(" (")
                .and_then(|rest| rest.strip_suffix(')'))
                .is_some_and(|end| end.len() == 4 && end.bytes().all(|byte| byte.is_ascii_alphanumeric()))
    })
}

/// Whether `name` only stands in for one that does not open here: [`shared_placeholder_name`], also beside another.
pub(super) fn is_placeholder_name(name: &str) -> bool {
    [ItemKind::File, ItemKind::Folder].iter().any(|kind| is_or_beside(name, shared_placeholder_name(kind)))
}

/// Whether `name` only stands in until the share's key comes: [`shared_claimed_name`], also beside another.
pub(super) fn is_opening_name(name: &str) -> bool {
    [ItemKind::File, ItemKind::Folder].iter().any(|kind| is_or_beside(name, shared_claimed_name(kind)))
}

pub(super) fn safe_shared_leaf_name(name: &str) -> Option<String> {
    let leaf = name.trim();
    if crate::reject_unsafe_rel_path(leaf).is_err() || leaf.contains(['/', '\\', '\0']) {
        return None;
    }
    if leaf.is_empty() {
        return None;
    }
    Some(leaf.to_string())
}

pub(crate) fn decrypt_shared_name_with_key(
    file_key: &beebeeb_core::kdf::FileKey,
    name_encrypted: &str,
) -> Option<String> {
    beebeeb_core::encrypt::decrypt_file_metadata_with_key(file_key, name_encrypted)
        .ok()
        .map(|m| m.name)
}

/// The name of the shared item `f` here. One that does not open gets a name that stands in for it, with the end of the
/// item's id, so that two of them in one folder have two places.
pub(super) fn shared_name_from_metadata(
    f: &serde_json::Value,
    item_kind: &ItemKind,
    file_key: Option<&beebeeb_core::kdf::FileKey>,
) -> String {
    if let (Some(key), Some(name_encrypted)) = (file_key, f["name_encrypted"].as_str())
        && let Some(name) = decrypt_shared_name_with_key(key, name_encrypted)
            && let Some(leaf) = safe_shared_leaf_name(&name) {
                return leaf;
            }

    let stands_in = shared_placeholder_name(item_kind);
    match f["id"].as_str().filter(|id| !id.is_empty()) {
        Some(id) => crate::shared_container::beside(stands_in, id),
        None => stands_in.to_string(),
    }
}

/// The last name in the path `row` has here, for a shared file whose served name does not open now. `None`: it has none,
/// or one that only stood in until the share's key came, or that stands in without the end of the item's id.
pub(super) fn kept_shared_leaf(row: &FileEntry) -> Option<String> {
    let leaf = row.path.trim_matches('/').rsplit('/').next().and_then(safe_shared_leaf_name)?;
    (!is_opening_name(&leaf) && leaf != shared_placeholder_name(&ItemKind::File)).then_some(leaf)
}

/// The path the row of the folder `folder_id` has now. A refresh wrote the path down before it listed the folder, and the
/// folder can be renamed or moved here in between. `None`: it has no row.
fn folder_place_now(db: &StateDb, folder_id: &str) -> Result<Option<String>, EngineError> {
    Ok(db.get_file(folder_id)?.map(|folder| folder.path).filter(|path| !path.trim_matches('/').is_empty()))
}

/// `file_key`: the key that opens the served name (`EngineBridge::key_of_shared_version`). `None`: none does, and
/// a file this PC knows keeps its name, version, size and times, so the copy here is not replaced by one that cannot be
/// opened. It is marked until a name opens.
pub(super) fn apply_shared_metadata_file_row(
    db: &StateDb,
    f: &serde_json::Value,
    root: &SharedRootMapping,
    now: i64,
    parent_id: Option<String>,
    parent_rel_path: &str,
    file_key: Option<&beebeeb_core::kdf::FileKey>,
) -> Result<Option<FileEntry>, EngineError> {
    let file_id = f["id"].as_str().unwrap_or_default();
    if file_id.is_empty() {
        return Ok(None);
    }

    // The version the list names: a file of a shared folder has it in `download_version` alone.
    let served = &f["download_version"];
    let version = f["current_version"]
        .as_i64()
        .or_else(|| f["version"].as_i64())
        .or_else(|| f["version_number"].as_i64())
        .or_else(|| served["version_number"].as_i64());
    let object_version_id = f["current_object_version_id"]
        .as_str()
        .or_else(|| f["object_version_id"].as_str())
        .or_else(|| served["object_version_id"].as_str())
        .map(str::to_string);
    // Read and written in one transaction: a landing or a delete in between is never written over, and a
    // folder's row and the new items in it change their place together.
    let row_and_contract = db.write_batch(usize::MAX)?;
    let folder = parent_id.as_deref().map(|id| folder_place_now(db, id)).transpose()?.flatten();
    let parent_rel_path = folder.as_deref().unwrap_or(parent_rel_path);
    let existing = db.get_file(file_id)?;
    let held_version = match &existing {
        Some(_) => db.get_file_contract_state(file_id)?.map_or(0, |contract| contract.current_version),
        None => 0,
    };
    let mut size = f["size_bytes"].as_i64().or_else(|| f["size"].as_i64()).unwrap_or(0);
    // An item without a date keeps the one its row has: a new one at every refresh is a change every time.
    let mut remote_updated = json_timestamp_secs(f, &["updated_at", "uploaded_at", "created_at"])
        .or_else(|| existing.as_ref().map(|row| row.remote_updated_at))
        .unwrap_or(now);
    let mut modified_at = remote_updated;
    let item_kind = item_kind_from_metadata(f);
    let unreadable = item_kind == ItemKind::File && file_key.is_none();
    // A folder has no version to keep: only its name is marked.
    let closed_folder = item_kind == ItemKind::Folder && file_key.is_none() && f["name_encrypted"].is_string();
    let kept = existing.as_ref().filter(|_| unreadable);
    // A list from before a save of this device landed: the version, the size and the times stay the landed ones.
    let older = existing.as_ref().filter(|_| version.is_some_and(|version| version < held_version));
    if let Some(row) = kept.or(older) {
        (size, modified_at, remote_updated) = (row.size_bytes, row.modified_at, row.remote_updated_at);
    }
    let leaf = kept
        .and_then(kept_shared_leaf)
        .unwrap_or_else(|| shared_name_from_metadata(f, &item_kind, file_key));
    let path = if parent_rel_path.is_empty() {
        leaf
    } else {
        format!("{}/{}", parent_rel_path.trim_end_matches('/'), leaf)
    };
    // As for the share itself (`EngineBridge::refresh_shared_roots`).
    let path = if cfg!(target_os = "macos") {
        db.free_shared_place(path, file_id, item_kind == ItemKind::Folder)?
    } else {
        path
    };
    crate::reject_unsafe_rel_path(&path).map_err(|e| anyhow::anyhow!("unsafe shared item path for {file_id}: {e}"))?;
    let status = existing
        .as_ref()
        .map(|entry| entry.status.clone())
        .unwrap_or(FileStatus::CloudOnly);

    let mut entry = FileEntry {
        file_id: file_id.to_string(),
        path,
        status,
        size_bytes: size,
        modified_at,
        content_hash: existing.as_ref().and_then(|entry| entry.content_hash.clone()),
        remote_updated_at: remote_updated,
        parent_id: parent_id.clone(),
        item_kind: item_kind.clone(),
    };
    // As for an own row: a change that is still to be sent, or a delete, has its own way to the version it needs.
    let takes_version = kept.is_none()
        && matches!(
            entry.status,
            FileStatus::Local | FileStatus::CloudOnly | FileStatus::Downloading
        );
    // Spec §7.2 (final review): the row and its contract in one transaction, so no listing
    // sees a new shared row in the person's own namespace.
    // The path written: what is in a folder renamed or moved here is listed under it.
    entry.path = db.upsert_shared_file_row(&entry, |contract| {
        contract.namespace = Namespace::SharedWithMe;
        contract.parent_id = parent_id;
        contract.shared_root_id = Some(root.file_id.clone());
        contract.share_id = Some(root.invite_id.clone());
        contract.owner_email = root.owner_email.clone();
        contract.permission_bits = root.permission_bits;
        contract.item_kind = item_kind;
        contract.content_type = f["content_type"]
            .as_str()
            .or_else(|| f["mime_type"].as_str())
            .map(str::to_string);
        if let Some(version) = version.filter(|version| takes_version && *version >= contract.current_version) {
            // The id of an older version never stands beside a newer number.
            let same = version == contract.current_version;
            contract.current_object_version_id =
                object_version_id.or_else(|| contract.current_object_version_id.take().filter(|_| same));
            contract.current_version = version;
        }
        contract.last_sync_at = now;
    })?;
    record_name_readability(db, file_id, unreadable || closed_folder, false, &entry.path)?;
    if let Some(version) = version.filter(|version| kept.is_some() && *version > held_version) {
        db.note_newer_not_opened(file_id, version)?;
    }
    new_items_follow_a_shared_folder(db, existing.as_ref(), &entry.path)?;
    row_and_contract.finish()?;
    Ok(Some(entry))
}

/// The place of a file the list of the shared folder `root` names, whose version is not known to open yet: a row of that
/// share follows the folder it is in, `parent_id` at `parent_rel_path`, under the name it has. Only the place changes, and
/// a rename or move made here holds against it, as in [`apply_shared_metadata_file_row`].
pub(super) fn shared_file_follows_its_folder(
    db: &StateDb,
    file_id: &str,
    root: &SharedRootMapping,
    parent_id: &str,
    parent_rel_path: &str,
) -> Result<(), EngineError> {
    // Read and written in one transaction, as above.
    let row_and_contract = db.write_batch(usize::MAX)?;
    let folder = folder_place_now(db, parent_id)?;
    let parent_rel_path = folder.as_deref().unwrap_or(parent_rel_path);
    let Some(row) = db.get_file(file_id)? else {
        return Ok(());
    };
    let Some(leaf) = kept_shared_leaf(&row) else {
        return Ok(());
    };
    let path = format!("{}/{leaf}", parent_rel_path.trim_matches('/'));
    // As in [`apply_shared_metadata_file_row`]: the folder it came to can have another item of that name.
    let path = if cfg!(target_os = "macos") {
        db.free_shared_place(path, file_id, row.is_dir())?
    } else {
        path
    };
    if row.path.trim_matches('/') == path && row.parent_id.as_deref() == Some(parent_id) {
        return Ok(());
    }
    let of_this_share = db.get_file_contract_state(file_id)?.is_some_and(|contract| {
        contract.namespace == Namespace::SharedWithMe && contract.shared_root_id.as_deref() == Some(root.file_id.as_str())
    });
    if !of_this_share {
        return Ok(());
    }
    crate::reject_unsafe_rel_path(&path).map_err(|e| anyhow::anyhow!("unsafe shared item path for {file_id}: {e}"))?;
    let parent_id = Some(parent_id.to_string());
    let entry = FileEntry { path, parent_id: parent_id.clone(), ..row };
    db.upsert_shared_file_row(&entry, |contract| contract.parent_id = parent_id)?;
    row_and_contract.finish()?;
    Ok(())
}

/// The row of a shared folder was `before` and is at `path` now: the new items made here in it are at their place in it
/// still.
pub(super) fn new_items_follow_a_shared_folder(
    db: &StateDb,
    before: Option<&FileEntry>,
    path: &str,
) -> Result<(), EngineError> {
    if let Some(before) = before.filter(|row| row.is_dir() && row.path.trim_matches('/') != path.trim_matches('/')) {
        db.new_items_follow_their_folder(&before.file_id, &before.path, path)?;
    }
    Ok(())
}

pub(super) fn apply_shared_context(metadata: &mut serde_json::Value, contract: Option<&FileContractState>) {
    let Some(contract) = contract else {
        return;
    };
    metadata["shared_root_id"] = serde_json::json!(contract.shared_root_id);
    metadata["share_id"] = serde_json::json!(contract.share_id);
    metadata["permission_bits"] = serde_json::json!(contract.permission_bits);
    metadata["uploaded_by"] = serde_json::json!("authenticated_desktop_user");
}

/// The name a server row gives its item.
struct ServerLeaf {
    /// Empty: there is none to take.
    leaf: String,
    /// It carries one that cannot be read.
    unreadable: bool,
    /// Task 2413: of those, a name that did not decrypt: only that one may read better from a fresh list.
    undecryptable: bool,
}

fn server_leaf(
    db: &StateDb,
    f: &serde_json::Value,
    existing: Option<&FileEntry>,
    file_id: &str,
    master_key: &[u8; 32],
) -> Result<ServerLeaf, EngineError> {
    let stored = crate::owner_keys::stored_name(db, file_id, master_key)?;
    // P3-2 (task 2445): the typed return distinguishes blocked from named.
    // A blocked record keeps the path empty so the row retries its name on
    // the next sync with the right key; it is never stored as the path.
    // dc-136b: a name the server sent that does not decrypt (a wrong key, a damaged blob) never becomes a path. The
    // leaf stays empty, so the row keeps its last good path below, and the row is marked.
    // dc-136c: every name core's reader gives (see `read_server_name`) is the name; only the rest is marked.
    let mut undecryptable = false;
    let mut from_a_listing = false;
    let leaf = match stored {
        crate::owner_keys::StoredName::Blocked => String::new(),
        crate::owner_keys::StoredName::Name(name) => name,
        // The name of a request row, as the prepare pass opened it: the account's own keys do not open it.
        crate::owner_keys::StoredName::None => match f[crate::owner_keys::OPENED_NAME]
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            Some(name) => name.to_string(),
            None => match read_server_name(f, existing, file_id, master_key) {
                ServerName::Readable(name) => name,
                ServerName::Unreadable => {
                    undecryptable = true;
                    String::new()
                }
                ServerName::Absent => {
                    from_a_listing = true;
                    resolve_relative_path(f, file_id, master_key)
                }
            },
        },
    };
    // Task 2413: a name that is not ONE name (`..`, or one with a `/` in it) is never put into a path: the row is kept
    // as one whose name could not be read. (An old listing's plaintext `path` may be several names: each is one.)
    let one_name = if from_a_listing {
        crate::stored_path::is_a_path(&leaf)
    } else {
        crate::stored_path::is_one_name(&leaf)
    };
    let refused = !leaf.is_empty() && !one_name;
    Ok(ServerLeaf {
        leaf: if refused { String::new() } else { leaf },
        unreadable: undecryptable || refused,
        undecryptable,
    })
}

// Mirrors the server row plus its ownership context; callers pass each part from a different place.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_metadata_file_row(
    db: &StateDb,
    f: &serde_json::Value,
    namespace: Namespace,
    shared_root_id: Option<String>,
    share_id: Option<String>,
    permission_bits: i64,
    now: i64,
    master_key: &[u8; 32],
    // Server-relative path of the PARENT directory ("" at the vault root).
    // The decrypted leaf name is composed under it so nested files/folders
    // get a full `<parent>/<leaf>` path that round-trips with the upload
    // watcher's `relative_db_path` (also '/'-joined, no leading slash).
    parent_rel_path: &str,
) -> Result<Option<FileEntry>, EngineError> {
    let file_id = f["id"].as_str().unwrap_or_default();
    if file_id.is_empty() {
        return Ok(None);
    }

    let existing = db.get_file(file_id)?;
    let size = f["size_bytes"].as_i64().or_else(|| f["size"].as_i64()).unwrap_or(0);
    let remote_updated = json_timestamp_secs(f, &["updated_at"]).unwrap_or(0);
    let ServerLeaf {
        leaf,
        unreadable: mut name_unreadable,
        undecryptable,
    } = server_leaf(db, f, existing.as_ref(), file_id, master_key)?;
    let leaf = match namespace {
        Namespace::SharedWithMe => leaf,
        _ => crate::shared_container::own_leaf(parent_rel_path, leaf, file_id),
    };
    // Compose the nested path. An empty leaf means the name didn't decrypt;
    // keep it empty so the placeholder seeder skips the row (and retries next
    // tick) rather than seeding a bare parent dir. A leaf that already carries
    // a leading slash (legacy plaintext-`path` fallback) is normalised.
    let path = if parent_rel_path.is_empty() || leaf.is_empty() {
        leaf
    } else {
        format!(
            "{}/{}",
            parent_rel_path.trim_end_matches('/'),
            leaf.trim_start_matches('/')
        )
    };
    // Task 2204 S0.3: while a Windows rename of this file is queued (parked included), the row's
    // path and parent are where the file is on disk; the server's are still the old ones.
    // Fix-all 2, item 17: the same for the Mac window's own rename or move (`queue_app_rename`), of a file OR a
    // FOLDER: the row is the person's (the window shows it) until the op is gone, and a row the server wrote before it
    // had the op (a pull that began earlier, a late op of the log) must not write the old name or parent back.
    // 0.9.4: a folder renamed on Windows is held the same way, and what is in it is written under its held path. A rename
    // holds the name alone there: a move made elsewhere is followed, or trashing the old folder would take the item along.
    let held = match existing.as_ref() {
        // Only `handle_rename` (Windows) and the Mac window's rename queue these ops, so other builds skip the query.
        Some(entry)
            if cfg!(any(
                target_os = "windows",
                target_os = "macos",
                any(test, feature = "test-support")
            )) && db.has_queued_local_rename(file_id)? =>
        {
            Some(entry.clone())
        }
        _ => None,
    };
    // Fix-all 2, item 17: one line, once for each row a queued rename or move holds against a different word of the server's
    // (the id only, never a name): a pull that began before the op, or an op of the log older than it, was held back.
    if let Some(entry) = held.as_ref()
        && (entry.path.trim_matches('/') != path.trim_matches('/')
            || entry.parent_id.as_deref() != f["parent_id"].as_str())
    {
        tracing::info!(file_id = %file_id, "a pull row was held back by a queued rename or move");
        if cfg!(target_os = "macos") {
            let leaf = path.trim_matches('/').rsplit('/').next().filter(|leaf| !leaf.is_empty());
            db.note_change_elsewhere(file_id, leaf, f["parent_id"].as_str())?;
        }
    }
    let holds_folder = held.is_some() && db.rename_holds_folder(file_id, f["parent_id"].as_str())?;
    let path = match held.as_ref() {
        Some(entry) if holds_folder => entry.path.clone(),
        Some(entry) => crate::state_db::held_name_in(&entry.path, parent_rel_path),
        None => path,
    };
    // P1-2 (task 2445): never overwrite a non-empty stored path with an empty one.
    // A blocked record must not blank a name the previous sync already resolved.
    let path = if path.is_empty() {
        existing.as_ref().map_or(path, |entry| {
            if entry.path.is_empty() {
                String::new()
            } else {
                entry.path.clone()
            }
        })
    } else {
        path
    };
    // Task 2413: the same for the path as a whole: one an earlier build stored is not kept when it breaks the rule.
    let path = if path.is_empty() || crate::stored_path::is_a_path(&path) {
        path
    } else {
        name_unreadable = true;
        String::new()
    };
    let status = existing
        .as_ref()
        .map(|entry| entry.status.clone())
        .unwrap_or(FileStatus::CloudOnly);
    // Task 1640 (review N1, condition 1): a remote move or rename gives the row another place;
    // the fetch candidate described the entry at the old one.
    // P2-3 (task 2445): an empty previous path is "placed for the first time", not moved.
    // Without this guard, healing ~44k empty-path rows would create ~44k poison + ~88k orphan records.
    let moved = existing
        .as_ref()
        .is_some_and(|entry| entry.path != path && !entry.path.is_empty());

    let item_kind = if f["is_folder"].as_bool().unwrap_or(false)
        || f["kind"].as_str() == Some("folder")
        || f["type"].as_str() == Some("folder")
    {
        ItemKind::Folder
    } else {
        ItemKind::File
    };
    let is_file = item_kind == ItemKind::File;
    let server_parent_id = match held.as_ref() {
        Some(entry) if holds_folder => entry.parent_id.clone(),
        _ => f["parent_id"].as_str().map(str::to_string),
    };

    // Fix-all 2, item 12: a row this PC held at the top level that the server now places in a folder was MOVED (a new row
    // is logged before its parent is written, and reads the same). The move is logged once more with the top named as
    // the parent it left, so Finder, which holds the top, is told it went even when that folder was never listed.
    let moved_from_the_top = !holds_folder
        && server_parent_id.is_some()
        && existing
            .as_ref()
            .is_some_and(|entry| entry.parent_id.is_none() && !entry.path.is_empty());

    let mut entry = FileEntry {
        file_id: file_id.to_string(),
        path,
        status,
        size_bytes: size,
        modified_at: remote_updated,
        content_hash: existing.as_ref().and_then(|entry| entry.content_hash.clone()),
        remote_updated_at: remote_updated,
        // NOTE: parent_id/item_kind are NOT persisted by upsert_file — the
        // contract write in the same transaction (below) writes the
        // authoritative `files.parent_id` / `files.item_kind` columns. These
        // struct fields exist so the in-memory `FileEntry` returned to callers
        // (notably the windows_cf placeholder seeder reading via list_by_status)
        // carries the correct folder/parent classification.
        parent_id: server_parent_id.clone(),
        item_kind: item_kind.clone(),
    };
    // Spec §7.2 (final review): the row and its contract in one transaction, so no listing
    // sees a new nested row without its parent.
    // Task 2204 S0.3 (review-155): the hold is decided again inside the write's own
    // transaction, so a Windows rename committed after the reads above is never written over.
    entry.path = db.upsert_server_file_row(&entry, |contract| {
        contract.namespace = namespace;
        contract.parent_id = server_parent_id;
        contract.shared_root_id = shared_root_id;
        contract.share_id = share_id;
        contract.permission_bits = permission_bits;
        contract.item_kind = item_kind;
        contract.content_type = f["content_type"]
            .as_str()
            .or_else(|| f["mime_type"].as_str())
            .map(str::to_string);
        contract.current_version = f["current_version"]
            .as_i64()
            .or_else(|| f["version"].as_i64())
            .or_else(|| f["version_number"].as_i64())
            .unwrap_or(contract.current_version);
        contract.current_object_version_id = f["current_object_version_id"]
            .as_str()
            .or_else(|| f["object_version_id"].as_str())
            .map(str::to_string)
            .or(contract.current_object_version_id.take());
        // Task 2190 (plan §7.1 E3): a `Local` row's base is never invented from the server's
        // version. 0 stays unknown; an edit on an unknown base is held, not sent (task 2229).
        contract.last_sync_at = now;
    })?;
    if moved_from_the_top {
        db.record_move_from_the_top(file_id)?;
    }
    apply_system_role_field(db, file_id, f)?;
    record_name_readability(db, file_id, name_unreadable, undecryptable, &entry.path)?;
    // Task 1640 (review F1): a move changes no byte, but the candidate is never promoted at the
    // new place: it becomes mixed, its version kept.
    if moved {
        db.poison_fetched_content(file_id)?;
    }
    // Task 2191 (D12, review-114 F-P1-7, R2-P2-2): a remote rename or move leaves this file's
    // placeholder at the old path (T9), and the new path may still hold another file's. Both
    // places are recorded for the tick's retry (Windows), which keeps one only when the identity
    // there names a file of unknown content living elsewhere (`unknown_check::verify_orphan`).
    if moved && cfg!(any(target_os = "windows", any(test, feature = "test-support"))) && is_file {
        // 0.9.4: as places on disk. Its own entry is where its line says (its old place), which the retry finds to be no
        // orphan; at the new path another file's may still be.
        if let Some(previous) = existing.as_ref() {
            db.put_unknown_orphan(&db.disk_path_of(file_id, &previous.path)?, file_id, true)?;
        }
        // By its folder: the path itself is this item's now, whose line would give the old place again.
        let new_place = match entry.path.rsplit_once('/') {
            Some((folder, leaf)) if !folder.is_empty() => format!("{}/{leaf}", db.disk_path_at(folder)?),
            _ => entry.path.clone(),
        };
        db.put_unknown_orphan(&new_place, file_id, true)?;
    }
    Ok(Some(entry))
}

/// dc-136c: what a row's `name_encrypted` gives this PC.
enum ServerName {
    /// The row carries no `name_encrypted` (a row this desktop built from a move, an old listing): the plaintext
    /// fields are read, as before.
    Absent,
    /// The name, trimmed and never empty.
    Readable(String),
    /// A value is there and no key this PC holds opens it, or nothing authenticates a name that would replace the
    /// one this PC has.
    Unreadable,
}

/// dc-136c: read a row's `name_encrypted` with core's one name reader (`decrypt_name`), the reader the web and the
/// CLI list with, so a file they show is never "unreadable" here. It opens every shape the server can hold:
/// - a legacy plaintext name (rows from before names were encrypted, folders the server made);
/// - a v1 envelope under the file's own key, native (`cipher_suite` + byte arrays) or web (`{nonce, ciphertext}`
///   in base64 or arrays), the key derived from the id as text or as its 16 bytes, holding the name/mime JSON or
///   a bare name;
/// - an envelope under the name subkey, with or without a recorded chunk format and a version commitment (v2),
///   and one recording a chunk format a newer client wrote: the name authenticated, only the content is refused.
///
/// What stays unreadable: an envelope no key opens (a wrong key, a damaged blob, the uppercase-id repair
/// convention, which core's shared reader leaves out on purpose) and a raw-key envelope claiming v2 or a version
/// (core's downgrade refusal). The check dc-136b made with `decrypt_file_metadata` also refused a plaintext name
/// and an unknown chunk format: that reader is the pin for a file's CONTENT, and it hid files whose name reads.
///
/// One rule is this desktop's own (dc-136b, desktop #59): nothing authenticates a plaintext value, so on a FILE
/// it names a row that has no name yet, or repeats the name the row has; it never renames a file this PC already
/// names. A folder keeps core's reader as it is.
fn read_server_name(
    f: &serde_json::Value,
    existing: Option<&FileEntry>,
    file_id: &str,
    master_key: &[u8; 32],
) -> ServerName {
    let Some(name_encrypted) = f["name_encrypted"].as_str().filter(|value| !value.trim().is_empty()) else {
        return ServerName::Absent;
    };
    let mk = beebeeb_core::kdf::MasterKey::from_bytes(*master_key);
    let Ok(name) = beebeeb_core::encrypt::decrypt_name(&mk, file_id, name_encrypted) else {
        return ServerName::Unreadable;
    };
    let name = name.trim();
    if name.is_empty() {
        return ServerName::Unreadable;
    }
    let is_folder = item_kind_from_metadata(f) == ItemKind::Folder || existing.is_some_and(FileEntry::is_dir);
    // Core's own test for "not an envelope" (`decrypt_name`'s plaintext fast path).
    let plaintext = !name_encrypted.starts_with('{');
    if plaintext && !is_folder {
        // The row's path ends in this very name (an old plaintext name may itself hold a `/`).
        let leaf = name.trim_matches('/');
        let repeats = |path: &str| path == leaf || path.strip_suffix(leaf).is_some_and(|parent| parent.ends_with('/'));
        if existing.is_some_and(|entry| !entry.path.is_empty() && !repeats(&entry.path)) {
            return ServerName::Unreadable;
        }
    }
    ServerName::Readable(name.to_string())
}

/// dc-136b: store whether the row's newest server name could be read. The first time a name is unreadable the
/// row is marked (the window shows "name could not be read") and a re-snapshot is asked for, so the real name is
/// read again from the server's list; a later list whose name decrypts (the keys changed, another client fixed
/// the name) clears the mark. An unchanged mark asks nothing, so a name that stays unreadable is no loop.
/// dc-136c: when the keys change, `StateDb::retry_unreadable_names` asks for that list again, and
/// `process_metadata_row` applies a marked row from it whatever its times say.
/// Task 2413: a name that decrypts but is not one name (`undecryptable` is `false`) is marked the same and asks for no
/// list: that would say the same name again.
pub(super) fn record_name_readability(
    db: &StateDb,
    file_id: &str,
    unreadable: bool,
    undecryptable: bool,
    path: &str,
) -> Result<(), EngineError> {
    if unreadable {
        if db.set_name_unreadable(file_id, true)? {
            // Zero-knowledge: the id only, never the blob nor the kept name.
            tracing::warn!(
                file_id = %file_id,
                category = "name_unreadable",
                "the server's name for this item could not be read; its last readable name is kept"
            );
            if undecryptable {
                db.request_resnapshot()?;
            }
        }
    } else if !path.is_empty() && db.set_name_unreadable(file_id, false)? {
        // A line per file, and a shared folder whose keys are back can have many.
        tracing::debug!(file_id = %file_id, "the name of this item can be read again");
    }
    Ok(())
}

/// LD-0113 (spec §5.4): a server row's `system_role` (`"backups_root"` or `null`) into
/// `files.system_role`. A row that does not carry the field leaves the stored role as it is: an older
/// server never sends it (so a new row stays `None`), and the rows this desktop builds itself from a
/// sync op or a parent's rename (`synthesize_op_row`, `rebase_folder_descendants`) carry only the
/// fields that op changed. An explicit `null`, or a role this build does not know, clears it. The
/// `folder_system_role` sync op sets it through [`super::syncflow`].
pub(super) fn apply_system_role_field(db: &StateDb, file_id: &str, f: &serde_json::Value) -> Result<(), EngineError> {
    if let Some(raw) = f.get("system_role") {
        let role = raw.as_str().and_then(beebeeb_types::backup::SystemRole::parse);
        if db.set_system_role(file_id, role)? {
            // Zero-knowledge: the id and the role's wire string, never a name.
            tracing::info!(file_id = %file_id, role = role.map_or("none", |r| r.as_str()), "system role of a folder changed");
            crate::backup_protect::system_role_changed(db, file_id);
        }
    }
    Ok(())
}

/// Task 1640 (review F3): whether `dir` holds only what this PC keeps from a deletion elsewhere:
/// originals that still wait to be removed or whose entry was dismissed (review-151d P2-1),
/// folders that themselves hold only that, and names the sync folder ignores (an Office owner
/// file). Anything else is the person's, and the folder is wanted again. Fails closed (review-151d
/// P3-5): what cannot be read, and a tree deeper than 32, count as held, so a folder the server
/// removed is never created again on an error.
pub(super) fn held_only_for_kept(db: &StateDb, sync_root: &Path, dir: &Path, depth: usize) -> bool {
    if depth >= 32 {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return true;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return true;
        };
        let path = entry.path();
        if entry.file_name().to_str().is_some_and(is_ignored_finder_name) {
            continue;
        }
        let Some(rel) = relative_db_path(sync_root, &path) else {
            return true;
        };
        let held = if entry.file_type().map_or(true, |kind| kind.is_dir()) {
            db.is_removed_folder(&rel).unwrap_or(true) && held_only_for_kept(db, sync_root, &path, depth + 1)
        } else {
            db.is_kept_original(&rel).unwrap_or(true)
        };
        if !held {
            return false;
        }
    }
    true
}

/// How far past the server's own time a row's time must sit before it is read as this PC's op-echo stamp.
const STAMPED_NOW_GAP_SECS: i64 = 86_400;

/// Apply one server metadata row during [`sync_tick`]'s recursive walk,
/// running the same three-way decision the flat sweep used (new → cloud_only;
/// local + remote-moved → conflict check; otherwise refresh metadata). On
/// success returns `Some((resolved_rel_path, item_kind))` so the BFS can
/// recurse into folders using the row's full nested path; returns `None` only
/// when the row is unusable (empty id / undecryptable name).
///
/// fa2-photos: a row that carries the server's `created_at` (a snapshot node, a canonical row) has it kept
/// ([`StateDb::set_server_created_at`]) whatever the decision above was, even for a row it skips. A row an op made
/// carries none and leaves the stored one as it is. The day a photo or video was taken is read from its encrypted
/// record in the same way ([`StateDb::set_photo_taken_at`]): Photos dates a photo by it, else by the server's date.
pub(super) fn process_metadata_row(
    bridge: &EngineBridge,
    f: &serde_json::Value,
    parent_rel_path: &str,
    now_secs: i64,
    source: RowSource,
    _conflicts: &mut Vec<ConflictDetected>,
) -> Result<Option<(String, ItemKind)>, EngineError> {
    let placed = process_metadata_row_decided(bridge, f, parent_rel_path, now_secs, source, _conflicts)?;
    if let Some((path, kind)) = &placed
        && let Some(id) = f["id"].as_str()
    {
        if let Some(created) = json_timestamp_secs(f, &["created_at"]).filter(|at| *at > 0) {
            bridge.db().set_server_created_at(id, created)?;
        }
        // Only what Photos shows: a list costs one more opened record per photo, not per file.
        if *kind != ItemKind::Folder
            && crate::drive_v2::model::is_photo_or_video(path.rsplit('/').next().unwrap_or(path))
            && let Some(sealed) = f["name_encrypted"].as_str()
            && let Some(day) = day_in_record(bridge, id, sealed).or_else(|| {
                let opened = f[crate::owner_keys::OPENED_DAY].as_i64()?;
                Some(Some(opened.div_euclid(1_000)))
            })
        {
            bridge.db().set_photo_taken_at(id, day)?;
        }
    }
    Ok(placed)
}

/// The day the encrypted record `sealed` of file `id` says the photo was taken, in Unix seconds (`Some(None)`: it says
/// none). `None`: the record opens with neither the account's own key for `id` nor the key this PC holds for it (an
/// item somebody else put in a folder of this account).
pub(super) fn day_in_record(bridge: &EngineBridge, id: &str, sealed: &str) -> Option<Option<i64>> {
    let master = bridge.api().master_key();
    let own = beebeeb_core::kdf::MasterKey::from_bytes(*master);
    let opened = beebeeb_core::encrypt::decrypt_name_metadata(&own, id, sealed)
        .ok()
        .or_else(|| {
            let (key, _, _) = owned_material(bridge.db(), master, id).ok()?;
            beebeeb_core::encrypt::decrypt_file_metadata_with_key(&key, sealed).ok()
        })?;
    Some(opened.taken_ms.map(|ms| ms.div_euclid(1_000)))
}

/// `f` with this PC's own version, size and time in place of the older ones it names; `None`: it names no older version.
fn older_than_held(
    db: &StateDb,
    f: &serde_json::Value,
    source: RowSource,
) -> Result<Option<serde_json::Value>, EngineError> {
    let (Some(id), Some(named)) = (f["id"].as_str(), f["version_number"].as_i64()) else {
        return Ok(None);
    };
    if source != RowSource::Op {
        return Ok(None);
    }
    let (Some(row), Some(held)) = (db.get_file(id)?, db.get_file_contract_state(id)?) else {
        return Ok(None);
    };
    if row.is_dir() || named >= held.current_version {
        return Ok(None);
    }
    let mut kept = f.clone();
    kept["version_number"] = held.current_version.into();
    kept["size_bytes"] = row.size_bytes.into();
    kept["updated_at"] = row.remote_updated_at.into();
    if let Some(fields) = kept.as_object_mut() {
        fields.remove("current_object_version_id");
    }
    Ok(Some(kept))
}

fn process_metadata_row_decided(
    bridge: &EngineBridge,
    f: &serde_json::Value,
    parent_rel_path: &str,
    now_secs: i64,
    source: RowSource,
    // Task 2190 (plan §7.1 E1): the detector reports no `ConflictDetected`; a concurrent edit is
    // the parked op. Kept so the tick's conflict plumbing stays as it is.
    _conflicts: &mut Vec<ConflictDetected>,
) -> Result<Option<(String, ItemKind)>, EngineError> {
    let file_id = f["id"].as_str().unwrap_or_default();
    if file_id.is_empty() {
        return Ok(None);
    }
    // A page of the change log can be older than the row: a save lands here between the page and its apply, or the page
    // is applied again. An op that names an earlier version than this PC holds then says nothing about the content;
    // written, it would lower the row's version, and the next save would go up on a base the server refuses.
    let kept_content;
    let f = match older_than_held(bridge.db(), f, source)? {
        Some(row) => {
            kept_content = row;
            &kept_content
        }
        None => f,
    };
    let size = f["size_bytes"].as_i64().unwrap_or(0);
    let remote_updated = json_timestamp_secs(f, &["updated_at"]).unwrap_or(0);

    // §6.3.2: a snapshot node fills a row at version 0, or raises an older one, in any
    // status but Trashing and Conflict. Only the version (and the size) changes here; the
    // short-circuit below still holds for every other field.
    #[cfg(target_os = "macos")]
    if source == RowSource::Snapshot
        && let Some(node_version) = f["version_number"].as_i64()
    {
        let is_uploading = f["is_uploading"].as_bool() == Some(true);
        match bridge
            .db()
            .apply_snapshot_version(file_id, node_version, size, is_uploading)?
        {
            crate::state_db::SnapshotVersion::Raised { old, new } => tracing::warn!(
                file_id = %file_id,
                old_version = old,
                new_version = new,
                "file version raised from the snapshot"
            ),
            crate::state_db::SnapshotVersion::Filled { resolved_ops } => {
                for op_id in resolved_ops {
                    tracing::warn!(
                        op_id = %op_id,
                        file_id = %file_id,
                        base_version = node_version,
                        "queued write based on the version the snapshot reported"
                    );
                }
            }
            crate::state_db::SnapshotVersion::Unchanged | crate::state_db::SnapshotVersion::SkippedUploading => {}
        }
    }

    // Helper to refresh metadata + return the resolved path/kind. The single
    // place that writes the row's nested path and folder/file classification.
    let apply = |bridge: &EngineBridge| -> Result<Option<(String, ItemKind)>, EngineError> {
        let entry = apply_metadata_file_row(
            bridge.db(),
            f,
            Namespace::MyFiles,
            None,
            None,
            PERMISSION_READ | PERMISSION_WRITE | PERMISSION_OWNER,
            now_secs,
            bridge.api().master_key(),
            parent_rel_path,
        )?;
        Ok(entry.map(|e| (e.path, e.item_kind)))
    };

    match bridge.db().get_file(file_id)? {
        // (0) Locally-deleted, server-trash pending (task 0802). The row is in
        // `Trashing` because the user deleted the file and the `TrashFile` op has
        // already succeeded (op removed) OR is still in flight. A `/sync/snapshot`
        // that STILL lists this file is just propagation lag — the server has set
        // `is_trashed=TRUE` but the snapshot read hasn't caught up. We MUST NOT
        // re-materialise the row: neither re-insert it nor flip it back to
        // `CloudOnly`, which would re-mint the placeholder (the "deleted file comes
        // back" race). Keep it EXACTLY as-is (`Trashing`, no placeholder). When the
        // trash finally propagates the file drops out of the snapshot and
        // `prune_absent` removes the row; if the `file_trash` op echo arrives first
        // `apply_sync_op` deletes it. Either way it converges WITHOUT resurrecting.
        Some(entry) if entry.status == FileStatus::Trashing => {
            // 0.9.3: except once, in the list asked for after the update (`settle_trash_once`): an item it lists that
            // was in the Trash at the update, with no trash of it queued here, was restored under a version that did
            // not take that into its rows. One moved to the Trash since stays there.
            if source == RowSource::Snapshot
                && bridge.db().is_settling(file_id)?
                && !bridge.db().has_pending_trash(file_id)?
            {
                bridge.db().set_status(file_id, FileStatus::CloudOnly)?;
                bridge.db().forget_settling(file_id)?;
                return apply(bridge);
            }
            // 0.9.4: nor when it went to the Trash with its folder here, while another device had moved it out of that
            // folder: the server did not trash it. A list that lags is put right by the later `file_trash`. (An op's row
            // names no parent for the top level.)
            let parent = f["parent_id"].as_str().filter(|parent| !parent.is_empty());
            if cfg!(any(target_os = "windows", target_os = "macos", test))
                && (source == RowSource::Op || f.get("parent_id").is_some())
                && parent != entry.parent_id.as_deref().filter(|parent| !parent.is_empty())
                && bridge.db().moved_out_of_the_trash(file_id, parent)?
            {
                tracing::info!(file_id = %file_id, "an item in a folder deleted here was moved out of it elsewhere; it is not in the Trash");
                return apply(bridge);
            }
            // Still report path/kind so a (rare) trashing folder's independent
            // children continue to enumerate; do NOT touch this row's status.
            Ok(Some((entry.path, entry.item_kind)))
        }
        // (1a) New to us but still an in-progress upload (`is_uploading`): it
        // has no completed content yet — hydrating it would 409 — so minting a
        // placeholder shows a broken duplicate in Finder/Explorer (flow 7: an
        // interrupted upload's orphan row). Skip it; once `complete` lands the
        // row is listed with `is_uploading = false` and materialises normally.
        None if f["is_uploading"].as_bool() == Some(true) => Ok(None),
        None => {
            // (1) New to us — insert as cloud_only. base = remote.
            apply(bridge)
        }
        Some(entry) if entry.status == FileStatus::Local => {
            // (2) Local copy + remote moved? Nothing to check if the
            // timestamps haven't drifted past base. Still report the row's
            // path/kind so a folder we already have locally is still descended.
            // Snapshot rows only: an op row's `updated_at` is a local
            // same-second stamp, not a freshness token (see `RowSource::Op`).
            // Task 2445: a row written with an empty path (vault was locked)
            // must be re-applied now that the key may be correct.
            // Task 2538: the time alone is not enough. A snapshot node naming a
            // later version than the row holds re-anchors it whatever the times
            // (a row's time may have been stamped by an earlier build from this
            // PC's clock); one naming an earlier version never does, since the
            // write below would lower the row's version. A node whose upload is
            // still running is left to the time rule, as before.
            if source == RowSource::Snapshot && !entry.path.is_empty() {
                let node_version = f["current_version"]
                    .as_i64()
                    .or_else(|| f["version"].as_i64())
                    .or_else(|| f["version_number"].as_i64());
                let held_version = bridge
                    .db()
                    .get_file_contract_state(file_id)?
                    .map(|contract| contract.current_version);
                match node_version.zip(held_version).map(|(node, held)| node.cmp(&held)) {
                    Some(std::cmp::Ordering::Less) => {
                        tracing::debug!(
                            "sync_tick: snapshot node names an earlier version than this PC holds; skipped"
                        );
                        return Ok(Some((entry.path, entry.item_kind)));
                    }
                    Some(std::cmp::Ordering::Greater) if f["is_uploading"].as_bool() != Some(true) => {}
                    // dc-136c: a row whose name could not be read is applied again from every list (the keys may
                    // have arrived since); its unchanged times say nothing about its name.
                    _ if remote_updated <= entry.remote_updated_at && !bridge.db().name_unreadable(file_id)? => {
                        // An op echo stamps this PC's clock as the row's time (see `synthesize_op_row`), which is
                        // later than the server's own. The snapshot is the server's word: a row whose time is that
                        // stamp (no local write moved `modified_at` off it) takes the server's time, so the window
                        // shows the real date, not "Just now".
                        // Only a stamp days away from the server's time is corrected: a snapshot at a slightly
                        // older time is the time rule's skip and leaves the row as it is.
                        if remote_updated > 0
                            && f["is_uploading"].as_bool() != Some(true)
                            && entry.remote_updated_at - remote_updated > STAMPED_NOW_GAP_SECS
                            && entry.modified_at == entry.remote_updated_at
                        {
                            let mut corrected = entry.clone();
                            corrected.remote_updated_at = remote_updated;
                            corrected.modified_at = remote_updated;
                            bridge.db().upsert_file(&corrected)?;
                        }
                        return Ok(Some((entry.path, entry.item_kind)));
                    }
                    _ => {}
                }
            }

            // Task 2190 (follow-up 1, plan §7.2 as corrected after review-169 #7): a `Local` row has no
            // pending write (a queued or parked one makes the row `Uploading` or `Error`, branch 3), so
            // the pull re-anchors it to the server's version. An edit on disk that the scan has not
            // queued yet keeps its base (1640's agreed content, which this write never touches), is
            // queued on it, refused as stale and parked: the parked op is the conflict (E1). The pull
            // reads no file: `content_hash` is not read either (E2), and no hash is taken on a cold
            // cache just to choose a log line.
            let mut updated = entry.clone();
            updated.remote_updated_at = remote_updated;
            updated.size_bytes = size;
            updated.modified_at = remote_updated;
            bridge.db().upsert_file(&updated)?;
            apply(bridge)
        }
        Some(entry) => {
            // (3) Pending download/upload/conflict/error — let the dedicated
            // path own its transitions, but still refresh cloud_only/downloading
            // metadata (and always report path/kind so folders are descended).
            // Task 2445 / P3-3: an empty path without a pending op (not Uploading,
            // not Conflict) is re-applied so the heal can name it.
            // dc-136c: the same for a row whose name could not be read and that kept its last good path.
            let heal_empty = !matches!(entry.status, FileStatus::Uploading | FileStatus::Conflict)
                && (entry.path.is_empty() || bridge.db().name_unreadable(file_id)?);
            if matches!(entry.status, FileStatus::CloudOnly | FileStatus::Downloading) || heal_empty {
                return apply(bridge);
            }
            // Audit S12: its content is this device's to send or settle, its name and folder are the server's.
            let leaf = server_leaf(bridge.db(), f, Some(&entry), file_id, bridge.api().master_key())?.leaf;
            let leaf = crate::shared_container::own_leaf(parent_rel_path, leaf, file_id);
            let path = bridge.db().follow_server_place(
                file_id,
                Some(leaf.as_str()),
                f["parent_id"].as_str().filter(|parent| !parent.is_empty()),
                parent_rel_path,
            )?;
            Ok(Some((path.unwrap_or(entry.path), entry.item_kind)))
        }
    }
}

// Task 2538 (engine) and L409: a version restored elsewhere reaches this PC; Keep there into the file's own place.
#[cfg(test)]
#[path = "restore_elsewhere_tests.rs"]
mod restore_elsewhere_tests;

// dc-re-f: a row an op echo stamped "now" takes the server's date from the snapshot.
#[cfg(test)]
#[path = "just_now_dates_tests.rs"]
mod just_now_dates_tests;

// dc-136c: which server names are readable, and the retry of the unreadable ones when the keys change.
#[cfg(test)]
#[path = "name_unreadable_tests.rs"]
mod name_unreadable_tests;

// fa2-photos: the server's creation time is kept from every list; a thumbnail op moves no photo's times.
#[cfg(test)]
#[path = "photo_dates_tests.rs"]
mod photo_dates_tests;
