//! What the account shares and what is shared with it, for a host without a UI toolkit (the native Shared window):
//! the invitations waiting for an answer, the items shared with the account, the items it shares with people and
//! who they are, its links and its file requests; and three changes (accept an invitation, change a person's access,
//! take a person off a share). The view-model moved from the Tauri shell's `share_v2/reads.rs` and `flows.rs`
//! (`share_list`, `share_people`, `share_accept`, `share_set_access`, `share_revoke` with a member); those commands
//! are left as they were.
//!
//! From the SERVER, for the session in memory. A name is decrypted here, with the session's vault key: an incoming
//! file's through core's member key flow (`share_flow::open_member_file_key`), one of the account's own through
//! `owner_keys::display_name`. An approved incoming FOLDER's key is a folder key, which opens the key its name is
//! sealed with: the name is the one the sync side read (`engine_bridge::known_shared_folder_name`, the one thing read
//! from this computer's local state). No crypto step is built here. A name that cannot be opened is fixed words, never
//! a field the server sent.
//!
//! What is handed out ([`SharesOverview`]) carries ids, names, emails, choices and times only. The server's rows also
//! hold link tokens, wrapped keys and sealed keys: none of them leaves this file, in an answer or in an error.
//!
//! Every method BLOCKS on the handle's runtime: call it from a worker thread, never from the UI thread. Every answer
//! is bound to the session that asked ([`SharesOverview::session`]); a change names the session it was decided under
//! and is refused, before anything is sent, when that is no longer the session.
//!
//! Must not: log a name, an email, an id or anything the server sends.

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use beebeeb_core::auth_flow::{HttpRequest, Method};
use beebeeb_core::item_id::{ItemClass, item_class};
use beebeeb_core::kdf::{FileKey, MasterKey};
use beebeeb_core::owned_keys::ItemKind as KeyKind;
use beebeeb_core::share_flow::{self, access, request::FILE_REQUESTS_PATH};
use beebeeb_sync::key_resolution as keys;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::settings_api::AccountCallError;
use super::owned_state::OwnedState;
use super::{CredentialStores, Engine, LocalStateRefused};
use crate::account::SessionGeneration;

use crate::engine_bridge::{KnownFolderName, known_shared_folder_name};
use crate::state_db::{FileStatus, StateDb};
use crate::{auth_transport, owner_keys};

const INCOMING: &str = "/api/v1/shares/invites/incoming";
const SENT: &str = "/api/v1/shares/invites/sent";
const MINE: &str = "/api/v1/shares/mine";
/// Most keys one publish call carries (the server's `MAX_FOLDER_KEYS_PER_CALL`).
const KEYS_PER_CALL: usize = 1_000;
/// Most publish calls one [`Engine::share_these`] makes in all, the halvings after a 400 included.
const MAX_KEY_CALLS: usize = 40;
/// How often a batch is sent again after `409 share_busy`, and how long is waited before each.
const BUSY_TRIES: usize = 3;
const BUSY_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// Most steps the walk from an item up to its shared folder takes.
const WAY_UP_STEPS: usize = 256;
const FOLDER_LINKS: &str = "/api/v1/shares/folder-links";
const SHARED_FOLDERS: &str = "/api/v1/shared-folders";

/// The name of an incoming item whose key is here and does not open its name.
pub const ENCRYPTED_ITEM: &str = "Encrypted item";
/// The name of an incoming folder whose key is not sealed for this account yet, or that the sync side has not read:
/// neutral, never a misleading label.
pub const OPENING_SHARED_FOLDER: &str = "Opening shared folder\u{2026}";
/// The same for an incoming file.
pub const OPENING_SHARED_ITEM: &str = "Opening shared item\u{2026}";
/// The name of one of the account's own shared items whose name cannot be opened.
pub const SHARED_ITEM: &str = "Shared item";

/// Everything Shared shows, and the session it was read for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharesOverview {
    /// A host compares it with [`Engine::session_turn`] and drops an overview whose session is gone.
    pub session: SessionGeneration,
    /// The session's own email (the owner of everything in `by_me`).
    pub owner_email: Option<String>,
    /// Invitations waiting for an answer, and the items shared with the account (accepted and approved).
    pub incoming: Vec<IncomingShare>,
    /// The items the account shares with people, in the server's order, each with its people.
    pub by_me: Vec<SentShare>,
    pub links: Vec<OwnedLink>,
    pub requests: Vec<FileRequestRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingShare {
    pub invite_id: String,
    pub item_id: String,
    pub name: String,
    pub is_folder: bool,
    pub from_email: String,
    pub size_bytes: i64,
    /// `true`: an invitation waiting for this account's answer. `false`: shared with the account.
    pub waiting: bool,
    /// When it was approved (an invitation: when it was sent), as the server wrote it.
    pub shared_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentShare {
    pub item_id: String,
    pub name: String,
    pub is_folder: bool,
    pub members: Vec<ShareMember>,
}

/// One person on a share of the account's. `invite_id` is what a change names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareMember {
    pub invite_id: String,
    pub email: String,
    pub can_edit: bool,
    /// Approved: the person has the item. Otherwise invited, waiting.
    pub accepted: bool,
}

/// A live (not revoked) link of the account's. Its token and keys stay in the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedLink {
    /// The first live link's id: what the row is named by (never the item's id, which a share with people also has).
    pub share_id: String,
    /// Every live link of the item (what taking the row off revokes), `share_id` first.
    pub share_ids: Vec<String>,
    pub item_id: String,
    pub name: String,
    pub expires_at: Option<String>,
    pub has_password: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRequestRow {
    pub id: String,
    pub title: String,
    pub files_received: u64,
    pub max_files: Option<u64>,
    pub expires_at: Option<String>,
    pub closed: bool,
    /// The folder the request's uploads land in, when it has one.
    pub target_folder_id: Option<String>,
}

/// A change to a share, on the server, for the session's account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareChange {
    /// Accept an invitation (claim it; the owner approves and seals the key).
    Accept { invite_id: String },
    /// What a person may do with a share of the account's.
    SetAccess { invite_id: String, can_edit: bool },
    /// Take one person off a share of the account's.
    RemoveMember { invite_id: String },
    /// Decline an invitation (`POST /shares/invites/{id}/decline`): it leaves the inbox and the sender sees it declined.
    Decline { invite_id: String },
    /// End a share with people: cancel each of its invites (one already gone counts as done).
    CancelInvites { invite_ids: Vec<String> },
    /// Take links of the account's off: revoke each (one already revoked counts as done).
    RevokeLinks { share_ids: Vec<String> },
    /// Close a file request of the account's: no new uploads, what arrived stays.
    CloseRequest { request_id: String },
    /// Take a CLOSED file request off the account's list (`POST /file-requests/{id}/hide`): the row stays on the
    /// server with its key, so what arrived can still be opened. Never the DELETE route, which destroys the key.
    HideRequest { request_id: String },
    /// Change when an OPEN file request of the account's stops taking uploads (`PATCH /file-requests/{id}`);
    /// `None` is never. A closed request is `Refused` (409).
    RequestExpiry { request_id: String, expires_in_secs: Option<u64> },
    /// Leave a share that was approved for the account (`POST /shares/invites/{id}/leave`); already left is done.
    Leave { invite_id: String },
}

