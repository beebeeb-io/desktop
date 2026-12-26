//! Opaque owner-key state and account-scoped transport. Crypto belongs to core.

use crate::state_db::StateDb;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::sync::Arc;

use beebeeb_core::{
    encrypt::NameMetadata,
    item_id::ItemClass,
    kdf::{FileKey, MasterKey},
    owned_keys::ItemKind,
};
use beebeeb_sync::key_resolution::{self as keys, FolderWrap};
use std::collections::{HashMap, HashSet};

pub struct PreparedOwnedRow {
    pub row: Value,
    pub record: OwnedKeyRecord,
    pub readable: bool,
}

struct Custody {
    key: FileKey,
    version: Option<i32>,
    /// Durable "this device has seen custody" memory. Only a real custody
    /// record or a purpose-bound registration sets it (L7c/L7d).
    remember: bool,
}
/// dc-163: records a prepare pass writes per commit. One commit is a short insert loop (no other
/// work runs under the lock), so it can be larger than the ingest's row batch.
const RECORDS_PER_COMMIT: usize = 5_000;

/// dc-163: the records a prepare pass has decided but not yet written. They are written
/// [`RECORDS_PER_COMMIT`] at a time in one transaction (the first pull wrote one commit per row),
/// and always before anything that reads another row's record or posts a wrap. A pass that fails
/// or dies before a write loses only records the next pass derives again.
struct PendingRecords {
    rows: Vec<OwnedKeyRecord>,
    index: HashMap<String, usize>,
    revision: u64,
}

impl PendingRecords {
    fn new(db: &StateDb) -> Self {
        Self {
            rows: Vec::new(),
            index: HashMap::new(),
            revision: db.account_revision(),
        }
    }

    /// The record of `id`: the one decided in this pass, else the stored one.
    fn get(&self, db: &StateDb, id: &str) -> anyhow::Result<Option<OwnedKeyRecord>> {
        match self.index.get(id) {
            Some(&at) => Ok(Some(self.rows[at].clone())),
            None => Ok(db.get_owned_key_record(id)?),
        }
    }

    fn put(&mut self, scope: &AccountScope<'_>, record: &OwnedKeyRecord) -> anyhow::Result<()> {
        scope.check()?;
        match self.index.get(&record.file_id) {
            Some(&at) => self.rows[at] = record.clone(),
            None => {
                self.index.insert(record.file_id.clone(), self.rows.len());
                self.rows.push(record.clone());
            }
        }
        if self.rows.len() >= RECORDS_PER_COMMIT {
            self.flush(scope)?;
        }
        Ok(())
    }

    /// Writes every pending record in one transaction, only while the account is still the
    /// pass's (the revision is checked under the database lock, as `AccountScope::put` does).
    fn flush(&mut self, scope: &AccountScope<'_>) -> anyhow::Result<()> {
        if self.rows.is_empty() {
            return Ok(());
        }
        scope.check()?;
        scope.db.put_owned_key_records_at_revision(&self.rows, self.revision)?;
        self.rows.clear();
        self.index.clear();
        Ok(())
    }
}

/// The sent invites (`GET /shares/invites/sent`) as one maintenance pass read them. Every folder of a pass reads its
/// custody through its own [`Batch`]; without this each of them asked for the same list again.
#[derive(Default)]
pub(crate) struct PassInvites(std::sync::Mutex<Option<Vec<Value>>>);

impl PassInvites {
    fn get(&self) -> Option<Vec<Value>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, invites: &Option<Vec<Value>>) {
        if invites.is_some() {
            *self.0.lock().unwrap_or_else(|e| e.into_inner()) = invites.clone();
        }
    }
}

#[derive(Default)]
struct Batch {
    /// The parent of each row, by id: all that [`Batch::shared_root`] reads of it. The rows themselves are held once.
    parents: HashMap<String, Option<String>>,
    custody: HashMap<String, Option<Custody>>,
    /// Typed per-folder failures, so a batch asks once per folder whether its
    /// custody is usable instead of once per row.
    failures: HashMap<String, SharedFolderKeyError>,
    inventory: HashMap<String, HashMap<String, Value>>,
    invites: Option<Vec<Value>>,
}

fn parent_of(row: &Value) -> Option<String> {
    row["parent_id"].as_str().map(str::to_string)
}

fn missing(error: &anyhow::Error) -> bool {
    crate::engine_bridge::error_http_status(error) == Some(404) || error.to_string().starts_with("HTTP 404 ")
}

/// The server's "this invite's rows are not yours to read" answers (task 2276
/// P3-A): 404 when the invite is gone or not ours, 400 for `not a folder share`
/// and `invite not approved` (server `invites.rs::get_folder_keys`). Only these
/// mean "try another approved invite" — authentication, other client errors,
/// server errors and transport failures must reach the caller.
fn invite_rows_gone(error: &anyhow::Error) -> bool {
    matches!(crate::engine_bridge::error_http_status(error), Some(400 | 404))
        || ["HTTP 400 ", "HTTP 404 "]
            .iter()
            .any(|prefix| error.to_string().starts_with(prefix))
}

/// These statuses describe the pre-feature custody endpoint only. Authentication,
/// transport and other server failures must never select the legacy reader.
pub fn custody_absent(error: &anyhow::Error) -> bool {
    matches!(crate::engine_bridge::error_http_status(error), Some(404 | 405 | 501))
        || ["HTTP 404 ", "HTTP 405 ", "HTTP 501 "]
            .iter()
            .any(|prefix| error.to_string().starts_with(prefix))
}

/// A shared folder whose owner copy cannot be trusted (task 2265). Typed so a
/// caller can tell "no key" from a transport failure and never fall back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedFolderKeyError {
    /// An APPROVED invite exists, but no owner copy opens: not purpose-bound,
    /// and not a legacy copy with possession proof over that invite's rows.
    Unverified,
    /// The folder still has legacy key rows and its owner must upgrade it
    /// before custody can exist (task 2258, L11).
    UpgradeRequired,
    /// There is no custody key here: either the invite copy was only proven as
    /// a legacy key (read-only for one batch, L11), or the deployment's
    /// shared-folders feature gate answered that custody is unavailable
    ///. Never a reason to write a key.
    NoCustody,
    /// This device has seen custody for the folder, and the server now answers
    /// that it is absent (L7c, task 2279 R2). Refuses this row only: the
    /// folder is never read as legacy and the seen-custody fact is never
    /// forgotten.
    CustodyGone,
}

