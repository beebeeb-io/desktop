//! Notes which keys of what the owner adds to a folder that is shared already are owed to its members: the desktop
//! side of the web client's `owner-upload-key.ts`, up to the question.
//!
//! [`EngineBridge::for_members`] decides at the person's own change, before it is queued, which shared folders it goes
//! into, and [`EngineBridge::owe_member_keys`] writes that down (`state_db/share_keys.rs`, ids only). What was there
//! already, or came from the web, a phone or another computer, is noted by comparing the folder with the keys it holds
//! ([`EngineBridge::look_for_own_shared_folders`]). Nothing here sends a key: what is owed is only noted, and the window
//! (`crate::app::shares_api::files_only_yours`) asks and shares exactly what it showed
//! (`crate::app::shares_api::share_these`).
//!
//! The hooks of the person's own changes (create, move, upload) are in `engine_bridge/finder_create.rs`,
//! `engine_bridge/finder_edit.rs` and `engine_bridge/upload.rs`.

use super::*;
use crate::engine_bridge::{EngineBridge, error_http_status};

/// The most folders a walk up goes through.
pub(super) const MOST_FOLDERS_UP: usize = 256;
/// The most folders asked about in one look for shared ones, and the most compared in one.
const MOST_ASKED: usize = 50;
/// Between two looks for folders this account shared on another device.
const LOOK_EVERY_SECS: i64 = 10 * 60;
/// After a pass that did not read everything.
const LOOK_AGAIN_SECS: i64 = 60;
/// Between two questions for the custody of one folder that had none, and between two comparisons of one folder.
const ASK_AGAIN_SECS: i64 = 60 * 60;
/// What changed this short ago is not compared yet: the device that sent it may still be storing its key.
const SETTLES_IN_SECS: i64 = 10 * 60;
/// What changed then is settled: `owe_what_was_there` takes what is older than [`SETTLES_IN_SECS`].
const AGAIN_AFTER_SECS: i64 = SETTLES_IN_SECS + 1;

/// What the passes remember while the engine runs.
#[derive(Default)]
pub(crate) struct MemberKeyPasses {
    /// The last pass that read everything.
    looked_at: Option<i64>,
    /// The last pass that did not.
    failed_at: Option<i64>,
    /// Folders whose custody was not there or did not open, and when they were asked.
    without: HashMap<String, i64>,
    /// Folders whose content was compared with the keys they hold, and when.
    compared: HashMap<String, i64>,
    /// Folders that are compared again before their hour is over, and from when: something in them had not settled yet, or
    /// the pull brought something for them.
    again: HashMap<String, i64>,
    /// Something was noted that the windows have not been told of ([`EngineBridge::take_noted_for_members`]).
    noted: bool,
    /// The engine's own tests count requests: only a test about these passes has them.
    #[cfg(test)]
    pub(crate) in_this_test: bool,
}

impl MemberKeyPasses {
    /// `root` is compared again from `due` on, or from before that when it was to be already.
    fn compare_again(&mut self, root: &str, due: i64) {
        let at = self.again.entry(root.to_string()).or_insert(due);
        *at = (*at).min(due);
    }

    fn is_due_again(&self, root: &str, now: i64) -> bool {
        self.again.get(root).is_some_and(|due| *due <= now)
    }
}

/// One comparison of the shared folder `root`. Dropped before its end (the step it ran beside ended), the folder is due
/// again at once.
struct Halfway<'a> {
    bridge: &'a EngineBridge,
    root: &'a str,
    now: i64,
}

impl Drop for Halfway<'_> {
    fn drop(&mut self) {
        self.bridge.member_keys().compare_again(self.root, self.now);
    }
}

