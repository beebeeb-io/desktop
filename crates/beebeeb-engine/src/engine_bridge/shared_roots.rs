//! `shared_roots` — the `EngineBridge` impl for shared-folder names, keys and the shared-root refresh, split out of `engine_bridge.rs`.

use super::*;
use std::time::{Duration, Instant};

mod beside; // What others changed in a shared folder, taken in while a long step runs.
pub(crate) use beside::SharesBeside;

/// How long nothing has to be at the place of a file shared on its own before it is online only again: a program that
/// saves a file takes it away for a moment, and a rename made elsewhere is followed on disk after the row.
#[cfg(target_os = "windows")]
const GONE_FOR: Duration = Duration::from_secs(60);
/// How long the owner's list of a shared folder names an item that was deleted here before it comes back.
const LISTED_FOR: Duration = Duration::from_secs(60);
/// Since when it named each of those items. In memory only.
static LISTED_SINCE: std::sync::LazyLock<std::sync::Mutex<HashMap<String, Instant>>> =
    std::sync::LazyLock::new(Default::default);
/// How long the owner's list of a shared folder leaves an item out before it goes here too.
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
/// How often a shared folder in which nothing changed is listed all the same ([`EngineBridge::nothing_new_in`]).
const LISTED_ANYWAY_EVERY: Duration = Duration::from_secs(10 * 60);
/// A longer queue is not read to see whether a change in a share waits: the share is listed then.
const QUEUE_READ_UP_TO: u64 = 1000;
/// How many folders of a share are asked for side by side.
const LISTS_AT_ONCE: usize = 4;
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
/// At most this many versions are asked for a chunk of their content in one refresh of a share.
const CONTENTS_ASKED_AT_ONCE: usize = 20;
/// How long a refresh of a share waits for those answers in all, and how long a file the engine opens waits for its own:
/// Windows gives up on a file for which nothing arrives for a minute. A question that takes longer goes on by itself
/// ([`EngineBridge::ask_which_opens`]), and its answer is there the next time.
const CONTENT_WAITED_FOR: Duration = Duration::from_secs(20);
/// A version whose chunk did not come is not asked for again in a refresh for this long, so the others get their turn;
/// each time it does not come again twice as long, up to [`NOT_ANSWERED_AT_MOST`].
const NOT_ANSWERED_FOR: Duration = Duration::from_secs(5 * 60);
const NOT_ANSWERED_AT_MOST: Duration = Duration::from_secs(6 * 60 * 60);
/// The versions (their ids) whose chunk did not come. In memory only.
static NOT_ANSWERED: std::sync::LazyLock<std::sync::Mutex<HashMap<String, Unanswered>>> =
    std::sync::LazyLock::new(Default::default);
/// Whether a key ([`key_tag`]) opens the content of a version (its id): what this run was told. The database keeps it
/// ([`StateDb::content_opens`]).
type ContentAnswers = HashMap<(String, String), bool>;
static CONTENT_OPENS: std::sync::LazyLock<std::sync::Mutex<ContentAnswers>> =
    std::sync::LazyLock::new(Default::default);
/// The questions that wait for their chunk now: of which database, and about which version.
type About = (usize, String);
type Running = (tokio::sync::watch::Receiver<()>, Instant);
static ASKING: std::sync::LazyLock<std::sync::Mutex<HashMap<About, Running>>> =
    std::sync::LazyLock::new(Default::default);

/// A version whose chunk did not come.
struct Unanswered {
    at: Instant,
    /// How long it is left alone after that.
    wait: Duration,
    /// The answer was about this version alone, so the others can be asked for.
    others_can: bool,
}

/// A question that runs: whoever waits for it is woken when this goes, also when it is dropped halfway.
struct Asking {
    about: About,
    answered: tokio::sync::watch::Sender<()>,
}

impl Drop for Asking {
    fn drop(&mut self) {
        ASKING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&self.about);
    }
}

/// What a refresh of a share may still ask of the content of its files.
struct ContentAsks {
    left: usize,
    /// How long it may still wait for answers. What else the refresh does, as listing the folders, does not count.
    waits: Duration,
}

impl ContentAsks {
    fn new() -> Self {
        Self {
            left: CONTENTS_ASKED_AT_ONCE,
            waits: CONTENT_WAITED_FOR,
        }
    }
}

/// Beebeeb did not answer whether the content of a version opens.
struct NotAnswered;

/// How the last look through a shared folder left it.
#[derive(Clone)]
pub(super) struct LookedThrough {
    /// When all of it was listed.
    at: Instant,
    /// What was here after the look ([`EngineBridge::share_as_it_is`]). `None`: something in it waits for a whole list.
    here: Option<[u8; 32]>,
    /// The keys of the items in it then.
    keys: KeyTags,
    /// What Beebeeb had in it, asked before the list. `None`: not asked, or the look changed something here.
    digest: Option<String>,
    /// The digest of each folder in it, read before the list of that folder. `None`: not known (the first look of a run,
    /// too many folders, or one that did not come).
    digests: Option<ShareDigests>,
}

/// How many folders of a share have their digest kept beside the last look: more are not kept, and the share is listed
/// whole each time something changed.
const MOST_DIGESTS: usize = 20_000;
/// When more folders than this changed, all of them are listed: those lists come side by side, and what changed is asked
/// for one folder at a time.
const MOST_CHANGED: usize = 200;

/// The key a share gives for each of its items (by id), as a short number: it says no more than whether it is another key.
type KeyTags = HashMap<String, u64>;

fn key_tags(folder_keys_response: &serde_json::Value) -> KeyTags {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    let hasher = BuildHasherDefault::<DefaultHasher>::default();
    folder_keys_map(folder_keys_response).into_iter().map(|(id, key)| (id, hasher.hash_one(key))).collect()
}

/// Which folders a look through a share lists, and what it learns of them.
#[derive(Default)]
struct FolderLists {
    /// These folders alone, with those in a folder that is new here or at another place now. `None`: all of them.
    only: Option<HashSet<String>>,
    /// What is in a folder that is not listed: it counts as named.
    named: HashSet<String>,
    /// Filled with the digest of each folder, read before its list. `None`: not asked for, or one did not come.
    digests: Option<ShareDigests>,
}

impl FolderLists {
    /// The digest of `folder` came with its list. All of them or none: from a digest that is missing nothing can be told.
    fn note_digest(&mut self, folder: &str, digest: Option<String>) {
        if let Some(mut digests) = self.digests.take().filter(|digests| digests.digests.len() < MOST_DIGESTS)
            && let Some(digest) = digest
        {
            digests.digests.insert(folder.to_string(), digest);
            self.digests = Some(digests);
        }
    }
}

/// The digests of every folder in one share (the share's root included), and the folder each one lies in.
#[derive(Clone, Default)]
struct ShareDigests {
    /// Folder id -> digest hex, as read before a list.
    digests: crate::folder_digest::Known,
    /// Folder id -> the id of the folder it lies in (the share's root has no entry).
    parent_of: HashMap<String, String>,
}

