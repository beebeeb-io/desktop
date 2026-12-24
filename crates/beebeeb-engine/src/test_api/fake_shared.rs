//! Test support: two accounts and what one shares with the other, as the API answers it. The owner shares a folder (a
//! file and a folder in it) and one file by itself, both with write permission; the member has a file of its own.
//!
//! The items stay the owner's ([`FakeAccount`], its key and its rows). The member's session gets them as the server
//! gives them to somebody else: the invites and the folder's key list with the real key wraps, rows and lists without
//! a top-level version number, and the owner's upload, update and trash routes behind the server's own checks
//! ([`refused`]): every write into somebody else's item says that it is sealed for its owner ([`refused_undeclared`]),
//! a protected version is replaced only with its version metadata, `complete` publishes a name only while the file has
//! the name it had at `init`, a protected file is renamed only by a client that keeps its metadata, and a member moves
//! an item only inside the share. The member's own files pass the same checks.
//!
//! Must not: be reachable from a product build (`cfg(test)`).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use beebeeb_core::chunk_stream::{ChunkDecryptor, ExpectedChunkFormat};
use beebeeb_core::encrypt::{decrypt_file_metadata_with_key, encrypt_chunk_raw, encrypt_name_for};
use beebeeb_core::kdf::{FileKey, MasterKey, derive_file_key};
use beebeeb_core::opaque;
use beebeeb_sync::key_resolution::wrap_child_key;
use serde_json::{Value, json};

use super::fake_account::{FakeAccount, TEST_PHRASE, account_handler};
use super::{FakeApi, Handler, Reply, Request};

/// The shared folder, the file and the folder in it, and the file shared by itself: the owner's.
pub const TEAM: &str = "a0000000-0000-4000-8000-000000000701";
pub const PLAN: &str = "a0000000-0000-4000-8000-000000000702";
pub const OLD: &str = "a0000000-0000-4000-8000-000000000703";
pub const NOTES: &str = "a0000000-0000-4000-8000-000000000704";
/// The member's own file.
pub const MINE: &str = "b0000000-0000-4000-8000-000000000705";
pub const CONTENT: &[u8] = b"the first version\n";

const TEAM_INVITE: &str = "c0000000-0000-4000-8000-000000000711";
const NOTES_INVITE: &str = "c0000000-0000-4000-8000-000000000712";
const FOLDER_KEY: [u8; 32] = [0x33; 32];

/// How the current version of every file was uploaded, and how the shared folder keeps its keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Uploaded {
    /// By a client from before version metadata: the server holds none, and accepts a new version without it. The
    /// folder has its invite's keys alone.
    WithoutMetadata,
    /// With version metadata: a protected version. The folder has a key record of its own.
    Protected,
}

/// What the member is told of the shared items' keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Keys {
    Given,
    /// Not there yet: the file's invite waits for its owner, and the folder's list has no key for its items.
    NotYet,
    /// The server does not answer for them.
    NoAnswer,
}

/// What the server keeps of an account's versions and open uploads, for its checks.
#[derive(Default)]
struct Kept {
    protected: HashSet<String>,
    /// By upload session: the file, its name at `init`, and whether `init` carried version metadata.
    sessions: HashMap<String, (String, Option<String>, bool)>,
}

pub struct SharedDrive {
    pub api: FakeApi,
    pub owner: Arc<FakeAccount>,
    pub member: Arc<FakeAccount>,
    keys: Arc<AtomicU8>,
}