/// Why a change was not made. Fixed words only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareChangeError {
    /// No session in memory, or not the session the change was decided under. Nothing was sent.
    NotSignedIn,
    Offline,
    /// Beebeeb no longer accepts this session (401).
    SessionEnded,
    /// Not an id, or Beebeeb knows no such invitation or person.
    NotFound,
    /// Beebeeb refused or failed.
    Refused,
    /// A declined invitation had been accepted already (409).
    AlreadyAccepted,
    /// A file request that is still open cannot be taken off the list (409): close it first.
    RequestOpen,
}

impl ShareChangeError {
    pub fn words(self) -> &'static str {
        match self {
            Self::NotSignedIn => "not signed in",
            Self::Offline => "offline",
            Self::SessionEnded => "the session ended",
            Self::NotFound => "not found",
            Self::Refused => "refused",
            Self::AlreadyAccepted => "already accepted",
            Self::RequestOpen => "request open",
        }
    }
}

impl std::fmt::Display for ShareChangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.words())
    }
}

/// What a person or a link may do with a shared folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    View,
    Edit,
}

/// Why one of the person's new items in a shared folder cannot be shared now. Fixed words only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhyNot {
    /// Still uploading. You can share it when that is done.
    Uploading,
    /// Added by somebody else (the words [`owner_keys::ADDED_BY_SOMEONE_ELSE`]). Only they can share it.
    AddedBySomebodyElse(String),
    /// Sent to the account through a file request. It can't be shared here.
    FileRequest,
    /// Beebeeb can't read this file's name, so it can't be shared here.
    NameUnreadable,
}

/// One person a shared folder is shared with. `name_or_email`: the address as the server wrote it. `waiting`: invited,
/// and not in yet; it says nothing about what is shared, so no comparison looks at it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub name_or_email: String,
    pub may: Access,
    pub waiting: bool,
}

/// One of the person's new items in a shared folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnlyYoursItem {
    pub id: String,
    pub name: String,
    /// The item's path inside the shared folder, `""` when it is the folder itself.
    pub rel_path: String,
    pub is_folder: bool,
    /// `Ok(())`: it can be shared now. `Err(why)`: it is listed and shown why not.
    pub can_share: Result<(), WhyNot>,
    /// The person answered "Not now" to it, or left it out: only the window People lists it.
    pub not_now: bool,
    /// It was moved in, not made there.
    pub moved: bool,
    pub size_bytes: i64,
    /// When it came in, in seconds. `None`: not known.
    pub added_at: Option<i64>,
}

/// A shared folder with items of the person's own in it that its members cannot open yet: one question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnlyYours {
    pub root_id: String,
    pub folder_name: String,
    pub people: Vec<Person>,
    /// A live link of the folder allows anyone with the link.
    pub by_link: bool,
    pub items: Vec<OnlyYoursItem>,
}

/// What sharing did. `shared`: the item ids whose key is stored for the folder's members now. `not_shared`: the ones
/// still owed (left for a later call). `unknown`: sent, and neither an answer nor a later read said whether they are
/// stored. `incomplete`: a call failed or the session ended partway, so `shared` is only what is sure and the others
/// wait. `dropped`: the connection broke, or Beebeeb did not answer, during this call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shared {
    pub shared: Vec<String>,
    pub not_shared: Vec<String>,
    pub unknown: Vec<String>,
    pub incomplete: bool,
    pub dropped: bool,
}

/// Why sharing did nothing. Fixed words only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareRefused {
    /// No session in memory, or not the session the question was read for. Nothing was sent.
    NotSignedIn,
    Offline,
    /// Beebeeb no longer accepts this session (401).
    SessionEnded,
    /// The people, what they may do, the link, the folder or one of the files changed since the question was shown.
    /// Nothing was sent.
    Changed,
    /// Beebeeb refused or failed; the keys still owed.
    Refused,
}

impl ShareRefused {
    pub fn words(self) -> &'static str {
        match self {
            Self::NotSignedIn => "not signed in",
            Self::Offline => "offline",
            Self::SessionEnded => "the session ended",
            Self::Changed => "changed",
            Self::Refused => "refused",
        }
    }
}

impl std::fmt::Display for ShareRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.words())
    }
}

/// The token, the vault key, the email and the generation of the session in memory, copied out under one lock.
type SessionParts = (
    Zeroizing<String>,
    Zeroizing<[u8; 32]>,
    Option<String>,
    SessionGeneration,
);

impl<C: CredentialStores> Engine<C> {
    fn share_session(&self) -> Option<SessionParts> {
        self.person_session(|current, generation| {
            (
                Zeroizing::new(current.token.clone()),
                Zeroizing::new(current.master_key),
                current.email.clone(),
                generation,
            )
        })
        .ok()
    }

    /// Everything Shared shows (see [`SharesOverview`]): four reads, every name decrypted here. No session in memory,
    /// or a session that changed while the call ran: [`AccountCallError::NotSignedIn`], and the answer is dropped.
    pub fn shares_overview(&self) -> Result<SharesOverview, AccountCallError> {
        let (token, key, owner_email, session) = self.share_session().ok_or(AccountCallError::NotSignedIn)?;
        let client = auth_transport::client_for(&self.config.api_base).map_err(|_| AccountCallError::Offline)?;
        let base = self.config.api_base.trim_end_matches('/');
        let read = self.runtime.block_on(async {
            let mut bodies = Vec::with_capacity(4);
            for path in [INCOMING, SENT, MINE, FILE_REQUESTS_PATH] {
                bodies.push(fetch(base, &client, &token, path).await?);
            }
            Ok::<_, AccountCallError>(bodies)
        });
        drop(token);
        let bodies = read?;
        if !self.acct.session_unchanged_since(session) {
            return Err(AccountCallError::NotSignedIn);
        }
        let master = MasterKey::from_bytes(*key);
        let by_me = sent_shares(&bodies[1], &key);
        let mut incoming: Vec<_> = list(&bodies[0], "invites")
            .filter_map(|i| incoming_share(i, &master))
            .collect();
        self.name_shared_folders(&mut incoming);
        let overview = SharesOverview {
            session,
            owner_email,
            incoming,
            links: owned_links(&bodies[2], &by_me, &key),
            by_me,
            requests: list(&bodies[3], "file_requests").filter_map(request_row).collect(),
        };
        // The hand-over, as the Trash listing's: only while the session in memory is the very one the token and the
        // key were copied from, asked with no session change half done.
        if !self.session_is_still(session, &key) {
            return Err(AccountCallError::NotSignedIn);
        }
        Ok(overview)
    }

    /// The names of the folders among `incoming` that are shared with the account, as the sync side read them. One it
    /// has not read yet, or every one while there is no local state to read, keeps its words.
    fn name_shared_folders(&self, incoming: &mut [IncomingShare]) {
        let mut folders = incoming.iter_mut().filter(|item| item.is_folder && !item.waiting).peekable();
        if folders.peek().is_none() {
            return;
        }
        let Ok(state) = self.local_state() else {
            return;
        };
        let _ = state.with(|db| {
            for folder in folders {
                match known_shared_folder_name(db, &folder.item_id) {
                    KnownFolderName::Named(name) => folder.name = name,
                    KnownFolderName::Unreadable => folder.name = ENCRYPTED_ITEM.to_string(),
                    KnownFolderName::NotRead => {}
                }
            }
        });
    }