impl ShareDigests {
    /// After a look that read `folders` (its root included): folders the look read get their new digest, folders whose
    /// digest the parent gave the same as before stay with what lies in them, and what is no longer reached (a folder
    /// that went, with all that was in it) is dropped. `None`: the root was not read, or there are more than
    /// [`MOST_DIGESTS`] folders.
    fn after_walk(&self, folders: &[crate::folder_digest::FolderDigests], root: &str) -> Option<Self> {
        let read: HashSet<&str> = folders.iter().map(|folder| folder.id.as_str()).collect();
        if !read.contains(root) {
            return None;
        }
        let mut listed_parent: HashMap<&str, &str> = HashMap::new();
        let mut children_of_read: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut unchanged: HashMap<&str, &str> = HashMap::new();
        for folder in folders {
            let mut kids = Vec::new();
            for (child, digest) in &folder.child_folders {
                listed_parent.insert(child.as_str(), folder.id.as_str());
                kids.push(child.as_str());
                if !read.contains(child.as_str()) && self.digests.get(child) == Some(digest) {
                    unchanged.insert(child.as_str(), digest.as_str());
                }
            }
            children_of_read.insert(folder.id.as_str(), kids);
        }
        let mut old_children: HashMap<&str, Vec<&str>> = HashMap::new();
        for (child, parent) in &self.parent_of {
            old_children.entry(parent.as_str()).or_default().push(child.as_str());
        }
        let mut known = Self { digests: HashMap::new(), parent_of: HashMap::new() };
        let mut stack = vec![root];
        let mut seen = HashSet::new();
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            if read.contains(id) {
                let Some(folder) = folders.iter().find(|folder| folder.id == id) else {
                    continue;
                };
                known.digests.insert(id.to_string(), folder.digest.clone());
                for child in children_of_read.get(id).cloned().unwrap_or_default() {
                    if read.contains(child) {
                        known.parent_of.insert(child.to_string(), id.to_string());
                        stack.push(child);
                    } else if let Some(digest) = unchanged.get(child) {
                        known.parent_of.insert(child.to_string(), id.to_string());
                        known.digests.insert(child.to_string(), digest.to_string());
                        stack.push(child);
                    }
                    // Neither read nor unchanged: the folder went, and what was in it goes with it.
                }
            } else {
                let Some(digest) = self.digests.get(id) else {
                    continue;
                };
                known.digests.insert(id.to_string(), digest.clone());
                for child in old_children.get(id).cloned().unwrap_or_default() {
                    // Moved to a folder the walk read: the old link does not stay.
                    if listed_parent.contains_key(child) {
                        continue;
                    }
                    known.parent_of.insert(child.to_string(), id.to_string());
                    stack.push(child);
                }
            }
            if known.digests.len() > MOST_DIGESTS {
                return None;
            }
        }
        Some(known)
    }
}

/// For a test: makes what the list of `root` left out count as seen `before`, so that it may go now.
#[cfg(test)]
pub(crate) fn left_out_before(root: &str, before: Instant) {
    if let Some(waits) = LEFT_OUT_SINCE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_mut(root) {
        for at in waits.values_mut() {
            *at = before;
        }
    }
}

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
/// `folder_keys`: what a new item in a shared folder is sealed under, kept [`KEYS_KEPT_FOR`] across passes
/// ([`EngineBridge::key_of_share`]).
#[derive(Default)]
pub(super) struct KeysOfPass {
    passes: usize,
    shares: HashMap<String, (Instant, Arc<OpenShare>)>,
    folder_keys: HashMap<String, (Instant, Arc<ShareFolderKey>)>,
}

/// The key a new item in a shared folder is wrapped under and sealed with, and where it goes: the share's invite, the
/// shared folder's id, its key, and whether the folder is under custody.
pub(super) struct ShareFolderKey {
    pub(super) invite_id: String,
    pub(super) root_id: String,
    pub(super) folder_key: Zeroizing<[u8; 32]>,
    pub(super) custody: bool,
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
    if is_opening_name(&leaf) {
        KnownFolderName::NotRead
    } else if is_placeholder_name(&leaf) {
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
    // A new item of this member in somebody else's folder has a foreign-class id: its name is sealed under the member's
    // key derived from that id. An own-class id keeps the own-derived rule.
    let key = match beebeeb_core::item_id::item_class(id) {
        Ok(beebeeb_core::item_id::ItemClass::Foreign) => file_key_for(master, id),
        _ => own_derived_material(master, id).ok()?.0,
    };
    let opened = beebeeb_core::encrypt::decrypt_file_metadata_with_key(&key, served).ok()?;
    Some((key, opened))
}

/// The name Beebeeb gives a shared item, opened.
struct SharedName {
    /// What opens it: the key of the share, or this account's own ([`own_key_of_shared_name`]).
    key: beebeeb_core::kdf::FileKey,
    own: bool,
    record: crate::content_record::ContentRecord,
}

impl SharedName {
    /// Whether the content is under the name's key for sure. A name that names no version can be newer than the content:
    /// an older version sealed a rename with another key than the content has. `listed`: the share has a key for this
    /// file; without one the item is this account's own upload, and all of it is under the own key.
    fn speaks_for_the_content(&self, listed: bool) -> bool {
        self.record.version.is_some() || (self.own && !listed)
    }
}

/// `served`, the name of the shared item `id`, opened with the key of the share or this account's own. `None`: neither
/// opens it.
fn open_shared_name(
    master: &[u8; 32],
    id: &str,
    from_share: Option<&beebeeb_core::kdf::FileKey>,
    served: Option<&str>,
) -> Option<SharedName> {
    let served = served?;
    if let Some(key) = from_share
        && let Ok(opened) = beebeeb_core::encrypt::decrypt_file_metadata_with_key(key, served)
    {
        return Some(SharedName {
            key: beebeeb_core::kdf::FileKey::from_bytes(*key.as_bytes()),
            own: false,
            record: crate::content_record::ContentRecord::of(&opened),
        });
    }
    let (key, opened) = own_key_of_shared_name(master, id, served)?;
    Some(SharedName {
        key,
        own: true,
        record: crate::content_record::ContentRecord::of(&opened),
    })
}

/// A short tag of `key` (a domain-separated SHA-256, 8 bytes in hex), so an answer about a key can be kept without it.
fn key_tag(key: &beebeeb_core::kdf::FileKey) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"beebeeb/content-opens/v1");
    h.update(key.as_bytes());
    h.finalize()[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether `error` is a request that failed, or this PC's own database, and so says nothing of a key.
pub(super) fn is_no_answer_about_keys(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.is::<reqwest::Error>() || cause.is::<crate::api_client::DesktopApiError>() || cause.is::<rusqlite::Error>()
    })
}

