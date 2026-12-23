//! The keys of what the owner adds to a folder that is shared already, stored for its members: the desktop side of the
//! web client's `owner-upload-key.ts`.
//!
//! [`EngineBridge::for_members`] decides at the person's own change, before it is queued, which shared folders it goes
//! into; [`EngineBridge::owe_member_keys`] writes that down (`state_db/share_keys.rs`, ids only) and
//! [`EngineBridge::store_owed_member_keys`] stores the keys once the server has the items, in batches. Nothing that the
//! server reports adds an item: no listing, no sync change and no move made elsewhere.

use super::*;
use crate::api_client::SHARED_KEYS_PER_CALL;
use crate::engine_bridge::{EngineBridge, error_http_status};
use crate::state_db::OwedShareKey;

/// Whether this app stores keys for members. Off: design 2275 (L15, option A) says that the desktop never does, and an
/// owner's new item says so ([`OWNER_ONLY_NOTICE`]). Turning it on is that design's decision, not this file's. With it
/// goes the expectation of `a14b_owner_write_into_a_shared_folder_stays_owner_only` and of
/// `review_p2_5_only_a_create_shows_the_owner_only_notice`.
const MEMBERS_GET_KEYS_FROM_HERE: bool = false;

/// The most folders a walk up goes through.
const MOST_FOLDERS_UP: usize = 256;
/// The most calls that store keys in one pass, those that look for the one refused item included.
const MOST_CALLS: usize = 40;
/// The most readings of one folder's stored keys in one pass.
const MOST_READINGS: usize = 3;
/// The most folders asked about in one look for shared ones.
const MOST_ASKED: usize = 50;
/// How long an item is tried after its first try.
const TRY_FOR_SECS: i64 = 7 * 24 * 60 * 60;
/// Between two passes while something is owed.
const BETWEEN_PASSES_SECS: i64 = 15;
/// Between two looks for folders this account shared on another device.
const LOOK_EVERY_SECS: i64 = 10 * 60;
/// Between two questions for the custody of one folder that had none.
const ASK_AGAIN_SECS: i64 = 60 * 60;

/// What the passes remember while the engine runs.
#[derive(Default)]
pub(crate) struct MemberKeyPasses {
    /// No pass before this second, and how many in a row could not end.
    next_at: i64,
    failures: u32,
    /// `(shared folder, folder in it)` whose stored key was read and is the folder's own.
    proven: HashSet<(String, String)>,
    /// Per shared folder: its stored keys are not read again before this second.
    read_again_at: HashMap<String, i64>,
    looked_at: Option<i64>,
    /// Folders without custody, and when they were asked.
    without: HashMap<String, i64>,
}

/// The shared folders an item goes into by the person's own change.
pub(crate) struct ForMembers {
    roots: Vec<String>,
    revision: u64,
}

impl ForMembers {
    pub(crate) fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }
}

/// How an item came into a shared folder.
#[derive(Clone, Copy)]
pub(crate) enum Added<'a> {
    Made,
    /// From this folder, with all that is in it.
    Moved { from: Option<&'a str> },
}

/// One item that can be stored: its id, its kind and the folder it is in.
struct Ready {
    owed: OwedShareKey,
    parent: String,
    kind: ItemKind,
}

/// What came of one call.
enum Stored {
    /// `true`: every key was new, so what is stored is what was sent.
    Done(bool),
    /// One or more of them are refused for good.
    Refused,
    /// The folder takes no keys.
    NoFolder,
}

impl EngineBridge {
    fn member_keys(&self) -> std::sync::MutexGuard<'_, MemberKeyPasses> {
        self.member_keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The shared folders of this account that `parent` is in, itself included, as the person sees them at this moment.
    /// `place`: the item's path as the person's own change named it. A shared folder counts only when its path is part of
    /// that path; without one (a change that names its folder by id only) only when the person made every folder between.
    pub(crate) fn for_members(&self, parent: Option<&str>, place: Option<&str>) -> ForMembers {
        let mut to = ForMembers {
            roots: Vec::new(),
            revision: self.db().account_revision(),
        };
        if MEMBERS_GET_KEYS_FROM_HERE && parent.is_some() {
            to.roots = self.shared_folders_above(parent, place).unwrap_or_default();
        }
        to
    }

