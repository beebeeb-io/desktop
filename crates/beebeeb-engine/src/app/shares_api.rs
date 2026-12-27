//! What the account shares and what is shared with it, for a host without a UI toolkit (the native Shared window):
//! the invitations waiting for an answer, the items shared with the account, the items it shares with people and
//! who they are, its links and its file requests; and three changes (accept an invitation, change a person's access,
//! take a person off a share). The view-model moved from the Tauri shell's `share_v2/reads.rs` and `flows.rs`
//! (`share_list`, `share_people`, `share_accept`, `share_set_access`, `share_revoke` with a member); those commands
//! are left as they were.
//!
//! From the SERVER, for the session in memory. A name is decrypted here, with the session's vault key: an incoming
//! file's through core's member key flow (`share_flow::open_member_file_key`), one of the account's own through
//! `owner_keys::display_name`. An approved incoming FOLDER's key is a folder key (`encrypted_folder_key`), and its name
//! is sealed under a key that one opens: the name is the one the sync side read
//! (`engine_bridge::known_shared_folder_name`, the one thing read from this computer's local state), else it is
//! opened with the sync side's own steps after the lists (`shared_names.rs`), which never wait for it. No crypto step is built here. A name that cannot be opened is fixed words, never a field the server sent. One more thing comes from this computer's local state: whether a link's item is a folder, which the server's link row does not say.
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
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Duration;

use base64::Engine as _;
use beebeeb_core::auth_flow::{HttpRequest, HttpResponse, Method};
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
use crate::state_db::{FileStatus, ItemKind, StateDb};
use crate::{auth_transport, owner_keys};

pub(super) const INCOMING: &str = "/api/v1/shares/invites/incoming";
const SENT: &str = "/api/v1/shares/invites/sent";
const MINE: &str = "/api/v1/shares/mine";
/// Most keys one publish call carries (the server's `MAX_FOLDER_KEYS_PER_CALL`).
const KEYS_PER_CALL: usize = 1_000;
/// Most publish calls one [`Engine::share_these`] makes in all, the halvings after a 400 included.
const MAX_KEY_CALLS: usize = 40;
/// How often a batch is sent again after `409 share_busy`, and how long is waited before each.
const BUSY_TRIES: usize = 3;
const BUSY_WAIT: Duration = Duration::from_secs(2);
/// Most steps the walk from an item up to its shared folder takes.
const WAY_UP_STEPS: usize = 256;
const SHARED_FOLDERS: &str = "/api/v1/shared-folders";
/// The links made for a folder itself (the web app's), all of the account's: `mine` lists them as revoked.
const FOLDER_LINKS: &str = "/api/v1/shares/folder-links";

/// How long the lists wait for what the server can do; a question not answered in time is asked again by the next read.
const ROUTES_WAIT: Duration = Duration::from_secs(5);
/// No row's id: what [`Engine::share_routes_for`] names, so its questions can change nothing.
pub const NO_ITEM: &str = "00000000-0000-0000-0000-000000000000";

/// The name of an incoming item whose key is here and does not open its name.
pub const ENCRYPTED_ITEM: &str = "Encrypted item";
/// The names of an incoming item that nobody can open yet: an invitation not answered, and one accepted whose owner
/// has not approved it.
pub const SHARED_FOLDER: &str = "Shared folder";
pub const SHARED_FILE: &str = "Shared file";
pub const FOLDER_NOT_APPROVED: &str = "Shared folder, waiting for approval";
pub const FILE_NOT_APPROVED: &str = "Shared file, waiting for approval";
/// The name of an approved incoming folder whose name is not read yet: neutral, never a misleading label.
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
    /// Names of shared folders are still to be asked: [`Engine::shared_folder_names_for`], after the lists are drawn.
    pub folder_names_due: bool,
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
    /// Accepted, and the owner has not approved it yet: nothing opens, and leaving it is
    /// [`ShareChange::Decline`] (the server's leave takes an approved one only).
    pub claimed: bool,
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

