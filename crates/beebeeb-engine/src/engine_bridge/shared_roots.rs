//! `shared_roots` — the `EngineBridge` impl for shared-folder names, keys and the shared-root refresh, split out of `engine_bridge.rs`.

use super::*;
use std::time::{Duration, Instant};

/// How long nothing has to be at the place of a file shared on its own before it is online only again: a program that
/// saves a file takes it away for a moment, and a rename made elsewhere is followed on disk after the row.
#[cfg(target_os = "windows")]
const GONE_FOR: Duration = Duration::from_secs(60);
/// How long the owner's list of a shared folder names an item that was deleted here before it comes back.
const LISTED_FOR: Duration = Duration::from_secs(60);
/// Since when it named each of those items. In memory only.
static LISTED_SINCE: std::sync::LazyLock<std::sync::Mutex<HashMap<String, Instant>>> =
    std::sync::LazyLock::new(Default::default);
/// How long the owner's list of a shared folder leaves an item out before what is online only of it goes here too.
const LEFT_OUT_FOR: Duration = Duration::from_secs(60);
/// Per shared folder, since when its list leaves out each item that has a row here. In memory only.
static LEFT_OUT_SINCE: std::sync::LazyLock<std::sync::Mutex<HashMap<String, HashMap<String, Instant>>>> =
    std::sync::LazyLock::new(Default::default);
/// How many of those items go at once: their rows, then their entries, then the next. After a stop in between no more
/// entries than these are left without a row.
const LEFT_OUT_AT_ONCE: usize = 200;
/// How often Beebeeb is asked whether a share that was deleted here is out of the Trash again.
const TRASH_ASKED_EVERY: Duration = Duration::from_secs(10 * 60);
/// At most this many shares are asked about in one refresh, the longest ago first.
const TRASH_ASKED_AT_ONCE: usize = 20;
/// The shares looked at by [`EngineBridge::settle_shared_roots`]: where the row had the item, and since when (or when
/// Beebeeb was asked). In memory only.
static LOOKED_AT: std::sync::LazyLock<std::sync::Mutex<HashMap<String, (String, Instant)>>> =
    std::sync::LazyLock::new(Default::default);
/// How often Beebeeb is asked which version a file shared on its own is at: the list of shares does not name it.
const VERSION_ASKED_EVERY: Duration = Duration::from_secs(10 * 60);
/// At most this many files are asked about in one refresh, the longest ago first.
const VERSIONS_ASKED_AT_ONCE: usize = 20;
/// When the version of each of those files was asked for. In memory only.
static VERSION_ASKED: std::sync::LazyLock<std::sync::Mutex<HashMap<String, Instant>>> =
    std::sync::LazyLock::new(Default::default);

/// How long the keys of a share are used without asking for them again.
const KEYS_KEPT_FOR: Duration = Duration::from_secs(60);

/// A share with what its items are opened and sealed with.
pub(super) struct OpenShare {
    pub(super) mapping: SharedRootMapping,
    /// A shared folder's key, and the answer that lists the keys of what is in it.
    pub(super) folder: Option<(Zeroizing<[u8; 32]>, serde_json::Value)>,
}

/// 0.9.4: the shares the changes of a queue pass asked for, each with when. Every change asked for the share and the keys
/// of all that is in it again. Kept only while a pass runs. An older answer can do no harm: the name Beebeeb holds is
/// read for each change and has to open under the key, else the change waits and asks again.
#[derive(Default)]
pub(super) struct KeysOfPass {
    passes: usize,
    shares: HashMap<String, (Instant, Arc<OpenShare>)>,
}

/// A queue pass runs ([`KeysOfPass`]). After the last one nothing is kept.
pub(super) struct KeepsShareKeys<'a>(&'a EngineBridge);

impl Drop for KeepsShareKeys<'_> {
    fn drop(&mut self) {
        let mut kept = self.0.keys_of_pass.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        kept.passes = kept.passes.saturating_sub(1);
        if kept.passes == 0 {
            kept.shares.clear();
        }
    }
}

/// The name of an approved incoming folder, as far as this computer's own state holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KnownFolderName {
    /// The sync side opened it.
    Named(String),
    /// The sync side had the folder's key material and it did not open.
    Unreadable,
    /// The sync side has not read this folder since it was approved.
    NotRead,
}