    fn shared_folders_above(&self, parent: Option<&str>, place: Option<&str>) -> anyhow::Result<Vec<String>> {
        if self.db().place_of_new(parent)? != crate::state_db::PlaceOfNew::OwnDrive
            || place.is_some_and(|place| {
                crate::known_folder::backup_source_key_for_this_device(place.trim_matches('/')).is_some()
            })
        {
            return Ok(Vec::new());
        }
        let place = place.map(|place| place.trim_matches('/'));
        let mut roots = Vec::new();
        let mut own_so_far = true;
        let mut above = parent.map(str::to_string);
        for _ in 0..MOST_FOLDERS_UP {
            let Some(id) = above else { break };
            let Some(row) = self.db().get_file(&id)? else { break };
            if self.db().has_seen_folder_custody(&id)? {
                let path = row.path.trim_matches('/');
                let seen = match place {
                    Some(place) => !path.is_empty() && place.strip_prefix(path).is_some_and(|rest| rest.starts_with('/')),
                    None => own_so_far,
                };
                if seen {
                    roots.push(id.clone());
                }
            }
            own_so_far &= matches!(class_of(&id), Ok(ItemClass::Owner));
            above = row.parent_id;
        }
        Ok(roots)
    }

    /// The person's change of `item` is queued: its key, and of a folder that came from outside those of all in it, are
    /// owed to the folders of `to`. Never fails the change. Whether the item's key is owed.
    pub(crate) fn owe_member_keys(&self, to: &ForMembers, item: &str, added: Added<'_>) -> bool {
        if to.is_empty() || !matches!(class_of(item), Ok(ItemClass::Owner)) || self.is_request_row(item) {
            return false;
        }
        let made = matches!(added, Added::Made);
        let mut owed = false;
        for root in &to.roots {
            let written = self.db().owe_share_key(root, item, made, to.revision).and_then(|()| match added {
                Added::Moved { from } if !self.is_in_folder(from, root) => {
                    self.db().owe_share_keys_in(root, item, to.revision).map(|_| ())
                }
                _ => Ok(()),
            });
            match written {
                Ok(()) => owed = true,
                Err(e) => tracing::warn!(error = %e, "member keys: an item could not be noted"),
            }
        }
        if owed {
            // A new item does not wait for the pause of an earlier one that could not be stored.
            let mut passes = self.member_keys();
            if std::mem::take(&mut passes.failures) > 0 {
                passes.next_at = 0;
            }
        }
        owed
    }

    /// The item of this create was made by the queue, not by the person: its key is owed to nobody.
    pub(crate) fn owe_no_member_key(&self, created: &crate::engine_bridge::FinderWriteOutcome) {
        let crate::engine_bridge::FinderWriteOutcome::Queued { file_id: Some(id), .. } = created else {
            return;
        };
        for root in self.db().roots_owed_share_keys().unwrap_or_default() {
            if let Err(e) = self.db().forget_owed_share_keys(&root, [id.as_str()]) {
                tracing::warn!(error = %e, "member keys: the noted items could not be read");
            }
        }
    }

    /// Whether `folder` is `root` or in it, by the rows.
    fn is_in_folder(&self, folder: Option<&str>, root: &str) -> bool {
        self.way_up(folder, root) != WayUp::Elsewhere
    }

    fn way_up(&self, folder: Option<&str>, root: &str) -> WayUp {
        let mut above = folder.map(str::to_string);
        let mut waits = false;
        for _ in 0..MOST_FOLDERS_UP {
            let Some(id) = above else { break };
            if id == root {
                return if waits { WayUp::Waits } else { WayUp::Inside };
            }
            waits |= self.db().has_queued_change(&id).unwrap_or(true);
            above = self.db().get_file(&id).ok().flatten().and_then(|row| row.parent_id);
        }
        WayUp::Elsewhere
    }