    /// WRITES on the server: one change, for the account of `session`. Refused before anything is sent when
    /// `session` is not the session in memory any more, or an id is not a canonical id.
    pub fn share_change(&self, session: SessionGeneration, change: &ShareChange) -> Result<(), ShareChangeError> {
        let (token, key, _, now) = self.share_session().ok_or(ShareChangeError::NotSignedIn)?;
        let (reqs, gone_is_done) = change_requests(change)?;
        // Asked last before sending, with no session change half done: a change for a session that ended, or that a
        // lock or a sign-out is ending, is never sent.
        if now != session || !self.session_is_still(session, &key) {
            return Err(ShareChangeError::NotSignedIn);
        }
        let client = auth_transport::client_for(&self.config.api_base).map_err(|_| ShareChangeError::Offline)?;
        let base = self.config.api_base.trim_end_matches('/');
        for req in reqs {
            let resp = self
                .runtime
                .block_on(auth_transport::send_to(base, &client, Some(&token), req))
                .map_err(|_| ShareChangeError::Offline)?;
            match resp.status {
                200..=299 => {}
                // Taking off a person or a link that is already off: done.
                404 if gone_is_done => {}
                404 => return Err(ShareChangeError::NotFound),
                409 => {
                    return Err(match change {
                        ShareChange::Decline { .. } => ShareChangeError::AlreadyAccepted,
                        ShareChange::HideRequest { .. } => ShareChangeError::RequestOpen,
                        _ => ShareChangeError::Refused,
                    });
                }
                401 => return Err(ShareChangeError::SessionEnded),
                // A 403 (Beebeeb refusing this account the change: a frozen account, sharing paused) is `Refused`
                // below, never a session that ended, which only a 401 is.
                _ => return Err(ShareChangeError::Refused),
            }
        }
        Ok(())
    }

    /// The shared folders with new items of the person's own in them whose key its members are still owed: one
    /// question per folder. Reads the server's sent list and the account's links, and the local state for the noted
    /// items. No session, or a session that changed while the call ran: [`AccountCallError::NotSignedIn`].
    pub fn files_only_yours(&self, session: SessionGeneration) -> Result<Vec<OnlyYours>, AccountCallError> {
        let (token, key, _, now) = self.share_session().ok_or(AccountCallError::NotSignedIn)?;
        if now != session || !self.session_is_still(session, &key) {
            return Err(AccountCallError::NotSignedIn);
        }
        let state = self.local_state().map_err(account_refusal)?;
        let mut roots: Vec<String> = state
            .with(|db| db.roots_owed_share_keys())
            .map_err(|_| AccountCallError::Unreadable)?
            .map_err(|_| AccountCallError::Unreadable)?;
        roots.sort();
        roots.dedup();
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        let client = auth_transport::client_for(&self.config.api_base).map_err(|_| AccountCallError::Offline)?;
        let base = self.config.api_base.trim_end_matches('/');
        let (sent, mine, links) = self.runtime.block_on(async {
            Ok::<_, AccountCallError>((
                fetch(base, &client, &token, SENT).await?,
                fetch(base, &client, &token, MINE).await?,
                fetch_folder_links(base, &client, &token).await?,
            ))
        })?;
        // Keys of a shared folder cannot be stored for this account yet: there is nothing to ask.
        let Some(links) = links else {
            return Ok(Vec::new());
        };
        if !self.acct.session_unchanged_since(session) || !self.session_is_still(session, &key) {
            return Err(AccountCallError::NotSignedIn);
        }
        let master = MasterKey::from_bytes(*key);
        let mut folders = state
            .with(|db| {
                let mut out = Vec::new();
                for root in &roots {
                    if let Some(folder) = only_yours_for(db, &sent, &mine, &links, &master, root)?
                        && !folder.items.is_empty()
                    {
                        out.push(folder);
                    }
                }
                Ok::<_, rusqlite::Error>(out)
            })
            .map_err(|_| AccountCallError::Unreadable)?
            .map_err(|_| AccountCallError::Unreadable)?;
        // What the members can open already (shared on the web, or by another computer) is not asked about, and forgotten
        // here. A read that fails keeps the items.
        for folder in &mut folders {
            let ids: Vec<String> = folder.items.iter().map(|item| item.id.clone()).collect();
            let wanted: HashSet<String> = ids.iter().cloned().collect();
            let read = self.runtime.block_on(async {
                let custody = fetch(base, &client, &token, &format!("{SHARED_FOLDERS}/{}", folder.root_id)).await?;
                let wraps = stored_wraps(base, &client, &token, &folder.root_id, &wanted).await?;
                Ok::<_, AccountCallError>((custody, wraps))
            });
            if !self.session_is_still(session, &key) {
                return Err(AccountCallError::NotSignedIn);
            }
            let (custody, wraps) = match read {
                Ok(read) => read,
                // Nothing is said about files whose state could not be asked: the next read does it.
                Err(
                    error @ (AccountCallError::Offline | AccountCallError::Unavailable | AccountCallError::SessionEnded),
                ) => return Err(error),
                Err(_) => continue,
            };
            let Some(folder_key) = custody_key(&custody, &master, &folder.root_id) else {
                continue;
            };
            let there = self.forget_stored(&folder.root_id, &folder_key, &master, &wraps, &ids);
            folder.items.retain(|item| !there.contains(&item.id));
        }
        folders.retain(|folder| !folder.items.is_empty());
        if !self.session_is_still(session, &key) {
            return Err(AccountCallError::NotSignedIn);
        }
        Ok(folders)
    }

    /// Those of `ids` whose stored wrap in `wraps` opens to the item's own key: the members of `root` can open them. They
    /// are owed no more, and written down so.
    fn forget_stored(
        &self,
        root: &str,
        folder_key: &FileKey,
        master: &MasterKey,
        wraps: &HashMap<String, Vec<u8>>,
        ids: &[String],
    ) -> HashSet<String> {
        let Ok(state) = self.local_state_for_changes() else {
            return HashSet::new();
        };
        let read = state.with(|db| -> rusqlite::Result<HashSet<String>> {
            let made_here: HashMap<String, bool> = db
                .owed_share_keys_to_ask(root)?
                .into_iter()
                .map(|owed| (owed.item, owed.made_here))
                .collect();
            let mut there = HashSet::new();
            for id in ids {
                let (Some(wrap), Some(entry)) = (wraps.get(id), db.get_file(id)?) else {
                    continue;
                };
                let kind = if entry.is_dir() { KeyKind::Folder } else { KeyKind::File };
                let made = made_here.get(id).copied().unwrap_or(false);
                if owner_keys::publish::provable_key(db, master, id, kind, made)
                    .ok()
                    .flatten()
                    .is_some_and(|item_key| {
                        keys::child_wrap_matches(folder_key, root, id, kind.as_u8(), wrap, &item_key)
                    })
                {
                    there.insert(id.clone());
                }
            }
            // They are stored, also when the note cannot be taken off now: the next read tries again.
            if db.forget_owed_share_keys(root, there.iter().map(String::as_str)).is_err() {
                tracing::warn!("member keys: the noted items could not be forgotten");
            }
            Ok(there)
        });
        match read {
            Ok(Ok(there)) => there,
            _ => HashSet::new(),
        }
    }

