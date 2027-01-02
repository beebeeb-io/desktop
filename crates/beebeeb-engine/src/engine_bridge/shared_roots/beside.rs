//! What others changed in a folder they share with this account, taken in while a long step runs: a look at the shares
//! that are here, beside the queue (`runner/beside_pull.rs`).
//!
//! It is the smaller half of [`EngineBridge::refresh_shared_roots`]. It lists the folders whose digest is another one and
//! brings their items here. Everything that takes something away or needs the queue to stand still is the tick's: a share
//! that ended, an item the owner took out, one that comes back from the Trash, a share that has no place here yet, the
//! share's own name, the versions of files shared on their own.
//!
//! Changes made here are sent meanwhile, so an item is written only when nothing of it waits, and only when it is here as it
//! was before the list was asked for: a list from before a rename, a move or a delete of this device landed never takes
//! that back. What is left out is looked at again by the next look.
//!
//! Nothing is noted for the tick: its next refresh compares with its own last look.

use super::*;

/// How the looks beside a step left each shared folder, since the last refresh of a tick. Who holds it is the only one that
/// looks through the shares.
#[derive(Default)]
pub(crate) struct SharesBeside(HashMap<String, LookedThrough>);

/// What an item is here, for telling whether it is still that after a list came.
#[derive(Debug, PartialEq)]
struct AsHere {
    path: String,
    parent_id: Option<String>,
    status: FileStatus,
    size_bytes: i64,
    modified_at: i64,
    /// Something of it is still to be sent.
    waits: bool,
}

/// What every folder of one share needs in a look.
struct ShareLook<'a> {
    /// The account the look began for.
    scope: &'a crate::owner_keys::AccountScope<'a>,
    /// Held for each write alone.
    turn: &'a tokio::sync::Mutex<()>,
    root: &'a SharedRootMapping,
    folder_key: &'a [u8; 32],
    keys_response: &'a serde_json::Value,
    key_map: HashMap<String, String>,
    now: i64,
}

/// What became of one item of a list.
enum Taken {
    /// It is here as it is listed, or it is the tick's. A folder at this path before (`None`: a new one) is at the second now.
    Yes(Option<(Option<String>, String)>),
    /// Not now: its folder is listed again by the next look. The path of a folder that can be looked into all the same.
    NotNow(Option<String>),
}

/// Whether `error` is about one share alone: the next share can still be asked for.
fn is_about_one_share(error: &anyhow::Error) -> bool {
    !is_no_answer_about_keys(error) || matches!(error_http_status(error), Some(403 | 404 | 409 | 410))
}

impl ShareDigests {
    /// `folder` is to be listed again, and with it the folders above it, through which a walk reaches it.
    fn forget(&mut self, folder: &str) {
        let mut at = Some(folder.to_string());
        let mut left = self.parent_of.len() + 1;
        while let Some(id) = at.filter(|_| left > 0) {
            self.digests.remove(&id);
            at = self.parent_of.get(&id).cloned();
            left -= 1;
        }
    }
}