/// The name of the shared folder `file_id` in the row [`EngineBridge::refresh_shared_roots`] keeps of it. Reads the
/// database only.
pub(crate) fn known_shared_folder_name(db: &StateDb, file_id: &str) -> KnownFolderName {
    let shared = |id: &str| {
        db.get_file_contract_state(id)
            .ok()
            .flatten()
            .is_some_and(|contract| contract.namespace == Namespace::SharedWithMe)
    };
    let Some(leaf) = db
        .get_file(file_id)
        .ok()
        .flatten()
        .filter(|_| shared(file_id))
        .and_then(|row| row.path.strip_prefix("Shared with me/").map(str::to_string))
    else {
        return KnownFolderName::NotRead;
    };
    if leaf == shared_claimed_name(&ItemKind::Folder) {
        KnownFolderName::NotRead
    } else if leaf == shared_placeholder_name(&ItemKind::Folder) {
        KnownFolderName::Unreadable
    } else {
        KnownFolderName::Named(leaf)
    }
}

/// This account's own key for the shared item `id` with what `served`, its name, says, when that opens under it: an
/// older version sealed what this account put or saved in a share so. For reading only: a change is sealed with the
/// share's key.
pub(super) fn own_key_of_shared_name(
    master: &[u8; 32],
    id: &str,
    served: &str,
) -> Option<(beebeeb_core::kdf::FileKey, beebeeb_core::encrypt::NameMetadata)> {
    let (key, ..) = own_derived_material(master, id).ok()?;
    let opened = beebeeb_core::encrypt::decrypt_file_metadata_with_key(&key, served).ok()?;
    Some((key, opened))
}

/// The key that opens `served`, the name Beebeeb gives the shared item `id`, and so its content: the one of the share,
/// or this account's own ([`own_key_of_shared_name`]). `None`: neither does.
/// `listed`: the share has a key for this file. An own name that names no version is then not taken: the file may only
/// have been renamed here, and its content is under the share's key.
pub(super) fn key_of_served_shared_name(
    master: &[u8; 32],
    id: &str,
    from_share: Option<beebeeb_core::kdf::FileKey>,
    listed: bool,
    served: Option<&str>,
) -> Option<beebeeb_core::kdf::FileKey> {
    let served = served?;
    if let Some(key) = from_share
        && beebeeb_core::encrypt::decrypt_file_metadata_with_key(&key, served).is_ok()
    {
        return Some(key);
    }
    let (key, opened) = own_key_of_shared_name(master, id, served)?;
    (opened.version.is_some() || !listed).then_some(key)
}