    /// Stores what is owed, as far as the server has the items. A pass that could not end is tried again after a wait
    /// that doubles, up to an hour. Never ends the tick, and no upload waits for it or is repeated by it.
    pub(super) async fn store_owed_member_keys(&self, now: i64) {
        if !MEMBERS_GET_KEYS_FROM_HERE {
            return;
        }
        self.look_for_own_shared_folders(now).await;
        let next_at = self.member_keys().next_at;
        // A time further ahead than the longest wait was written before the clock was set back.
        if now < next_at && next_at <= now.saturating_add(ASK_AGAIN_SECS) {
            return;
        }
        let mut ended = true;
        let mut any = false;
        match self.db().roots_owed_share_keys() {
            Ok(roots) => {
                any = !roots.is_empty();
                for root in roots {
                    if self.is_stopping() {
                        return;
                    }
                    match self.store_owed_keys_of(&root, now).await {
                        Ok(all) => ended &= all,
                        Err(e) => {
                            // The class of the failure only: its text can name the folder.
                            tracing::info!(status = error_http_status(&e).unwrap_or(0), "member keys: tried again later");
                            ended = false;
                        }
                    }
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "member keys: the noted items could not be read");
                ended = false;
            }
        }
        let mut passes = self.member_keys();
        if ended {
            passes.failures = 0;
            // Many new files go in few calls: those that land in between wait for the next pass.
            passes.next_at = if any { now.saturating_add(BETWEEN_PASSES_SECS) } else { 0 };
        } else {
            passes.next_at = now.saturating_add((30_i64 << passes.failures.min(7)).min(ASK_AGAIN_SECS));
            passes.failures = passes.failures.saturating_add(1);
        }
    }

    /// `true`: nothing of `root` waits for more than its own upload.
    async fn store_owed_keys_of(&self, root: &str, now: i64) -> anyhow::Result<bool> {
        let owed = self.db().owed_share_keys(root)?;
        if owed.is_empty() {
            return Ok(true);
        }
        let scope = self.owner_key_scope();
        let stored = self.store_these(&scope, root, owed, now).await;
        // An answer that says no counts as a try. No connection, no session and too many calls do not.
        if let Err(error) = &stored
            && (shared_folder_key_unavailable(error)
                || error_http_status(error).is_some_and(|status| matches!(status, 400 | 402..=428)))
        {
            scope.check()?;
            self.wait_or_forget(root, &self.db().owed_share_keys(root)?, now)?;
        }
        stored
    }

    async fn store_these(
        &self,
        scope: &AccountScope<'_>,
        root: &str,
        owed: Vec<OwedShareKey>,
        now: i64,
    ) -> anyhow::Result<bool> {
        let folder_key = self
            .shared_folder_custody_key_in(root, &PassInvites::default())
            .await?;
        let mut waiting = Vec::new();
        let mut not_here = Vec::new();
        let mut ways: HashMap<String, WayUp> = HashMap::new();
        for owed in owed {
            // An item without a row was deleted; one of somebody else keeps its own key.
            let row = self.db().get_file(&owed.item)?;
            let Some(row) = row.filter(|_| matches!(class_of(&owed.item), Ok(ItemClass::Owner))) else {
                self.db().forget_owed_share_keys(root, [owed.item.as_str()])?;
                continue;
            };
            let Some(parent) = row.parent_id else {
                not_here.push(owed);
                continue;
            };
            let way = *ways
                .entry(parent.clone())
                .or_insert_with(|| self.way_up(Some(&parent), root));
            match way {
                WayUp::Inside if row.status != crate::state_db::FileStatus::Trashing => {
                    let kind = match row.item_kind {
                        crate::state_db::ItemKind::Folder => ItemKind::Folder,
                        _ => ItemKind::File,
                    };
                    waiting.push(Ready { owed, parent, kind });
                }
                // The folder it is in is sent first; the queue says when.
                WayUp::Waits => {}
                _ => not_here.push(owed),
            }
        }
        let mut calls = MOST_CALLS;
        let mut readings = MOST_READINGS;
        loop {
            let (ready, rest): (Vec<_>, Vec<_>) = {
                let passes = self.member_keys();
                waiting.into_iter().partition(|item| {
                    item.parent == root || passes.proven.contains(&(root.to_string(), item.parent.clone()))
                })
            };
            waiting = rest;
            if !ready.is_empty() {
                let left = self.store_ready(scope, root, &folder_key, ready, &mut calls).await?;
                let Some(left) = left else {
                    // The folder takes no keys: nothing of it is tried again.
                    self.db().forget_all_owed_share_keys(root)?;
                    tracing::info!("member keys: the shared folder takes none");
                    return Ok(true);
                };
                not_here.extend(left);
                if calls == 0 {
                    break;
                }
                continue;
            }
            // Folders whose own key is still owed are stored with the next round, not looked for.
            let own: HashSet<&str> = waiting.iter().map(|item| item.owed.item.as_str()).collect();
            let wanted: HashSet<String> = waiting
                .iter()
                .filter(|item| !own.contains(item.parent.as_str()))
                .map(|item| item.parent.clone())
                .collect();
            if wanted.is_empty() || readings == 0 || !self.prove_folders(scope, root, &folder_key, wanted, now).await? {
                break;
            }
            readings -= 1;
        }
        let all = waiting.is_empty() && not_here.is_empty();
        not_here.extend(waiting.into_iter().map(|item| item.owed));
        self.wait_or_forget(root, &not_here, now)?;
        Ok(all)
    }

