//! A19 moves: the source side comes from the op, never the moved row (P1-2),
//! and the subtree walk is bounded and explicit (P2-7).

use super::*;

impl crate::engine_bridge::EngineBridge {
    /// `id` and everything in it, in the local mirror: what somebody else added, and the person's own items.
    fn foreign_and_own_ids_in(&self, id: &str) -> anyhow::Result<(Vec<String>, Vec<String>)> {
        let entries = self.db().list_files()?;
        let mut by_parent: HashMap<&str, Vec<&str>> = HashMap::new();
        for entry in &entries {
            if let Some(parent) = entry.parent_id.as_deref() {
                by_parent.entry(parent).or_default().push(entry.file_id.as_str());
            }
        }
        let mut seen: HashSet<&str> = HashSet::from([id]);
        let mut stack = vec![id];
        while let Some(parent) = stack.pop() {
            for child in by_parent.get(parent).into_iter().flatten() {
                if seen.insert(child) {
                    stack.push(child);
                }
            }
        }
        Ok(seen
            .into_iter()
            .map(str::to_string)
            .partition(|id| beebeeb_core::item_id::is_foreign_item_id(id).unwrap_or(false)))
    }

    /// A19: an owner move that takes an item (or a subtree) out of the shared
    /// folder whose custody key opens its foreign descendants must adopt every
    /// foreign item involved first, confirmed by read-back. A move that stays
    /// in the same shared root, or touches no foreign item, needs nothing.
    /// With an unknown source (private, pruned, made only on the server, or a
    /// rehomed kept row) every foreign item must have its own confirmed owner
    /// wrap too: then no custody key is left behind (P2-4). Anything else is a
    /// [`MoveNeedsAdoption`], with the reason. The source side comes from the
    /// op's `vacated_parent_id` (a local rename already moved the row).
    pub async fn adopt_foreign_subtree(
        &self,
        item_id: &str,
        from_parent: Option<&str>,
        new_parent: Option<&str>,
    ) -> anyhow::Result<()> {
        let scope = self.owner_key_scope();
        scope.check()?;
        // Never the moved row: its `parent_id` is already the destination here.
        let from_root = self.shared_folder_root_of(from_parent);
        if from_root.is_some() && self.shared_folder_root_of(new_parent) == from_root {
            return Ok(());
        }
        let (foreign, own) = self.foreign_and_own_ids_in(item_id)?;
        self.ask_whether_shared_now(item_id, &own, new_parent).await?;
        // §5: above ten thousand foreign items the move is refused, not judged
        // from a truncated list; own items need nothing and are not counted.
        ensure_adoption_bound(foreign.len())?;
        // A shared folder that moves along keeps the custody of its own items. Out of a shared folder nothing in it is
        // shared by itself (the server allows no share in a share): a folder that says so was shared once, and the key
        // that opened its items went with the share.
        let foreign: Vec<String> = foreign
            .into_iter()
            .filter(|id| from_root.is_some() || !self.in_shared_folder_below(id, item_id))
            .collect();
        if foreign.is_empty() {
            return Ok(());
        }
        let mut rows = Vec::with_capacity(foreign.len());
        for id in &foreign {
            let row = self.api().get_file(id).await?;
            scope.check()?;
            rows.push(row);
        }
        let prepared = self.prepare_owned_rows(&rows).await?;
        let adopted: HashSet<&str> = prepared
            .iter()
            .filter(|item| {
                item.readable
                    && item.record.owner_wrap.is_some()
                    && item.record.pending_owner_wrap.is_none()
                    && item.record.blocked_fingerprint.is_none()
            })
            .map(|item| item.record.file_id.as_str())
            .collect();
        // A row the preparation left out is not proven either.
        match foreign.iter().find(|id| !adopted.contains(id.as_str())) {
            Some(id) => {
                Err(MoveNeedsAdoption(format!("{id}, added by someone else, has no key of your own yet")).into())
            }
            None => Ok(()),
        }
    }

    /// Before a move the person is told of ([`OWNER_ONLY_NOTICE`]): whether the folder it goes into is shared at this
    /// moment, and whether the others there can open `own` (the item and what is in it) already. This device keeps a
    /// folder's custody after the sharing ended, and then nobody else is in there to tell of; and the server keeps an
    /// item's key for a folder it left, so one that comes back is open to the others again.
    /// The answer is kept a minute; without one (no connection, another server) the person is told, as before.
    async fn ask_whether_shared_now(
        &self,
        item_id: &str,
        own: &[String],
        new_parent: Option<&str>,
    ) -> anyhow::Result<()> {
        let Some(folder) = new_parent.filter(|_| cfg!(any(target_os = "macos", test))) else {
            return Ok(());
        };
        if self.owner_only_notice(Some(item_id), new_parent).is_none() {
            return Ok(());
        }
        if !shared_now::known(folder) {
            let scope = self.owner_key_scope();
            let asked = tokio::join!(
                self.api().sent_folder_invites(),
                self.api().own_share_links(),
                self.api().own_folder_links()
            );
            scope.check()?;
            let (Ok(invites), Ok(links), Ok(folder_links)) = asked else {
                return Ok(());
            };
            let shared = self.shared_folder_above(folder, &invites, &links, &folder_links)?;
            // Without the list of keys nothing is known to be open: the person is told.
            let open = match shared.as_deref() {
                Some(root) => self.shared_root_child_wraps(root).await.unwrap_or_default(),
                None => HashMap::new(),
            };
            scope.check()?;
            shared_now::set(folder, shared.is_some(), open.into_keys().collect());
        }
        shared_now::note_open(folder, item_id, own);
        Ok(())
    }