impl EngineBridge {
    /// The shares asked for from now on are kept until the guard drops ([`KeysOfPass`]).
    pub(super) fn keep_share_keys(&self) -> KeepsShareKeys<'_> {
        self.keys_of_pass.lock().unwrap_or_else(std::sync::PoisonError::into_inner).passes += 1;
        KeepsShareKeys(self)
    }

    /// The share `share_id`, when this pass asked for it a moment ago.
    pub(super) fn kept_share(&self, share_id: &str) -> Option<Arc<OpenShare>> {
        let kept = self.keys_of_pass.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        kept.shares.get(share_id).filter(|(at, _)| at.elapsed() < KEYS_KEPT_FOR).map(|(_, share)| share.clone())
    }

    pub(super) fn keep_share(&self, share_id: &str, share: &Arc<OpenShare>) {
        let mut kept = self.keys_of_pass.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if kept.passes > 0 {
            kept.shares.insert(share_id.to_string(), (Instant::now(), share.clone()));
        }
    }

    /// The key that opens `served`, the name of the file `root`, shared on its own.
    fn key_of_shared_file(&self, root: &SharedRootMapping, served: Option<&str>) -> Option<beebeeb_core::kdf::FileKey> {
        let from_share = root
            .sender_public_key
            .as_deref()
            .zip(root.encrypted_file_key.as_deref())
            .and_then(|(sender, wrapped)| {
                unwrap_direct_shared_file_key(self.api.master_key(), sender, &root.file_id, wrapped).ok()
            });
        key_of_served_shared_name(self.api.master_key(), &root.file_id, from_share, true, served)
    }

    fn decrypted_direct_shared_root_name(&self, root: &SharedRootMapping) -> Option<String> {
        let served = root.file_name_encrypted.as_deref();
        decrypt_shared_name_with_key(&self.key_of_shared_file(root, served)?, served?)
    }

    /// For the tests of another crate: whether [`Self::shared_folder_material`] opens the folder. That function stays
    /// private (it returns the folder key); this one returns nothing but the refusal.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn shared_folder_material_for_test(&self, root: &SharedRootMapping) -> Result<(), EngineError> {
        self.shared_folder_material(root).await.map(|_| ())
    }

    pub(super) async fn shared_folder_material(
        &self,
        root: &SharedRootMapping,
    ) -> Result<(Zeroizing<[u8; 32]>, serde_json::Value), EngineError> {
        let sender_public_key = root
            .sender_public_key
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("folder share {} is missing sender_public_key", root.invite_id))?;
        let encrypted_folder_key = root
            .encrypted_folder_key
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("folder share {} is missing encrypted_folder_key", root.invite_id))?;
        let folder_key = unwrap_folder_share_key(
            self.api.master_key(),
            sender_public_key,
            &root.file_id,
            encrypted_folder_key,
        )?;
        let scope = self.owner_key_scope();
        scope.check()?;
        let response = self.api.get_shared_folder(&root.file_id).await;
        scope.check()?;
        let custody = match response {
            Ok(row) => {
                if !(row["folder_id"].as_str() == Some(&root.file_id)
                    && row["key_version"].as_u64().is_some_and(|v| v > 0))
                {
                    return Err(anyhow::anyhow!("invalid folder custody record").into());
                };
                // The server returns the caller's copy: L6 for owners, the
                // existing authenticated invite envelope for members. A member
                // cannot open another account's owner/L6 envelope.
                let custody_key = if row["role"] == "member" {
                    let wrapped = row["wrapped_folder_key"]
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("missing member custody key"))?;
                    unwrap_folder_share_key(self.api.master_key(), sender_public_key, &root.file_id, wrapped)?
                } else {
                    if !(row["role"] == "owner") {
                        return Err(anyhow::anyhow!("invalid custody role").into());
                    };
                    let wrap = crate::owner_keys::normalize_wrap(&row["owner_wrapped_folder_key"])?
                        .ok_or_else(|| anyhow::anyhow!("missing owner custody key"))?;
                    let key = beebeeb_sync::key_resolution::unwrap_folder_custody(
                        &beebeeb_core::kdf::MasterKey::from_bytes(*self.api.master_key()),
                        &root.file_id,
                        &wrap,
                    )?;
                    Zeroizing::new(*key.as_bytes())
                };
                if *custody_key != *folder_key {
                    return Err(anyhow::anyhow!("custody and invite keys differ").into());
                };
                scope.remember_custody(&root.file_id)?;
                true
            }
            Err(error) if crate::owner_keys::custody_absent(&error) => {
                if self.db.has_seen_folder_custody(&root.file_id)? {
                    return Err(anyhow::anyhow!("This folder's keys are unavailable").into());
                };
                false
            }
            Err(error) => return Err(error.into()),
        };
        let mut folder_keys_response = self.api.get_folder_keys(&root.invite_id).await?;
        scope.check()?;
        folder_keys_response["desktop_has_custody"] = serde_json::json!(custody);
        Ok((folder_key, folder_keys_response))
    }

    pub(super) fn shared_folder_child_key(
        &self,
        folder: &[u8; 32],
        root: &str,
        id: &str,
        kind: u8,
        wrap: &str,
        custody: KeyCustody,
    ) -> Result<beebeeb_core::kdf::FileKey, EngineError> {
        if custody.is_custody() {
            return unwrap_folder_child_for_format(folder, root, id, kind, wrap, KeyCustody::Custody);
        }
        self.db
            .read_without_folder_custody(root, || {
                unwrap_folder_child_for_format(folder, root, id, kind, wrap, KeyCustody::Invite)
            })?
            .ok_or_else(|| anyhow::anyhow!("This folder's keys are unavailable"))?
    }

    pub(super) fn decrypted_folder_root_name(
        &self,
        root: &SharedRootMapping,
        folder_key: &[u8; 32],
        folder_keys_response: &serde_json::Value,
    ) -> Option<String> {
        let name_encrypted = root.file_name_encrypted.as_deref()?;
        let encrypted_file_key = encrypted_file_key_from_folder_keys_response(folder_keys_response, &root.file_id)?;
        let file_key = self
            .shared_folder_child_key(
                folder_key,
                &root.file_id,
                &root.file_id,
                2,
                encrypted_file_key,
                KeyCustody::from_folder_keys(folder_keys_response),
            )
            .ok()?;
        decrypt_shared_name_with_key(&file_key, name_encrypted)
    }

    fn shared_root_display_name(
        &self,
        root: &SharedRootMapping,
        folder_key: Option<&[u8; 32]>,
        folder_keys_response: Option<&serde_json::Value>,
    ) -> String {
        let item_kind = if root.is_folder {
            ItemKind::Folder
        } else {
            ItemKind::File
        };
        let decrypted = if root.claimed {
            return shared_claimed_name(&item_kind).to_string();
        } else if root.is_folder {
            folder_key
                .zip(folder_keys_response)
                .and_then(|(key, keys_response)| self.decrypted_folder_root_name(root, key, keys_response))
        } else {
            self.decrypted_direct_shared_root_name(root)
        };

        decrypted
            .as_deref()
            .and_then(safe_shared_leaf_name)
            .unwrap_or_else(|| shared_placeholder_name(&item_kind).to_string())
    }

    /// `back` counts the items that came back ([`Self::is_out_of_the_trash`]), also when the refresh stops halfway.
    /// Returns the items the list names, when every folder of it was read to its end.
    async fn refresh_shared_folder_children(
        &self,
        root: &SharedRootMapping,
        root_path: String,
        folder_key: &[u8; 32],
        folder_keys_response: &serde_json::Value,
        now: i64,
        back: &mut usize,
    ) -> Result<Option<HashSet<String>>, EngineError> {
        let (mut named, mut whole) = (HashSet::new(), true);
        let key_map = folder_keys_map(folder_keys_response);
        // With each folder: whether it is live here. What is in one that is still in the Trash here waits for it.
        let root_is_live = self.db.get_file(&root.file_id)?.is_some_and(|row| row.status != FileStatus::Trashing);
        let mut queue: VecDeque<(Option<String>, String, String, bool)> =
            VecDeque::from([(None, root.file_id.clone(), root_path, root_is_live)]);

        while let Some((api_parent_id, db_parent_id, parent_path, folder_is_live)) = queue.pop_front() {
            let children = self
                .api
                .list_shared_folder_files(&root.file_id, api_parent_id.as_deref())
                .await?;

            for child in children {
                let Some(child_id) = child["id"].as_str().map(str::to_string) else {
                    whole = false;
                    continue;
                };
                named.insert(child_id.clone());
                let is_folder = item_kind_from_metadata(&child) == ItemKind::Folder;
                let encrypted = key_map.get(&child_id);
                let from_share = encrypted.and_then(|encrypted| {
                    self.shared_folder_child_key(
                        folder_key,
                        &root.file_id,
                        &child_id,
                        if is_folder { 2 } else { 1 },
                        encrypted,
                        KeyCustody::from_folder_keys(folder_keys_response),
                    )
                    .ok()
                });
                let child_file_key = key_of_served_shared_name(
                    self.api.master_key(),
                    &child_id,
                    from_share,
                    encrypted.is_some() && !is_folder,
                    child["name_encrypted"].as_str(),
                );
                let Some(entry) = apply_shared_metadata_file_row(
                    &self.db,
                    &child,
                    root,
                    now,
                    Some(db_parent_id.clone()),
                    &parent_path,
                    child_file_key.as_ref(),
                )?
                else {
                    whole = false;
                    continue;
                };

                let mut is_live = folder_is_live && entry.status != FileStatus::Trashing;
                if self.is_out_of_the_trash(&entry) && folder_is_live {
                    let came = self.comes_back(&entry);
                    *back += came;
                    is_live = came > 0;
                }

                if entry.item_kind == ItemKind::Folder {
                    queue.push_back((Some(child_id.clone()), child_id, entry.path, is_live));
                }
            }
        }

        Ok(whole.then_some(named))
    }

    /// What the owner of the shared folder `root` deleted or moved out of it goes here too, as far as it is online only:
    /// its entry opens nothing any more. A file that is on this PC stays, with the folders it is in, and so does
    /// everything with a change that is not sent. `named`: the whole list. It left the item out [`LEFT_OUT_FOR`] ago as
    /// well: one look alone can be at a list from before the item was made or moved.
    fn drop_left_out(&self, root: &str, named: &HashSet<String>) -> Result<(), EngineError> {
        let left_out: Vec<FileEntry> =
            self.db.shared_items_online_in(root)?.into_iter().filter(|row| !named.contains(&row.file_id)).collect();
        let mut since = LEFT_OUT_SINCE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = since.remove(root).unwrap_or_default();
        if left_out.is_empty() {
            return Ok(());
        }
        let first_seen = |row: &FileEntry| before.get(&row.file_id).copied().unwrap_or_else(Instant::now);
        // Until the first walk ended, and while a rename made here waits, an entry may be at another place than its row says.
        let not_walked = crate::state_db::first_walk_owed();
        let renamed = self.renames_waiting();
        let can_go = |row: &FileEntry| {
            !not_walked && !renamed.takes_along(&row.file_id) && holds_nothing_here(&self.db, row)
        };
        let (mut waits, mut due) = (HashMap::new(), Vec::new());
        for row in left_out {
            let at = first_seen(&row);
            waits.insert(row.file_id.clone(), at);
            if at.elapsed() >= LEFT_OUT_FOR && can_go(&row) {
                due.push(row);
            }
        }
        since.insert(root.to_string(), waits);
        drop(since);
        if due.is_empty() {
            return Ok(());
        }
        // What was deleted here keeps its row, which would keep the folder it was in: it goes with that folder.
        let folders: HashSet<&str> = due.iter().filter(|row| row.is_dir()).map(|row| row.file_id.as_str()).collect();
        let mut deleted = HashSet::new();
        if !folders.is_empty() {
            let rows = self.db.shared_items_deleted_in(root)?;
            let ids: HashSet<&str> = rows.iter().map(|row| row.file_id.as_str()).collect();
            let in_one = |row: &FileEntry| {
                row.parent_id.as_deref().is_some_and(|folder| folders.contains(folder) || ids.contains(folder))
            };
            let go = rows.iter().filter(|row| in_one(row) && !named.contains(&row.file_id) && can_go(row));
            deleted.extend(go.map(|row| row.file_id.clone()));
        }
        // What is in a folder goes before the folder.
        due.sort_by_key(|row| std::cmp::Reverse(row.path.trim_matches('/').split('/').count()));
        let mut items = 0;
        for some in due.chunks(LEFT_OUT_AT_ONCE) {
            let gone = self.db.forget_left_out_shared_items(root, some, &deleted)?;
            items += gone.len();
            #[cfg(target_os = "windows")]
            if let Some(sync_root) = crate::windows_cf::sync_root().filter(|_| !gone.is_empty()) {
                remove_pruned_placeholders(&self.db, &sync_root, &gone);
            }
        }
        if items > 0 {
            tracing::info!(items, "shared items their owner deleted or moved out are gone here, online only");
        }
        Ok(())
    }

    /// Whether `row`, an item its owner's list of a shared folder just named, was deleted here and is not in the Trash
    /// (any more). The list leaves out what is there. It named the item [`LISTED_FOR`] ago as well, both times after the
    /// delete had ended: one look alone can be at a list from before the delete. Nothing more is asked of Beebeeb,
    /// however many items there are. What is in a folder in the Trash is in the Trash for the list as well.
    fn is_out_of_the_trash(&self, row: &FileEntry) -> bool {
        // A change still to be sent, or refused, waits for its own end.
        let deleted = row.status == FileStatus::Trashing && !self.db.shared_item_waits(&row.file_id).unwrap_or(true);
        let mut listed = LISTED_SINCE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !deleted {
            listed.remove(&row.file_id);
            return false;
        }
        listed.entry(row.file_id.clone()).or_insert_with(Instant::now).elapsed() >= LISTED_FOR
    }

    /// `row`, a shared item with nothing at its place, is online only again. With a folder goes what was on this PC in it.
    /// Returns how many items came back.
    fn comes_back(&self, row: &FileEntry) -> usize {
        match self.db.shared_item_back_online(row) {
            Ok(true) => {
                forget_look(&row.file_id);
                LISTED_SINCE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&row.file_id);
            }
            Ok(false) => return 0,
            Err(error) => {
                tracing::warn!(%error, "shared item could not be made online only");
                return 0;
            }
        }
        if !row.is_dir() {
            return 1;
        }
        let inside = self.db.shared_items_here_in(&row.file_id).unwrap_or_else(|error| {
            tracing::warn!(%error, "the items in a shared folder that came back could not be read");
            Vec::new()
        });
        let went_with_it = inside
            .iter()
            .filter(|item| entry_is_gone(&self.db, item))
            .filter(|item| matches!(self.db.shared_item_back_online(item), Ok(true)))
            .count();
        1 + went_with_it
    }

    /// Whether Beebeeb says that `row`, a share that was deleted here, is not in the Trash (any more): the list of shares
    /// does not say. `None`: Beebeeb did not answer.
    async fn share_is_out_of_the_trash(&self, row: &FileEntry) -> Option<bool> {
        match self.api.get_file(&row.file_id).await {
            Ok(file) => Some(file["is_trashed"].as_bool() == Some(false)),
            // An answer about this one share.
            Err(error) if matches!(error_http_status(&error), Some(403 | 404)) => Some(false),
            Err(_) => None,
        }
    }

    /// The refresh keeps what this PC knows of a share, so what is no longer true is put right here: the share is online
    /// only again, and its entry comes back in the folder. That is a file with nothing at its place for [`GONE_FOR`]
    /// (Windows: deleted while it is read-only, or renamed by its owner), and a share deleted here that Beebeeb says is
    /// not in the Trash (any more). Never one with anything open. Best effort: the next refresh looks again.
    /// `back`: how many items inside the shares came back already.
    async fn settle_shared_roots(&self, roots: &[SharedRootMapping], mut back: usize) {
        let mut in_the_trash = Vec::new();
        for root in roots {
            let row = match self.db.get_file(&root.file_id) {
                Ok(Some(row)) => row,
                _ => continue,
            };
            match row.status {
                #[cfg(target_os = "windows")]
                FileStatus::Local if !row.is_dir() => {
                    // Until the first walk ended, and while a rename made here waits, its entry may be at another place.
                    if !crate::state_db::first_walk_owed()
                        && !self.renames_waiting().takes_along(&row.file_id)
                        && nothing_at_its_place(&self.db, &row)
                    {
                        back += self.comes_back(&row);
                    }
                }
                FileStatus::Trashing => in_the_trash.push(row),
                _ => {}
            }
        }
        let mut asked = 0;
        for row in due_longest_ago_first(in_the_trash) {
            // A trash still to be sent, or refused, waits for its own end.
            if self.db.shared_item_waits(&row.file_id).unwrap_or(true) {
                continue;
            }
            if asked == TRASH_ASKED_AT_ONCE {
                break;
            }
            asked += 1;
            looked_at(&row, |_| true);
            match self.share_is_out_of_the_trash(&row).await {
                Some(true) => back += self.comes_back(&row),
                Some(false) => {}
                None => break,
            }
        }
        if back > 0 {
            tracing::info!(back, "shared items missing here come back, online only");
            #[cfg(target_os = "windows")]
            if let Some(sync_root) = crate::windows_cf::sync_root() {
                crate::backup_protect::restore_placeholders_soon(self.db.clone(), &sync_root);
            }
        }
    }

    /// A file shared on its own is brought to the version Beebeeb names, so an older copy on this PC is fetched again
    /// and the app's editor knows what a save is based on. Best effort: after a request that failed the others wait for
    /// the next refresh, and that one for [`VERSION_ASKED_EVERY`]. A version whose name does not open is not taken, as
    /// for a file inside a shared folder: the copy here stays.
    async fn ask_shared_file_versions(&self, roots: &[SharedRootMapping]) {
        for file_id in versions_to_ask(roots) {
            let Some(root) = roots.iter().find(|root| root.file_id == file_id) else {
                continue;
            };
            VERSION_ASKED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(file_id.clone(), Instant::now());
            let Ok(file) = self.api.get_file(&file_id).await else {
                return;
            };
            let opens = self.key_of_shared_file(root, file["name_encrypted"].as_str()).is_some();
            if let Err(error) = self.db.set_name_unreadable(&file_id, !opens) {
                tracing::warn!(%file_id, %error, "the version of a shared file could not be written");
                continue;
            }
            if !opens {
                continue;
            }
            let served = &file["download_version"];
            let Some(version) = served["version_number"].as_i64().filter(|version| *version > 0) else {
                continue;
            };
            let object_version_id = served["object_version_id"].as_str();
            let size = file["size_bytes"].as_i64();
            if let Err(error) = self.db.shared_version_told(&file_id, version, object_version_id, size) {
                tracing::warn!(%file_id, %error, "the version of a shared file could not be written");
            }
        }
    }

    pub async fn refresh_shared_roots(&self) -> anyhow::Result<SharedRootRefreshOutcome> {
        let body = self.api.list_shared_roots().await?;
        let roots = shared_roots_from_invite_response(&body);
        let active_shared_root_ids: Vec<String> = roots.iter().map(|root| root.file_id.clone()).collect();
        let now = now_secs();
        // dc-136d: a share accepted since the last refresh (a root this PC has no row for yet) brings a key.
        let mut accepted = false;
        let mut back = 0;

        for root in &roots {
            accepted |= self.db.get_file(&root.file_id)?.is_none();
            let mut folder_material = None;
            if root.is_folder && !root.claimed {
                match self.shared_folder_material(root).await {
                    Ok((folder_key, folder_keys_response)) => {
                        folder_material = Some((folder_key, folder_keys_response));
                    }
                    Err(e) => {
                        tracing::warn!(
                            invite_id = %root.invite_id,
                            error = %e,
                            "shared folder key unwrap failed during refresh"
                        );
                    }
                }
            }
            let mut display_name = self.shared_root_display_name(
                root,
                folder_material.as_ref().map(|(folder_key, _)| &**folder_key),
                folder_material.as_ref().map(|(_, keys_response)| keys_response),
            );
            // Keys that did not come now say nothing of the name: the folder keeps the one it has, here and on disk.
            if root.is_folder
                && !root.claimed
                && folder_material.is_none()
                && let KnownFolderName::Named(name) = known_shared_folder_name(&self.db, &root.file_id)
            {
                display_name = name;
            }
            // The same for a file whose name does not open: it is marked, and keeps its name, size and times below.
            let unreadable = !root.is_folder
                && !root.claimed
                && self.key_of_shared_file(root, root.file_name_encrypted.as_deref()).is_none();
            if unreadable && let Some(name) = self.db.get_file(&root.file_id)?.as_ref().and_then(kept_shared_leaf) {
                display_name = name;
            }
            let root_path = format!("Shared with me/{display_name}");
            crate::reject_unsafe_rel_path(&root_path)
                .map_err(|e| anyhow::anyhow!("unsafe shared root path for {}: {e}", root.file_id))?;

            let item_kind = if root.is_folder {
                ItemKind::Folder
            } else {
                ItemKind::File
            };
            // What this PC knows of the item stays, as for a file inside a shared folder: only a new row starts as
            // online only. A row put back to that on every refresh hid a file that is on this PC from the scan.
            // Read and written in one transaction: a landing or a delete in between is never written over.
            let row_and_contract = self.db.write_batch(usize::MAX)?;
            let before = self.db.get_file(&root.file_id)?;
            let (status, content_hash) = before
                .as_ref()
                .map_or((FileStatus::CloudOnly, None), |row| (row.status.clone(), row.content_hash.clone()));
            let (size_bytes, modified_at, remote_updated_at) = before.as_ref().filter(|_| unreadable).map_or(
                (root.size_bytes, root.approved_at.unwrap_or(now), root.approved_at.unwrap_or(0)),
                |row| (row.size_bytes, row.modified_at, row.remote_updated_at),
            );
            // Spec §7.2 (final review): the row and its contract in one transaction, so no
            // listing sees a new shared root in the person's own namespace.
            let root_path = self.db.upsert_shared_file_row(
                &FileEntry {
                    file_id: root.file_id.clone(),
                    path: root_path,
                    status,
                    size_bytes,
                    modified_at,
                    content_hash,
                    remote_updated_at,
                    // upsert_file does not persist these; the contract update sets the
                    // authoritative parent_id/item_kind.
                    parent_id: None,
                    item_kind: item_kind.clone(),
                },
                |contract| {
                    contract.namespace = Namespace::SharedWithMe;
                    contract.parent_id = None;
                    contract.shared_root_id = Some(root.file_id.clone());
                    contract.share_id = Some(root.invite_id.clone());
                    contract.owner_email = root.owner_email.clone();
                    contract.permission_bits = root.permission_bits;
                    contract.item_kind = item_kind;
                    contract.content_type = root.content_type.clone();
                    contract.last_sync_at = now;
                },
            )?;
            if !root.is_folder && !root.claimed {
                record_name_readability(&self.db, &root.file_id, unreadable, false, &root_path)?;
            }
            new_items_follow_a_shared_folder(&self.db, before.as_ref(), &root_path)?;
            row_and_contract.finish()?;

            if let Some((folder_key, folder_keys_response)) = folder_material {
                let children = self
                    .refresh_shared_folder_children(root, root_path, &folder_key, &folder_keys_response, now, &mut back)
                    .await;
                let settled = match children {
                    Ok(Some(named)) => self.drop_left_out(&root.file_id, &named),
                    Ok(None) => Ok(()),
                    Err(error) => Err(error),
                };
                if let Err(e) = settled {
                    tracing::warn!(
                        invite_id = %root.invite_id,
                        error = %e,
                        "shared folder child refresh failed"
                    );
                }
            }
        }

        self.settle_shared_roots(&roots, back).await;
        self.ask_shared_file_versions(&roots).await;

        // dc-136d: the names no key opened are tried again once the accepted share's key is here. Best effort.
        if accepted && let Err(error) = self.db.retry_unreadable_names() {
            tracing::warn!(%error, "could not ask to read the unreadable names again after a share was accepted");
        }

        #[cfg(target_os = "macos")]
        let removed = self.db.purge_revoked_shared_content(&active_shared_root_ids)?;
        #[cfg(not(target_os = "macos"))]
        let removed = {
            let ended = self.db.purge_ended_shares(&active_shared_root_ids, now)?;
            if ended.kept_changes > 0 {
                tracing::info!(
                    changes = ended.kept_changes,
                    "changes of items that are no longer shared with this account are kept here"
                );
            }
            ended.removed
        };
        let mut removed_shared_file_ids = Vec::new();
        let mut removed_cache_paths = Vec::new();
        for cache in removed {
            removed_shared_file_ids.push(cache.file_id);
            if let Some(path) = cache.cache_path {
                if let Err(e) = std::fs::remove_file(&path)
                    && e.kind() != std::io::ErrorKind::NotFound {
                        tracing::warn!(path = %path, error = %e, "failed to remove revoked shared cache file");
                    }
                removed_cache_paths.push(path);
            }
        }

        Ok(SharedRootRefreshOutcome {
            active_shared_root_ids,
            removed_shared_file_ids,
            removed_cache_paths,
        })
    }
}