    /// WRITES on the server: stores the keys of exactly the items `shown` lists for the folder `shown.root_id`, in
    /// batches. Refused before anything is sent when the people, what they may do, the link or the files are no longer
    /// those of `shown` ([`ShareRefused::Changed`]), and when `session` is no longer the session in memory.
    pub fn share_these(
        &self,
        session: SessionGeneration,
        root_id: &str,
        item_ids: &[String],
        shown: &OnlyYours,
    ) -> Result<Shared, ShareRefused> {
        let (token, key, _, now) = self.share_session().ok_or(ShareRefused::NotSignedIn)?;
        if now != session || !self.session_is_still(session, &key) || root_id != shown.root_id {
            return Err(ShareRefused::NotSignedIn);
        }
        let master = MasterKey::from_bytes(*key);
        let client = auth_transport::client_for(&self.config.api_base).map_err(|_| ShareRefused::Offline)?;
        let base = self.config.api_base.trim_end_matches('/');
        // The question is asked of the server again: the people, what they may do, the link and the folder's name.
        let fresh = self.runtime.block_on(async {
            Ok::<_, AccountCallError>((
                fetch(base, &client, &token, SENT).await?,
                fetch(base, &client, &token, MINE).await?,
                fetch_folder_links(base, &client, &token).await?,
                fetch(base, &client, &token, &format!("{SHARED_FOLDERS}/{root_id}")).await?,
            ))
        });
        let (sent, mine, links, custody) = fresh.map_err(read_refusal)?;
        let links = links.ok_or(ShareRefused::Refused)?;
        if !self.acct.session_unchanged_since(session) || !self.session_is_still(session, &key) {
            return Err(ShareRefused::NotSignedIn);
        }
        // Every id is one the question listed as sharable, and its key is provable here now.
        let mut wanted = Vec::new();
        for id in item_ids {
            let Some(item) = shown.items.iter().find(|item| &item.id == id) else {
                return Err(ShareRefused::Changed);
            };
            if item.can_share.is_err() || wanted.iter().any(|(known, _)| known == id) {
                return Err(ShareRefused::Changed);
            }
            wanted.push((id.clone(), item.is_folder));
        }
        // A folder left out of the question takes everything in it along.
        for folder in &shown.items {
            if !folder.is_folder || folder.can_share.is_err() || item_ids.iter().any(|id| id == &folder.id) {
                continue;
            }
            let below = format!("{}/", folder.rel_path);
            if wanted.iter().any(|(id, _)| {
                shown
                    .items
                    .iter()
                    .any(|item| &item.id == id && item.rel_path.starts_with(&below))
            }) {
                return Err(ShareRefused::Changed);
            }
        }
        let state = self.local_state_for_changes().map_err(share_refusal)?;
        let prepared = state
            .with(|db| -> Result<SealedKeys, ShareRefused> {
                // The question is asked again of the local state and the server's lists: the people, what they may
                // do, the link, the folder's name and every item's place and kind.
                let Some(fresh) = only_yours_for(db, &sent, &mine, &links, &master, root_id)
                    .map_err(|_| ShareRefused::Refused)?
                else {
                    return Err(ShareRefused::Changed);
                };
                // The same guard on what is here now: a folder that can be shared by now and was not chosen.
                for folder in &fresh.items {
                    if !folder.is_folder || folder.can_share.is_err() || wanted.iter().any(|(id, _)| id == &folder.id) {
                        continue;
                    }
                    let below = format!("{}/", folder.rel_path);
                    if fresh
                        .items
                        .iter()
                        .any(|item| item.rel_path.starts_with(&below) && wanted.iter().any(|(id, _)| id == &item.id))
                    {
                        return Err(ShareRefused::Changed);
                    }
                }
                let same_people = fresh.people.len() == shown.people.len()
                    && shown.people.iter().all(|shown_person| {
                        fresh
                            .people
                            .iter()
                            .any(|p| p.name_or_email == shown_person.name_or_email && p.may == shown_person.may)
                    });
                if !same_people || fresh.by_link != shown.by_link || fresh.folder_name != shown.folder_name {
                    return Err(ShareRefused::Changed);
                }
                for (id, _) in &wanted {
                    let Some(shown_item) = shown.items.iter().find(|item| &item.id == id) else {
                        return Err(ShareRefused::Changed);
                    };
                    let Some(fresh_item) = fresh.items.iter().find(|item| &item.id == id) else {
                        return Err(ShareRefused::Changed);
                    };
                    if fresh_item.name != shown_item.name
                        || fresh_item.rel_path != shown_item.rel_path
                        || fresh_item.is_folder != shown_item.is_folder
                        || fresh_item.can_share.is_err()
                    {
                        return Err(ShareRefused::Changed);
                    }
                }
                let folder_key = custody_key(&custody, &master, root_id).ok_or(ShareRefused::Refused)?;
                // What is owed right now, by item id: an item no longer owed is not sent.
                let owed = db.owed_share_keys_to_ask(root_id).map_err(|_| ShareRefused::Refused)?;
                let mut sealed = Vec::new();
                let mut pending = Vec::new();
                for (id, is_folder) in &wanted {
                    let Some(entry) = db.get_file(id).map_err(|_| ShareRefused::Refused)? else {
                        return Err(ShareRefused::Changed);
                    };
                    if entry.status == FileStatus::Trashing || (*is_folder) != entry.is_dir() {
                        return Err(ShareRefused::Changed);
                    }
                    let kind = if entry.is_dir() { KeyKind::Folder } else { KeyKind::File };
                    let made_here = owed.iter().find(|o| &o.item == id).is_some_and(|o| o.made_here);
                    let Some(item_key) = owner_keys::publish::provable_key(db, &master, id, kind, made_here)
                        .ok()
                        .flatten()
                    else {
                        return Err(ShareRefused::Changed);
                    };
                    let wrapped = keys::wrap_child_key(&folder_key, root_id, id, kind.as_u8(), &item_key)
                        .map_err(|_| ShareRefused::Changed)?;
                    sealed.push((id.clone(), base64::engine::general_purpose::STANDARD.encode(wrapped)));
                    pending.push(id.clone());
                }
                Ok((sealed, pending, folder_key))
            })
            .map_err(share_refusal)?;
        let (sealed, mut pending, folder_key) = prepared?;
        let mut shared: Vec<String> = Vec::new();
        let mut unknown: Vec<String> = Vec::new();
        let mut incomplete = false;
        let mut dropped = false;
        let mut busy = 0usize;
        // Batches on a stack, the first to send on top: a 400 with several items gives two halves to try again.
        let mut stack: Vec<Vec<(String, String)>> = sealed
            .chunks(KEYS_PER_CALL)
            .map(|chunk| chunk.to_vec())
            .collect();
        stack.reverse();
        let mut calls = 0usize;
        while let Some(batch) = stack.pop() {
            // At most this many calls in all; what is left stays in `pending` and is marked incomplete.
            if calls >= MAX_KEY_CALLS || !self.session_is_still(session, &key) {
                incomplete = true;
                break;
            }
            calls += 1;
            let body = json!({
                "keys": batch.iter().map(|(id, wrap)| json!({ "file_id": id, "encrypted_file_key": wrap })).collect::<Vec<_>>(),
                "format": "l7",
            });
            let path = format!("{SHARED_FOLDERS}/{root_id}/keys");
            let answer = self.runtime.block_on(auth_transport::send_to(
                base,
                &client,
                Some(&token),
                HttpRequest::session_post(path, body),
            ));
            match answer {
                // The keys it wrote and the ones it had already (skipped) are stored alike.
                Ok(resp) if (200..=299).contains(&resp.status) => {
                    busy = 0;
                    let stored: HashSet<&str> = batch.iter().map(|(id, _)| id.as_str()).collect();
                    pending.retain(|id| !stored.contains(id.as_str()));
                    shared.extend(batch.iter().map(|(id, _)| id.clone()));
                    // Only the note here: one that stays is read off the server's list at the next question.
                    let forgotten = self.local_state_for_changes().ok().and_then(|state| {
                        state
                            .with(|db| db.forget_owed_share_keys(root_id, stored.iter().copied()))
                            .ok()
                            .and_then(Result::ok)
                    });
                    if forgotten.is_none() {
                        tracing::warn!("member keys: the noted items could not be forgotten");
                    }
                }
                // Another change of the sharing runs: the same batch again, a few times.
                Ok(resp)
                    if resp.status == 409
                        && busy < BUSY_TRIES
                        && resp.body.get("error").and_then(Value::as_str) == Some("share_busy") =>
                {
                    busy += 1;
                    std::thread::sleep(BUSY_WAIT);
                    stack.push(batch);
                }
                Ok(resp) if resp.status == 400 && batch.len() > 1 => {
                    // One item the server does not have at this place: try each half on its own.
                    let mut batch = batch;
                    let second = batch.split_off(batch.len() / 2);
                    stack.push(second);
                    stack.push(batch);
                }
                Ok(resp) if resp.status == 400 => {
                    // A single item the server refuses: it stays owed (`pending`), the others go on.
                }
                // Refused: nothing of this batch is stored.
                Ok(resp) if resp.status < 500 || resp.status == 501 => {
                    if shared.is_empty() {
                        return Err(if resp.status == 401 {
                            ShareRefused::SessionEnded
                        } else {
                            ShareRefused::Refused
                        });
                    }
                    incomplete = true;
                    break;
                }
                // No answer, or a server error: the keys may be stored. The list below says it.
                _ => {
                    let sent: HashSet<&str> = batch.iter().map(|(id, _)| id.as_str()).collect();
                    pending.retain(|id| !sent.contains(id.as_str()));
                    unknown.extend(batch.iter().map(|(id, _)| id.clone()));
                    incomplete = true;
                    dropped = true;
                    break;
                }
            }
        }
        if !unknown.is_empty() && self.session_is_still(session, &key) {
            let wanted: HashSet<String> = unknown.iter().cloned().collect();
            let read = self
                .runtime
                .block_on(stored_wraps(base, &client, &token, root_id, &wanted));
            if let Ok(wraps) = read
                && self.session_is_still(session, &key)
            {
                let there = self.forget_stored(root_id, &folder_key, &master, &wraps, &unknown);
                for id in unknown.drain(..) {
                    if there.contains(&id) {
                        shared.push(id);
                    } else {
                        pending.push(id);
                    }
                }
            }
        }
        if pending.is_empty() && unknown.is_empty() {
            incomplete = false;
            // What was shown and left out is answered too: not asked about again. What still uploads was no choice.
            let left_out: Vec<&str> = shown
                .items
                .iter()
                .filter(|item| item.can_share != Err(WhyNot::Uploading) && !item_ids.contains(&item.id))
                .map(|item| item.id.as_str())
                .collect();
            if !left_out.is_empty()
                && self.session_is_still(session, &key)
                && self.waive(root_id, left_out.into_iter()).is_err()
            {
                tracing::warn!("member keys: the noted items could not be read");
            }
        }
        Ok(Shared {
            shared,
            not_shared: pending,
            unknown,
            incomplete,
            dropped,
        })
    }