/// Keep the server's date of a photo or video in a shared folder, and the day it was taken as its encrypted record says,
/// as [`process_metadata_row`] does for an item of this account. A record that `key` does not open leaves the stored day.
pub(super) fn note_days_of_a_shared_item(
    db: &StateDb,
    child: &serde_json::Value,
    entry: &FileEntry,
    key: Option<&beebeeb_core::kdf::FileKey>,
) -> Result<(), EngineError> {
    let name = entry.path.rsplit('/').next().unwrap_or(&entry.path);
    if entry.item_kind == ItemKind::Folder || !crate::drive_v2::model::is_photo_or_video(name) {
        return Ok(());
    }
    if let Some(created) = json_timestamp_secs(child, &["created_at"]).filter(|at| *at > 0) {
        db.set_server_created_at(&entry.file_id, created)?;
    }
    if let (Some(key), Some(sealed)) = (key, child["name_encrypted"].as_str())
        && let Ok(opened) = beebeeb_core::encrypt::decrypt_file_metadata_with_key(key, sealed)
    {
        db.set_photo_taken_at(&entry.file_id, opened.taken_ms.map(|ms| ms.div_euclid(1_000)))?;
    }
    Ok(())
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

    /// What a new item in the share `share_id` is sealed under, when it was asked for a moment ago (`key_of_share`).
    pub(super) fn kept_share_folder_key(&self, share_id: &str) -> Option<Arc<ShareFolderKey>> {
        let kept = self.keys_of_pass.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        kept.folder_keys
            .get(share_id)
            .filter(|(at, _)| at.elapsed() < KEYS_KEPT_FOR)
            .map(|(_, key)| key.clone())
    }

    fn keep_share_folder_key(&self, share_id: &str, key: &Arc<ShareFolderKey>) {
        let mut kept = self.keys_of_pass.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        kept.folder_keys.insert(share_id.to_string(), (Instant::now(), key.clone()));
    }

    /// Drops what was kept for the share `share_id`, so the next [`Self::key_of_share`] reads its custody row again.
    pub(super) fn forget_share_folder_key(&self, share_id: &str) {
        let mut kept = self.keys_of_pass.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        kept.folder_keys.remove(share_id);
    }

    /// The shared folder's key for the share `share_id`, as a new item in it is sealed and its wrap is made — from the
    /// invites and the folder's custody row, not the list of keys of what is in it. Kept [`KEYS_KEPT_FOR`]. The folder
    /// must be a folder share: a direct file share has no new items in it.
    pub(super) async fn key_of_share(&self, share_id: &str) -> Result<Arc<ShareFolderKey>, EngineError> {
        let scope = self.owner_key_scope();
        scope.check()?;
        if let Some(key) = self.kept_share_folder_key(share_id) {
            return Ok(key);
        }
        let invites = self.api.list_shared_roots().await?;
        scope.check()?;
        let invite = invites["invites"]
            .as_array()
            .and_then(|invites| invites.iter().find(|invite| shared_invite_id_matches(invite, share_id)))
            .ok_or_else(|| anyhow::anyhow!("share {share_id} is not in this account's incoming invites"))?;
        let root = shared_root_from_invite(invite)
            .ok_or_else(|| anyhow::anyhow!("shared invite {share_id} is not approved or is malformed"))?;
        if root.claimed {
            return Err(anyhow::anyhow!("shared invite {share_id} is still opening: its key has not arrived").into());
        }
        if !root.is_folder {
            return Err(anyhow::anyhow!("shared invite {share_id} is not a folder share").into());
        }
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
        scope.check()?;
        let custody = match self.api.get_shared_folder(&root.file_id).await {
            Ok(row) => {
                if !(row["folder_id"].as_str() == Some(&root.file_id)
                    && row["key_version"].as_u64().is_some_and(|v| v > 0))
                {
                    return Err(anyhow::anyhow!("invalid folder custody record").into());
                }
                let custody_key = if row["role"] == "member" {
                    let wrapped = row["wrapped_folder_key"]
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("missing member custody key"))?;
                    unwrap_folder_share_key(self.api.master_key(), sender_public_key, &root.file_id, wrapped)?
                } else {
                    if !(row["role"] == "owner") {
                        return Err(anyhow::anyhow!("invalid custody role").into());
                    }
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
                }
                scope.remember_custody(&root.file_id)?;
                true
            }
            Err(error) if crate::owner_keys::custody_absent(&error) => {
                if self.db.has_seen_folder_custody(&root.file_id)? {
                    return Err(anyhow::anyhow!("This folder's keys are unavailable").into());
                }
                false
            }
            Err(error) => return Err(error.into()),
        };
        scope.check()?;
        let key = Arc::new(ShareFolderKey {
            invite_id: root.invite_id,
            root_id: root.file_id,
            folder_key,
            custody,
        });
        self.keep_share_folder_key(share_id, &key);
        Ok(key)
    }

    /// Which of `keys` opens the content of `version` of the file `file_id`, as far as this was asked before: `Some(None)`
    /// is none of them, `None` is not known.
    pub(super) fn content_known_to_open(
        &self,
        file_id: &str,
        version: &str,
        keys: &[&beebeeb_core::kdf::FileKey],
    ) -> Option<Option<usize>> {
        let tags: Vec<String> = keys.iter().map(|key| key_tag(key)).collect();
        let mut known: Vec<Option<bool>> = {
            let answers = CONTENT_OPENS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            tags.iter().map(|tag| answers.get(&(version.to_string(), tag.clone())).copied()).collect()
        };
        if known.contains(&None) {
            let kept = self.db.content_opens(file_id, version).unwrap_or_default();
            for (tag, known) in tags.iter().zip(&mut known) {
                *known = known.or_else(|| kept.iter().find(|(of, _)| of == tag).map(|(_, opens)| *opens));
            }
        }
        match known.iter().position(|opens| *opens == Some(true)) {
            Some(index) => {
                self.keep_what_opens(file_id, version, &tags, &known);
                Some(Some(index))
            }
            None => known.iter().all(Option::is_some).then_some(None),
        }
    }

    /// The line of what opens the content goes with the row of the file, the answer of this run does not: a row that came
    /// back (signed in again, shared again) gets its line again, as nothing asks for that version any more.
    fn keep_what_opens(&self, file_id: &str, version: &str, tags: &[String], known: &[Option<bool>]) {
        let revision = self.db.account_revision();
        if self.stopping.load(Ordering::SeqCst) || self.db.content_was_asked(file_id).unwrap_or(true) {
            return;
        }
        let answers: Vec<(String, bool)> =
            tags.iter().zip(known).filter_map(|(tag, opens)| Some((tag.clone(), (*opens)?))).collect();
        if let Err(error) = self.db.remember_content_opens(file_id, version, &answers, revision) {
            tracing::warn!(%file_id, %error, "the version of a shared file could not be written");
        }
    }

    /// Which of `keys` opens the content of the version `pin` under `record`, what a name that names no version says of
    /// it, for a file that is opened: `Some(None)` is none of them. `None`: there is no answer now, which must not keep
    /// the file from being opened.
    pub(super) async fn content_opens_with(
        &self,
        file_id: &str,
        pin: &crate::download_pin::PinnedVersion,
        record: crate::content_record::ContentRecord,
        keys: &[&beebeeb_core::kdf::FileKey],
    ) -> Option<Option<usize>> {
        // Such a record without its version opens nothing, whatever the key.
        if record.format == beebeeb_core::chunk_stream::ExpectedChunkFormat::V2 && record.version.is_none() {
            return Some(None);
        }
        if let Some(known) = self.content_known_to_open(file_id, &pin.object_version_id, keys) {
            return Some(known);
        }
        let (mut answered, since) = self.ask_which_opens(file_id, pin, record, keys);
        if self.is_the_engines {
            // Counted from its start: a file read in many pieces waits once, not for each of them.
            let left = CONTENT_WAITED_FOR.saturating_sub(since.elapsed());
            let _ = tokio::time::timeout(left, answered.changed()).await;
        } else {
            // Opened in the app, which nothing hurries: the question ends by itself.
            let _ = answered.changed().await;
        }
        self.content_known_to_open(file_id, &pin.object_version_id, keys)
    }

    /// Fetch one chunk of the version `pin` and keep which of `keys` opens it. This runs by itself, for as long as a slow
    /// line needs for the chunk, and ends with the engine or the account; that of a bridge made for one call also when
    /// nobody waits for it any more ([`Self::is_the_engines`]). One question at a time per version. Returns
    /// what tells that the answer is there (it changes) and that the question is over (it closes), and when it started.
    fn ask_which_opens(
        &self,
        file_id: &str,
        pin: &crate::download_pin::PinnedVersion,
        record: crate::content_record::ContentRecord,
        keys: &[&beebeeb_core::kdf::FileKey],
    ) -> Running {
        let version = pin.object_version_id.clone();
        let about = (self.asks_of(), version.clone());
        let mut asking = ASKING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(running) = asking.get(&about) {
            return running.clone();
        }
        let (answered, waits) = tokio::sync::watch::channel(());
        let running = (waits, Instant::now());
        asking.insert(about.clone(), running.clone());
        drop(asking);
        let question = Asking { about, answered };

        // The last chunk: never larger than the others, and in this format each chunk opens by itself.
        let index = pin.chunk_count.saturating_sub(1);
        let length = pin.wire_size(index).unwrap_or(0);
        let keys: Vec<beebeeb_core::kdf::FileKey> =
            keys.iter().map(|key| beebeeb_core::kdf::FileKey::from_bytes(*key.as_bytes())).collect();
        let kbps_limit = crate::config::DesktopConfig::load_for(self.identity)
            .map(|c| c.download_kbps_limit)
            .unwrap_or(0);
        let (db, api, wire) = (self.db.clone(), self.api.clone(), self.wire.clone());
        let (stopping, revision, file_id) = (self.stopping.clone(), self.db.account_revision(), file_id.to_string());
        let is_the_engines = self.is_the_engines;
        tokio::spawn(async move {
            // One of those who wait is the entry in the list itself.
            let is_waited_for = || is_the_engines || question.answered.receiver_count() > 1;
            let goes_on =
                || !stopping.load(Ordering::SeqCst) && is_waited_for() && db.account_revision() == revision;
            let look_every = Duration::from_millis(if is_the_engines { 1000 } else { 100 });
            let stopped = async {
                while goes_on() {
                    tokio::time::sleep(look_every).await;
                }
            };
            let asked = async {
                let started = Instant::now();
                let frame = match api.download_chunk_pinned_by_length(&file_id, index, &version, length).await {
                    Ok(frame) => frame,
                    Err(error) => {
                        use crate::api_client::ChunkApiError;
                        let others_can = matches!(error, ChunkApiError::Restart | ChunkApiError::Terminal(_));
                        return not_answered(&version, others_can);
                    }
                };
                wire.download_bytes.fetch_add(frame.len() as u64, Ordering::Relaxed);
                let content = content_frame(&frame).ok();
                let answers: Vec<(String, bool)> = keys
                    .iter()
                    .map(|key| {
                        let opened = content
                            .as_deref()
                            .and_then(|content| record.open_chunk(key, &file_id, index, true, content).ok())
                            .map(Zeroizing::new);
                        (key_tag(key), opened.is_some())
                    })
                    .collect();
                if !goes_on() {
                    return;
                }
                if let Err(error) = db.remember_content_opens(&file_id, &version, &answers, revision) {
                    tracing::warn!(%file_id, %error, "the version of a shared file could not be written");
                }
                NOT_ANSWERED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&version);
                CONTENT_OPENS
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extend(answers.into_iter().map(|(tag, opens)| ((version.clone(), tag), opens)));
                question.answered.send_replace(());
                // The person's own limit: the next question waits for this one's time.
                if kbps_limit > 0 {
                    let budget = Duration::from_secs_f64(length as f64 / (kbps_limit as f64 * 1024.0));
                    tokio::time::sleep(budget.saturating_sub(started.elapsed())).await;
                }
            };
            tokio::select! {
                () = asked => {}
                () = stopped => {}
            }
        });
        running
    }

    /// Which questions are this engine's: those of its database.
    fn asks_of(&self) -> usize {
        std::sync::Arc::as_ptr(&self.db) as usize
    }

    /// The key that opens the name `meta` gives the shared item `id`. `None`: no key here opens the name, or none opens
    /// the content while a copy on this PC depends on it: a copy of an older version, which this one would replace, or any
    /// copy while the name is under this account's own key and the content may not be. The copy is then to stay. Without such a copy the name
    /// decides alone.
    /// Without an answer a file whose name is under the own key is marked, so its copy is not emptied meanwhile: nothing
    /// says that its content could be fetched again. The answer that opens it takes the mark away.
    async fn key_of_shared_version(
        &self,
        id: &str,
        meta: &serde_json::Value,
        from_share: Option<beebeeb_core::kdf::FileKey>,
        listed: bool,
        asks: &mut ContentAsks,
    ) -> Result<Option<beebeeb_core::kdf::FileKey>, NotAnswered> {
        let Some(name) =
            open_shared_name(self.api.master_key(), id, from_share.as_ref(), meta["name_encrypted"].as_str())
        else {
            return Ok(None);
        };
        if name.speaks_for_the_content(listed) {
            return Ok(Some(name.key));
        }
        let version = meta["download_version"]["version_number"].as_i64().unwrap_or(0);
        let row = self.db.get_file_contract_state(id).map_err(|_| NotAnswered)?;
        let copy_depends_on_it = if name.own {
            self.may_have_a_copy(row.as_ref()).map_err(|_| NotAnswered)?
        } else {
            row.is_some_and(|row| {
                row.local_hash.is_some() && row.local_base_version > 0 && version > row.local_base_version
            })
        };
        if !copy_depends_on_it {
            return Ok(Some(name.key));
        }
        let pin = match crate::download_pin::PinnedVersion::from_metadata(meta) {
            Ok(Some(pin)) => pin,
            // No version that can be asked for: no newer one replaces the copy, and an own name stays in doubt.
            Ok(None) => return Ok((!name.own).then_some(name.key)),
            Err(_) => return Err(self.stays_in_doubt(id, &name)),
        };
        let keys: Vec<&beebeeb_core::kdf::FileKey> =
            from_share.iter().filter(|_| name.own).chain([&name.key]).collect();
        let opens = match self.content_known_to_open(id, &pin.object_version_id, &keys) {
            Some(known) => known.is_some(),
            None => match self.ask_content(id, &pin, name.record, &keys, asks).await {
                Ok(opens) => opens,
                Err(NotAnswered) => return Err(self.stays_in_doubt(id, &name)),
            },
        };
        Ok(opens.then_some(name.key))
    }

    /// Mark the shared file `id`, whose content was not asked for yet, when `name` is under this account's own key.
    fn stays_in_doubt(&self, id: &str, name: &SharedName) -> NotAnswered {
        if name.own
            && let Err(error) = self.db.set_name_unreadable(id, true)
        {
            tracing::warn!(file_id = %id, %error, "the version of a shared file could not be written");
        }
        NotAnswered
    }

    /// Whether the shared file `row` has a copy on this PC, also one whose content is not known here.
    fn may_have_a_copy(&self, row: Option<&FileContractState>) -> rusqlite::Result<bool> {
        let Some(row) = row else { return Ok(false) };
        Ok(row.local_hash.is_some()
            || self.db.get_file(&row.file_id)?.is_some_and(|file| file.status == FileStatus::Local))
    }

    /// [`Self::content_opens_with`] for a refresh, which waits for no more than it has to: one question at a time, and
    /// none while one still runs.
    async fn ask_content(
        &self,
        id: &str,
        pin: &crate::download_pin::PinnedVersion,
        record: crate::content_record::ContentRecord,
        keys: &[&beebeeb_core::kdf::FileKey],
        asks: &mut ContentAsks,
    ) -> Result<bool, NotAnswered> {
        // Such a record without its version opens nothing, whatever the key.
        if record.format == beebeeb_core::chunk_stream::ExpectedChunkFormat::V2 && record.version.is_none() {
            return Ok(false);
        }
        let version = &pin.object_version_id;
        if asks.left == 0 || is_left_alone(version) || self.asks_already() {
            return Err(NotAnswered);
        }
        asks.left -= 1;
        let (mut answered, _) = self.ask_which_opens(id, pin, record, keys);
        let since = Instant::now();
        let _ = tokio::time::timeout(asks.waits, async { while answered.changed().await.is_ok() {} }).await;
        asks.waits = asks.waits.saturating_sub(since.elapsed());
        if asks.waits.is_zero() {
            asks.left = 0;
        }
        if let Some(known) = self.content_known_to_open(id, version, keys) {
            return Ok(known.is_some());
        }
        // An answer about this one version leaves the others their turn; without a line they wait for the next refresh.
        let others_can = NOT_ANSWERED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(version)
            .is_some_and(|unanswered| unanswered.others_can);
        if !others_can {
            asks.left = 0;
        }
        Err(NotAnswered)
    }

    /// Whether a question of this engine still runs.
    fn asks_already(&self) -> bool {
        let of = self.asks_of();
        ASKING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).keys().any(|(asks, _)| *asks == of)
    }

    /// The key the share gives for the file `root`, shared on its own.
    fn share_key_of_file(&self, root: &SharedRootMapping) -> Option<beebeeb_core::kdf::FileKey> {
        let (sender, wrapped) = root.sender_public_key.as_deref().zip(root.encrypted_file_key.as_deref())?;
        unwrap_direct_shared_file_key(self.api.master_key(), sender, &root.file_id, wrapped).ok()
    }

    /// The name the list of shares gives the file `root`, shared on its own.
    fn name_of_shared_file(&self, root: &SharedRootMapping) -> Option<SharedName> {
        let from_share = self.share_key_of_file(root);
        open_shared_name(
            self.api.master_key(),
            &root.file_id,
            from_share.as_ref(),
            root.file_name_encrypted.as_deref(),
        )
    }

    fn decrypted_direct_shared_root_name(&self, root: &SharedRootMapping) -> Option<String> {
        decrypt_shared_name_with_key(&self.name_of_shared_file(root)?.key, root.file_name_encrypted.as_deref()?)
    }

    /// The name of an approved incoming folder, from its row of the incoming list: the folder's key is in
    /// `encrypted_folder_key`, and it opens the key the name is sealed with. The same steps as
    /// [`Self::refresh_shared_roots`]; asks Beebeeb twice. [`KnownFolderName::Unreadable`]: Beebeeb answered and it did
    /// not open; [`KnownFolderName::NotRead`]: not an approved folder, or its keys could not be fetched now.
    pub(crate) async fn incoming_folder_name(&self, invite: &serde_json::Value) -> KnownFolderName {
        let Some(root) = shared_root_from_invite(invite).filter(|root| root.is_folder && !root.claimed) else {
            return KnownFolderName::NotRead;
        };
        let (folder_key, folder_keys) = match self.shared_folder_material(&root).await {
            Ok(material) => material,
            Err(error) => {
                let not_fetched = anyhow::Error::from(error).chain().any(|cause| {
                    cause.is::<crate::api_client::DesktopApiError>()
                        || cause.is::<reqwest::Error>()
                        || cause.is::<rusqlite::Error>()
                });
                return if not_fetched { KnownFolderName::NotRead } else { KnownFolderName::Unreadable };
            }
        };
        self.decrypted_folder_root_name(&root, &folder_key, &folder_keys)
            .as_deref()
            .and_then(safe_shared_leaf_name)
            .map_or(KnownFolderName::Unreadable, KnownFolderName::Named)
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
            .unwrap_or_else(|| crate::shared_container::beside(shared_placeholder_name(&item_kind), &root.file_id))
    }

    /// The rows of all that is in the shared folder `root`, with what the look through it reads beside the lists: the share
    /// and where the folder is, as one number (not the keys of its items: [`key_tags`]). `None`: something in it waits for
    /// the next list. That is a change made here that is still in the queue, as a refused one is put right by the list; an
    /// item that was deleted here and is named all the same ([`Self::is_out_of_the_trash`]); one the list leaves out
    /// ([`Self::drop_left_out`]).
    fn share_as_it_is(
        &self,
        root: &SharedRootMapping,
        root_path: &str,
        folder_keys_response: &serde_json::Value,
    ) -> Option<[u8; 32]> {
        use sha2::{Digest, Sha256};
        if LEFT_OUT_SINCE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains_key(&root.file_id) {
            return None;
        }
        if self.db.queued_or_staged_count().ok()? > QUEUE_READ_UP_TO
            || self.db.get_file(&root.file_id).ok()?.is_none_or(|row| row.status == FileStatus::Trashing)
        {
            return None;
        }
        let rows = self.db.rows_inside(&root.file_id).ok()?;
        let inside: HashSet<&str> =
            rows.iter().map(|row| row.file_id.as_str()).chain([root.file_id.as_str()]).collect();
        let of_it = |id: &Option<String>| id.as_deref().is_some_and(|id| inside.contains(id));
        let queued = self.db.operations_queued_since(&HashSet::new()).ok()?;
        if queued.iter().any(|op| of_it(&op.file_id) || of_it(&op.parent_id)) {
            return None;
        }
        let named = LISTED_SINCE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if named.keys().any(|deleted| inside.contains(deleted.as_str())) {
            return None;
        }
        drop(named);
        let beside_the_keys: Vec<_> =
            folder_keys_response.as_object().into_iter().flatten().filter(|(name, _)| *name != "keys").collect();
        let mut h = Sha256::new();
        h.update(format!("{root:?}\n{root_path:?}\n{beside_the_keys:?}\n"));
        for row in &rows {
            h.update(format!("{row:?}\n"));
        }
        Some(h.finalize().into())
    }

    /// Whether the shared folder `root` needs no list now: what is `here` and its `keys` are as the last look left them, and
    /// Beebeeb has in it what it had then. With it what Beebeeb has in it, one request for the whole folder, asked only when
    /// nothing changed here, and the last look. That one is forgotten, unless the answer is yes: the next one says how it is
    /// then.
    async fn nothing_new_in(
        &self,
        root: &str,
        here: Option<[u8; 32]>,
        keys: &KeyTags,
    ) -> (bool, Option<String>, Option<LookedThrough>) {
        let looked = || self.looked_through.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(last) = looked().remove(root) else {
            return (false, None, None);
        };
        if here.is_none() || here != last.here {
            return (false, None, Some(last));
        }
        let digest = crate::folder_digest::digest_now(&self.api, root, &Default::default()).await.ok();
        let nothing_new = digest.is_some()
            && digest == last.digest
            && last.keys == *keys
            && last.at.elapsed() < LISTED_ANYWAY_EVERY;
        if nothing_new {
            looked().insert(root.to_string(), last);
            return (true, digest, None);
        }
        (false, digest, Some(last))
    }

    /// The digests of the folders in the share `root` as they are now, read before any list, and the lists that bring what
    /// is here up to them after the `last` look: of the folders whose digest is another one, and of those with an item in
    /// them whose key is another one (a key that came for an item that is not here yet says nothing: that item changes the
    /// digest of its folder). `None`: the digests of the last look are not known, the walk did not end, or too much changed.
    async fn changed_since(
        &self,
        root: &str,
        last: &LookedThrough,
        keys: &KeyTags,
    ) -> Option<(ShareDigests, FolderLists)> {
        let known = last.digests.as_ref()?;
        let changed = crate::folder_digest::few_changed_folders(
            &self.api,
            root,
            &known.digests,
            &Default::default(),
            MOST_CHANGED,
        )
        .await
        .ok()
        .flatten()?;
        let digests = if changed.is_empty() { known.clone() } else { known.after_walk(&changed, root)? };
        let rows = self.db.rows_inside(root).ok()?;
        let folder_of: HashMap<&str, Option<&str>> =
            rows.iter().map(|row| (row.file_id.as_str(), row.parent_id.as_deref())).collect();
        let mut only: HashSet<String> = changed.into_iter().map(|folder| folder.id).collect();
        only.insert(root.to_string());
        for row in rows.iter().filter(|row| last.keys.get(&row.file_id) != keys.get(&row.file_id)) {
            // With the folders it is in: a folder is reached through the one above it.
            let mut above = row.parent_id.as_deref();
            while let Some(folder) = above.filter(|folder| !only.contains(*folder)) {
                only.insert(folder.to_string());
                above = folder_of.get(folder).copied().flatten();
            }
        }
        // What is in a folder that went is not named: that folder is in no list any more.
        let is_beside = |folder: &str| !only.contains(folder) && digests.digests.contains_key(folder);
        let named: HashSet<String> = rows
            .iter()
            .filter(|row| row.parent_id.as_deref().is_some_and(is_beside))
            .map(|row| row.file_id.clone())
            .collect();
        let lists = FolderLists { only: Some(only), named, digests: None };
        Some((digests, lists))
    }

    /// The key the share `root` gives for its item `id`, out of the wrap `encrypted`. `None`: it does not open.
    fn key_given_by_the_share(
        &self,
        folder_key: &[u8; 32],
        root: &SharedRootMapping,
        id: &str,
        is_folder: bool,
        encrypted: &str,
        folder_keys_response: &serde_json::Value,
    ) -> Option<beebeeb_core::kdf::FileKey> {
        let kind = if is_folder { 2 } else { 1 };
        let custody = KeyCustody::from_folder_keys(folder_keys_response);
        self.shared_folder_child_key(folder_key, &root.file_id, id, kind, encrypted, custody).ok()
    }

    /// The list of `folder` in the share `share` (`None`: of the share itself), with its digest when `reads`: asked before
    /// the list, so that a change between the two is found the next time.
    async fn list_with_digest(
        &self,
        share: &str,
        folder: Option<&str>,
        reads: bool,
    ) -> (Option<String>, anyhow::Result<Vec<serde_json::Value>>) {
        let digest = if reads {
            crate::folder_digest::digest_now(&self.api, folder.unwrap_or(share), &Default::default()).await.ok()
        } else {
            None
        };
        (digest, self.api.list_shared_folder_files(share, folder).await)
    }

    /// `back` counts the items that came back ([`Self::is_out_of_the_trash`]), also when the refresh stops halfway.
    /// Returns the items the list names, when every folder of it was read to its end, and whether one of them is still to be
    /// asked about.
    #[cfg(test)]
    pub(super) async fn refresh_shared_folder_children(
        &self,
        root: &SharedRootMapping,
        root_path: String,
        folder_key: &[u8; 32],
        folder_keys_response: &serde_json::Value,
        now: i64,
        back: &mut usize,
    ) -> Result<Option<(HashSet<String>, bool)>, EngineError> {
        let mut look = FolderLists::default();
        self.refresh_shared_folder_children_in(root, root_path, folder_key, folder_keys_response, now, back, &mut look).await
    }

    /// The items in the folders of the share `root` that `look` names are brought to what Beebeeb lists. `back` counts the
    /// items that came back ([`Self::is_out_of_the_trash`]), also when the refresh stops halfway. Returns the items that are
    /// named, those in the folders that are not listed too, when every list was read to its end, and whether one of them is
    /// still to be asked about.
    #[allow(clippy::too_many_arguments)]
    async fn refresh_shared_folder_children_in(
        &self,
        root: &SharedRootMapping,
        root_path: String,
        folder_key: &[u8; 32],
        folder_keys_response: &serde_json::Value,
        now: i64,
        back: &mut usize,
        look: &mut FolderLists,
    ) -> Result<Option<(HashSet<String>, bool)>, EngineError> {
        let mut named = std::mem::take(&mut look.named);
        let (mut whole, mut asks_again) = (true, false);
        let key_map = folder_keys_map(folder_keys_response);
        // With each folder: whether it is live here. What is in one that is still in the Trash here waits for it.
        let root_is_live = self.db.get_file(&root.file_id)?.is_some_and(|row| row.status != FileStatus::Trashing);
        let mut asks = ContentAsks::new();
        let mut queue: VecDeque<(Option<String>, String, String, bool)> =
            VecDeque::from([(None, root.file_id.clone(), root_path, root_is_live)]);

        let mut lists = VecDeque::new();
        loop {
            // The folders in the queue have their rows, so the lists of some can come in together. They are taken in one after
            // the other.
            if lists.is_empty() {
                let folders: Vec<_> = queue.drain(..queue.len().min(LISTS_AT_ONCE)).collect();
                let reads = look.digests.is_some();
                let mut asked = Vec::with_capacity(folders.len());
                for (api_parent_id, ..) in &folders {
                    asked.push(self.list_with_digest(&root.file_id, api_parent_id.as_deref(), reads));
                }
                let answers = futures_util::future::join_all(asked).await;
                lists.extend(folders.into_iter().zip(answers));
            }
            let Some(((_, db_parent_id, parent_path, folder_is_live), (digest, children))) = lists.pop_front() else {
                break;
            };
            look.note_digest(&db_parent_id, digest);

            for child in children? {
                let Some(child_id) = child["id"].as_str().map(str::to_string) else {
                    whole = false;
                    continue;
                };
                named.insert(child_id.clone());
                let is_folder = item_kind_from_metadata(&child) == ItemKind::Folder;
                // The list names a new file of this device from the start of its upload. Until it landed it stays a new
                // item here, so that it goes home when the share ends (`state_db/new_items_home.rs`); its landing marks it
                // as an item of the share.
                if !is_folder && child["is_uploading"].as_bool() == Some(true) && self.db.is_own_new_upload(&child_id)? {
                    continue;
                }
                let encrypted = key_map.get(&child_id);
                let from_share = encrypted.and_then(|encrypted| {
                    self.key_given_by_the_share(folder_key, root, &child_id, is_folder, encrypted, folder_keys_response)
                });
                let listed = encrypted.is_some() && !is_folder;
                // Without an answer the row stays as it is, with the copy it has here, but for the folder it is in: the next
                // refresh asks again.
                let Ok(child_file_key) =
                    self.key_of_shared_version(&child_id, &child, from_share, listed, &mut asks).await
                else {
                    asks_again = true;
                    if !is_folder {
                        shared_file_follows_its_folder(&self.db, &child_id, root, &db_parent_id, &parent_path)?;
                    }
                    continue;
                };
                let was_at = match &look.only {
                    Some(_) if is_folder => self.db.get_file(&child_id)?.map(|row| row.path),
                    _ => None,
                };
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
                note_days_of_a_shared_item(&self.db, &child, &entry, child_file_key.as_ref())?;

                let mut is_live = folder_is_live && entry.status != FileStatus::Trashing;
                if self.is_out_of_the_trash(&entry) && folder_is_live {
                    let came = self.comes_back(&entry);
                    *back += came;
                    is_live = came > 0;
                }

                // A folder that came or is at another place now is listed as well: each row in it holds its whole path.
                let goes_in = look
                    .only
                    .as_ref()
                    .is_none_or(|only| only.contains(&child_id) || was_at.as_deref() != Some(entry.path.as_str()));
                if entry.item_kind == ItemKind::Folder && goes_in {
                    if let Some(digests) = look.digests.as_mut() {
                        digests.parent_of.insert(child_id.clone(), db_parent_id.clone());
                    }
                    queue.push_back((Some(child_id.clone()), child_id, entry.path, is_live));
                }
            }
        }

        Ok(whole.then_some((named, asks_again)))
    }

    /// What the owner of the shared folder `root` deleted or moved out of it goes here too, also when it is
    /// kept offline: its entry opens nothing any more. Of a file on this PC [`remove_pruned_entries`] looks at the bytes: a
    /// copy the person changed stays, as a file of their own. What has a change that is not sent, or is open, stays where
    /// it is. `named`: the whole list. It left the item out [`LEFT_OUT_FOR`] ago as well: one look alone can be at a list
    /// from before the item was made or moved.
    fn drop_left_out(&self, root: &str, named: &HashSet<String>) -> Result<(), EngineError> {
        let left_out: Vec<FileEntry> =
            self.db.shared_items_settled_in(root)?.into_iter().filter(|row| !named.contains(&row.file_id)).collect();
        let mut since = LEFT_OUT_SINCE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = since.remove(root).unwrap_or_default();
        if left_out.is_empty() {
            return Ok(());
        }
        let first_seen = |row: &FileEntry| before.get(&row.file_id).copied().unwrap_or_else(Instant::now);
        // Until the first walk ended, and while a rename made here waits, an entry may be at another place than its row says.
        let not_walked = crate::state_db::first_walk_owed();
        let renamed = self.renames_waiting();
        // Without the sync folder no entry can go with its row.
        let folder_is_here = sync_folder_is_here();
        let can_go = |row: &FileEntry| {
            !not_walked
                && folder_is_here
                && !renamed.takes_along(&row.file_id)
                && (row.status == FileStatus::Local || holds_nothing_here(&self.db, row))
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
            tracing::info!(items, "shared items their owner deleted or moved out are gone here");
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
    /// the next refresh, and that one for [`VERSION_ASKED_EVERY`]. A version whose name does not open, or its content, is
    /// not taken, as for a file inside a shared folder: the copy here stays.
    async fn ask_shared_file_versions(&self, roots: &[SharedRootMapping]) {
        let mut asks = ContentAsks::new();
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
            let from_share = self.share_key_of_file(root);
            let Ok(key) = self.key_of_shared_version(&file_id, &file, from_share, true, &mut asks).await else {
                continue;
            };
            let opens = key.is_some();
            if let Err(error) = self.db.set_name_unreadable(&file_id, !opens) {
                tracing::warn!(%file_id, %error, "the version of a shared file could not be written");
                continue;
            }
            let served = &file["download_version"];
            let Some(version) = served["version_number"].as_i64().filter(|version| *version > 0) else {
                continue;
            };
            if !opens {
                if let Err(error) = self.db.note_newer_not_opened(&file_id, version) {
                    tracing::warn!(%file_id, %error, "the version of a shared file could not be written");
                }
                continue;
            }
            let object_version_id = served["object_version_id"].as_str();
            let size = file["size_bytes"].as_i64();
            if let Err(error) = self.db.shared_version_told(&file_id, version, object_version_id, size) {
                tracing::warn!(%file_id, %error, "the version of a shared file could not be written");
            }
        }
    }

    /// The shares of this account, as Beebeeb lists them now.
    async fn listed_shares(&self) -> anyhow::Result<Vec<SharedRootMapping>> {
        let body = self.api.list_shared_roots().await?;
        // An answer without the list says nothing of the shares: it is no list without shares.
        if !body["invites"].is_array() {
            anyhow::bail!("the answer has no list of shares");
        }
        let mut roots = shared_roots_from_invite_response(&body);
        // An item shared by two invites is one item in Finder: the newest invite whose key is here speaks for it.
        if cfg!(target_os = "macos") {
            roots.sort_by_key(|root| root.claimed);
            let mut seen = HashSet::new();
            roots.retain(|root| seen.insert(root.file_id.clone()));
        }
        Ok(roots)
    }

    pub async fn refresh_shared_roots(&self) -> anyhow::Result<SharedRootRefreshOutcome> {
        let roots = self.listed_shares().await?;
        let active_shared_root_ids: Vec<String> = roots.iter().map(|root| root.file_id.clone()).collect();
        self.looked_through
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|root, _| active_shared_root_ids.contains(root));
        let now = now_secs();
        // dc-136d: a share accepted since the last refresh (a root this PC has no row for yet) brings a key.
        let mut accepted = false;
        let mut back = 0;
        // Where each share is now: two folders with one name do not become one here. One without a row is where its
        // folder is on disk, whatever the order of the list.
        let folders = share_places::share_folders(&self.db);
        let with_keys: Vec<&str> =
            roots.iter().filter(|root| root.is_folder && !root.claimed).map(|root| root.file_id.as_str()).collect();
        let together_known = self.note_shares_together(&folders)?;
        self.separate_shares(&with_keys, &active_shared_root_ids, &folders)?;
        // What the owner of each shared folder calls it. `None`: that was not answered now, or its keys do not open.
        let mut names: HashMap<String, Option<String>> = HashMap::new();
        let mut places = HashMap::new();
        for root in &roots {
            let row = self.db.get_file(&root.file_id)?;
            let on_disk = row.is_none().then(|| folders.of(&root.file_id)).flatten();
            if let Some(place) = on_disk {
                places.insert(root.file_id.clone(), place.to_lowercase());
            } else if let Some(leaf) = row.and_then(|row| kept_shared_leaf(&row)) {
                places.insert(root.file_id.clone(), crate::shared_container::place_of(&leaf));
            }
        }
        let on_disk = folders.items();
        // Whether each share has its row, and one with a folder here the rows of what is in it, unless its keys do not open.
        let mut every_share = true;
        // Whether each share was read to its end: only then is a file of a share without a row here not in it.
        let mut all_read = true;

        for root in &roots {
            // The folders could not be read: a share that has a name here keeps it, and another one waits for the next
            // refresh.
            let mut keeps_its_name = None;
            if matches!(folders, share_places::ShareFolders::Unread) && root.is_folder && !root.claimed {
                keeps_its_name = self.db.get_file(&root.file_id)?.as_ref().and_then(kept_shared_leaf);
                if keeps_its_name.is_none() {
                    every_share = false;
                    all_read = false;
                    continue;
                }
            }
            // One that stands in the folder of another keeps its name until it has a place of its own: under another one its
            // entries would be left there.
            if keeps_its_name.is_none() && root.is_folder && !root.claimed {
                let leaf = self.db.get_file(&root.file_id)?.as_ref().and_then(kept_shared_leaf);
                let together = self.db.shares_together()?;
                keeps_its_name = leaf.filter(|leaf| {
                    folders.is_anothers(leaf, &root.file_id) || folders.is_of_several(leaf, &together)
                });
            }
            accepted |= self.db.get_file(&root.file_id)?.is_none();
            // A file shared on its own that is also in a shared folder stays in that folder: two places in turn would be a
            // change at every refresh. When that folder's share ends, the file goes to the top below, before the purge.
            if cfg!(target_os = "macos")
                && !root.is_folder
                && let Some(contract) = self.db.get_file_contract_state(&root.file_id)?
                && contract.is_shared()
                && contract.parent_id.is_some()
                && contract
                    .shared_root_id
                    .as_ref()
                    .is_some_and(|share| *share != root.file_id && active_shared_root_ids.contains(share))
                && !self.db.name_unreadable(&root.file_id)?
            {
                continue;
            }
            let mut folder_material = None;
            if root.is_folder && !root.claimed {
                let scope = self.owner_key_scope();
                match self.shared_folder_material(root).await {
                    Ok((folder_key, folder_keys_response)) => {
                        folder_material = Some((folder_key, folder_keys_response));
                    }
                    Err(e) => {
                        all_read = false;
                        tracing::warn!(
                            invite_id = %root.invite_id,
                            error = %e,
                            "shared folder key unwrap failed during refresh"
                        );
                        // Nothing in it can be fetched as long as its keys do not open: the copies here stay. A request
                        // that failed, a stop or an account change says nothing of the keys.
                        self.looked_through
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .remove(&root.file_id);
                        names.insert(root.file_id.clone(), None);
                        let error = land_error_to_anyhow(e);
                        if !is_no_answer_about_keys(&error) && scope.check().is_ok() {
                            self.db.mark_share_unreadable(&root.file_id)?;
                        } else {
                            every_share &= !folders.can_have(&root.file_id);
                        }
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
                names.insert(root.file_id.clone(), Some(crate::shared_container::without_mark(&name, &root.file_id).into()));
                display_name = name;
            }
            // The same for a file whose name does not open: it is marked, and keeps its name, size and times below.
            // A name that does not speak for the content leaves the mark to the version ([`Self::ask_shared_file_versions`]).
            let is_file = !root.is_folder && !root.claimed;
            let name = is_file.then(|| self.name_of_shared_file(root)).flatten();
            let in_doubt = name.as_ref().is_some_and(|name| !name.speaks_for_the_content(true));
            let contract = if in_doubt { self.db.get_file_contract_state(&root.file_id)? } else { None };
            // Until the version was asked for once, a copy under this account's own key is not to be emptied.
            let not_asked = name.as_ref().is_some_and(|name| name.own)
                && self.may_have_a_copy(contract.as_ref())?
                && !self.db.content_was_asked(&root.file_id)?;
            let unreadable = is_file
                && (name.is_none() || (in_doubt && (not_asked || self.db.name_unreadable(&root.file_id)?)));
            // So does the size of a copy here: it goes with the version.
            let keeps_size = contract.is_some_and(|contract| contract.local_hash.is_some());
            if unreadable && let Some(name) = self.db.get_file(&root.file_id)?.as_ref().and_then(kept_shared_leaf) {
                display_name = name;
            }
            if root.is_folder && !root.claimed {
                if folder_material.is_some() {
                    names.insert(root.file_id.clone(), Some(display_name.clone()));
                }
                display_name = keeps_its_name.unwrap_or_else(|| {
                    crate::shared_container::shared_leaf(display_name, &root.file_id, &places, &on_disk)
                });
            }
            let root_path = format!("{}/{display_name}", crate::shared_container::NAME);
            // Finder has one item of a name in a folder. Windows has its own rule (`drive_v2/case_place.rs`).
            let root_path = if cfg!(target_os = "macos") {
                self.db.free_shared_place(root_path, &root.file_id, root.is_folder)?
            } else {
                root_path
            };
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
            // A share without a date keeps the one its row has: a new one at every refresh is a change every time.
            let approved_at = root.approved_at.unwrap_or_else(|| before.as_ref().map_or(now, |row| row.modified_at));
            let (mut size_bytes, modified_at, remote_updated_at) = before.as_ref().filter(|_| unreadable).map_or(
                (root.size_bytes, approved_at, root.approved_at.unwrap_or(0)),
                |row| (row.size_bytes, row.modified_at, row.remote_updated_at),
            );
            if let Some(row) = before.as_ref().filter(|_| keeps_size) {
                size_bytes = row.size_bytes;
            }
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
            // The path that was written: a rename made here that waits holds its own.
            let leaf = root_path.rsplit('/').next().unwrap_or(&root_path);
            places.insert(root.file_id.clone(), crate::shared_container::place_of(leaf));
            if !root.is_folder && !root.claimed {
                record_name_readability(&self.db, &root.file_id, unreadable, false, &root_path)?;
            }
            new_items_follow_a_shared_folder(&self.db, before.as_ref(), &root_path)?;
            // Its folder is here under another name: it follows its row, and that name is not sent.
            if before.is_none()
                && let Some(at) = folders.of(&root.file_id)
                && !same_place(at, &root_path)
            {
                self.db.set_moved_place(&root.file_id, None, at)?;
            }
            row_and_contract.finish()?;

            if let Some((folder_key, folder_keys_response)) = folder_material {
                // A share at rest is one request, not one for each folder in it and a write for each item.
                let here = self.share_as_it_is(root, &root_path, &folder_keys_response);
                let keys = key_tags(&folder_keys_response);
                let (nothing_new, digest, last) = self.nothing_new_in(&root.file_id, here, &keys).await;
                if nothing_new {
                    continue;
                }
                let changed = match &last {
                    Some(last) => self.changed_since(&root.file_id, last, &keys).await,
                    None => None,
                };
                // Only the folders that changed are listed while all else is as the last look left it, and all of them when
                // that whole list is too long ago.
                let whole_at = last
                    .as_ref()
                    .filter(|last| here.is_some() && here == last.here && last.at.elapsed() < LISTED_ANYWAY_EVERY)
                    .map(|last| last.at);
                let (mut look, digests, whole_at) = match (changed, whole_at) {
                    (Some((digests, look)), Some(at)) => {
                        let folders = look.only.as_ref().map_or(0, HashSet::len);
                        tracing::debug!(folders, "a shared folder: only the folders that changed are listed");
                        (look, Some(digests), Some(at))
                    }
                    (Some((digests, _)), None) => (FolderLists::default(), Some(digests), None),
                    // The digests are asked for beside the lists. Not at the first look of a run: more waits for that one.
                    (None, _) => {
                        let reads = last.is_some()
                            && self.db.rows_inside(&root.file_id)?.iter().filter(|row| row.is_dir()).count() < MOST_DIGESTS;
                        let digests = reads.then(ShareDigests::default);
                        (FolderLists { digests, ..Default::default() }, None, None)
                    }
                };
                let children = self
                    .refresh_shared_folder_children_in(
                        root,
                        root_path.clone(),
                        &folder_key,
                        &folder_keys_response,
                        now,
                        &mut back,
                        &mut look,
                    )
                    .await;
                let settled = match children {
                    Ok(Some((named, asks_again))) => {
                        self.drop_left_out(&root.file_id, &named).map(|()| !asks_again)
                    }
                    Ok(None) => Ok(false),
                    Err(error) => Err(error),
                };
                match settled {
                    Ok(settled) => {
                        // Where something waits the next look lists all of it. The digests stay good for that one: they are
                        // from before the lists, so a change between the two is found then.
                        let left = settled.then(|| self.share_as_it_is(root, &root_path, &folder_keys_response)).flatten();
                        let looked = LookedThrough {
                            at: whole_at.unwrap_or_else(Instant::now),
                            here: left,
                            keys,
                            digest: digest.filter(|_| here == left),
                            digests: digests.or(look.digests),
                        };
                        self.looked_through
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .insert(root.file_id.clone(), looked);
                        // Asked again by the next refresh. Each file has its row, so a walk can say whose its entry is.
                        all_read &= settled;
                    }
                    Err(e) => {
                        all_read = false;
                        every_share &= !folders.can_have(&root.file_id);
                        tracing::warn!(
                            invite_id = %root.invite_id,
                            error = %e,
                            "shared folder child refresh failed"
                        );
                    }
                }
            }
        }

        self.settle_shares_together(&folders, &names, together_known)?;
        // From now on a walk can say of every folder in the container whose it is.
        if every_share {
            self.db.note_shares_together_known()?;
            self.db.note_shares_listed()?;
        }

        self.settle_shared_roots(&roots, back).await;
        self.ask_shared_file_versions(&roots).await;

        // dc-136d: the names no key opened are tried again once the accepted share's key is here. Best effort.
        if accepted && let Err(error) = self.db.retry_unreadable_names() {
            tracing::warn!(%error, "could not ask to read the unreadable names again after a share was accepted");
        }

        let removed = {
            let mut only_staged = self.db.edits_of_ended_shares_to_look_at(&active_shared_root_ids)?;
            only_staged.retain(|(file_id, path)| change_is_not_in_the_folder(&self.db, file_id, path));
            let only_staged: Vec<String> = only_staged.into_iter().map(|(file_id, _)| file_id).collect();
            let ended = self.take_home_and_purge(&active_shared_root_ids, &only_staged, now)?;
            if ended.kept_changes > 0 {
                tracing::info!(
                    changes = ended.kept_changes,
                    "changes of items that are no longer shared with this account are kept here"
                );
            }
            // The rows first, then their entries. A folder with a file of the person's in it stays.
            #[cfg(target_os = "windows")]
            if let Some(sync_root) = crate::windows_cf::sync_root().filter(|_| !ended.entries.is_empty()) {
                remove_pruned_placeholders(&self.db, &sync_root, &ended.entries);
            }
            ended.removed
        };
        let mut removed_shared_file_ids = Vec::new();
        let mut removed_cache_paths = Vec::new();
        let sync_folder = share_places::sync_folder();
        for cache in removed {
            removed_shared_file_ids.push(cache.file_id);
            if let Some(path) = cache.cache_path {
                // A place in the sync folder is the entry's own: it went above with its checks, or it stays for what is in it.
                if sync_folder.as_ref().is_some_and(|folder| Path::new(&path).starts_with(folder)) {
                    continue;
                }
                // Only the app's own copies: not a place in a sync folder that is not known now, and not an empty path.
                if !crate::is_disposable_cache_path(self.identity, Path::new(&path)) {
                    continue;
                }
                if let Err(e) = std::fs::remove_file(&path)
                    && e.kind() != std::io::ErrorKind::NotFound {
                        tracing::warn!(reason = ?e.kind(), "failed to remove revoked shared cache file");
                    }
                removed_cache_paths.push(path);
            }
        }

        // One that is being stopped can be of a session that ended.
        if all_read && !self.is_stopping() {
            share_home::note_shares_read();
        }
        Ok(SharedRootRefreshOutcome {
            active_shared_root_ids,
            removed_shared_file_ids,
            removed_cache_paths,
        })
    }
}

/// The chunk of `version` did not come. `others_can`: that says nothing of the others.
fn not_answered(version: &str, others_can: bool) {
    let mut all = NOT_ANSWERED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = all.get(version).map(|unanswered| unanswered.wait);
    let wait = before.map_or(NOT_ANSWERED_FOR, |wait| (wait * 2).min(NOT_ANSWERED_AT_MOST));
    let at = Instant::now();
    all.insert(version.to_string(), Unanswered { at, wait, others_can });
}

/// Whether the chunk of `version` did not come a short while ago.
fn is_left_alone(version: &str) -> bool {
    let mut all = NOT_ANSWERED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // How long it waited last is remembered for longer than the next question about it can run.
    all.retain(|_, unanswered| unanswered.at.elapsed() < unanswered.wait + NOT_ANSWERED_AT_MOST);
    all.get(version).is_some_and(|unanswered| unanswered.at.elapsed() < unanswered.wait)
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

/// Whether the queued edit of the file `file_id` at `path` is not in the sync folder: nothing is there, or a placeholder
/// that holds no bytes or no change. Asked of the system without fetching anything; one that cannot be read may hold it.
#[cfg(target_os = "windows")]
fn change_is_not_in_the_folder(db: &StateDb, file_id: &str, path: &str) -> bool {
    use crate::windows_cf::placeholders::placeholder_local_entry;
    crate::windows_cf::sync_root().is_some_and(|sync_root| {
        sync_root.is_dir()
            && entry_place(db, &sync_root, file_id, path).is_some_and(|place| match std::fs::symlink_metadata(&place) {
                Err(error) => error.kind() == std::io::ErrorKind::NotFound,
                Ok(_) => matches!(placeholder_local_entry(&place), LocalEntry::NothingLocal | LocalEntry::InSync),
            })
    })
}

/// Linux has no placeholders: the row says it. A Mac has no sync folder this app reads: the staged copy is all there is.
#[cfg(not(target_os = "windows"))]
fn change_is_not_in_the_folder(_db: &StateDb, _file_id: &str, _path: &str) -> bool {
    cfg!(target_os = "macos")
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

/// Whether the sync folder is there, so that an entry can go with its row.
#[cfg(target_os = "windows")]
fn sync_folder_is_here() -> bool {
    crate::windows_cf::sync_root().is_some_and(|sync_root| sync_root.is_dir())
}

/// The other systems keep no entries of this app's making.
#[cfg(not(target_os = "windows"))]
fn sync_folder_is_here() -> bool {
    true
}

/// Whether `row`, online only or deleted here, has no bytes at its place in the sync folder: nothing is there, or an
/// entry that holds none, or that is another item's (two items of one name). A folder holds none itself, and a name
/// Windows does not take has no entry.
#[cfg(target_os = "windows")]
fn holds_nothing_here(db: &StateDb, row: &FileEntry) -> bool {
    use crate::unknown_check::{Ownership, entry_identity_at, ownership};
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
        Ok(_) => {
            row.is_dir()
                || placeholder_local_entry_trusting(&place, false) == LocalEntry::NothingLocal
                || ownership(db, &entry_identity_at(&place), &row.file_id, &on_disk) == Ownership::Other
        }
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// The other systems keep no entries of this app's making.
#[cfg(not(target_os = "windows"))]
fn holds_nothing_here(_db: &StateDb, _row: &FileEntry) -> bool {
    true
}