/// The files shared on their own whose version is to be asked for now, at most [`VERSIONS_ASKED_AT_ONCE`]: never asked,
/// then the longest ago. A share that is gone is forgotten.
fn versions_to_ask(roots: &[SharedRootMapping]) -> Vec<String> {
    let files: HashSet<&str> = roots
        .iter()
        .filter(|root| !root.is_folder && !root.claimed)
        .map(|root| root.file_id.as_str())
        .collect();
    let mut asked = VERSION_ASKED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    asked.retain(|file_id, _| files.contains(file_id.as_str()));
    let mut due: Vec<(Option<Instant>, &str)> = files
        .into_iter()
        .map(|file_id| (asked.get(file_id).copied(), file_id))
        .filter(|(at, _)| at.is_none_or(|at| at.elapsed() >= VERSION_ASKED_EVERY))
        .collect();
    due.sort_unstable();
    due.truncate(VERSIONS_ASKED_AT_ONCE);
    due.into_iter().map(|(_, file_id)| file_id.to_string()).collect()
}

/// Whether `due` says so of when `row` was looked at last at this path (`None`: never); then it is looked at now.
fn looked_at(row: &FileEntry, due: impl FnOnce(Option<Instant>) -> bool) -> bool {
    let mut looked = LOOKED_AT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let due = due(looked.get(&row.file_id).filter(|(path, _)| *path == row.path).map(|(_, at)| *at));
    if due {
        looked.insert(row.file_id.clone(), (row.path.clone(), Instant::now()));
    }
    due
}