    /// Writes down that these items of `root` are not asked about again.
    fn waive<'a>(&self, root: &str, items: impl Iterator<Item = &'a str>) -> Result<(), ShareRefused> {
        let state = self.local_state_for_changes().map_err(share_refusal)?;
        let at = chrono::Utc::now().timestamp();
        state
            .with(|db| db.waive_owed_share_keys(root, items, at))
            .map_err(share_refusal)?
            .map_err(|_| ShareRefused::Refused)?;
        Ok(())
    }

    /// The person answered "Not now" to these items of `root_id`, the ones the question showed: they are not asked about
    /// again; every other item still is. A write in the local state: nothing is sent.
    pub fn not_now(&self, session: SessionGeneration, root_id: &str, item_ids: &[String]) -> Result<(), ShareRefused> {
        let (_, key, _, now) = self.share_session().ok_or(ShareRefused::NotSignedIn)?;
        if now != session || !self.session_is_still(session, &key) {
            return Err(ShareRefused::NotSignedIn);
        }
        self.waive(root_id, item_ids.iter().map(String::as_str))
    }
}

impl<C: CredentialStores> Engine<C> {
    /// A later invitation or link of the folder `root`, which is shared already: only the folder's own key and those it
    /// holds already stay in the `folder_keys` of `req`, read off the server at this moment. What is left out is noted
    /// (`revision`: the account's, when the share began), so that the question asks about it: a file added elsewhere, or
    /// one this computer has no note of, is never handed out along the way. A list that cannot be read stops the
    /// request. A folder without a custody record (no `format`) has no question; there only the noted ones stay out.
    pub(crate) fn keep_what_is_stored(
        &self,
        session: SessionGeneration,
        state: &OwnedState<'_>,
        revision: u64,
        root: &str,
        req: &mut HttpRequest,
    ) -> Result<(), ShareRefused> {
        let ids = folder_key_ids(req);
        if ids.is_empty() {
            return Ok(());
        }
        let owed = state
            .with(|db| db.owed_share_key_ids(root))
            .map_err(share_refusal)?
            .map_err(|_| ShareRefused::Refused)?;
        let l7 = req.body.as_ref().is_some_and(|body| text(body, "format") == Some("l7"));
        if !l7 {
            leave_out(req, |id| owed.contains(id));
            return Ok(());
        }
        let (token, key, _, now) = self.share_session().ok_or(ShareRefused::NotSignedIn)?;
        if now != session || !self.session_is_still(session, &key) {
            return Err(ShareRefused::NotSignedIn);
        }
        let client = auth_transport::client_for(&self.config.api_base).map_err(|_| ShareRefused::Offline)?;
        let base = self.config.api_base.trim_end_matches('/');
        let stored = self
            .runtime
            .block_on(stored_wraps(base, &client, &token, root, &ids))
            .map_err(read_refusal)?;
        let new: Vec<&str> = ids
            .iter()
            .map(String::as_str)
            .filter(|id| *id != root && !stored.contains_key(*id))
            .collect();
        state
            .with(|db| {
                let mut noted = Vec::new();
                for id in new.iter().copied().filter(|id| !owed.contains(*id)) {
                    // Another person's item is theirs to share, and one from a file request cannot be shared here.
                    if matches!(item_class(id), Ok(ItemClass::Owner))
                        && !db.get_owned_key_record(id)?.is_some_and(|record| record.request_row)
                    {
                        noted.push(id);
                    }
                }
                db.owe_left_out_share_keys(root, noted, revision)
            })
            .map_err(share_refusal)?
            .map_err(|_| ShareRefused::Refused)?;
        let new: HashSet<&str> = new.into_iter().collect();
        leave_out(req, |id| new.contains(id));
        Ok(())
    }
}

/// The items' wrapped keys, ready to send: (item id, wrapped key), the item ids still owed, and the folder's key.
type SealedKeys = (Vec<(String, String)>, Vec<String>, FileKey);