    /// The items stay owed for [`TRY_FOR_SECS`] from their first try.
    fn wait_or_forget(&self, root: &str, items: &[OwedShareKey], now: i64) -> anyhow::Result<()> {
        let (over, waits): (Vec<_>, Vec<_>) = items.iter().partition(|owed| {
            owed.first_try
                .is_some_and(|first| now.saturating_sub(first) > TRY_FOR_SECS)
        });
        let ids = |items: Vec<&'_ OwedShareKey>| items.into_iter().map(|owed| owed.item.clone()).collect::<Vec<_>>();
        let (over, waits) = (ids(over), ids(waits));
        self.db().forget_owed_share_keys(root, over.iter().map(String::as_str))?;
        self.db()
            .note_owed_share_keys_tried(root, waits.iter().map(String::as_str), now)?;
        Ok(())
    }

    /// Stores the keys of `items`, whose folders are proven. What could not be tried, or has no key that can be proven
    /// yet, comes back; `None`: the folder takes no keys.
    async fn store_ready(
        &self,
        scope: &AccountScope<'_>,
        root: &str,
        folder_key: &FileKey,
        items: Vec<Ready>,
        calls: &mut usize,
    ) -> anyhow::Result<Option<Vec<OwedShareKey>>> {
        let master = MasterKey::from_bytes(*scope.api.master_key());
        let mut left = Vec::new();
        let mut sealed = Vec::with_capacity(items.len());
        for item in items {
            let Some(key) = self.provable_key(&master, &item.owed.item, item.kind, item.owed.made_here)? else {
                left.push(item.owed);
                continue;
            };
            let wrapped = keys::wrap_child_key(folder_key, root, &item.owed.item, item.kind.as_u8(), &key)?;
            sealed.push(((item.owed.item.clone(), STANDARD.encode(wrapped)), item));
        }
        let mut stack: Vec<Vec<((String, String), Ready)>> = Vec::new();
        while !sealed.is_empty() {
            let rest = sealed.split_off(sealed.len().min(SHARED_KEYS_PER_CALL));
            stack.push(std::mem::replace(&mut sealed, rest));
        }
        stack.reverse();
        let mut stored = 0;
        while let Some(mut batch) = stack.pop() {
            if *calls == 0 {
                left.extend(batch.into_iter().map(|(_, item)| item.owed));
                continue;
            }
            *calls -= 1;
            scope.check()?;
            let body: Vec<(String, String)> = batch.iter().map(|(entry, _)| entry.clone()).collect();
            let answer = answer_of(scope.api.publish_shared_folder_keys(root, &body).await, body.len());
            scope.check()?;
            match answer? {
                Stored::Done(all_new) => {
                    stored += batch.len();
                    self.db()
                        .forget_owed_share_keys(root, batch.iter().map(|(_, item)| item.owed.item.as_str()))?;
                    if all_new {
                        let folders = batch.into_iter().filter(|(_, item)| item.kind == ItemKind::Folder);
                        let mut passes = self.member_keys();
                        passes
                            .proven
                            .extend(folders.map(|(_, item)| (root.to_string(), item.owed.item)));
                    }
                }
                // The server refuses all for one that is not in the folder any more: the halves find it.
                Stored::Refused if batch.len() > 1 => {
                    let second = batch.split_off(batch.len() / 2);
                    stack.push(second);
                    stack.push(batch);
                }
                Stored::Refused => self
                    .db()
                    .forget_owed_share_keys(root, batch.iter().map(|(_, item)| item.owed.item.as_str()))?,
                Stored::NoFolder => return Ok(None),
            }
        }
        if stored > 0 {
            tracing::info!(count = stored, "member keys: stored");
        }
        Ok(Some(left))
    }