impl std::fmt::Display for SharedFolderKeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unverified => f.write_str("Can't verify this folder's existing sharing key."),
            Self::UpgradeRequired => {
                f.write_str("The owner must upgrade this folder before its keys can be used here.")
            }
            Self::NoCustody => f.write_str("This folder has no custody key here."),
            Self::CustodyGone => f.write_str("This folder's keys are unavailable"),
        }
    }
}

impl std::error::Error for SharedFolderKeyError {}

/// Either typed state means this row gets no key on this pass: no custody is
/// registered, no key is minted, and no L8 envelope is pinned under it.
pub fn shared_folder_key_unavailable(error: &anyhow::Error) -> bool {
    error.downcast_ref::<SharedFolderKeyError>().is_some()
}

/// Open only the purpose-bound owner-copy format.
/// The wire frame is `nonce(12) || ciphertext(48)`.
fn invite_owner_copy(master: &MasterKey, id: &str, frame: &[u8]) -> Option<FileKey> {
    if frame.len() != 60 {
        return None;
    }
    let blob = beebeeb_types::EncryptedBlob {
        cipher_suite: beebeeb_types::CipherSuite::V1Aes256Gcm,
        nonce: frame[..12].to_vec(),
        ciphertext: frame[12..].to_vec(),
    };
    beebeeb_core::kdf::unwrap_invite_owner_copy(master, id.as_bytes(), &blob).ok()
}

/// L10: the `format` a key write declares. A custody folder's rows are L7; a
/// no-custody (legacy) write sends no `format` at all.
pub fn custody_write_format(has_custody: bool) -> Option<&'static str> {
    has_custody.then_some("l7")
}

fn folder(row: &Value) -> bool {
    row["is_folder"].as_bool() == Some(true) || row["kind"] == "folder"
}

/// The served id decides the class (2275 L12); attribution and envelopes never do.
fn class_of(id: &str) -> anyhow::Result<ItemClass> {
    beebeeb_core::item_id::item_class(id).map_err(|error| anyhow::anyhow!("{error}"))
}

pub fn row_kind(row: &Value) -> ItemKind {
    if folder(row) { ItemKind::Folder } else { ItemKind::File }
}

fn authenticate(key: &FileKey, encrypted: &str) -> anyhow::Result<NameMetadata> {
    // Known foreign folders need authenticated names too. Core's display-only
    // folder reader permits plaintext legacy names; the file reader refuses it.
    let metadata = beebeeb_core::encrypt::decrypt_file_metadata_with_key(key, encrypted)?;
    anyhow::ensure!(
        !metadata.name.is_empty()
            && !metadata.name.contains('/')
            && !metadata.name.contains('\\')
            && crate::reject_unsafe_rel_path(&metadata.name).is_ok(),
        "unsafe decrypted item name"
    );
    Ok(metadata)
}

pub fn record_key(
    master: &MasterKey,
    record: &OwnedKeyRecord,
    kind: ItemKind,
) -> anyhow::Result<(FileKey, NameMetadata)> {
    // A block already persisted by a build that fingerprinted it survives the
    // fingerprint growing a field: the flag, not equality, is the block.
    if record.blocked_fingerprint.is_some() {
        anyhow::bail!("item key is unavailable");
    }
    match class_of(&record.file_id)? {
        // The class decides (L12): no served or persisted envelope is opened
        // for an owner id, and its key must authenticate the served name (A1).
        ItemClass::Owner => {
            let resolved =
                keys::resolve_owned_key(master, &record.file_id, kind, None, None, &record.name_encrypted, None)?;
            let metadata = authenticate(&resolved.key, &record.name_encrypted)?;
            Ok((resolved.key, metadata))
        }
        ItemClass::Foreign => {
            for wrap in [record.owner_wrap.as_deref(), record.pending_owner_wrap.as_deref()]
                .into_iter()
                .flatten()
            {
                if let Ok(key) = keys::unwrap_owner_file_key(master, &record.file_id, wrap)
                    && let Ok(metadata) = authenticate(&key, &record.name_encrypted)
                {
                    return Ok((key, metadata));
                }
            }
            anyhow::bail!("item key is unavailable")
        }
    }
}

/// The Finder/Explorer display name for a listed item (L12). The class decides
/// which reader runs; a plaintext owner name is display text, never a key
/// selector. `None` means the name is unavailable and must not be shown.
pub fn display_name(file_meta: &Value, id: &str, master_key: &[u8; 32]) -> Option<String> {
    let name = file_meta["name_encrypted"].as_str()?;
    let mk = MasterKey::from_bytes(*master_key);
    let kind = row_kind(file_meta);
    let class = beebeeb_core::item_id::item_class(id).ok()?;
    if class == ItemClass::Owner && !name.starts_with('{') {
        return Some(name.to_string()).filter(|name| safe_display_name(name));
    }
    let owner = match class {
        ItemClass::Owner => None,
        ItemClass::Foreign => normalize_wrap(&file_meta["owner_wrapped_file_key"]).ok()?,
    };
    let resolved = keys::resolve_owned_key(&mk, id, kind, owner.as_deref(), None, name, None).ok()?;
    let display = match resolved.name {
        keys::ResolvedName::Encrypted(metadata) => metadata.name,
        keys::ResolvedName::Plaintext(text) => text,
    };
    Some(display).filter(|name| safe_display_name(name))
}

/// Whether the encrypted name of the served `row` of the own item `id` opens under one of the keys an own item can have
/// and be written with.
pub(crate) fn own_name_opens(master_key: &[u8; 32], id: &str, row: &Value) -> bool {
    let master = MasterKey::from_bytes(*master_key);
    row["name_encrypted"].as_str().is_some_and(|name| {
        matches!(class_of(id), Ok(ItemClass::Owner))
            && keys::resolve_owned_key(&master, id, row_kind(row), None, None, name, None)
                .is_ok_and(|resolved| resolved.write_target.is_some() && authenticate(&resolved.key, name).is_ok())
    })
}

pub fn safe_display_name(name: &str) -> bool {
    crate::reject_unsafe_rel_path(name).is_ok() && !name.contains('/') && !name.contains('\\')
}

mod activity;
mod moves;
pub use moves::MoveNeedsAdoption;
mod requests;
mod scope;

// The keys of what the owner adds to a shared folder: noted here, sent only by the window's share (W16).
pub(crate) mod publish;
mod upgrade;

pub use scope::{AccountScope, normalize_wrap};