/// The live (not revoked) links to one item of the account's. Their tokens and keys stay in the engine. What the row
/// says holds for ALL of them that still open: it never says more protection than the weakest one has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedLink {
    /// The first live link's id: what the row is named by (never the item's id, which a share with people also has).
    pub share_id: String,
    /// Every live link of the item (what taking the row off revokes), `share_id` first, past their expiry too.
    pub links: Vec<OneLink>,
    pub item_id: String,
    pub name: String,
    /// Known to be a folder, from this computer's own list or a share with people. `false`: a file, or not known.
    pub is_folder: bool,
    /// Made for the folder itself: [`ShareChange::RevokeFolderLinks`] ends it, and nothing here copies or changes it.
    /// An item with links of both kinds has a row for each.
    pub folder_link: bool,
    /// One link over several files (the web app's): `item_id` and `name` are its first file's. A row of its own.
    pub bundle: bool,
    /// When the last of the links that still open ends; `None`: one of them never does. Every link past its expiry:
    /// the last of those dates.
    pub expires_at: Option<String>,
    /// Every link that still opens asks for a password. Every link past its expiry: what `share_id` asks.
    pub has_password: bool,
}

/// One link of an [`OwnedLink`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OneLink {
    pub share_id: String,
    pub expires_at: Option<String>,
    pub has_password: bool,
}

impl OwnedLink {
    /// Works the row out over its links (see the fields).
    fn settle(&mut self, now: chrono::DateTime<chrono::Utc>) {
        let ends = |link: &OneLink| {
            let at = link.expires_at.as_deref()?;
            chrono::DateTime::parse_from_rfc3339(at).ok()
        };
        let open: Vec<&OneLink> = self.links.iter().filter(|link| ends(link).is_none_or(|at| at > now)).collect();
        self.has_password = match open.is_empty() {
            true => self.links.first().is_some_and(|link| link.has_password),
            false => open.iter().all(|link| link.has_password),
        };
        let counted = if open.is_empty() { self.links.iter().collect() } else { open };
        self.expires_at = match counted.iter().any(|link| ends(link).is_none()) {
            true => None,
            false => counted.iter().max_by_key(|link| ends(link)).and_then(|link| link.expires_at.clone()),
        };
    }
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
    /// The same for links made for a folder itself ([`OwnedLink::folder_link`]), which `RevokeLinks` never reaches.
    RevokeFolderLinks { share_ids: Vec<String> },
    /// Close a file request of the account's: no new uploads, what arrived stays.
    CloseRequest { request_id: String },
    /// Take a CLOSED file request off the account's list (`POST /file-requests/{id}/hide`): the row stays on the
    /// server with its key, so what arrived can still be opened. Never the DELETE route, which destroys the key.
    HideRequest { request_id: String },
    /// Change when an OPEN file request of the account's stops taking uploads (`PATCH /file-requests/{id}`);
    /// `None` is never. A closed request is `Refused` (409).
    RequestExpiry { request_id: String, expires_in_secs: Option<u64> },
    /// Leave a share that was approved for the account (`POST /shares/invites/{id}/leave`). A 404 is
    /// [`ShareChangeError::NotFound`], never done: a server without the route answers it too.
    Leave { invite_id: String },
}

/// Which changes this server can make: a server without the route refuses the change every time, so a host does not
/// offer it. `None`: not known (Beebeeb was not reached, or did not say); a host offers it only on `Some(true)`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShareRoutes {
    /// A live link's expiry and password (`PATCH /shares/{id}`).
    pub link_change: Option<bool>,
    /// An open file request's expiry (`PATCH /file-requests/{id}`).
    pub request_expiry: Option<bool>,
    /// Leaving a share (`POST /shares/invites/{id}/leave`).
    pub leave: Option<bool>,
}