    /// The key of an own item, only when it opens the item's encrypted name. An item made on this device has the key of
    /// its id also before the server's list named it. `None`: not known here, or a name that proves nothing.
    fn provable_key(
        &self,
        master: &MasterKey,
        id: &str,
        kind: ItemKind,
        made_here: bool,
    ) -> anyhow::Result<Option<FileKey>> {
        if class_of(id)? != ItemClass::Owner || self.is_request_row(id) {
            return Ok(None);
        }
        let Some(record) = self.db().get_owned_key_record(id)? else {
            return Ok(made_here.then(|| beebeeb_core::kdf::derive_file_key(master, id.as_bytes())));
        };
        if record.blocked_fingerprint.is_some() || !record.name_encrypted.starts_with('{') {
            return Ok(None);
        }
        let resolved = keys::resolve_owned_key(master, id, kind, None, None, &record.name_encrypted, None);
        Ok(resolved.ok().and_then(|resolved| {
            let proven = matches!(
                resolved.origin,
                keys::KeyOrigin::Derived | keys::KeyOrigin::DerivedBinary
            ) && authenticate(&resolved.key, &record.name_encrypted).is_ok();
            proven.then_some(resolved.key)
        }))
    }

    /// Reads the keys stored for `root` until all of `wanted` were met, and remembers the folders whose stored key is
    /// their own. `false`: none more are proven. A long list is read again after a longer wait.
    async fn prove_folders(
        &self,
        scope: &AccountScope<'_>,
        root: &str,
        folder_key: &FileKey,
        mut wanted: HashSet<String>,
        now: i64,
    ) -> anyhow::Result<bool> {
        let wait_until = self.member_keys().read_again_at.get(root).copied().unwrap_or(0);
        if now < wait_until && wait_until <= now.saturating_add(ASK_AGAIN_SECS) {
            return Ok(false);
        }
        let master = MasterKey::from_bytes(*scope.api.master_key());
        let mut proven = false;
        let mut pages = 0_i64;
        let mut cursor: Option<String> = None;
        let mut seen = HashSet::new();
        loop {
            scope.check()?;
            let page = scope.api.get_shared_folder_keys(root, cursor.as_deref()).await?;
            scope.check()?;
            pages += 1;
            for entry in page["keys"].as_array().into_iter().flatten() {
                let Some(id) = entry["file_id"].as_str() else { continue };
                if !wanted.remove(id) {
                    continue;
                }
                let Some(wrap) = normalize_wrap(&entry["encrypted_file_key"]).ok().flatten() else {
                    continue;
                };
                let Some(key) = self.folder_key_to_compare(&master, id, root, folder_key, &wrap)? else {
                    continue;
                };
                if keys::child_wrap_matches(folder_key, root, id, ItemKind::Folder.as_u8(), &wrap, &key) {
                    self.member_keys().proven.insert((root.to_string(), id.to_string()));
                    proven = true;
                }
            }
            match page["next_cursor"].as_str() {
                Some(next) if !wanted.is_empty() && seen.insert(next.to_string()) => cursor = Some(next.to_string()),
                _ => break,
            }
        }
        if !wanted.is_empty() {
            let wait = (pages * 10).clamp(60, ASK_AGAIN_SECS);
            self.member_keys()
                .read_again_at
                .insert(root.to_string(), now.saturating_add(wait));
        }
        Ok(proven)
    }