#[allow(unused_imports)]
pub(crate) use requests::{OPENED_DAY, OPENED_NAME, RequestKeys, rename_material};
#[allow(unused_imports)]
pub use requests::{RequestName, RequestNameKey, block_malformed_row, request_envelope, request_upload_fields};

/// The item's real kind as this device last stored it. A key record does not
/// carry one, and assuming a file would ask the resolver for the wrong L7 kind.
pub fn kind_in_db(db: &StateDb, id: &str) -> ItemKind {
    match db.get_file(id).ok().flatten().map(|entry| entry.item_kind) {
        Some(crate::state_db::ItemKind::Folder) => ItemKind::Folder,
        _ => ItemKind::File,
    }
}

/// P3-2 (task 2445): a typed return so callers distinguish a real name from a blocked label
/// without comparing the label string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredName {
    /// The decrypted display name.
    Name(String),
    /// The row is blocked; the label is `blocked_name(id)`.
    Blocked,
    /// No record or no name could be resolved.
    None,
}

impl StoredName {
    /// For test compatibility: returns `Some(&str)` for Name, None otherwise.
    pub fn as_deref(&self) -> Option<&str> {
        match self {
            StoredName::Name(name) => Some(name.as_str()),
            _ => Option::None,
        }
    }
}

pub fn stored_name(db: &StateDb, id: &str, master: &[u8; 32]) -> anyhow::Result<StoredName> {
    let Some(record) = db.get_owned_key_record(id)? else {
        return Ok(StoredName::None);
    };
    if record.blocked_fingerprint.is_some() {
        return Ok(StoredName::Blocked);
    }
    Ok(
        match record_key(&MasterKey::from_bytes(*master), &record, kind_in_db(db, id)) {
            Ok((_, metadata)) => StoredName::Name(metadata.name),
            // P2-9: a foreign id has no derived key, so the listing's fallback
            // reader would seal/open a key the attacker chose and then show the
            // server's plaintext name. The row is unavailable, by its class.
            Err(_) if class_of(id).ok() == Some(ItemClass::Foreign) => StoredName::Blocked,
            Err(_) => StoredName::None,
        },
    )
}

impl Batch {
    async fn custody(&mut self, scope: &AccountScope<'_>, id: &str) -> anyhow::Result<()> {
        if self.custody.contains_key(id) {
            return Ok(());
        }
        if let Some(error) = self.failures.get(id) {
            return Err(anyhow::Error::new(*error));
        }
        scope.check()?;
        let response = scope.api.get_shared_folder(id).await;
        scope.check()?;
        let master = MasterKey::from_bytes(*scope.api.master_key());
        let custody = match response {
            Ok(row) => {
                // An invalid permanent record is never replaced from an invite.
                normalize_wrap(&row["owner_wrapped_folder_key"])
                    .ok()
                    .flatten()
                    .and_then(|wrap| keys::unwrap_folder_custody(&master, id, &wrap).ok())
                    .map(|key| Custody {
                        key,
                        version: row["key_version"].as_i64().map(|version| version as i32),
                        remember: true,
                    })
            }
            Err(error) if custody_absent(&error) => {
                // Task 2279 R2 / L7c: a device that has seen custody for this
                // folder must never downgrade it to a legacy read, whatever
                // the server answers now. A typed refusal blocks this row and
                // is swallowed where the other typed states are; the
                // seen-custody fact stays.
                if scope.db.has_seen_folder_custody(id)? {
                    let refused = SharedFolderKeyError::CustodyGone;
                    self.failures.insert(id.to_string(), refused);
                    return Err(anyhow::Error::new(refused));
                }
                if !missing(&error) {
                    self.custody.insert(id.to_string(), None);
                    return Ok(());
                }
                match self.invite_owner_key(scope, &master, id).await {
                    Ok(custody) => custody,
                    Err(error) => {
                        if let Some(typed) = error.downcast_ref::<SharedFolderKeyError>() {
                            self.failures.insert(id.to_string(), *typed);
                        }
                        return Err(error);
                    }
                }
            }
            Err(error) => return Err(error),
        };
        if custody.as_ref().is_some_and(|custody| custody.remember) {
            scope.remember_custody(id)?;
        }
        self.custody.insert(id.to_string(), custody);
        Ok(())
    }