/// The people a folder is shared with, as the sent list names them, in a fixed order (email, then access).
fn folder_people(sent: &Value, root: &str, master_key: &[u8; 32]) -> (Vec<Person>, String) {
    let mut people: Vec<Person> = Vec::new();
    let mut name: Option<String> = None;
    for invite in list(sent, "invites") {
        if text(invite, "file_id") != Some(root) || !flag(invite, "is_folder_share") {
            continue;
        }
        if !matches!(text(invite, "status"), Some("invited" | "claimed" | "approved")) {
            continue;
        }
        let Some(email) = text(invite, "recipient_email") else {
            continue;
        };
        let person = Person {
            name_or_email: email.to_string(),
            may: if text(invite, "permission").unwrap_or("read") == "read" {
                Access::View
            } else {
                Access::Edit
            },
            waiting: text(invite, "status") != Some("approved"),
        };
        match people
            .iter_mut()
            .find(|p| p.name_or_email == person.name_or_email && p.may == person.may)
        {
            Some(known) => known.waiting &= person.waiting,
            None => people.push(person),
        }
        if name.is_none() {
            name = text(invite, "file_name_encrypted")
                .and_then(|n| owner_keys::display_name(&json!({ "name_encrypted": n }), root, master_key))
                .filter(|n| owner_keys::safe_display_name(n));
        }
    }
    people.sort_by(|a, b| {
        a.name_or_email
            .cmp(&b.name_or_email)
            .then_with(|| (a.may == Access::Edit).cmp(&(b.may == Access::Edit)))
    });
    (people, name.unwrap_or_else(|| SHARED_ITEM.to_string()))
}

/// Whether a live link of `root` allows anyone with the link: by the account's link list or the folder's links.
fn folder_has_link(mine: &Value, links: &Value, root: &str) -> bool {
    let live = |row: &Value| text(row, "file_id").or_else(|| text(row, "folder_id")) == Some(root)
        && !flag(row, "revoked");
    list(mine, "shares").any(live) || list(links, "links").any(|l| {
        text(l, "file_id").or_else(|| text(l, "folder_id")) == Some(root)
            && text(l, "revoked_at").is_none()
    })
}

/// The items whose keys `req` hands out, by its `folder_keys`.
pub(crate) fn folder_key_ids(req: &HttpRequest) -> HashSet<String> {
    req.body
        .iter()
        .flat_map(|body| list(body, "folder_keys"))
        .filter_map(|key| text(key, "file_id").map(str::to_string))
        .collect()
}

/// Leaves the keys of the items `out` names out of the `folder_keys` of `req`: a later invitation or new link must not
/// hand them to anybody. `rewrap` is never touched.
fn leave_out(req: &mut HttpRequest, out: impl Fn(&str) -> bool) {
    if let Some(keys) = req
        .body
        .as_mut()
        .and_then(|b| b.get_mut("folder_keys"))
        .and_then(Value::as_array_mut)
    {
        keys.retain(|k| !k["file_id"].as_str().is_some_and(&out))
    }
}

/// Whether a folder is shared with somebody already: a person in its sent list or a live link of it.
pub(crate) fn shared_with_somebody(sent: &Value, links: &Value, root: &str, key: &[u8; 32]) -> bool {
    !folder_people(sent, root, key).0.is_empty() || folder_has_link(&Value::Null, links, root)
}

/// Where an item stands with the shared folder `root`: inside it, waiting on a folder that is still moving there, or
/// elsewhere (outside it, gone, or in the Trash).
enum WayUp {
    Inside,
    Waits,
    Elsewhere,
}

/// Walks from `parent` up to `root` by the rows' parents, at most [`WAY_UP_STEPS`] steps. A folder on the way waits
/// when it still uploads or has a change in the queue; the root's own changes do not count.
fn way_up(db: &StateDb, parent: Option<String>, root: &str) -> rusqlite::Result<WayUp> {
    let mut id = parent;
    let mut waited = false;
    for _ in 0..WAY_UP_STEPS {
        let Some(current) = id else {
            return Ok(WayUp::Elsewhere);
        };
        if current == root {
            return Ok(if waited { WayUp::Waits } else { WayUp::Inside });
        }
        let Some(row) = db.get_file(&current)? else {
            return Ok(WayUp::Elsewhere);
        };
        if row.status == FileStatus::Trashing {
            return Ok(WayUp::Elsewhere);
        }
        if row.is_dir()
            && (row.status == FileStatus::Uploading || db.has_queued_change(&current)?)
        {
            waited = true;
        }
        id = row.parent_id;
    }
    Ok(WayUp::Elsewhere)
}

/// One folder's question, from the local state and the server's lists; `None` when it is not a shared folder of the
/// account's own (no people and no link) or its row is gone.
fn only_yours_for(
    db: &StateDb,
    sent: &Value,
    mine: &Value,
    links: &Value,
    master: &MasterKey,
    root: &str,
) -> rusqlite::Result<Option<OnlyYours>> {
    let (people, mut folder_name) = folder_people(sent, root, &master.to_bytes());
    let by_link = folder_has_link(mine, links, root);
    if people.is_empty() && !by_link {
        return Ok(None);
    }
    let Some(root_row) = db.get_file(root)?.filter(|r| r.status != FileStatus::Trashing) else {
        return Ok(None);
    };
    let root_path = root_row.path.trim_matches('/').to_string();
    if root_path.is_empty() {
        return Ok(None);
    }
    if folder_name == SHARED_ITEM
        && let Some(name) = root_path.rsplit('/').next().filter(|name| !name.is_empty())
    {
        folder_name = name.to_string();
    }
    let mut items = Vec::new();
    for owed in db.owed_share_keys_to_ask(root)? {
        let Some(entry) = db.get_file(&owed.item)? else {
            continue;
        };
        if entry.status == FileStatus::Trashing {
            continue;
        }
        let path = entry.path.trim_matches('/').to_string();
        let Some(inside) = path
            .strip_prefix(&root_path)
            .and_then(|rest| rest.strip_prefix('/'))
            .map(str::to_string)
        else {
            continue;
        };
        let name = path.rsplit('/').next().unwrap_or("").to_string();
        if name.is_empty() {
            continue;
        }
        let is_folder = entry.is_dir();
        let kind = if is_folder { KeyKind::Folder } else { KeyKind::File };
        let record = db.get_owned_key_record(&owed.item)?;
        let owner = matches!(item_class(&owed.item), Ok(ItemClass::Owner));
        let can_share = if record.as_ref().is_some_and(|r| r.request_row) {
            Err(WhyNot::FileRequest)
        } else if (!owner && !db.create_is_queued(&owed.item)?)
            || record
                .as_ref()
                .is_some_and(|r| r.member_added || r.foreign_added)
        {
            Err(WhyNot::AddedBySomebodyElse(
                owner_keys::ADDED_BY_SOMEONE_ELSE.to_string(),
            ))
        } else {
            match way_up(db, entry.parent_id.clone(), root)? {
                WayUp::Elsewhere => continue,
                WayUp::Waits => Err(WhyNot::Uploading),
                WayUp::Inside => {
                    if entry.status == FileStatus::Uploading || db.has_queued_change(&owed.item)? {
                        Err(WhyNot::Uploading)
                    } else if owner_keys::publish::provable_key(db, master, &owed.item, kind, owed.made_here)
                        .ok()
                        .flatten()
                        .is_none()
                    {
                        Err(WhyNot::NameUnreadable)
                    } else {
                        Ok(())
                    }
                }
            }
        };
        items.push(OnlyYoursItem {
            id: owed.item,
            name,
            rel_path: inside,
            is_folder,
            can_share,
            not_now: owed.not_now,
            moved: !owed.made_here,
            size_bytes: entry.size_bytes,
            added_at: owed.noted_at,
        });
    }
    // A folder that was answered "Not now" is asked about again with what came into it later: without its key the
    // members would see a folder without a name.
    let asked: Vec<String> = items
        .iter()
        .filter(|item| !item.not_now && item.can_share.is_ok())
        .map(|item| item.rel_path.clone())
        .collect();
    for folder in items.iter_mut().filter(|item| item.is_folder && item.not_now) {
        let below = format!("{}/", folder.rel_path);
        if asked.iter().any(|path| path.starts_with(&below)) {
            folder.not_now = false;
        }
    }
    Ok(Some(OnlyYours {
        root_id: root.to_string(),
        folder_name,
        people,
        by_link,
        items,
    }))
}