    /// The key the folder `id` has by this device's own knowledge: derived for an own folder; for one that somebody else
    /// made, the adopted key or the stored one, when it opens the folder's name.
    fn folder_key_to_compare(
        &self,
        master: &MasterKey,
        id: &str,
        root: &str,
        folder_key: &FileKey,
        wrap: &[u8],
    ) -> anyhow::Result<Option<FileKey>> {
        if class_of(id)? == ItemClass::Owner {
            return self.provable_key(master, id, ItemKind::Folder, false);
        }
        let Some(record) = self.db().get_owned_key_record(id)? else {
            return Ok(None);
        };
        let stored = FolderWrap {
            shared_folder_id: root,
            kind: ItemKind::Folder.as_u8(),
            folder_key,
            wrapped_key: wrap,
        };
        let resolved = keys::resolve_owned_key(
            master,
            id,
            ItemKind::Folder,
            record.owner_wrap.as_deref(),
            Some(stored),
            &record.name_encrypted,
            None,
        );
        Ok(resolved
            .ok()
            .filter(|resolved| authenticate(&resolved.key, &record.name_encrypted).is_ok())
            .map(|resolved| resolved.key))
    }

    /// Learns which of the account's folders were shared on another device, from the one list of the invites it sent and
    /// a folder's custody record. Reads only.
    async fn look_for_own_shared_folders(&self, now: i64) {
        {
            let mut passes = self.member_keys();
            if passes
                .looked_at
                .is_some_and(|at| now >= at && now.saturating_sub(at) < LOOK_EVERY_SECS)
            {
                return;
            }
            passes.looked_at = Some(now);
        }
        if let Err(e) = self.learn_own_shared_folders(now).await {
            tracing::debug!(status = error_http_status(&e).unwrap_or(0), "member keys: shared folders not read");
        }
    }

    async fn learn_own_shared_folders(&self, now: i64) -> anyhow::Result<()> {
        let scope = self.owner_key_scope();
        let body = scope.api.sent_folder_invites().await?;
        scope.check()?;
        let folders: std::collections::BTreeSet<&str> = body["invites"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|invite| invite["is_folder_share"] == true)
            .filter_map(|invite| invite["file_id"].as_str())
            .collect();
        let mut asked = 0;
        for id in folders {
            let lately = self
                .member_keys()
                .without
                .get(id)
                .is_some_and(|at| now >= *at && now.saturating_sub(*at) < ASK_AGAIN_SECS);
            if lately || asked >= MOST_ASKED || self.db().has_seen_folder_custody(id)? || self.db().get_file(id)?.is_none() {
                continue;
            }
            asked += 1;
            let custody = scope.api.get_shared_folder(id).await;
            scope.check()?;
            let opens = match custody {
                Ok(row) => {
                    let master = MasterKey::from_bytes(*scope.api.master_key());
                    normalize_wrap(&row["owner_wrapped_folder_key"])
                        .ok()
                        .flatten()
                        .is_some_and(|wrap| keys::unwrap_folder_custody(&master, id, &wrap).is_ok())
                }
                Err(error) if custody_absent(&error) => false,
                Err(error) => return Err(error),
            };
            if opens {
                scope.remember_custody(id)?;
            } else {
                self.member_keys().without.insert(id.to_string(), now);
            }
        }
        Ok(())
    }
}

/// Where a folder is, seen from a shared folder.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WayUp {
    Inside,
    /// Inside, but a folder on the way has a change that was not sent yet.
    Waits,
    Elsewhere,
}

/// What an answer to a call that stores `sent` keys means. An error is one that can pass: no connection, no session, a
/// frozen account or an open bill, a busy folder, too many calls, a fault of the server.
fn answer_of(answer: anyhow::Result<usize>, sent: usize) -> anyhow::Result<Stored> {
    let error = match answer {
        Ok(new) => return Ok(Stored::Done(new >= sent)),
        Err(error) => error,
    };
    if custody_absent(&error) {
        return Ok(Stored::NoFolder);
    }
    match error_http_status(&error) {
        Some(401 | 402 | 403 | 408 | 409 | 423 | 425 | 429) => Err(error),
        Some(400..=499) => Ok(Stored::Refused),
        _ => Err(error),
    }
}