/// What was seen of the share `file_id` is over: the next look at it is the first.
fn forget_look(file_id: &str) {
    LOOKED_AT.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(file_id);
}

/// The shares of `rows` Beebeeb was not asked about in [`TRASH_ASKED_EVERY`]: never asked, then the longest ago.
fn due_longest_ago_first(rows: Vec<FileEntry>) -> Vec<FileEntry> {
    let looked = LOOKED_AT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut due: Vec<(Option<Instant>, FileEntry)> = rows
        .into_iter()
        .map(|row| {
            let at = looked.get(&row.file_id).filter(|(path, _)| *path == row.path).map(|(_, at)| *at);
            (at, row)
        })
        .filter(|(at, _)| at.is_none_or(|at| at.elapsed() >= TRASH_ASKED_EVERY))
        .collect();
    due.sort_by_key(|(at, _)| *at);
    due.into_iter().map(|(_, row)| row).collect()
}

/// Whether nothing has been at `row`'s place in the sync folder for [`GONE_FOR`]. A place that cannot be read, or a
/// sync folder that is not there, says nothing.
#[cfg(target_os = "windows")]
fn nothing_at_its_place(db: &StateDb, row: &FileEntry) -> bool {
    if !entry_is_gone(db, row) {
        forget_look(&row.file_id);
        return false;
    }
    let mut first = false;
    let gone = looked_at(row, |at| {
        first = at.is_none();
        at.is_none_or(|at| at.elapsed() >= GONE_FOR)
    });
    gone && !first
}