fn account_refusal(refusal: LocalStateRefused) -> AccountCallError {
    match refusal {
        LocalStateRefused::SessionEnded => AccountCallError::SessionEnded,
        LocalStateRefused::Unreadable => AccountCallError::Unreadable,
        LocalStateRefused::NothingSynced => AccountCallError::Offline,
        _ => AccountCallError::NotSignedIn,
    }
}

fn share_refusal(refusal: LocalStateRefused) -> ShareRefused {
    match refusal {
        LocalStateRefused::SessionEnded => ShareRefused::SessionEnded,
        LocalStateRefused::NothingSynced => ShareRefused::Offline,
        LocalStateRefused::Unreadable => ShareRefused::Refused,
        _ => ShareRefused::NotSignedIn,
    }
}

/// The request of a change, through core where core builds it, and whether a 404 means it is already so. An id that
/// is not a canonical lower-case UUID is refused here (never normalized: core v0.2.8 items 10 and 13).
fn change_requests(change: &ShareChange) -> Result<(Vec<HttpRequest>, bool), ShareChangeError> {
    let not_found = |_| ShareChangeError::NotFound;
    match change {
        ShareChange::Decline { invite_id } => {
            let path = format!("/api/v1/shares/invites/{}/decline", canonical(invite_id)?);
            Ok((vec![request(Method::Post, path)], false))
        }
        ShareChange::HideRequest { request_id } => {
            let path = format!("/api/v1/file-requests/{}/hide", canonical(request_id)?);
            Ok((vec![request(Method::Post, path)], false))
        }
        ShareChange::RequestExpiry {
            request_id,
            expires_in_secs,
        } => {
            let path = format!("/api/v1/file-requests/{}", canonical(request_id)?);
            let mut req = HttpRequest::session_post(path, json!({ "expires_in_secs": expires_in_secs }));
            req.method = Method::Patch;
            Ok((vec![req], false))
        }
        ShareChange::Leave { invite_id } => {
            let path = format!("/api/v1/shares/invites/{}/leave", canonical(invite_id)?);
            Ok((vec![request(Method::Post, path)], true))
        }
        ShareChange::CancelInvites { invite_ids } => {
            let reqs = invite_ids
                .iter()
                .map(|id| share_flow::cancel_invite_request(canonical(id)?).map_err(not_found))
                .collect::<Result<Vec<_>, _>>()?;
            Ok((reqs, true))
        }
        ShareChange::RevokeLinks { share_ids } => {
            let reqs = share_ids
                .iter()
                .map(|id| share_flow::revoke_link_request(canonical(id)?).map_err(not_found))
                .collect::<Result<Vec<_>, _>>()?;
            Ok((reqs, true))
        }
        ShareChange::CloseRequest { request_id } => {
            let req = share_flow::request::close_request(canonical(request_id)?).map_err(not_found)?;
            Ok((vec![req], false))
        }
        other => change_request(other).map(|(req, gone)| (vec![req], gone)),
    }
}

fn change_request(change: &ShareChange) -> Result<(HttpRequest, bool), ShareChangeError> {
    let not_found = |_| ShareChangeError::NotFound;
    match change {
        ShareChange::Accept { invite_id } => {
            let path = format!("/api/v1/shares/invites/{}/claim", canonical(invite_id)?);
            Ok((request(Method::Post, path), false))
        }
        ShareChange::SetAccess { invite_id, can_edit } => {
            let permission = if *can_edit {
                access::MemberPermission::parse("write")
            } else {
                access::MemberPermission::parse("read")
            }
            .map_err(|_| ShareChangeError::Refused)?;
            let req = access::set_member_access_request(canonical(invite_id)?, permission).map_err(not_found)?;
            Ok((req, false))
        }
        ShareChange::RemoveMember { invite_id } => {
            let req = share_flow::cancel_invite_request(canonical(invite_id)?).map_err(not_found)?;
            Ok((req, true))
        }
        // Several requests: [`change_requests`] builds these.
        _ => Err(ShareChangeError::Refused),
    }
}

fn canonical(id: &str) -> Result<&str, ShareChangeError> {
    match uuid::Uuid::parse_str(id) {
        Ok(u) if u.hyphenated().to_string() == id => Ok(id),
        _ => Err(ShareChangeError::NotFound),
    }
}

/// A request on the session with no confirm token and no body.
fn request(method: Method, path: String) -> HttpRequest {
    let mut req = HttpRequest::session_post(path, Value::Null);
    req.method = method;
    req.body = None;
    req
}

async fn fetch(base: &str, client: &reqwest::Client, token: &str, path: &str) -> Result<Value, AccountCallError> {
    fetch_unless_off(base, client, token, path)
        .await?
        .ok_or(AccountCallError::ServerError)
}

/// The account's folder links; `None` when sharing folders by key is not on for it (501).
async fn fetch_folder_links(
    base: &str,
    client: &reqwest::Client,
    token: &str,
) -> Result<Option<Value>, AccountCallError> {
    fetch_unless_off(base, client, token, FOLDER_LINKS).await
}

/// The folder's own key, from its custody record.
fn custody_key(custody: &Value, master: &MasterKey, root: &str) -> Option<FileKey> {
    owner_keys::normalize_wrap(&custody["owner_wrapped_folder_key"])
        .ok()
        .flatten()
        .and_then(|wrap| keys::unwrap_folder_custody(master, root, &wrap).ok())
}

/// The wrapped keys the folder `root` holds of the items in `wanted`, page by page, until all of those were met.
async fn stored_wraps(
    base: &str,
    client: &reqwest::Client,
    token: &str,
    root: &str,
    wanted: &HashSet<String>,
) -> Result<HashMap<String, Vec<u8>>, AccountCallError> {
    let mut found = HashMap::new();
    let mut met: HashSet<String> = HashSet::new();
    let mut cursor: Option<String> = None;
    let mut path = format!("{SHARED_FOLDERS}/{root}/keys?limit={KEYS_PER_CALL}");
    loop {
        let body = fetch(base, client, token, &path).await?;
        for row in list(&body, "keys") {
            let Some(id) = text(row, "file_id").filter(|id| wanted.contains(*id)) else {
                continue;
            };
            met.insert(id.to_string());
            if let Ok(Some(wrap)) = owner_keys::normalize_wrap(&row["encrypted_file_key"]) {
                found.insert(id.to_string(), wrap);
            }
        }
        let Some(next) = text(&body, "next_cursor") else {
            return Ok(found);
        };
        if met.len() == wanted.len() {
            return Ok(found);
        }
        if cursor.as_deref() == Some(next) {
            return Err(AccountCallError::Unreadable);
        }
        // The server writes a cursor in the URL-safe alphabet; anything else is not one of its own.
        if !next.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
            return Err(AccountCallError::Unreadable);
        }
        path = format!("{SHARED_FOLDERS}/{root}/keys?limit={KEYS_PER_CALL}&cursor={next}");
        cursor = Some(next.to_string());
    }
}

/// What a failed read says about sharing.
fn read_refusal(error: AccountCallError) -> ShareRefused {
    match error {
        AccountCallError::NotSignedIn => ShareRefused::NotSignedIn,
        AccountCallError::SessionEnded => ShareRefused::SessionEnded,
        AccountCallError::Offline | AccountCallError::Unavailable => ShareRefused::Offline,
        _ => ShareRefused::Refused,
    }
}

