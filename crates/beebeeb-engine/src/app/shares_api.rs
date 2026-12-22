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
//! opened with the sync side's own steps (`EngineBridge::incoming_folder_name`). No crypto step is built here. A name that cannot be opened is fixed words, never a field the server sent.
//!
//! What is handed out ([`SharesOverview`]) carries ids, names, emails, choices and times only. The server's rows also
//! hold link tokens, wrapped keys and sealed keys: none of them leaves this file, in an answer or in an error.
//!
//! Every method BLOCKS on the handle's runtime: call it from a worker thread, never from the UI thread. Every answer
//! is bound to the session that asked ([`SharesOverview::session`]); a change names the session it was decided under
//! and is refused, before anything is sent, when that is no longer the session.
//!
//! Must not: log a name, an email, an id or anything the server sends.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use beebeeb_core::auth_flow::{HttpRequest, HttpResponse, Method};
use beebeeb_core::kdf::MasterKey;
use beebeeb_core::share_flow::{self, access, request::FILE_REQUESTS_PATH};
use futures_util::StreamExt as _;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::settings_api::AccountCallError;
use super::{CredentialStores, Engine};
use crate::account::SessionGeneration;
use crate::api_client::ApiClient;
use crate::engine_bridge::{EngineBridge, KnownFolderName, known_shared_folder_name};
use crate::{auth_transport, owner_keys};

const INCOMING: &str = "/api/v1/shares/invites/incoming";
const SENT: &str = "/api/v1/shares/invites/sent";
const MINE: &str = "/api/v1/shares/mine";
/// The links made for a folder itself (the web app's), all of the account's: `mine` lists them as revoked.
const FOLDER_LINKS: &str = "/api/v1/shares/folder-links";

/// How long the overview waits for the names of folders the sync side has not read yet; the ones that did not come
/// in time read [`OPENING_SHARED_FOLDER`] until the next read.
const FOLDER_NAMES_WAIT: Duration = Duration::from_secs(10);
/// How many of those folders are read at once.
const FOLDER_NAMES_AT_ONCE: usize = 4;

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
    /// A change to several links reached some of them only.
    Partly,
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
        }
    }
}

impl std::fmt::Display for ShareChangeError {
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