/// Whether nothing is at `row`'s place in the sync folder now.
#[cfg(target_os = "windows")]
fn entry_is_gone(db: &StateDb, row: &FileEntry) -> bool {
    crate::windows_cf::sync_root().is_some_and(|sync_root| {
        sync_root.is_dir()
            && entry_place(db, &sync_root, &row.file_id, &row.path).is_some_and(|place| {
                std::fs::symlink_metadata(place).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            })
    })
}

/// The other systems keep no entries of this app's making.
#[cfg(not(target_os = "windows"))]
fn entry_is_gone(_db: &StateDb, _row: &FileEntry) -> bool {
    false
}

/// Whether `row`, online only or deleted here, has no bytes at its place in the sync folder: nothing is there, or an
/// entry that holds none. A folder holds none itself, and a name Windows does not take has no entry.
#[cfg(target_os = "windows")]
fn holds_nothing_here(db: &StateDb, row: &FileEntry) -> bool {
    use crate::windows_cf::placeholders::placeholder_local_entry_trusting;
    let Some(sync_root) = crate::windows_cf::sync_root().filter(|sync_root| sync_root.is_dir()) else {
        return false;
    };
    let Ok(on_disk) = db.disk_path_of(&row.file_id, &row.path) else {
        return false;
    };
    let Some(place) = EngineBridge::placeholder_path_under(&sync_root, &on_disk) else {
        return !crate::stored_path::has_place_on_windows(&on_disk);
    };
    match std::fs::symlink_metadata(&place) {
        Ok(_) => row.is_dir() || placeholder_local_entry_trusting(&place, false) == LocalEntry::NothingLocal,
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// The other systems keep no entries of this app's making.
#[cfg(not(target_os = "windows"))]
fn holds_nothing_here(_db: &StateDb, _row: &FileEntry) -> bool {
    true
}