async fn fetch_unless_off(
    base: &str,
    client: &reqwest::Client,
    token: &str,
    path: &str,
) -> Result<Option<Value>, AccountCallError> {
    let resp = auth_transport::send_to(base, client, Some(token), request(Method::Get, path.to_string()))
        .await
        .map_err(|_| AccountCallError::Offline)?;
    match resp.status {
        200..=299 if resp.body.is_object() => Ok(Some(resp.body)),
        200..=299 => Err(AccountCallError::Unreadable),
        401 => Err(AccountCallError::SessionEnded),
        501 => Ok(None),
        502..=504 | 429 => Err(AccountCallError::Unavailable),
        _ => Err(AccountCallError::ServerError),
    }
}

fn text<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

fn flag(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}

fn list<'a>(body: &'a Value, field: &str) -> impl Iterator<Item = &'a Value> {
    body.get(field).and_then(Value::as_array).into_iter().flatten()
}

/// An incoming invite as a row: `invited` waits for an answer, `approved` is shared with the account. A `claimed`
/// one (accepted, the owner has not approved yet) is listed too, named by its placeholder until the sealed key arrives.
fn incoming_share(invite: &Value, master: &MasterKey) -> Option<IncomingShare> {
    let waiting = match text(invite, "status")? {
        "invited" => true,
        // Accepted, not approved yet: no key is sealed for this account, so it reads as still opening.
        "approved" | "claimed" => false,
        _ => return None,
    };
    let is_folder = flag(invite, "is_folder") || flag(invite, "is_folder_share");
    Some(IncomingShare {
        invite_id: text(invite, "id")?.to_string(),
        item_id: text(invite, "file_id")?.to_string(),
        name: incoming_name(invite, master).unwrap_or_else(|| unopened_name(invite, is_folder).to_string()),
        is_folder,
        from_email: text(invite, "sender_email").unwrap_or_default().to_string(),
        size_bytes: invite.get("size_bytes").and_then(Value::as_i64).unwrap_or(0),
        waiting,
        shared_at: text(invite, "approved_at")
            .or_else(|| text(invite, "created_at"))
            .unwrap_or_default()
            .to_string(),
    })
}

/// The words for an incoming name that did not open: while no key is sealed for this account yet it is still being
/// opened (a placeholder); a sealed key that does not open is [`ENCRYPTED_ITEM`].
fn unopened_name(invite: &Value, is_folder: bool) -> &'static str {
    let sealed = text(invite, "encrypted_file_key").is_some_and(|k| !k.is_empty());
    match (sealed, is_folder) {
        (true, _) => ENCRYPTED_ITEM,
        (false, true) => OPENING_SHARED_FOLDER,
        (false, false) => OPENING_SHARED_ITEM,
    }
}

/// An incoming item's name, opened with core's member key flow. Only an encrypted envelope is opened: a name field
/// that is not one is never shown as the name.
fn incoming_name(invite: &Value, master: &MasterKey) -> Option<String> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let sender: [u8; 32] = b64.decode(text(invite, "sender_public_key")?).ok()?.try_into().ok()?;
    let sealed = b64.decode(text(invite, "encrypted_file_key")?).ok()?;
    let name = text(invite, "file_name_encrypted").filter(|name| name.starts_with('{'))?;
    let key = share_flow::open_member_file_key(master, &sender, text(invite, "file_id")?, &sealed).ok()?;
    beebeeb_core::encrypt::decrypt_name_with_key(&key, name).filter(|name| owner_keys::safe_display_name(name))
}

/// The invites the account sent, grouped by item in the server's order; an invite that is over (revoked, declined,
/// expired, denied) is no person of the share.
fn sent_shares(sent: &Value, master_key: &[u8; 32]) -> Vec<SentShare> {
    let mut out: Vec<SentShare> = Vec::new();
    for invite in list(sent, "invites") {
        let (Some(id), Some(item), Some(email), Some(status)) = (
            text(invite, "id"),
            text(invite, "file_id"),
            text(invite, "recipient_email"),
            text(invite, "status"),
        ) else {
            continue;
        };
        if !matches!(status, "invited" | "claimed" | "approved") {
            continue;
        }
        let member = ShareMember {
            invite_id: id.to_string(),
            email: email.to_string(),
            can_edit: text(invite, "permission").unwrap_or("read") != "read",
            accepted: status == "approved",
        };
        match out.iter_mut().find(|share| share.item_id == item) {
            Some(share) => share.members.push(member),
            None => out.push(SentShare {
                item_id: item.to_string(),
                name: own_name(invite, "file_name_encrypted", item, master_key),
                is_folder: flag(invite, "is_folder_share"),
                members: vec![member],
            }),
        }
    }
    out
}

/// The name of one of the account's own items, from the row's encrypted name (`owner_keys::display_name`).
fn own_name(row: &Value, field: &str, item: &str, master_key: &[u8; 32]) -> String {
    text(row, field)
        .and_then(|name| owner_keys::display_name(&json!({ "name_encrypted": name }), item, master_key))
        .unwrap_or_else(|| SHARED_ITEM.to_string())
}

/// The name of a link's item from the row's `file.name_encrypted`; [`SHARED_ITEM`] when it does not open.
fn link_name(share: &Value, item: &str, master_key: &[u8; 32]) -> String {
    match share.get("file") {
        Some(file) => own_name(file, "name_encrypted", item, master_key),
        None => SHARED_ITEM.to_string(),
    }
}

/// The account's live links, one per item. An item also shared with people has the name read there, any other the
/// name sealed on its link row, and only a name that does not open reads [`SHARED_ITEM`].
fn owned_links(mine: &Value, by_me: &[SentShare], master_key: &[u8; 32]) -> Vec<OwnedLink> {
    let mut out: Vec<OwnedLink> = Vec::new();
    for share in list(mine, "shares") {
        let (Some(item), Some(id)) = (text(share, "file_id"), text(share, "id")) else {
            continue;
        };
        if flag(share, "revoked") {
            continue;
        }
        // One row per item; its other live links are revoked with it, or they would show again.
        if let Some(link) = out.iter_mut().find(|link| link.item_id == item) {
            link.share_ids.push(id.to_string());
            continue;
        }
        out.push(OwnedLink {
            share_id: id.to_string(),
            share_ids: vec![id.to_string()],
            item_id: item.to_string(),
            // The invite names it; else the link row's own sealed name (`file`); else the fixed words.
            name: by_me.iter().find(|s| s.item_id == item).map_or_else(
                || link_name(share, item, master_key),
                |s| s.name.clone(),
            ),
            expires_at: text(share, "expires_at").map(str::to_string),
            has_password: flag(share, "has_passphrase"),
        });
    }
    out
}

fn request_row(r: &Value) -> Option<FileRequestRow> {
    // A request the person took off their list stays on the server (with its key): it is not listed.
    if flag(r, "hidden") {
        return None;
    }
    Some(FileRequestRow {
        id: text(r, "id")?.to_string(),
        title: text(r, "title")?.to_string(),
        files_received: r.get("files_received").and_then(Value::as_u64).unwrap_or(0),
        max_files: r.get("max_files").and_then(Value::as_u64).filter(|max| *max > 0),
        expires_at: text(r, "expires_at").map(str::to_string),
        closed: flag(r, "closed"),
        target_folder_id: text(r, "target_folder_id").map(str::to_string),
    })
}

#[cfg(test)]
#[path = "shares_api_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "shares_api_more_tests.rs"]
mod shares_api_more_tests;