impl EngineBridge {
    /// Bring the shared folders that are here up to what their owners have in them now. `changed` gets each item that is
    /// not what it was, also when this is dropped halfway or fails. `turn`: the lock of the pulls, taken for each write and
    /// never waited for, so a pull or a save does not wait for the requests of this look.
    pub(crate) async fn refresh_shared_folders_beside(
        &self,
        turn: &tokio::sync::Mutex<()>,
        looked: &mut SharesBeside,
        changed: &mut Vec<String>,
    ) -> anyhow::Result<()> {
        let scope = self.owner_key_scope();
        let roots = self.listed_shares().await?;
        scope.check()?;
        looked.0.retain(|id, _| roots.iter().any(|root| root.file_id == *id));
        for root in roots.iter().filter(|root| root.is_folder && !root.claimed) {
            // One without a row gets its place from the whole list and from what is on disk: by the tick.
            let row = self.db.get_file(&root.file_id)?;
            let is_here = row.is_some_and(|row| row.is_dir() && row.status != FileStatus::Trashing)
                && self.db.get_file_contract_state(&root.file_id)?.is_some_and(|contract| contract.is_share_root());
            if !is_here {
                continue;
            }
            match self.look_through_beside(&scope, turn, root, looked, changed).await {
                Ok(()) => {}
                Err(error) if is_about_one_share(&error) => {
                    scope.check()?;
                    tracing::debug!(
                        reason = error_category(error.as_ref()),
                        "a shared folder was not looked through beside a step; the tick does"
                    );
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    async fn look_through_beside(
        &self,
        scope: &crate::owner_keys::AccountScope<'_>,
        turn: &tokio::sync::Mutex<()>,
        root: &SharedRootMapping,
        looked: &mut SharesBeside,
        changed: &mut Vec<String>,
    ) -> anyhow::Result<()> {
        let id = root.file_id.as_str();
        let (folder_key, keys_response) = self.shared_folder_material(root).await.map_err(land_error_to_anyhow)?;
        let keys = key_tags(&keys_response);
        let of_the_tick =
            || self.looked_through.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(id).cloned();
        // It stays here until this look has another: one that is dropped at its first request leaves it to the next.
        let last = looked.0.get(id).cloned().or_else(of_the_tick);
        // One request for a share at rest.
        let digest = crate::folder_digest::digest_now(&self.api, id, &Default::default()).await.ok();
        if let Some(last) = last.as_ref().filter(|last| digest.is_some() && digest == last.digest && keys == last.keys) {
            looked.0.insert(id.to_string(), last.clone());
            return Ok(());
        }
        let changes = match &last {
            Some(last) => self.changed_since(id, last, &keys).await,
            None => None,
        };
        let (known, mut lists) = match changes {
            Some((digests, lists)) => (Some(digests), lists),
            None => (None, FolderLists { digests: Some(ShareDigests::default()), ..Default::default() }),
        };
        let look = ShareLook {
            scope,
            turn,
            root,
            folder_key: &folder_key,
            keys_response: &keys_response,
            key_map: folder_keys_map(&keys_response),
            now: now_secs(),
        };
        // Until this look is through, what it wrote can hold folders whose items it did not come to: the next one lists all.
        let unfinished =
            LookedThrough { at: Instant::now(), here: None, keys: KeyTags::default(), digest: None, digests: None };
        looked.0.insert(id.to_string(), unfinished);
        let again = self.take_in_beside(&look, &mut lists, changed).await?;
        let mut digests = known.or(lists.digests);
        if let Some(digests) = digests.as_mut() {
            again.iter().for_each(|folder| digests.forget(folder));
        }
        let left = LookedThrough {
            at: Instant::now(),
            here: None,
            keys,
            digest: digest.filter(|_| again.is_empty()),
            digests,
        };
        looked.0.insert(id.to_string(), left);
        Ok(())
    }

    /// The items in the folders that `lists` names, as Beebeeb lists them. Returns the folders that are to be listed again.
    async fn take_in_beside(
        &self,
        look: &ShareLook<'_>,
        lists: &mut FolderLists,
        changed: &mut Vec<String>,
    ) -> anyhow::Result<HashSet<String>> {
        let share = look.root.file_id.as_str();
        let mut again = HashSet::new();
        let mut asks = ContentAsks::new();
        let mut queue = VecDeque::from([share.to_string()]);
        while !queue.is_empty() {
            let folders: Vec<String> = queue.drain(..queue.len().min(LISTS_AT_ONCE)).collect();
            let reads = lists.digests.is_some();
            // What is here goes before the question.
            let mut before = Vec::with_capacity(folders.len());
            for folder in &folders {
                before.push(self.items_as_here(folder)?);
            }
            let mut asked = Vec::with_capacity(folders.len());
            for folder in &folders {
                let folder = Some(folder.as_str()).filter(|folder| *folder != share);
                asked.push(self.list_with_digest(share, folder, reads));
            }
            let answers = futures_util::future::join_all(asked).await;
            for ((folder, mut before), (digest, children)) in folders.into_iter().zip(before).zip(answers) {
                lists.note_digest(&folder, digest);
                let mut children = children?;
                // An item that was not in this folder is new, or was moved, or this device just took it away while the list
                // came. What is here of it is read now, and a list asked for after that says which.
                let named = children.iter().filter_map(|child| child["id"].as_str());
                let unseen: Vec<&str> = named.filter(|id| !before.contains_key(*id)).collect();
                if !unseen.is_empty() {
                    for id in unseen {
                        before.insert(id.to_string(), self.as_here(id)?);
                    }
                    let parent = Some(folder.as_str()).filter(|folder| *folder != share);
                    children = self.api.list_shared_folder_files(share, parent).await?;
                }
                for child in &children {
                    let Some(id) = child["id"].as_str().filter(|id| !id.is_empty()) else {
                        continue;
                    };
                    // A new file of this device is the landing's, as in the tick's refresh.
                    if child["is_uploading"].as_bool() == Some(true) && self.db.is_own_new_upload(id)? {
                        continue;
                    }
                    let into = match self.take_one_beside(look, &folder, child, &before, &mut asks, changed).await? {
                        // A folder that came or is at another place now is listed as well: each row in it holds its whole path.
                        Taken::Yes(place) => place.is_some_and(|(was_at, at)| {
                            lists.only.as_ref().is_none_or(|only| only.contains(id) || was_at != Some(at))
                        }),
                        Taken::NotNow(place) => {
                            again.insert(folder.clone());
                            place.is_some() && lists.only.as_ref().is_none_or(|only| only.contains(id))
                        }
                    };
                    if into {
                        if let Some(digests) = lists.digests.as_mut() {
                            digests.parent_of.insert(id.to_string(), folder.clone());
                        }
                        queue.push_back(id.to_string());
                    }
                }
            }
        }
        Ok(again)
    }

    /// One item of the list of `folder`. `before`: what was here when the list was asked for.
    async fn take_one_beside(
        &self,
        look: &ShareLook<'_>,
        folder: &str,
        child: &serde_json::Value,
        before: &HashMap<String, Option<AsHere>>,
        asks: &mut ContentAsks,
        changed: &mut Vec<String>,
    ) -> anyhow::Result<Taken> {
        let root = look.root;
        let id = child["id"].as_str().unwrap_or_default();
        let is_folder = item_kind_from_metadata(child) == ItemKind::Folder;
        let encrypted = look.key_map.get(id);
        let from_share = encrypted.and_then(|encrypted| {
            self.key_given_by_the_share(look.folder_key, root, id, is_folder, encrypted, look.keys_response)
        });
        let listed = encrypted.is_some() && !is_folder;
        let key = self.key_of_shared_version(id, child, from_share, listed, asks).await;
        look.scope.check()?;

        // From here to the write nothing waits. A pull or a send that has the turn goes first.
        let turn = look.turn.try_lock();
        let Some(place) = self.db.get_file(folder)?.filter(|row| row.status != FileStatus::Trashing) else {
            return Ok(Taken::Yes(None));
        };
        let here = self.as_here(id)?;
        if let Some(row) = &here {
            // One deleted here, and one that is here by another share, are settled by the tick.
            let share = self.db.get_file_contract_state(id)?.and_then(|contract| contract.shared_root_id);
            if row.status == FileStatus::Trashing || share.as_deref() != Some(root.file_id.as_str()) {
                return Ok(Taken::Yes(None));
            }
        }
        let path_of_folder = || here.as_ref().filter(|_| is_folder).map(|row| row.path.clone());
        let as_it_was = before.get(id).is_some_and(|before| *before == here);
        let free = turn.is_ok() && as_it_was && !self.db.shared_item_waits(id)?;
        let Ok(key) = key else {
            // Without an answer about its version the row stays as it is, but for the folder it is in.
            if free && !is_folder && here.is_some() {
                let was = self.item_as_listed(id)?;
                shared_file_follows_its_folder(&self.db, id, root, folder, &place.path)?;
                if self.item_as_listed(id)? != was {
                    changed.push(id.to_string());
                }
            }
            return Ok(Taken::NotNow(path_of_folder()));
        };
        if !free {
            return Ok(Taken::NotNow(path_of_folder()));
        }
        // A folder with something in it that is still to be sent stays at its place until that is sent.
        if let Some(row) = here.as_ref().filter(|_| is_folder) {
            let leaf = row.path.trim_matches('/').rsplit('/').next().unwrap_or_default();
            let kind = ItemKind::Folder;
            let moves = row.parent_id.as_deref() != Some(folder)
                || leaf != shared_name_from_metadata(child, &kind, key.as_ref());
            if moves && self.db.has_queued_change_at(id)? {
                return Ok(Taken::NotNow(path_of_folder()));
            }
        }
        let was = self.item_as_listed(id)?;
        let parent_id = Some(folder.to_string());
        let (db, key) = (&self.db, key.as_ref());
        let written = apply_shared_metadata_file_row(db, child, root, look.now, parent_id, &place.path, key)?;
        let Some(entry) = written else {
            return Ok(Taken::NotNow(None));
        };
        note_days_of_a_shared_item(db, child, &entry, key)?;
        if self.item_as_listed(id)? != was {
            changed.push(id.to_string());
        }
        Ok(Taken::Yes(is_folder.then(|| (here.map(|row| row.path), entry.path))))
    }

    /// The items in `folder` as they are here now, by id.
    fn items_as_here(&self, folder: &str) -> anyhow::Result<HashMap<String, Option<AsHere>>> {
        let mut items = HashMap::new();
        for (row, _) in self.db.children_of(Some(folder))? {
            let here = self.as_here(&row.file_id)?;
            items.insert(row.file_id, here);
        }
        Ok(items)
    }

    /// `None`: it has no row.
    fn as_here(&self, id: &str) -> anyhow::Result<Option<AsHere>> {
        // First whether anything waits: a change that lands between the two reads is then one that waited.
        let waits = self.db.shared_item_waits(id)?;
        Ok(self.db.get_file(id)?.map(|row| AsHere {
            path: row.path,
            parent_id: row.parent_id,
            status: row.status,
            size_bytes: row.size_bytes,
            modified_at: row.modified_at,
            waits,
        }))
    }
}