/// Whether what was done `at` is less than [`ASK_AGAIN_SECS`] ago.
fn lately(at: Option<&i64>, now: i64) -> bool {
    at.is_some_and(|at| now >= *at && now.saturating_sub(*at) < ASK_AGAIN_SECS)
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

impl EngineBridge {
    fn member_keys(&self) -> std::sync::MutexGuard<'_, MemberKeyPasses> {
        self.member_keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The shared folders of this account that `parent` is in, itself included, as the person sees them at this moment.
    /// `place`: the item's path as the person's own change named it. A shared folder counts only when its path is part of
    /// that path; without one (a change that names its folder by id only) every shared folder above counts, since the
    /// person chose that folder itself.
    pub(crate) fn for_members(&self, parent: Option<&str>, place: Option<&str>) -> ForMembers {
        let roots = if parent.is_some() {
            self.shared_folders_above(parent, place).unwrap_or_default()
        } else {
            Vec::new()
        };
        ForMembers {
            roots,
            revision: self.db().account_revision(),
        }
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
        let mut above = parent.map(str::to_string);
        for _ in 0..MOST_FOLDERS_UP {
            let Some(id) = above else { break };
            let Some(row) = self.db().get_file(&id)? else { break };
            if self.db().has_seen_folder_custody(&id)? {
                let path = row.path.trim_matches('/');
                let seen = match place {
                    Some(place) => !path.is_empty() && place.strip_prefix(path).is_some_and(|rest| rest.starts_with('/')),
                    None => true,
                };
                if seen {
                    roots.push(id.clone());
                }
            }
            above = row.parent_id;
        }
        Ok(roots)
    }

    /// The person changes `item`, noted before the change is queued so that no crash between the two loses it: its key,
    /// and of a folder that came from outside those of all in it, are owed to the folders of `to`. An item with another
    /// person's id has no own note, what is in it does; one that was never sent has, since it is sent as an own item and
    /// the note follows its new id. A note of a change that was refused after all names an item
    /// outside the folder and asks nothing. Never fails the change. Returns whether the item's key is owed. Only noted: the
    /// window sends (`crate::app::shares_api::share_these`), never this.
    pub(crate) fn owe_member_keys(&self, to: &ForMembers, item: &str, added: Added<'_>) -> bool {
        if to.is_empty() {
            return false;
        }
        let own = (matches!(class_of(item), Ok(ItemClass::Owner)) || self.db().create_is_queued(item).unwrap_or(false))
            && !self.is_request_row(item);
        let made = matches!(added, Added::Made);
        let mut owed = false;
        for root in &to.roots {
            if let Added::Moved { from } = added
                && self.is_in_folder(from, root)
            {
                continue;
            }
            let noted = if own {
                self.db().owe_share_key(root, item, made, to.revision)
            } else {
                Ok(())
            };
            let written = noted.and_then(|()| match added {
                Added::Moved { .. } => self.db().owe_share_keys_in(root, item, to.revision).map(|_| ()),
                _ => Ok(()),
            });
            match written {
                Ok(()) => owed |= own,
                Err(e) => tracing::warn!(error = %e, "member keys: an item could not be noted"),
            }
        }
        owed
    }

    /// The item of this create was made by the queue, not by the person: it is not asked about. It stays noted, as
    /// answered "Not now", so that a later invitation or link leaves it out.
    pub(crate) fn owe_no_member_key(&self, created: &crate::engine_bridge::FinderWriteOutcome) {
        let crate::engine_bridge::FinderWriteOutcome::Queued { file_id: Some(id), .. } = created else {
            return;
        };
        for root in self.db().roots_owed_share_keys().unwrap_or_default() {
            let written = self.db().owed_share_key_ids(&root).and_then(|owed| {
                if owed.contains(id) {
                    self.db()
                        .waive_owed_share_keys(&root, [id.as_str()], chrono::Utc::now().timestamp())?;
                }
                Ok(())
            });
            if let Err(e) = written {
                tracing::warn!(error = %e, "member keys: the noted items could not be read");
            }
        }
    }

    /// Whether `folder` is `root` or in it, by the rows.
    fn is_in_folder(&self, folder: Option<&str>, root: &str) -> bool {
        let mut above = folder.map(str::to_string);
        for _ in 0..MOST_FOLDERS_UP {
            let Some(id) = above else { break };
            if id == root {
                return true;
            }
            above = self.db().get_file(&id).ok().flatten().and_then(|row| row.parent_id);
        }
        false
    }

    /// Learns which of the account's folders were shared on another device, from the one list of the invites it sent
    /// and of its folder links, and a folder's custody record. A folder without one gets it (`upgrade.rs`); that is
    /// all this writes to the service, and nobody gets an item through it. Then notes what those folders hold no key of.
    pub(super) async fn look_for_own_shared_folders(&self, now: i64) {
        #[cfg(test)]
        if !self.member_keys().in_this_test {
            return;
        }
        {
            let passes = self.member_keys();
            let within = |at: Option<i64>, secs| at.is_some_and(|at| now >= at && now.saturating_sub(at) < secs);
            let again = passes.again.values().any(|due| *due <= now);
            if (within(passes.looked_at, LOOK_EVERY_SECS) && !again) || within(passes.failed_at, LOOK_AGAIN_SECS) {
                return;
            }
        }
        let read = self.learn_own_shared_folders(now).await;
        {
            let mut passes = self.member_keys();
            match read {
                Ok(()) => {
                    (passes.looked_at, passes.failed_at) = (Some(now), None);
                    // A folder that is not shared any more is not asked for again.
                    passes.again.retain(|_, due| *due > now);
                }
                Err(_) => passes.failed_at = Some(now),
            }
        }
        if let Err(e) = read {
            tracing::debug!(status = error_http_status(&e).unwrap_or(0), "member keys: shared folders not read");
        }
    }

    async fn learn_own_shared_folders(&self, now: i64) -> anyhow::Result<()> {
        let scope = self.owner_key_scope();
        let body = scope.api.sent_folder_invites().await?;
        scope.check()?;
        let mut folders: std::collections::BTreeSet<String> = body["invites"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|invite| invite["is_folder_share"] == true)
            .filter_map(|invite| invite["file_id"].as_str().map(str::to_string))
            .collect();
        // What could not be read makes the pass incomplete, not shorter: the other folders are still asked about.
        let mut missed = None;
        match scope.api.own_folder_links().await {
            Ok(links) => folders.extend(
                links["links"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|link| link["folder_id"].as_str().map(str::to_string)),
            ),
            // Not on for this account (501): it has no folder links.
            Err(error) if error_http_status(&error) == Some(501) => {}
            Err(error) => missed = Some(error),
        }
        let mut asked = 0;
        for id in &folders {
            if lately(self.member_keys().without.get(id), now)
                || self.db().has_seen_folder_custody(id)?
                || self.db().get_file(id)?.is_none()
            {
                continue;
            }
            if asked >= MOST_ASKED {
                missed.get_or_insert_with(|| anyhow::anyhow!("more folders to ask about"));
                break;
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
                Err(error) if custody_absent(&error) => match self.give_folder_its_record(&scope, id, &body).await {
                    Ok(given) => given,
                    Err(error) => {
                        missed.get_or_insert(error);
                        continue;
                    }
                },
                Err(error) => {
                    missed.get_or_insert(error);
                    continue;
                }
            };
            if opens {
                scope.remember_custody(id)?;
            } else {
                self.member_keys().without.insert(id.clone(), now);
            }
        }
        let mut looked = 0;
        for id in &folders {
            let skip = {
                let passes = self.member_keys();
                lately(passes.compared.get(id), now) && !passes.is_due_again(id, now)
            };
            if skip
                || !self.db().has_seen_folder_custody(id)?
                || self
                    .db()
                    .get_file(id)?
                    .is_none_or(|row| row.status == crate::state_db::FileStatus::Trashing)
            {
                continue;
            }
            if looked >= MOST_ASKED {
                missed.get_or_insert_with(|| anyhow::anyhow!("more folders to compare"));
                break;
            }
            looked += 1;
            // What the pull brings from here on asks for the next one.
            self.member_keys().again.remove(id);
            let halfway = Halfway { bridge: self, root: id, now };
            let compared = self.owe_what_was_there(&scope, id, now).await;
            std::mem::forget(halfway);
            scope.check()?;
            match compared {
                Err(error) if !custody_absent(&error) => {
                    missed.get_or_insert(error);
                    self.member_keys().compare_again(id, now);
                }
                // The service has no list of keys for this folder: there is nothing to compare with.
                Err(_) => {
                    self.member_keys().compared.insert(id.clone(), now);
                }
                Ok(newest) => {
                    let mut passes = self.member_keys();
                    passes.compared.insert(id.clone(), now);
                    if let Some(at) = newest {
                        passes.compare_again(id, at + AGAIN_AFTER_SECS);
                    }
                }
            }
        }
        missed.map_or(Ok(()), Err)
    }

    /// Notes the account's own items in the shared folder `root` that the folder holds no key of. One that is noted
    /// already stays as it is, its answer too, so the person is asked once about each. Returns when the youngest thing
    /// that has not settled yet changed; `None`: everything was compared.
    async fn owe_what_was_there(
        &self,
        scope: &AccountScope<'_>,
        root: &str,
        now: i64,
    ) -> anyhow::Result<Option<i64>> {
        let revision = self.db().account_revision();
        let stored = scope.inventory(root).await?;
        scope.check()?;
        let stored: HashSet<&str> = stored.iter().filter_map(|key| key["file_id"].as_str()).collect();
        let mut there = self.db().own_items_in(root)?;
        there.retain(|(id, _)| {
            !stored.contains(id.as_str()) && matches!(class_of(id), Ok(ItemClass::Owner)) && !self.is_request_row(id)
        });
        let before = now.saturating_sub(SETTLES_IN_SECS);
        let (settled, settling): (Vec<_>, Vec<_>) = there.into_iter().partition(|(_, at)| *at < before);
        if !settled.is_empty() {
            let noted = self
                .db()
                .owe_left_out_share_keys(root, settled.iter().map(|(id, _)| id.as_str()), revision)?;
            self.member_keys().noted |= noted > 0;
        }
        // Never later than now: a clock here that is behind the server's does not put the next comparison off.
        Ok(settling.into_iter().map(|(_, at)| at.min(now)).max())
    }

    /// Whether a look noted something since this was asked last: the windows read their lists again then, and the question
    /// comes also when nothing else changes.
    pub(crate) fn take_noted_for_members(&self) -> bool {
        std::mem::take(&mut self.member_keys().noted)
    }

    /// The pull brought these items: a shared folder they are in, and that was compared already, is compared again once they
    /// have settled. A folder not compared in this run needs no word: its first comparison is still to come.
    pub(crate) fn note_pulled_for_members(&self, items: &[String], now: i64) {
        let compared: HashSet<String> = self.member_keys().compared.keys().cloned().collect();
        if compared.is_empty() || items.is_empty() {
            return;
        }
        let mut climbed = HashSet::new();
        let mut roots = HashSet::new();
        for item in items {
            let Ok(Some(row)) = self.db().get_file(item) else { continue };
            if row.status == crate::state_db::FileStatus::Trashing {
                continue;
            }
            let mut above = row.parent_id;
            for _ in 0..MOST_FOLDERS_UP {
                let Some(id) = above else { break };
                if !climbed.insert(id.clone()) {
                    break;
                }
                above = self.db().get_file(&id).ok().flatten().and_then(|row| row.parent_id);
                if compared.contains(&id) {
                    roots.insert(id);
                }
            }
        }
        let mut passes = self.member_keys();
        for root in &roots {
            passes.compare_again(root, now + AGAIN_AFTER_SECS);
        }
    }

    /// Beside a step: the shared folders are looked at under the tick's own rules. The search index of a shared folder is
    /// left to the tick: making it anew reads the whole folder, and the next pull beside the step would wait for that. May
    /// be given up at any point. `true`: something was noted for the person to be asked about, and the windows read their
    /// lists again then, not after the step.
    pub(crate) async fn maintain_members_after_a_pull_beside(&self, now: i64) -> bool {
        self.look_for_own_shared_folders(now).await;
        self.take_noted_for_members()
    }
}

/// The key of an own item, only when it opens the item's encrypted name. An item made on this device has the key of
/// its id also before the server's list named it. `None`: not known here, or a name that proves nothing.
pub(crate) fn provable_key(
    db: &StateDb,
    master: &MasterKey,
    id: &str,
    kind: ItemKind,
    made_here: bool,
) -> anyhow::Result<Option<FileKey>> {
    if class_of(id)? != ItemClass::Owner {
        return Ok(None);
    }
    let Some(record) = db.get_owned_key_record(id)? else {
        return Ok(made_here.then(|| beebeeb_core::kdf::derive_file_key(master, id.as_bytes())));
    };
    if record.request_row || record.blocked_fingerprint.is_some() || !record.name_encrypted.starts_with('{') {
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

#[cfg(test)]
mod beside_tests {
    /// A pull beside a step that hangs: a noted item is taken for the windows while the step still runs, and the
    /// step's end does not ask for it a second time.
    #[tokio::test]
    async fn a_noted_item_is_asked_about_while_a_step_hangs() {
        let dir = tempfile::tempdir().unwrap();
        let db = std::sync::Arc::new(crate::state_db::StateDb::open(dir.path().join("state.db")).unwrap());
        let api =
            std::sync::Arc::new(crate::api_client::ApiClient::new("https://api.beebeeb.io".into(), "token".into(), [17u8; 32]));
        let bridge = crate::engine_bridge::EngineBridge::new(&crate::identity::TEST, db, api);
        bridge.member_keys().noted = true;
        let mut step = std::future::pending::<()>();
        let noted = tokio::select! {
            _ = &mut step => unreachable!("the step hangs"),
            noted = bridge.maintain_members_after_a_pull_beside(0) => noted,
        };
        assert!(noted, "noted is taken while the step still hangs");
        assert!(!bridge.take_noted_for_members(), "asked about once, not again at the step's end");
    }

    /// A comparison that is given up halfway is due again at once.
    #[test]
    fn a_comparison_given_up_halfway_is_due_again() {
        let dir = tempfile::tempdir().unwrap();
        let db = std::sync::Arc::new(crate::state_db::StateDb::open(dir.path().join("state.db")).unwrap());
        let api =
            std::sync::Arc::new(crate::api_client::ApiClient::new("https://api.beebeeb.io".into(), "token".into(), [17u8; 32]));
        let bridge = crate::engine_bridge::EngineBridge::new(&crate::identity::TEST, db, api);
        assert!(!bridge.member_keys().is_due_again("folder", 5));
        drop(super::Halfway { bridge: &bridge, root: "folder", now: 5 });
        assert!(bridge.member_keys().is_due_again("folder", 5));
    }
}