    /// Everything Shared shows (see [`SharesOverview`]): five reads, every name decrypted here. No session in memory,
    /// or a session that changed while the call ran: [`AccountCallError::NotSignedIn`], and the answer is dropped.
    pub fn shares_overview(&self) -> Result<SharesOverview, AccountCallError> {
        let (token, key, owner_email, session) = self.share_session().ok_or(AccountCallError::NotSignedIn)?;
        let client = auth_transport::client_for(&self.config.api_base).map_err(|_| AccountCallError::Offline)?;
        let base = self.config.api_base.trim_end_matches('/');
        let read = self.runtime.block_on(async {
            let mut bodies = Vec::with_capacity(5);
            for path in [INCOMING, SENT, MINE, FILE_REQUESTS_PATH] {
                bodies.push(fetch(base, &client, &token, path).await?);
            }
            bodies.push(fetch_folder_links(base, &client, &token).await?);
            Ok::<_, AccountCallError>(bodies)
        });
        let bodies = read?;
        if !self.acct.session_unchanged_since(session) {
            return Err(AccountCallError::NotSignedIn);
        }
        let folders = self.incoming_folder_names(session, &token, &key, &bodies[0]);
        drop(token);
        let master = MasterKey::from_bytes(*key);
        let by_me = sent_shares(&bodies[1], &key);
        let overview = SharesOverview {
            session,
            owner_email,
            incoming: list(&bodies[0], "invites")
                .filter_map(|i| incoming_share(i, &master))
                .map(|mut item| {
                    if let Some(name) = folders.get(&item.invite_id) {
                        item.name = name.clone();
                    }
                    item
                })
                .collect(),
            links: owned_links(&bodies[2], &bodies[4], &by_me, &key),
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

    /// The names of the approved incoming folders of `incoming`, by invite: the one the sync side read, else opened
    /// here (one bounded wait for all of them). An invite that is not in the answer has not been read yet.
    fn incoming_folder_names(
        &self,
        session: SessionGeneration,
        token: &str,
        key: &[u8; 32],
        incoming: &Value,
    ) -> HashMap<String, String> {
        let mut names = HashMap::new();
        let folders: Vec<(&str, &str, &Value)> = list(incoming, "invites")
            .filter(|i| text(i, "status") == Some("approved") && flag(i, "is_folder_share"))
            .filter_map(|i| Some((text(i, "id")?, text(i, "file_id")?, i)))
            .collect();
        if folders.is_empty() {
            return names;
        }
        // Read-only: it never waits for the sync engine's writes. What opening a folder would remember is left to the
        // next sync pass (`AccountScope::remember_custody`).
        let Ok(state) = self.local_state() else {
            return names;
        };
        if state.session() != session {
            return names;
        }
        let read = state.with_shared(|db| {
            let mut unread = Vec::new();
            for (invite, item, row) in folders {
                match known_shared_folder_name(&db, item) {
                    KnownFolderName::Named(name) => drop(names.insert(invite.to_string(), name)),
                    // Unreadable too: the sync side says so as well when it could not fetch the keys for a moment.
                    KnownFolderName::Unreadable | KnownFolderName::NotRead => unread.push((invite, row)),
                }
            }
            if unread.is_empty() {
                return;
            }
            let api = Arc::new(ApiClient::new(self.config.api_base.clone(), token.to_string(), *key));
            let bridge = EngineBridge::new(self.identity, db, api);
            let bridge = &bridge;
            self.runtime.block_on(async {
                let mut opened = futures_util::stream::iter(unread)
                    .map(|(invite, row)| async move { (invite, bridge.incoming_folder_name(row).await) })
                    .buffer_unordered(FOLDER_NAMES_AT_ONCE);
                let all = async {
                    while let Some((invite, name)) = opened.next().await {
                        let name = match name {
                            KnownFolderName::Named(name) => name,
                            KnownFolderName::Unreadable => ENCRYPTED_ITEM.to_string(),
                            // Beebeeb was not reached: still opening, and asked again at the next read.
                            KnownFolderName::NotRead => continue,
                        };
                        names.insert(invite.to_string(), name);
                    }
                };
                let _ = tokio::time::timeout(FOLDER_NAMES_WAIT, all).await;
            });
        });
        // The session moved while it was read: the overview is dropped by its own check too.
        if read.is_err() {
            names.clear();
        }
        names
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

/// The account's live links to folders. A server without them (501: not for this account, 404: no such route) has none.
async fn fetch_folder_links(base: &str, client: &reqwest::Client, token: &str) -> Result<Value, AccountCallError> {
    fetch_or_none(base, client, token, FOLDER_LINKS, &[404, 501]).await
}

async fn fetch(base: &str, client: &reqwest::Client, token: &str, path: &str) -> Result<Value, AccountCallError> {
    fetch_or_none(base, client, token, path, &[]).await
}

/// A listing; a status of `none` answers an empty one.
async fn fetch_or_none(
    base: &str,
    client: &reqwest::Client,
    token: &str,
    path: &str,
    none: &[u16],
) -> Result<Value, AccountCallError> {
    let resp = auth_transport::send_to(base, client, Some(token), request(Method::Get, path.to_string()))
        .await
        .map_err(|_| AccountCallError::Offline)?;
    match resp.status {
        200..=299 if resp.body.is_object() => Ok(resp.body),
        200..=299 => Err(AccountCallError::Unreadable),
        401 => Err(AccountCallError::SessionEnded),
        status if none.contains(&status) => Ok(json!({})),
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

/// The account's live links, one per item (and kind of link). An item also shared with people has the name read there, any other the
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
        // One row per item (and kind of link); its other live links are changed and revoked with it, or they would still open it.
        let same = |link: &&mut OwnedLink| link.item_id == item && link.folder_link == folder_link;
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