    /// `folder`, or the nearest one above it, that is in the server's lists of the invites and the links that still
    /// stand. `None`: nobody else has it.
    pub(super) fn shared_folder_above(
        &self,
        folder: &str,
        invites: &serde_json::Value,
        links: &serde_json::Value,
        folder_links: &serde_json::Value,
    ) -> anyhow::Result<Option<String>> {
        let mut shared: HashSet<&str> = HashSet::new();
        for invite in invites["invites"].as_array().into_iter().flatten() {
            if matches!(invite["status"].as_str(), Some("invited" | "claimed" | "approved")) {
                shared.extend(invite["file_id"].as_str());
            }
        }
        // A folder's link always reads as revoked in this list; those that stand are in the one of their own.
        for link in links["shares"].as_array().into_iter().flatten() {
            if link["revoked"] != true {
                shared.extend(link["file_id"].as_str());
            }
        }
        for link in folder_links["links"].as_array().into_iter().flatten() {
            shared.extend(link["folder_id"].as_str());
        }
        let mut current = Some(folder.to_string());
        for _ in 0..512 {
            let Some(id) = current else { break };
            if shared.contains(id.as_str()) {
                return Ok(Some(id));
            }
            current = self.db().get_file(&id)?.and_then(|row| row.parent_id);
        }
        Ok(None)
    }

    /// Whether `id` is in a shared folder that is `top` or inside it: a walk of the rows, ending at `top`.
    fn in_shared_folder_below(&self, id: &str, top: &str) -> bool {
        let mut current = id.to_string();
        for _ in 0..512 {
            if current == top {
                return false;
            }
            let Some(parent) = self.db().get_file(&current).ok().flatten().and_then(|row| row.parent_id) else {
                return false;
            };
            if self.db().has_seen_folder_custody(&parent).unwrap_or(false) {
                return true;
            }
            current = parent;
        }
        false
    }

    /// L15: the desktop publishes no key on a move, so an item of the person's own that comes into a shared folder is
    /// theirs alone to open, as a file made there is ([`Self::owner_only_notice`]). `None`: it stays in the same shared
    /// folder, or goes into none.
    pub(crate) fn owner_only_move_notice(
        &self,
        item_id: &str,
        from_parent: Option<&str>,
        new_parent: Option<&str>,
    ) -> Option<&'static str> {
        let into = self.shared_folder_root_of(new_parent)?;
        if self.shared_folder_root_of(from_parent) == Some(into) {
            return None;
        }
        self.owner_only_notice(Some(item_id), new_parent)
    }
}

/// What the server said a moment ago of the folders own items were moved into (`ask_whether_shared_now`).
pub(super) mod shared_now {
    use std::collections::{HashMap, HashSet};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const KEPT: Duration = Duration::from_secs(60);
    static ANSWERS: Mutex<Option<HashMap<String, Answer>>> = Mutex::new(None);

    struct Answer {
        shared: bool,
        /// The items the shared folder's list has a key of: whoever is in the folder can open them.
        keys: HashSet<String>,
        /// The moved items that are in that list with everything of the person's own in them.
        open: HashSet<String>,
        at: Instant,
    }

    fn with<T>(act: impl FnOnce(&mut HashMap<String, Answer>) -> T) -> T {
        let mut answers = ANSWERS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let answers = answers.get_or_insert_with(HashMap::new);
        answers.retain(|_, answer| answer.at.elapsed() < KEPT);
        act(answers)
    }

    pub(super) fn known(folder: &str) -> bool {
        with(|answers| answers.contains_key(folder))
    }

    pub(super) fn set(folder: &str, shared: bool, keys: HashSet<String>) {
        let answer = Answer {
            shared,
            keys,
            open: HashSet::new(),
            at: Instant::now(),
        };
        with(|answers| answers.insert(folder.to_string(), answer));
    }

    /// `item` goes into `folder`; `own` is the item and what is in it.
    pub(super) fn note_open(folder: &str, item: &str, own: &[String]) {
        with(|answers| {
            if let Some(answer) = answers.get_mut(folder)
                && own.iter().all(|id| answer.keys.contains(id))
            {
                answer.open.insert(item.to_string());
            }
        });
    }

    /// The server said nobody has `folder` now, nor a folder above it, or that they can open `item` already.
    pub(in crate::owner_keys) fn nobody_to_tell_of(folder: &str, item: Option<&str>) -> bool {
        with(|answers| {
            answers
                .get(folder)
                .is_some_and(|answer| !answer.shared || item.is_some_and(|item| answer.open.contains(item)))
        })
    }

    pub(in crate::owner_keys) fn forget() {
        with(HashMap::clear);
    }
}

/// A move was refused here, before the server heard of it: it would take items somebody else added away from the shared
/// folder whose key opens them. Asking again does not change that, so the item goes back at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveNeedsAdoption(String);

impl std::fmt::Display for MoveNeedsAdoption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "move needs adoption: {}", self.0)
    }
}

impl std::error::Error for MoveNeedsAdoption {}

/// §5: the adoption bound. Exactly 10,000 is allowed; 10,001 is refused, never
/// judged from a truncated list.
pub fn ensure_adoption_bound(count: usize) -> anyhow::Result<()> {
    if count > 10_000 {
        return Err(MoveNeedsAdoption(format!(
            "{count} items of others is above the 10,000 items this device can adopt at once"
        ))
        .into());
    }
    Ok(())
}