fn key_of(account: &FakeAccount, id: &str) -> FileKey {
    derive_file_key(&MasterKey::from_bytes(account.master_key), id.as_bytes())
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// `inner` as a share wraps it for `member`: under the key both sides derive for the shared item `id`.
fn wrapped_for(owner: &FakeAccount, member: &FakeAccount, id: &str, inner: &[u8; 32]) -> String {
    let private = |account: &FakeAccount| opaque::derive_x25519_private(&MasterKey::from_bytes(account.master_key));
    let recipient = opaque::derive_x25519_public(&private(member));
    let secret = opaque::x25519_shared_secret(&private(owner), &recipient).unwrap();
    let share_key = FileKey::from_bytes(*opaque::derive_share_key(&secret, id.as_bytes()));
    b64(&encrypt_chunk_raw(&share_key, inner).unwrap())
}

fn add_file(account: &FakeAccount, kept: &mut Kept, id: &str, parent: Option<&str>, name: &str, uploaded: Uploaded) {
    account.add_file_with_content(id, parent, name, CONTENT);
    let mut items = account.items.lock().unwrap();
    let item = items.get_mut(id).unwrap();
    item.object_version_id = Some(uuid::Uuid::new_v4().to_string());
    match uploaded {
        Uploaded::Protected => {
            kept.protected.insert(id.to_string());
        }
        Uploaded::WithoutMetadata => {
            let key = key_of(account, id);
            item.content_frames = Some(vec![encrypt_chunk_raw(&key, CONTENT).unwrap()]);
            item.name_encrypted = encrypt_name_for(&key, name, None, ExpectedChunkFormat::Unrecorded).unwrap();
        }
    }
}

/// A row as the server gives it: the version is told in `download_version` alone.
fn served_row(account: &FakeAccount, id: &str) -> Option<Value> {
    let items = account.items.lock().unwrap();
    let item = items.get(id).filter(|item| !item.is_trashed)?;
    let mut row = item.to_node();
    let fields = row.as_object_mut().unwrap();
    for told_elsewhere in ["version_number", "content_hash", "current_object_version_id"] {
        fields.remove(told_elsewhere);
    }
    if let Some(frames) = &item.content_frames {
        let sizes = frames.iter().map(Vec::len);
        let chunks = sizes.clone().enumerate().map(|(index, size)| json!({ "index": index, "size_bytes": size }));
        row["download_version"] = json!({
            "object_version_id": item.object_version_id,
            "version_number": item.version_number,
            "chunk_count": frames.len(),
            "chunk_size_bytes": super::fake_account::CONTENT_CHUNK_BYTES,
            "plaintext_size_bytes": item.size_bytes,
            "ciphertext_size_bytes": sizes.sum::<usize>(),
            "chunks": chunks.collect::<Vec<_>>(),
        });
    }
    Some(row)
}

/// The file or upload session a request names.
fn named(req: &Request) -> (Option<String>, Option<String>) {
    let path = req.path.split('?').next().unwrap_or_default();
    let parts: Vec<&str> = path.trim_start_matches("/api/v1/").split('/').collect();
    match parts.as_slice() {
        ["uploads", "init"] => (req.json()["file_id"].as_str().map(str::to_string), None),
        ["uploads", session, ..] => (None, Some((*session).to_string())),
        ["files", id, ..] => (Some((*id).to_string()), None),
        _ => (None, None),
    }
}

/// Whether `req` declares what it is as this app has to: a write into somebody else's item says so, a write into an
/// item of the caller's own does not. What was shared itself is its owner's to delete.
fn refused_undeclared(req: &Request, member: bool) -> Option<Reply> {
    let (id, session) = named(req);
    let writes = match req.method.as_str() {
        "PATCH" | "DELETE" => true,
        "GET" => false,
        _ => session.is_some() || req.route() == "POST /api/v1/uploads/init",
    };
    if !writes {
        return None;
    }
    let declared = req.header("x-beebeeb-capabilities").is_some_and(|all| all.contains("shared-write-v1"));
    let trash = req.method == "DELETE";
    match (member, declared) {
        (false, true) => Some(Reply::error(400, "not_somebody_elses_item")),
        (true, false) if trash => Some(Reply::error(409, "protected_folder")),
        (true, false) => Some(Reply::error(403, "shared_write_unsupported")),
        (true, true) if trash && id.is_some_and(|id| id == TEAM || id == NOTES) => {
            Some(Reply::error(403, "share_root"))
        }
        _ => None,
    }
}

/// The server's refusal of `req` on an item of `account`, before the account's own route answers it. `member`: the
/// caller is not the owner.
fn refused(account: &FakeAccount, kept: &Kept, req: &Request, member: bool) -> Option<Reply> {
    if let Some(refusal) = refused_undeclared(req, member) {
        return Some(refusal);
    }
    let body = req.json();
    let (id, session) = named(req);
    let protected = id.as_ref().is_some_and(|id| kept.protected.contains(id));
    if req.route() == "POST /api/v1/uploads/init" {
        let (version, ..) = account.item_state(id.as_deref()?)?;
        let stale = body["base_version_number"].as_i64().is_some_and(|base| base != i64::from(version));
        // A stale base is told first (`FakeAccount::upload_init`).
        return (!stale && protected && body["version_metadata_encrypted"].is_null())
            .then(|| Reply::error(400, "version_metadata_required"));
    }
    if let Some(session) = session.filter(|_| req.path.ends_with("/complete")) {
        let (file, name_at_init, _) = kept.sessions.get(&session)?;
        return (body["name_encrypted"].is_string() && account.stored_name(file) != *name_at_init)
            .then(|| Reply::error(409, "file_changed_during_upload"));
    }
    if req.method != "PATCH" {
        return None;
    }
    let keeps_metadata = req.header("x-beebeeb-capabilities").is_some_and(|all| all.contains("version-metadata-v1"));
    if body["name_encrypted"].is_string() && protected && !keeps_metadata {
        return Some(Reply::error(426, "client_upgrade_required"));
    }
    // A member moves an item only inside the share: never the shared item itself, never out of it.
    let to = body.get("parent_id").filter(|_| member)?;
    let shared_folder = |id: &str| [TEAM, OLD].contains(&id);
    let inside = id.is_some_and(|id| id != TEAM && id != NOTES) && to.as_str().is_some_and(shared_folder);
    (!inside).then(|| Reply::error(403, "forbidden"))
}

/// `req` as `account`'s own request, behind the server's checks.
fn answer(account: &FakeAccount, routes: &Handler, kept: &Mutex<Kept>, req: &Request, member: bool) -> Reply {
    let mut kept = kept.lock().unwrap();
    if let Some(refusal) = refused(account, &kept, req, member) {
        // A session that is refused for what its call declares is ended.
        if refusal.status == 403
            && let (_, Some(session)) = named(req)
        {
            kept.sessions.remove(&session);
        }
        return refusal;
    }
    let mut own = req.clone();
    own.headers.retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
    own.headers.push(("authorization".into(), format!("Bearer {}", account.session_token)));
    let reply = routes(&own);
    if reply.status != 200 {
        return reply;
    }
    let (id, session) = named(req);
    let sent_metadata = req.json()["version_metadata_encrypted"].is_string();
    if req.route() == "POST /api/v1/uploads/init" {
        let session = serde_json::from_slice::<Value>(&reply.body).unwrap()["upload_session_id"].clone();
        let id = id.expect("this client names the file");
        let name = account.stored_name(&id);
        kept.sessions.insert(session.as_str().unwrap().to_string(), (id, name, sent_metadata));
    } else if let Some((id, _, at_init)) = session
        .filter(|_| req.path.ends_with("/complete"))
        .and_then(|session| kept.sessions.remove(&session))
    {
        // The new current version is protected when it came with its metadata.
        if at_init || sent_metadata {
            kept.protected.insert(id);
        } else {
            kept.protected.remove(&id);
        }
    }
    match named(req) {
        (Some(id), _) if req.route() == format!("GET /api/v1/files/{id}") => {
            served_row(account, &id).map_or_else(|| Reply::error(404, "not_found"), Reply::ok)
        }
        _ => reply,
    }
}

/// What the server tells the member about the shares: `None`, a request about something else.
fn share_answer(
    owner: &FakeAccount,
    member: &FakeAccount,
    uploaded: Uploaded,
    keys: Keys,
    req: &Request,
) -> Option<Reply> {
    let route = req.route();
    let given = keys == Keys::Given;
    let own_record = uploaded == Uploaded::Protected;
    if route == "GET /api/v1/shares/invites/incoming" {
        if keys == Keys::NoAnswer {
            return Some(Reply::error(500, "internal"));
        }
        let private = opaque::derive_x25519_private(&MasterKey::from_bytes(owner.master_key));
        let sender = b64(&opaque::derive_x25519_public(&private));
        let invite = |invite: &str, id: &str, folder: bool, status: &str| {
            json!({
                "id": invite, "file_id": id, "status": status, "permission": "write", "can_reshare": false,
                "is_folder": folder, "is_folder_share": folder, "file_name_encrypted": owner.stored_name(id),
                "sender_email": owner.email, "sender_public_key": sender,
                "size_bytes": owner.item_state(id).map(|(_, _, size)| size),
            })
        };
        let mut team = invite(TEAM_INVITE, TEAM, true, "approved");
        team["encrypted_folder_key"] = json!(wrapped_for(owner, member, TEAM, &FOLDER_KEY));
        let mut notes = invite(NOTES_INVITE, NOTES, false, if given { "approved" } else { "claimed" });
        if given {
            notes["encrypted_file_key"] = json!(wrapped_for(owner, member, NOTES, key_of(owner, NOTES).as_bytes()));
        }
        return Some(Reply::ok(json!({ "invites": [team, notes] })));
    }
    if route == format!("GET /api/v1/shares/invites/{TEAM_INVITE}/folder-keys") {
        if keys == Keys::NoAnswer {
            return Some(Reply::error(500, "internal"));
        }
        let folder_key = FileKey::from_bytes(FOLDER_KEY);
        let listed = [TEAM, PLAN, OLD].into_iter().filter(|id| given || *id == TEAM).map(|id| {
            let (key, kind) = (key_of(owner, id), if id == PLAN { 1 } else { 2 });
            let wrap = if own_record {
                wrap_child_key(&folder_key, TEAM, id, kind, &key).unwrap()
            } else {
                encrypt_chunk_raw(&folder_key, key.as_bytes()).unwrap()
            };
            json!({ "file_id": id, "encrypted_file_key": b64(&wrap) })
        });
        return Some(Reply::ok(json!({ "keys": listed.collect::<Vec<_>>() })));
    }
    if route == "GET /api/v1/files" && req.query("shared_folder_id") == Some(TEAM) {
        let parent = req.query("parent_id").unwrap_or(TEAM);
        let rows = [PLAN, OLD].into_iter().filter_map(|id| served_row(owner, id));
        // The list of a shared folder does not name the parent.
        let children = rows.filter(|row| row["parent_id"] == parent).map(|mut row| {
            row.as_object_mut().unwrap().remove("parent_id");
            row
        });
        return Some(Reply::ok(json!({ "files": children.collect::<Vec<_>>(), "next_cursor": null })));
    }
    if own_record && route == format!("GET /api/v1/shared-folders/{TEAM}") {
        let wrapped = wrapped_for(owner, member, TEAM, &FOLDER_KEY);
        let record = json!({ "folder_id": TEAM, "key_version": 1, "role": "member", "wrapped_folder_key": wrapped });
        return Some(Reply::ok(record));
    }
    route.starts_with("GET /api/v1/shared-folders/").then(|| Reply::error(404, "not_found"))
}

impl SharedDrive {
    pub fn start(uploaded: Uploaded) -> Self {
        let account = |name: &str, phrase: &str| {
            Arc::new(FakeAccount::register(&format!("{name}@example.eu"), "an invented password", phrase).0)
        };
        let owner = account("owner", TEST_PHRASE);
        let member = account(
            "member",
            "legal winner thank year wave sausage worth useful legal winner thank yellow",
        );
        assert_ne!(owner.master_key, member.master_key);
        let (mut theirs, mut own) = (Kept::default(), Kept::default());
        owner.add_item(TEAM, None, "Team", true, 0);
        owner.add_item(OLD, Some(TEAM), "Old", true, 0);
        add_file(&owner, &mut theirs, PLAN, Some(TEAM), "plan.txt", uploaded);
        add_file(&owner, &mut theirs, NOTES, None, "notes.txt", uploaded);
        add_file(&member, &mut own, MINE, None, "mine.txt", uploaded);

        let keys = Arc::new(AtomicU8::new(Keys::Given as u8));
        let (owner_routes, member_routes) = (account_handler(owner.clone()), account_handler(member.clone()));
        let (theirs, own) = (Mutex::new(theirs), Mutex::new(own));
        let (a, b, told) = (owner.clone(), member.clone(), keys.clone());
        let api = FakeApi::start(Arc::new(move |req: &Request| {
            if req.bearer() != Some(b.session_token.as_str()) {
                return Reply::error(401, "unauthorized");
            }
            let told = match told.load(Ordering::SeqCst) {
                0 => Keys::Given,
                1 => Keys::NotYet,
                _ => Keys::NoAnswer,
            };
            if let Some(reply) = share_answer(&a, &b, uploaded, told, req) {
                return reply;
            }
            let of_the_owner = match named(req) {
                // A new item in the owner's folder is the owner's too.
                (Some(id), _) => {
                    let new_in = req.json()["parent_id"].as_str().filter(|_| req.method == "POST").map(str::to_string);
                    a.stored_name(&id).is_some()
                        || new_in.is_some_and(|folder| a.stored_name(&folder).is_some())
                        || theirs.lock().unwrap().sessions.values().any(|(file, ..)| *file == id)
                }
                (_, Some(session)) => theirs.lock().unwrap().sessions.contains_key(&session),
                _ => false,
            };
            if of_the_owner {
                answer(&a, &owner_routes, &theirs, req, true)
            } else {
                answer(&b, &member_routes, &own, req, false)
            }
        }));
        Self { api, owner, member, keys }
    }

    pub fn tell_keys(&self, keys: Keys) {
        self.keys.store(keys as u8, Ordering::SeqCst);
    }

    /// The requests so far that change something on the server.
    pub fn changes_sent(&self) -> Vec<String> {
        let mut routes = self.api.routes();
        routes.retain(|route| !route.starts_with("GET "));
        routes
    }

    /// The name and content of `id` as `account` opens them on the server with its own key for the item: for the
    /// owner, the key its shares wrap.
    pub fn opened_by(&self, account: &FakeAccount, id: &str) -> Result<(String, Vec<u8>), String> {
        let holder = if id == MINE { &self.member } else { &self.owner };
        let key = key_of(account, id);
        let name = holder.stored_name(id).expect("the item is on the server");
        let opened = decrypt_file_metadata_with_key(&key, &name).map_err(|e| format!("the name does not open: {e}"))?;
        let Some(frames) = holder.stored_frames(id) else {
            return Ok((opened.name, Vec::new()));
        };
        let mut reader = ChunkDecryptor::for_version_with_file_key(key, id, opened.chunk_format, opened.version);
        let mut content = Vec::new();
        for frame in frames {
            let chunk = reader.push_frame(&frame).map_err(|e| format!("the content does not open: {e}"))?;
            content.extend(chunk.data);
        }
        reader.finish().map_err(|e| format!("the content does not open: {e}"))?;
        Ok((opened.name, content))
    }
}