    /// Task 2265 / L9: recover the folder key from the owner copy of an
    /// APPROVED invite only — never the first invite of any status.
    ///
    /// The purpose-bound format opens on its own and is registered as custody
    /// first (L7b, declaring L10's `format: "l7"`). A legacy copy opens only
    /// when core proves possession over that same invite's rows; such a key is
    /// used for this batch only and is never registered (L11: only the
    /// owner's upgrade can give that folder custody). An approved copy that
    /// opens neither way is a typed error, never an empty key: a caller must
    /// never mint a second key for a folder that already has members.
    async fn invite_owner_key(
        &mut self,
        scope: &AccountScope<'_>,
        master: &MasterKey,
        id: &str,
    ) -> anyhow::Result<Option<Custody>> {
        if self.invites.is_none() {
            let body = match scope.api.sent_folder_invites().await {
                Ok(body) => body,
                // A server without the invites endpoint simply has none: a
                // folder with no custody and no invite is unavailable, never
                // a failed tick (L12: foreign items never abort the batch).
                Err(error) if custody_absent(&error) => Value::Null,
                Err(error) => return Err(error),
            };
            scope.check()?;
            self.invites = Some(body["invites"].as_array().cloned().unwrap_or_default());
        }
        let mut approved: Vec<Value> = self
            .invites
            .as_ref()
            .map(|invites| {
                invites
                    .iter()
                    .filter(|invite| {
                        invite["file_id"] == id && invite["is_folder_share"] == true && invite["status"] == "approved"
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if approved.is_empty() {
            return Ok(None);
        }
        // Newest first: the server keeps one row set per folder and serves it
        // through the invite being read.
        approved.sort_by(|a, b| {
            b["created_at"]
                .as_str()
                .unwrap_or_default()
                .cmp(a["created_at"].as_str().unwrap_or_default())
        });
        // every approved purpose-bound copy is tried before any
        // legacy copy. A newer legacy invite must not beat an older
        // purpose-bound one.
        for invite in &approved {
            let Some(copy) = normalize_wrap(&invite["encrypted_owner_folder_key"]).ok().flatten() else {
                continue;
            };
            if let Some(key) = invite_owner_copy(master, id, &copy) {
                return self.register_custody(scope, master, id, key).await;
            }
        }
        for invite in &approved {
            let Some(copy) = normalize_wrap(&invite["encrypted_owner_folder_key"]).ok().flatten() else {
                continue;
            };
            let Some(invite_id) = invite["id"].as_str() else {
                continue;
            };
            // one invite's rows can be gone (a race
            // made it unapproved between the two reads). Only the server's
            // own "gone / not approved" answers skip it; a 401, another client
            // error, a 5xx or a transport failure is the batch's failure.
            let rows = match self.invite_rows(scope, invite_id).await {
                Ok(rows) => rows,
                Err(error) if invite_rows_gone(&error) => {
                    scope.check()?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if let Some(key) = beebeeb_core::kdf::open_legacy_invite_owner_copy(
                master,
                id.as_bytes(),
                &copy,
                rows.iter().map(|(file_id, wrap)| (file_id.as_bytes(), wrap.as_slice())),
            ) {
                // Proven for this batch only; registering it would need the
                // owner's upgrade (L11), so it is never written as custody.
                return Ok(Some(Custody {
                    key,
                    version: None,
                    remember: false,
                }));
            }
        }
        Err(anyhow::Error::new(SharedFolderKeyError::Unverified))
    }

    /// The folder's key rows as served through one APPROVED invite. They are
    /// only possession proof for a legacy owner copy.
    async fn invite_rows(&self, scope: &AccountScope<'_>, invite_id: &str) -> anyhow::Result<Vec<(String, Vec<u8>)>> {
        let body = scope.api.get_folder_keys(invite_id).await?;
        scope.check()?;
        Ok(body["keys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let file_id = entry["file_id"].as_str()?;
                let wrap = normalize_wrap(&entry["encrypted_file_key"]).ok().flatten()?;
                Some((file_id.to_string(), wrap))
            })
            .collect())
    }

    /// Register a purpose-bound key as the folder's custody record (L7b),
    /// declaring L7 (L10). A 409 `upgrade_required` is its own typed state and
    /// is never retried as a legacy write (L11).
    async fn register_custody(
        &self,
        scope: &AccountScope<'_>,
        master: &MasterKey,
        id: &str,
        key: FileKey,
    ) -> anyhow::Result<Option<Custody>> {
        let wrap = STANDARD.encode(keys::wrap_folder_custody(master, id, &key)?);
        scope.check()?;
        match scope
            .api
            .register_shared_folder_key(id, &wrap, 1, custody_write_format(true))
            .await
        {
            Ok(_) => {}
            Err(error) if crate::api_client::upgrade_required(&error) => {
                return Err(anyhow::Error::new(SharedFolderKeyError::UpgradeRequired));
            }
            // with the feature gate off, web main still writes
            // purpose-bound owner copies but this deployment cannot hold
            // custody. That is a typed "no custody here", swallowed for the
            // row like `UpgradeRequired`; never a legacy write or a retry.
            Err(error) if crate::api_client::custody_unavailable(&error) => {
                return Err(anyhow::Error::new(SharedFolderKeyError::NoCustody));
            }
            // Another client registered a newer wrap first; re-read below.
            Err(error) if error.to_string().contains("key_version_conflict") => {}
            // Review 2276 P3-C: the server answers 404 from the custody PUT when
            // the folder is missing, not owned by the caller, or trashed
            // (`ensure_owned_folder`, shared_folders.rs:293-304) and when the
            // stored row is gone or owned by someone else (:650). A snapshot can
            // carry a live row under a trashed folder (its query has no ancestor
            // check), so this is the same typed "no custody here" as the feature
            // gate — never a reason to abort the whole batch.
            Err(error) if missing(&error) => {
                return Err(anyhow::Error::new(SharedFolderKeyError::NoCustody));
            }
            Err(error) => return Err(error),
        }
        scope.check()?;
        let winner = scope.api.get_shared_folder(id).await?;
        scope.check()?;
        let version = winner["key_version"].as_i64().map(|version| version as i32);
        let winner_key = normalize_wrap(&winner["owner_wrapped_folder_key"])
            .ok()
            .flatten()
            .and_then(|wrap| keys::unwrap_folder_custody(master, id, &wrap).ok());
        Ok(Some(Custody {
            key: winner_key.unwrap_or(key),
            version,
            remember: true,
        }))
    }

    async fn shared_root(
        &mut self,
        scope: &AccountScope<'_>,
        row: &Value,
        previous: Option<&str>,
    ) -> anyhow::Result<Option<String>> {
        let mut next = row["parent_id"]
            .as_str()
            .map(str::to_string)
            .or_else(|| previous.map(str::to_string));
        let mut seen = HashSet::new();
        while let Some(id) = next {
            if !seen.insert(id.clone()) {
                return Ok(None);
            }
            self.custody(scope, &id).await?;
            if self.custody.get(&id).is_some_and(Option::is_some) {
                return Ok(Some(id));
            }
            if !self.parents.contains_key(&id) {
                scope.check()?;
                let parent = scope.api.get_file(&id).await;
                scope.check()?;
                match parent {
                    Ok(parent) => {
                        self.parents.insert(id.clone(), parent_of(&parent));
                    }
                    Err(e) if missing(&e) => return Ok(None),
                    Err(e) => return Err(e),
                }
            }
            next = self.parents[&id].clone();
        }
        Ok(None)
    }

    async fn child_wrap(&mut self, scope: &AccountScope<'_>, root: &str, id: &str) -> anyhow::Result<Option<Vec<u8>>> {
        if !self.inventory.contains_key(root) {
            let inventory = scope
                .inventory(root)
                .await?
                .into_iter()
                .filter_map(|r| Some((r["file_id"].as_str()?.to_string(), r)))
                .collect();
            self.inventory.insert(root.to_string(), inventory);
        }
        let value = self.inventory[root]
            .get(id)
            .map(|r| &r["encrypted_file_key"])
            .unwrap_or(&Value::Null);
        Ok(normalize_wrap(value).ok().flatten())
    }
}

/// Constant-time key comparison: the position of a difference must not leak.
fn same_key(left: &FileKey, right: &FileKey) -> bool {
    use subtle::ConstantTimeEq;
    left.as_bytes().ct_eq(right.as_bytes()).into()
}

async fn verify_winner(
    scope: &AccountScope<'_>,
    record: &mut OwnedKeyRecord,
    key: &FileKey,
    canonical: &Value,
) -> anyhow::Result<bool> {
    let Some(frame) = normalize_wrap(&canonical["owner_wrapped_file_key"])? else {
        return Ok(false);
    };
    let winner = keys::unwrap_owner_file_key(&MasterKey::from_bytes(*scope.api.master_key()), &record.file_id, &frame)?;
    if !same_key(&winner, key) {
        record.blocked_fingerprint = Some(record.fingerprint());
        scope.put(record)?;
        anyhow::bail!("immutable owner envelope conflicts with authenticated item key");
    }
    record.owner_wrap = Some(frame);
    record.pending_owner_wrap = None;
    record.blocked_fingerprint = None;
    scope.put(record)?;
    Ok(true)
}

async fn adopt(
    scope: &AccountScope<'_>,
    record: &mut OwnedKeyRecord,
    key: &FileKey,
    read_first: bool,
) -> anyhow::Result<bool> {
    // A24: a served second wrap never replaces the authenticated winner.
    if let Some(frame) = record.owner_wrap.as_deref()
        && keys::unwrap_owner_file_key(&MasterKey::from_bytes(*scope.api.master_key()), &record.file_id, frame)
            .is_ok_and(|winner| !same_key(&winner, key))
    {
        record.blocked_fingerprint = Some(record.fingerprint());
        scope.put(record)?;
        anyhow::bail!("immutable owner envelope conflicts with authenticated item key");
    }
    if read_first {
        let canonical = scope.api.get_file(&record.file_id).await?;
        scope.check()?;
        if verify_winner(scope, record, key, &canonical).await? {
            return Ok(true);
        }
    }
    // Persist before POST. A network error can follow a committed write, so
    // confirm the immutable winner even when POST's answer was lost.
    let _answer = scope.adopt(record).await;
    scope.check()?;
    let canonical = scope.api.get_file(&record.file_id).await?;
    scope.check()?;
    verify_winner(scope, record, key, &canonical).await
}

impl crate::engine_bridge::EngineBridge {
    pub async fn maintain_owned_keys(&self, now: i64) -> anyhow::Result<()> {
        let scope = self.owner_key_scope();
        scope.check()?;
        let dirty = self.db().dirty_shared_index_roots()?;
        let pending = self.db().has_pending_owner_wrap()?;
        if (pending || !dirty.is_empty()) && self.db().claim_owned_key_maintenance(now)? {
            let _ = self.retry_owner_adoptions().await;
            scope.check()?;
            let invites = PassInvites::default();
            for root in dirty {
                // Durable markers retain failed or partial work for the next pass.
                let _ = self.repair_shared_folder_index_in(&root, &invites).await;
                scope.check()?;
            }
        }
        self.look_for_own_shared_folders(now).await;
        Ok(())
    }

    pub async fn append_shared_activity(&self, feed: &mut crate::account_dto::ActivityFeed) -> anyhow::Result<()> {
        let scope = self.owner_key_scope();
        let roots: std::collections::BTreeSet<_> = self
            .db()
            .list_owned_key_records()?
            .into_iter()
            .filter_map(|r| r.shared_root_id)
            .collect();
        for root in roots {
            let Ok(rows) = self.shared_folder_activity(&root).await else {
                scope.check()?;
                continue;
            };
            for row in rows {
                let id = format!("shared-folder:{}:{}", root, row["id"].as_str().unwrap_or_default());
                if feed.events.iter().any(|e| e.id == id) {
                    continue;
                }
                let label = row["label"].as_str().unwrap_or("shared folder");
                let actor = row["actor"].as_str().unwrap_or("Someone");
                feed.events.push(crate::account_dto::ActivityFeedEvent {
                    id,
                    event_type: "shared_folder.activity".into(),
                    subject: Some(label.into()),
                    details: Some(format!(
                        "{actor}: {} ({})",
                        row["kind"].as_str().unwrap_or("updated"),
                        row["item_count"].as_u64().unwrap_or(1)
                    )),
                    origin: None,
                    created_at: row["last_at"].as_str().unwrap_or_default().into(),
                });
                feed.total += 1;
            }
        }
        scope.check()?;
        feed.events
            .sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| a.id.cmp(&b.id)));
        Ok(())
    }

    pub async fn prepare_owned_rows(&self, rows: &[Value]) -> anyhow::Result<Vec<PreparedOwnedRow>> {
        self.prepare_rows_as(rows.to_vec(), &mut |_| {}, |prepared| prepared).await
    }

    /// RE-a: the rows alone of [`Self::prepare_owned_rows`], for a whole list, telling `progress` how many rows are done
    /// before each row (the first listing's bar and log; the caller decides how often it reports). It takes the rows: a
    /// whole list is a few GB on a large account, so each row is moved on and never copied, and its key record goes once
    /// it is stored.
    pub async fn prepare_owned_rows_reporting(
        &self,
        rows: Vec<Value>,
        progress: &mut (dyn FnMut(usize) + Send),
    ) -> anyhow::Result<Vec<Value>> {
        self.prepare_rows_as(rows, progress, |prepared| prepared.row).await
    }

    /// The prepare pass; `keep` takes what the caller needs of each prepared row.
    async fn prepare_rows_as<T: Send>(
        &self,
        rows: Vec<Value>,
        progress: &mut (dyn FnMut(usize) + Send),
        keep: fn(PreparedOwnedRow) -> T,
    ) -> anyhow::Result<Vec<T>> {
        let scope = self.owner_key_scope();
        let master = MasterKey::from_bytes(*self.api().master_key());
        let mut batch = Batch::default();
        // Loaded once per pass, and only when a request row actually needs it.
        let mut requests: Option<RequestKeys> = None;
        for row in &rows {
            if let Some(id) = row["id"].as_str() {
                batch.parents.insert(id.to_string(), parent_of(row));
            }
        }
        let mut prepared = Vec::with_capacity(rows.len());
        let mut pending = PendingRecords::new(self.db());
        for (done, mut row) in rows.into_iter().enumerate() {
            progress(done);
            scope.check()?;
            let Some(id) = row["id"].as_str().filter(|s| !s.is_empty()).map(str::to_string) else {
                continue;
            };
            let id = id.as_str();
            let old = pending.get(self.db(), id)?;
            let mut record = old.clone().unwrap_or_else(|| OwnedKeyRecord {
                file_id: id.to_string(),
                ..Default::default()
            });
            // L12: only the id class says whether a row is foreign. Served
            // attribution and envelopes never do.
            let class = class_of(id).ok();
            let is_foreign = class == Some(ItemClass::Foreign);
            let known_foreign = is_foreign;
            let text = row["name_encrypted"].as_str();
            let has_name = text.is_some();
            let derived_readable =
                text.is_some_and(|text| beebeeb_core::encrypt::decrypt_name_metadata(&master, id, text).is_ok());
            let sparse = !has_name && row["name"].is_null() && row["path"].is_null();
            // An owner row never needs the canonical listing for its key. A
            // foreign row does when the event carries no envelope and none is
            // persisted yet: the L8 frame lives on the item detail.
            let needs_envelope = is_foreign
                && text.is_some_and(|text| text.starts_with('{'))
                && record.owner_wrap.is_none()
                && row.get("owner_wrapped_file_key").is_none();
            if sparse || needs_envelope || (!derived_readable && !known_foreign && has_name) {
                let canonical = scope.api.get_file(id).await;
                scope.check()?;
                match canonical {
                    Ok(canonical) => row = canonical,
                    // An unreadable name whose canonical row is gone: keep it
                    // blocked so the mirror does not prune a file the snapshot
                    // still lists (task 2445, night slice 65).
                    Err(error) if missing(&error) && !sparse && !needs_envelope => {}
                    // A sparse or envelope-only row that is truly gone: omit it.
                    Err(error) if missing(&error) => continue,
                    Err(error) => return Err(error),
                }
                anyhow::ensure!(row["id"].as_str() == Some(id), "canonical item id mismatch");
                batch.parents.insert(id.to_string(), parent_of(&row));
            }
            record.foreign_added = is_foreign;
            if let Some(text) = row["name_encrypted"].as_str() {
                record.name_encrypted = text.to_string();
            }
            let mut malformed = false;
            if is_foreign {
                malformed = match normalize_wrap(&row["owner_wrapped_file_key"]) {
                    Ok(Some(wrap)) => {
                        record.owner_wrap = Some(wrap);
                        false
                    }
                    Ok(None) => false,
                    Err(_) => true,
                };
            } else {
                // A1b: an owner id's key is derived; a persisted pre-L12 envelope is cleared, never POSTed.
                record.owner_wrap = None;
                record.pending_owner_wrap = None;
            }
            record.member_added |= !row["uploaded_by"].is_null();
            record.blocked_fingerprint = None;
            // Only this pass writes these two; what the server sent under their names is dropped.
            if let Some(fields) = row.as_object_mut() {
                fields.remove(OPENED_NAME);
                fields.remove(OPENED_DAY);
            }
            // Review 4 P2-1: a malformed envelope makes only this row unreadable.
            let outcome = self
                .resolve_envelope(&master, &row, &mut requests, &mut record, id)
                .await;
            let Ok(outcome) = outcome else {
                pending.flush(&scope)?;
                block_malformed_row(&scope, old.as_ref(), &mut record)?;
                prepared.push(keep(PreparedOwnedRow {
                    row,
                    record,
                    readable: false,
                }));
                continue;
            };
            // The name and the day core opened go along with the row, in memory only.
            if let crate::owner_keys::requests::EnvelopeOutcome::Resolved { metadata, .. } = &outcome
                && let Some(fields) = row.as_object_mut()
            {
                fields.insert(OPENED_NAME.to_string(), metadata.name.clone().into());
                if let Some(day) = metadata.taken_ms {
                    fields.insert(OPENED_DAY.to_string(), day.into());
                }
            }
            // Review 4 P2-2: carrying but unresolved is never an owner row.
            let unresolved_request = matches!(&outcome, crate::owner_keys::requests::EnvelopeOutcome::Unresolved);
            let mut candidate = (!malformed && !unresolved_request && class.is_some())
                .then(|| record_key(&master, &record, row_kind(&row)).ok())
                .flatten();
            if let crate::owner_keys::requests::EnvelopeOutcome::Resolved { key, metadata } = outcome
                && candidate.is_none()
            {
                candidate = Some((key, metadata));
            }
            let ordinary_legacy = !unresolved_request
                && !is_foreign
                && class.is_some()
                && (derived_readable || (!has_name && !sparse));
            if candidate.is_none() && !ordinary_legacy && !malformed && is_foreign {
                // The shared root and its wraps are read from the stored records.
                pending.flush(&scope)?;
                match batch.shared_root(&scope, &row, record.shared_root_id.as_deref()).await {
                    Ok(Some(root)) => {
                        record.shared_root_id = Some(root.clone());
                        // a legacy-proven key (`remember == false`)
                        // is not custody — the server may have chosen it
                        // (core Attack B). It never resolves an L7 child wrap
                        // and never pins an L8 envelope; in the honest case a
                        // no-custody folder holds only legacy rows.
                        let durable = batch.custody[&root].as_ref().is_some_and(|c| c.remember);
                        if durable {
                            record.folder_key_version = batch.custody[&root].as_ref().and_then(|c| c.version);
                            record.folder_wrap = batch.child_wrap(&scope, &root, id).await?;
                        }
                        if let Some(custody) = batch.custody[&root].as_ref().filter(|c| c.remember) {
                            let wrap = record.folder_wrap.as_deref().map(|wrapped_key| FolderWrap {
                                shared_folder_id: &root,
                                kind: if folder(&row) { 2 } else { 1 },
                                folder_key: &custody.key,
                                wrapped_key,
                            });
                            if let Ok(resolved) = keys::resolve_owned_key(
                                &master,
                                id,
                                row_kind(&row),
                                record.owner_wrap.as_deref(),
                                wrap,
                                &record.name_encrypted,
                                None,
                            ) && let Ok(metadata) = authenticate(&resolved.key, &record.name_encrypted)
                            {
                                candidate = Some((resolved.key, metadata));
                            }
                        }
                    }
                    Ok(None) => {}
                    // Task 2265: without a proven folder key this row stays
                    // unavailable. No custody, no minted key, no L8 envelope.
                    // The typed state still surfaces through
                    // `shared_folder_custody_key`; it must not abort the tick.
                    Err(error) if shared_folder_key_unavailable(&error) => {}
                    Err(error) => return Err(error),
                }
            }
            let mut readable = candidate.is_some() || ordinary_legacy;
            if let Some((key, _)) = candidate.as_ref()
                && record.foreign_added
                && record.owner_wrap.is_none()
                && record.pending_owner_wrap.is_none() {
                    record.pending_owner_wrap = Some(keys::wrap_owner_file_key(&master, id, key)?);
                }
            let tree_or_content_changed = self.db().get_file_contract_state(id)?.is_some_and(|previous| {
                previous.parent_id.as_deref() != row["parent_id"].as_str()
                    || row["version_number"]
                        .as_i64()
                        .is_some_and(|version| version != previous.current_version)
            });
            let changed =
                tree_or_content_changed || old.as_ref().is_none_or(|old| old.fingerprint() != record.fingerprint());
            if changed {
                for root in old
                    .as_ref()
                    .and_then(|r| r.shared_root_id.as_deref())
                    .into_iter()
                    .chain(record.shared_root_id.as_deref())
                {
                    self.db().mark_shared_index_dirty(root)?;
                }
            }
            if !readable {
                record.blocked_fingerprint = Some(record.fingerprint());
            }
            pending.put(&scope, &record)?;
            if let Some((key, _)) = candidate.as_ref()
                && record.pending_owner_wrap.is_some()
            {
                // A24: the minted wrap is stored before it is posted.
                pending.flush(&scope)?;
                // A24: read the winner first; a second wrap is blocked, never re-posted.
                if let Err(_error) = adopt(&scope, &mut record, key, true).await {
                    scope.check()?;
                    if record.blocked_fingerprint.is_some() {
                        readable = false;
                    }
                }
            }
            prepared.push(keep(PreparedOwnedRow { row, record, readable }));
        }
        pending.flush(&scope)?;
        scope.check()?;
        Ok(prepared)
    }

    pub(crate) async fn resolved_owned_key(&self, id: &str) -> anyhow::Result<Arc<FileKey>> {
        let scope = self.owner_key_scope();
        scope.check()?;
        let master = MasterKey::from_bytes(*self.api().master_key());
        if let Some(record) = self.db().get_owned_key_record(id)? {
            return Ok(Arc::new(record_key(&master, &record, kind_in_db(self.db(), id))?.0));
        }
        match class_of(id)? {
            // No prepared record: an owner id's key is derived from it (the
            // string convention), exactly as before. A foreign id has no
            // envelope here, so it is unavailable.
            ItemClass::Owner => Ok(Arc::new(beebeeb_core::kdf::derive_file_key(&master, id.as_bytes()))),
            ItemClass::Foreign => anyhow::bail!("item key is unavailable"),
        }
    }

    /// T3.2: a request row's keys. The row is read-only; content is the sealed
    /// request key `C`, the name key is whatever authenticates the served name.
    /// The owner's request list is cached per bridge (P2-2), so two calls on
    /// this bridge cost one GET; a prepare pass loads its own copy.
    pub(crate) async fn request_row_keys(
        &self,
        row: &Value,
    ) -> anyhow::Result<beebeeb_core::owned_keys::RequestRowKeys> {
        let master = MasterKey::from_bytes(*self.api().master_key());
        if let Some(found) = self
            .request_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
            .and_then(|keys| keys.row_keys(&master, row))
        {
            return Ok(found);
        }
        let mut keys = RequestKeys::load(self.api()).await?;
        let found = keys.row_keys(&master, row);
        *self
            .request_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(keys);
        found.ok_or_else(|| anyhow::anyhow!("request keys are unavailable"))
    }

    pub(crate) async fn request_content_key(&self, row: &Value) -> anyhow::Result<FileKey> {
        self.request_row_keys(row).await.map(|found| found.content_key)
    }

    pub async fn retry_owner_adoptions(&self) -> anyhow::Result<usize> {
        let scope = self.owner_key_scope();
        let master = MasterKey::from_bytes(*self.api().master_key());
        let mut confirmed = 0;
        for mut record in self.db().list_pending_owner_wraps()? {
            scope.check()?;
            // A1b: an owner id never adopts. A persisted pre-L12 envelope is
            // cleared and never POSTed.
            if !matches!(class_of(&record.file_id), Ok(ItemClass::Foreign)) {
                if record.pending_owner_wrap.take().is_some() {
                    scope.put(&record)?;
                }
                continue;
            }
            if record.pending_owner_wrap.is_none() || record.blocked_fingerprint.is_some() {
                continue;
            }
            if let Ok((key, _)) = record_key(&master, &record, kind_in_db(self.db(), &record.file_id))
                && adopt(&scope, &mut record, &key, true).await.unwrap_or(false) {
                    confirmed += 1;
                }
        }
        scope.check()?;
        Ok(confirmed)
    }

    #[cfg(test)]
    pub(crate) async fn shared_folder_custody_key(&self, id: &str) -> anyhow::Result<Arc<FileKey>> {
        self.shared_folder_custody_key_in(id, &PassInvites::default()).await
    }

    /// [`Self::shared_folder_custody_key`] inside a pass: the sent invites are read once for the whole pass.
    pub(crate) async fn shared_folder_custody_key_in(&self, id: &str, invites: &PassInvites) -> anyhow::Result<Arc<FileKey>> {
        let scope = self.owner_key_scope();
        let mut batch = Batch {
            invites: invites.get(),
            ..Batch::default()
        };
        let asked = batch.custody(&scope, id).await;
        invites.set(&batch.invites);
        asked?;
        let custody = batch
            .custody
            .remove(id)
            .flatten()
            .ok_or_else(|| anyhow::Error::new(SharedFolderKeyError::NoCustody))?;
        // a legacy-proven key is readable for one batch only. It
        // is not custody, so the shared-index repair must never seal names
        // under it.
        if !custody.remember {
            return Err(anyhow::Error::new(SharedFolderKeyError::NoCustody));
        }
        Ok(Arc::new(custody.key))
    }

    /// L14: the L7 child wraps THIS root's own inventory holds, by item id.
    /// A wrap held by another root is never returned here.
    pub async fn shared_root_child_wraps(&self, root: &str) -> anyhow::Result<HashMap<String, Vec<u8>>> {
        let scope = self.owner_key_scope();
        let rows = scope.inventory(root).await?;
        scope.check()?;
        Ok(rows
            .iter()
            .filter_map(|row| {
                let id = row["file_id"].as_str()?;
                let wrap = normalize_wrap(&row["encrypted_file_key"]).ok().flatten()?;
                Some((id.to_string(), wrap))
            })
            .collect())
    }

    pub async fn shared_folder_activity(&self, id: &str) -> anyhow::Result<Vec<Value>> {
        let scope = self.owner_key_scope();
        let mut batch = Batch::default();
        batch.custody(&scope, id).await?;
        let key = &batch
            .custody
            .get(id)
            .and_then(Option::as_ref)
            .ok_or_else(|| anyhow::anyhow!("folder custody unavailable"))?
            .key;
        let body = self.api().shared_folder_activity(id).await?;
        scope.check()?;
        let master = beebeeb_core::kdf::MasterKey::from_bytes(*self.api().master_key());
        let root = uuid::Uuid::parse_str(id).ok();
        let mut result = Vec::new();
        for row in body["activity"].as_array().into_iter().flatten() {
            let mut dto = serde_json::json!({"id":row["id"],"kind":row["kind"],"item_count":row["item_count"],"first_at":row["first_at"],"last_at":row["last_at"]});
            // L16 readers (task 2275): a bound envelope wins. The link label is
            // sealed to the master key and bound to the share id (L16a); the
            // actor name is sealed under a folder-key subkey bound to this root
            // (L16b). Until every writer ships L16, a legacy folder-key name
            // still reads, exactly as the 2236 request rows keep their R5 gate.
            let (label, actor) = activity::open_labels(&master, key, root, row);
            dto["label"] = label;
            dto["actor"] = actor;
            result.push(dto);
        }
        Ok(result)
    }
}

mod record;
pub use record::{OwnedKeyRecord, blocked_name};

// normalize_wrap and AccountScope moved to owner_keys/scope.rs for the size ratchet.

impl crate::engine_bridge::EngineBridge {
    /// The nearest ancestor (the id itself included) whose custody this device
    /// holds: the shared folder a move is judged against.
    pub(super) fn shared_folder_root_of(&self, folder_id: Option<&str>) -> Option<String> {
        let mut current = folder_id.map(str::to_string);
        for _ in 0..256 {
            let folder = current?;
            if self.db().has_seen_folder_custody(&folder).unwrap_or(false) {
                return Some(folder);
            }
            current = self
                .db()
                .get_file(&folder)
                .ok()
                .flatten()
                .and_then(|entry| entry.parent_id);
        }
        None
    }

    /// Whether `folder_id` lies inside a shared folder whose custody this device
    /// holds (the folder itself included). A bounded walk of the DB ancestry.
    pub fn inside_shared_folder(&self, folder_id: &str) -> bool {
        let mut current = Some(folder_id.to_string());
        for _ in 0..256 {
            let Some(folder) = current else { return false };
            if self.db().has_seen_folder_custody(&folder).unwrap_or(false) {
                return true;
            }
            current = self
                .db()
                .get_file(&folder)
                .ok()
                .flatten()
                .and_then(|entry| entry.parent_id);
        }
        false
    }

    /// L15/A14b: the owner-only copy a CREATE of this device's own new item
    /// owes the person. A version or rename of an existing item says nothing: if
    /// that item is foreign or already wrapped, the sentence would be false (a
    /// move into a shared folder: [`Self::owner_only_move_notice`]). Only an owner-class, self-minted create in a shared folder
    /// stays unpublished here.
    pub fn owner_only_notice(&self, item_id: Option<&str>, parent_id: Option<&str>) -> Option<&'static str> {
        let id = item_id?;
        if beebeeb_core::item_id::item_class(id).ok() != Some(ItemClass::Owner) || self.is_request_row(id) {
            return None;
        }
        parent_id
            .filter(|parent| self.inside_shared_folder(parent))
            .map(|_| OWNER_ONLY_NOTICE)
    }
}

#[cfg(test)]
mod tests;

/// The visible mark every client owes an F item (L12): the class, never a
/// server field, says someone else added it.
pub const ADDED_BY_SOMEONE_ELSE: &str = "Added by someone else";

/// The answer after a new file in a shared folder, or a move into one: it stays the person's own until they share it. The
/// window asks, and only the person's answer shares.
pub const OWNER_ONLY_NOTICE: &str = "Only you can open this until you share it. Open Beebeeb to share it.";

/// A move that left [`OWNER_ONLY_NOTICE`] owed has reached the server ([`take_owner_only_move`]).
static OWNER_ONLY_MOVED: std::sync::Mutex<OwnerOnlyMoves> = std::sync::Mutex::new(OwnerOnlyMoves::NONE);

struct OwnerOnlyMoves {
    untold: bool,
    /// The last such move, once the person was told: those that follow it soon are the same drag, or the same work.
    last: Option<std::time::Instant>,
}

#[allow(dead_code)]
impl OwnerOnlyMoves {
    const NONE: Self = Self { untold: false, last: None };

    fn landed(&mut self, now: std::time::Instant) {
        match self.last {
            Some(last) if now.saturating_duration_since(last) < TOLD_AGAIN_AFTER => self.last = Some(now),
            _ => self.untold = true,
        }
    }

    fn take(&mut self, now: std::time::Instant) -> bool {
        let untold = std::mem::take(&mut self.untold);
        if untold {
            self.last = Some(now);
        }
        untold
    }
}

/// This long without such a move, the next one is told again.
const TOLD_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_secs(600);

fn owner_only_moves() -> std::sync::MutexGuard<'static, OwnerOnlyMoves> {
    OWNER_ONLY_MOVED.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `metadata["owner_only_in"]`: the folder `item` goes into and the item, for [`note_owner_only_move`].
pub(crate) fn owner_only_in(folder: Option<&str>, item: &str) -> serde_json::Value {
    serde_json::json!({ "folder": folder, "item": item })
}

/// The item of `metadata` (an op's) moved into a shared folder and only the person can open it. Nothing when the server
/// said that nobody else has the folder any more, or that the others there can open the item.
#[allow(dead_code)]
pub(crate) fn note_owner_only_move(metadata: &serde_json::Value) {
    let into = &metadata["owner_only_in"];
    if metadata["owner_only"] != serde_json::Value::Bool(true)
        || into["folder"]
            .as_str()
            .is_some_and(|folder| moves::shared_now::nobody_to_tell_of(folder, into["item"].as_str()))
    {
        return;
    }
    owner_only_moves().landed(std::time::Instant::now());
}

/// Whether such a move landed that nobody was told of yet. Nobody is told of it any more: the question about the folder
/// says it.
#[allow(dead_code)]
pub(crate) fn take_owner_only_move() -> bool {
    owner_only_moves().take(std::time::Instant::now())
}

/// The account's data left this device: the next account is told nothing of its moves.
pub(crate) fn forget_owner_only_moves() {
    *owner_only_moves() = OwnerOnlyMoves::NONE;
    moves::shared_now::forget();
}

/// Recoverable item copy. Only an authenticated, decrypted label may be passed here.
pub fn cannot_open_message(label: Option<&str>, member_added: bool) -> String {
    let source = label
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(if member_added { "shared folder" } else { "link" });
    format!("Can't open this file (added via {source})")
}