impl ShareRoutes {
    /// Every question is answered: nothing is left to ask in this session.
    pub fn complete(self) -> bool {
        self.link_change.is_some() && self.request_expiry.is_some() && self.leave.is_some()
    }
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
    /// A change to several people or links reached some of them only.
    Partly,
    /// A Mac: the item cannot be kept offline while Finder does not have the folder "Shared with me".
    NotInFinder,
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
            Self::Partly => "partly",
            Self::NotInFinder => "not in finder",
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
    /// It was moved in on this computer, not made there.
    pub moved: bool,
    /// It was in the folder already, or came from another device.
    pub found: bool,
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
    pub(super) fn share_session(&self) -> Option<SessionParts> {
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

    /// Marks the links to folders, from this computer's own list. A list that cannot be read marks none.
    fn mark_folder_links(&self, session: SessionGeneration, links: &mut [OwnedLink]) {
        if links.is_empty() {
            return;
        }
        let Ok(state) = self.local_state() else { return };
        if state.session() != session {
            return;
        }
        let ids: Vec<&str> = links.iter().map(|link| link.item_id.as_str()).collect();
        let Ok(Ok(rows)) = state.with(|db| db.get_files_by_ids(&ids)) else {
            return;
        };
        for link in links {
            link.is_folder |= rows.get(&link.item_id).is_some_and(|row| row.item_kind == ItemKind::Folder);
        }
    }

    /// Everything Shared shows (see [`SharesOverview`]): five reads at once, every name decrypted here. No session in memory,
    /// or a session that changed while the call ran: [`AccountCallError::NotSignedIn`], and the answer is dropped.
    pub fn shares_overview(&self) -> Result<SharesOverview, AccountCallError> {
        let (token, key, owner_email, session) = self.share_session().ok_or(AccountCallError::NotSignedIn)?;
        let client = auth_transport::client_for(&self.config.api_base).map_err(|_| AccountCallError::Offline)?;
        let base = self.config.api_base.trim_end_matches('/');
        // Side by side: the lists are there after the slowest answer, not after all of them.
        let read = self.runtime.block_on(async {
            tokio::try_join!(
                fetch(base, &client, &token, INCOMING),
                fetch(base, &client, &token, SENT),
                fetch(base, &client, &token, MINE),
                fetch(base, &client, &token, FILE_REQUESTS_PATH),
                fetch_folder_links(base, &client, &token),
            )
        });
        let (incoming, sent, mine, requests, folder_links) = read?;
        // A server without folder links has none to list.
        let folder_links = folder_links.unwrap_or_else(|| json!({}));
        if !self.acct.session_unchanged_since(session) {
            return Err(AccountCallError::NotSignedIn);
        }
        let (folders, folder_names_due) = self.folder_names_here(session, &incoming);
        drop(token);
        let master = MasterKey::from_bytes(*key);
        let by_me = sent_shares(&sent, &key);
        let mut overview = SharesOverview {
            session,
            owner_email,
            incoming: list(&incoming, "invites")
                .filter_map(|i| incoming_share(i, &master))
                .map(|mut item| {
                    if let Some(name) = folders.get(&item.invite_id) {
                        item.name = name.clone();
                    }
                    item
                })
                .collect(),
            folder_names_due,
            links: owned_links(&mine, &folder_links, &by_me, &key),
            by_me,
            requests: list(&requests, "file_requests").filter_map(request_row).collect(),
        };
        self.mark_folder_links(session, &mut overview.links);
        // The hand-over, as the Trash listing's: only while the session in memory is the very one the token and the
        // key were copied from, asked with no session change half done.
        if !self.session_is_still(session, &key) {
            return Err(AccountCallError::NotSignedIn);
        }
        Ok(overview)
    }

    /// Asks the server which of [`ShareRoutes`] it has, for the session `session`: only the ones `known` does not
    /// answer, side by side. Changes nothing: each question names [`NO_ITEM`] with nothing to change, and leaving is
    /// asked with a `GET`, which that route never takes. A host keeps the answer for the session.
    pub fn share_routes_for(&self, session: SessionGeneration, known: ShareRoutes) -> ShareRoutes {
        let Some((token, key, _, now)) = self.share_session() else {
            return known;
        };
        if known.complete() || now != session || !self.session_is_still(session, &key) {
            return known;
        }
        let Ok(client) = auth_transport::client_for(&self.config.api_base) else {
            return known;
        };
        let base = self.config.api_base.trim_end_matches('/');
        let ask = async |answered: Option<bool>, req: HttpRequest, read: fn(&HttpResponse) -> Option<bool>| {
            if answered.is_some() {
                return answered;
            }
            let resp = auth_transport::send_to_within(base, &client, Some(&token), req, Some(ROUTES_WAIT))
                .await
                .ok()?;
            read(&resp)
        };
        let no_change = |path: String| {
            let mut req = HttpRequest::session_post(path, json!({}));
            req.method = Method::Patch;
            req
        };
        let leave = request(Method::Get, format!("/api/v1/shares/invites/{NO_ITEM}/leave"));
        let (link_change, request_expiry, leave) = self.runtime.block_on(async {
            tokio::join!(
                ask(known.link_change, no_change(format!("/api/v1/shares/{NO_ITEM}")), takes_the_change),
                ask(known.request_expiry, no_change(format!("{FILE_REQUESTS_PATH}/{NO_ITEM}")), takes_the_change),
                ask(known.leave, leave, takes_another_method),
            )
        });
        ShareRoutes {
            link_change,
            request_expiry,
            leave,
        }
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
        let mut ended = false;
        for req in reqs {
            // Once a part of the change was made, a later refusal is never "nothing was changed".
            let not_made = |why| if ended { ShareChangeError::Partly } else { why };
            let resp = self
                .runtime
                .block_on(auth_transport::send_to(base, &client, Some(&token), req))
                .map_err(|_| not_made(ShareChangeError::Offline))?;
            match resp.status {
                200..=299 => ended = true,
                // Taking off a person or a link that is already off: done.
                404 if gone_is_done => {}
                404 => return Err(not_made(ShareChangeError::NotFound)),
                409 => {
                    return Err(not_made(match change {
                        ShareChange::Decline { .. } => ShareChangeError::AlreadyAccepted,
                        ShareChange::HideRequest { .. } => ShareChangeError::RequestOpen,
                        _ => ShareChangeError::Refused,
                    }));
                }
                401 => return Err(not_made(ShareChangeError::SessionEnded)),
                // A 403 (Beebeeb refusing this account the change: a frozen account, sharing paused) is `Refused`
                // below, never a session that ended, which only a 401 is.
                _ => return Err(not_made(ShareChangeError::Refused)),
            }
        }
        Ok(())
    }

    /// A number for what this computer noted for its shared folders: which files wait for the question, and how each was
    /// answered. The same number: nothing came and nothing was answered since. `None`: the local state is not handed out
    /// for `session`, or could not be read. Local state only, never a request.
    pub fn only_yours_notes(&self, session: SessionGeneration) -> Option<u64> {
        let state = self.local_state().ok()?;
        if state.session() != session {
            return None;
        }
        state
            .with(|db| {
                let mut hasher = DefaultHasher::new();
                let mut roots = db.roots_owed_share_keys()?;
                roots.sort();
                for root in &roots {
                    root.hash(&mut hasher);
                    let to_ask = db.owed_share_keys_to_ask(root)?;
                    to_ask.len().hash(&mut hasher);
                    for owed in &to_ask {
                        (&owed.item, owed.not_now).hash(&mut hasher);
                    }
                    // Those with no change waiting in the queue: one that was sent since can be shared now.
                    let sent = db.owed_share_keys(root)?;
                    sent.len().hash(&mut hasher);
                    for owed in &sent {
                        owed.item.hash(&mut hasher);
                    }
                }
                Ok::<_, rusqlite::Error>(hasher.finish())
            })
            .ok()?
            .ok()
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
            tokio::try_join!(
                fetch(base, &client, &token, SENT),
                fetch(base, &client, &token, MINE),
                fetch_folder_links(base, &client, &token),
            )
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
            let custody = format!("{SHARED_FOLDERS}/{}", folder.root_id);
            let read = self.runtime.block_on(async {
                tokio::try_join!(
                    fetch(base, &client, &token, &custody),
                    stored_wraps(base, &client, &token, &folder.root_id, &wanted),
                )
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
        let custody = format!("{SHARED_FOLDERS}/{root_id}");
        let fresh = self.runtime.block_on(async {
            tokio::try_join!(
                fetch(base, &client, &token, SENT),
                fetch(base, &client, &token, MINE),
                fetch_folder_links(base, &client, &token),
                fetch(base, &client, &token, &custody),
            )
        });
        let (sent, mine, links, custody) = fresh.map_err(read_refusal)?;
        let links = links.ok_or(ShareRefused::Refused)?;
        if !self.acct.session_unchanged_since(session) || !self.session_is_still(session, &key) {
            return Err(ShareRefused::NotSignedIn);
        }
        // Every id is one the question listed as sharable, and its key is provable here now.
        let listed = by_id(&shown.items);
        let mut chosen: HashSet<&str> = HashSet::new();
        let mut wanted = Vec::new();
        for id in item_ids {
            let Some(item) = listed.get(id.as_str()) else {
                return Err(ShareRefused::Changed);
            };
            if item.can_share.is_err() || !chosen.insert(id.as_str()) {
                return Err(ShareRefused::Changed);
            }
            wanted.push((id.clone(), item.is_folder));
        }
        // A folder left out of the question takes everything in it along.
        if chosen_in_a_folder_left_out(&shown.items, &chosen) {
            return Err(ShareRefused::Changed);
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
                if chosen_in_a_folder_left_out(&fresh.items, &chosen) {
                    return Err(ShareRefused::Changed);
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
                let here = by_id(&fresh.items);
                for (id, _) in &wanted {
                    let (Some(shown_item), Some(fresh_item)) = (listed.get(id.as_str()), here.get(id.as_str())) else {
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
                // What is owed right now, by item id: whether it was made here.
                let owed: HashMap<String, bool> = db
                    .owed_share_keys_to_ask(root_id)
                    .map_err(|_| ShareRefused::Refused)?
                    .into_iter()
                    .map(|owed| (owed.item, owed.made_here))
                    .collect();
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
                    let made_here = owed.get(id).copied().unwrap_or(false);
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
            // What was shown and left out is answered too: not asked about again. What could not be shared was no choice.
            let left_out: Vec<&str> = shown
                .items
                .iter()
                .filter(|item| item.can_share.is_ok() && !chosen.contains(item.id.as_str()))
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

/// The items of a question by their id.
fn by_id(items: &[OnlyYoursItem]) -> HashMap<&str, &OnlyYoursItem> {
    items.iter().map(|item| (item.id.as_str(), item)).collect()
}

/// Whether an item of `chosen` lies in a listed folder that can be shared and is not in `chosen` itself: without that
/// folder's key the members would see a folder without a name.
fn chosen_in_a_folder_left_out(items: &[OnlyYoursItem], chosen: &HashSet<&str>) -> bool {
    let left_out: HashSet<&str> = items
        .iter()
        .filter(|item| item.is_folder && item.can_share.is_ok() && !chosen.contains(item.id.as_str()))
        .map(|folder| folder.rel_path.as_str())
        .collect();
    !left_out.is_empty()
        && items
            .iter()
            .filter(|item| chosen.contains(item.id.as_str()))
            .any(|item| folders_of(&item.rel_path).any(|above| left_out.contains(above)))
}

/// The paths of the folders above `rel_path`, the nearest last: `a`, `a/b` for `a/b/c`.
fn folders_of(rel_path: &str) -> impl Iterator<Item = &str> {
    rel_path.match_indices('/').map(|(at, _)| &rel_path[..at])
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
#[derive(Clone, Copy)]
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
    // Files of one folder have the same way up.
    let mut ways: HashMap<Option<String>, WayUp> = HashMap::new();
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
            let way = match ways.get(&entry.parent_id) {
                Some(way) => *way,
                None => {
                    let way = way_up(db, entry.parent_id.clone(), root)?;
                    ways.insert(entry.parent_id.clone(), way);
                    way
                }
            };
            match way {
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
            moved: !owed.made_here && !owed.found,
            found: owed.found,
            size_bytes: entry.size_bytes,
            // The time of such a note is when it was found, not when it came in.
            added_at: owed.noted_at.filter(|_| !owed.found),
        });
    }
    // A folder that was answered "Not now" is asked about again with what came into it later: without its key the
    // members would see a folder without a name.
    let asked: HashSet<String> = items
        .iter()
        .filter(|item| !item.not_now && item.can_share.is_ok())
        .flat_map(|item| folders_of(&item.rel_path).map(str::to_string))
        .collect();
    for folder in items.iter_mut().filter(|item| item.is_folder && item.not_now) {
        if asked.contains(&folder.rel_path) {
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

/// A `PATCH` that names no item: a server without the route says 405, or the bare 404 of a path it does not know. One
/// that has it answers in JSON (its own "not found", or a refusal of this account).
fn takes_the_change(resp: &HttpResponse) -> Option<bool> {
    match resp.status {
        405 => Some(false),
        404 if !resp.body.is_object() => Some(false),
        200..=299 | 400 | 402 | 403 | 404 | 409 | 422 if resp.body.is_object() => Some(true),
        _ => None,
    }
}

/// A `GET` on a route that takes only `POST`: 405 where the route is, 404 where it is not.
fn takes_another_method(resp: &HttpResponse) -> Option<bool> {
    match resp.status {
        405 => Some(true),
        404 => Some(false),
        _ => None,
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
            Ok((vec![request(Method::Post, path)], false))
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
        ShareChange::RevokeFolderLinks { share_ids } => {
            let reqs = share_ids
                .iter()
                .map(|id| share_flow::folder::revoke_folder_link_request(canonical(id)?).map_err(not_found))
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

/// The account's live links to folders; `None` from a server without them (501: not for this account, 404: no such
/// route).
async fn fetch_folder_links(
    base: &str,
    client: &reqwest::Client,
    token: &str,
) -> Result<Option<Value>, AccountCallError> {
    fetch_or_none(base, client, token, FOLDER_LINKS, &[404, 501]).await
}

pub(super) async fn fetch(
    base: &str,
    client: &reqwest::Client,
    token: &str,
    path: &str,
) -> Result<Value, AccountCallError> {
    fetch_or_none(base, client, token, path, &[])
        .await?
        .ok_or(AccountCallError::ServerError)
}

/// A listing; `None` for a status of `none`.
async fn fetch_or_none(
    base: &str,
    client: &reqwest::Client,
    token: &str,
    path: &str,
    none: &[u16],
) -> Result<Option<Value>, AccountCallError> {
    let resp = auth_transport::send_to(base, client, Some(token), request(Method::Get, path.to_string()))
        .await
        .map_err(|_| AccountCallError::Offline)?;
    match resp.status {
        200..=299 if resp.body.is_object() => Ok(Some(resp.body)),
        200..=299 => Err(AccountCallError::Unreadable),
        401 => Err(AccountCallError::SessionEnded),
        status if none.contains(&status) => Ok(None),
        502..=504 | 429 => Err(AccountCallError::Unavailable),
        _ => Err(AccountCallError::ServerError),
    }
}

pub(super) fn text<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

pub(super) fn flag(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}

pub(super) fn list<'a>(body: &'a Value, field: &str) -> impl Iterator<Item = &'a Value> {
    body.get(field).and_then(Value::as_array).into_iter().flatten()
}

/// An incoming invite as a row: `invited` waits for an answer, `approved` is shared with the account. A `claimed`
/// one (accepted, the owner has not approved yet) is listed too, named by its placeholder until the sealed key arrives.
fn incoming_share(invite: &Value, master: &MasterKey) -> Option<IncomingShare> {
    let (waiting, claimed) = match text(invite, "status")? {
        "invited" => (true, false),
        "approved" => (false, false),
        // Accepted, not approved yet: no key is sealed for this account.
        "claimed" => (false, true),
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
        claimed,
        shared_at: text(invite, "approved_at")
            .or_else(|| text(invite, "created_at"))
            .unwrap_or_default()
            .to_string(),
    })
}

/// The words for an incoming name that did not open: before the owner approved it, what it is; after, a sealed key
/// that does not open is [`ENCRYPTED_ITEM`], and one that is not read yet is still being opened.
fn unopened_name(invite: &Value, is_folder: bool) -> &'static str {
    match (text(invite, "status"), is_folder) {
        (Some("invited"), true) => return SHARED_FOLDER,
        (Some("invited"), false) => return SHARED_FILE,
        (Some("claimed"), true) => return FOLDER_NOT_APPROVED,
        (Some("claimed"), false) => return FILE_NOT_APPROVED,
        _ => {}
    }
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

/// The account's live links, one per item (and kind of link), and each link over several files by itself. An item also shared with people has the name read there, any other the
/// name sealed on its link row (a folder link's own row in `folder_links` has none: its row in `mine` does), and only a name that does not open reads [`SHARED_ITEM`].
fn owned_links(mine: &Value, folder_links: &Value, by_me: &[SentShare], master_key: &[u8; 32]) -> Vec<OwnedLink> {
    let mut out: Vec<OwnedLink> = Vec::new();
    let links = list(mine, "shares").map(|share| (share, false));
    for (share, folder_link) in links.chain(list(folder_links, "links").map(|share| (share, true))) {
        let item = text(share, if folder_link { "folder_id" } else { "file_id" });
        let (Some(item), Some(id)) = (item, text(share, "id")) else {
            continue;
        };
        if flag(share, "revoked") || text(share, "revoked_at").is_some() {
            continue;
        }
        let one = OneLink {
            share_id: id.to_string(),
            expires_at: text(share, "expires_at").map(str::to_string),
            has_password: flag(share, if folder_link { "passphrase_protected" } else { "has_passphrase" }),
        };
        let bundle = !folder_link && text(share, "share_type") == Some("bundle");
        // One row per item (and kind of link); its other live links are changed and revoked with it, or they would still open it.
        let same = |link: &&mut OwnedLink| {
            link.item_id == item && link.folder_link == folder_link && !bundle && !link.bundle
        };
        if let Some(link) = out.iter_mut().find(same) {
            link.links.push(one);
            continue;
        }
        let named = match folder_link {
            true => list(mine, "shares").find(|row| text(row, "id") == Some(id)).unwrap_or(share),
            false => share,
        };
        out.push(OwnedLink {
            share_id: id.to_string(),
            links: vec![one],
            item_id: item.to_string(),
            // The invite names it; else the link row's own sealed name (`file`); else the fixed words.
            name: by_me.iter().find(|s| s.item_id == item).map_or_else(
                || link_name(named, item, master_key),
                |s| s.name.clone(),
            ),
            is_folder: folder_link || by_me.iter().any(|s| s.item_id == item && s.is_folder),
            folder_link,
            bundle,
            expires_at: None,
            has_password: false,
        });
    }
    let now = chrono::Utc::now();
    out.iter_mut().for_each(|link| link.settle(now));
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
