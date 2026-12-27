//! 0.9.7: two folders others shared with this person whose rows have one place in the container
//! ([`crate::shared_container`]). One keeps it; the other gets a place of its own, and its entries follow as after any
//! move ([`crate::follow_places`]). Which one keeps it, and what is in the folder, the caller read from the disk
//! (`engine_bridge::share_places`).
//!
//! And whether the list of shares was taken in once in this database: before that, a folder in the container has no row
//! to be judged by. And which folders two shares have, or had: the rows can say so no longer once one of the shares ended or
//! has another name, while what was put in the folder is still there.

use super::conn::{entry_is_at_conn, move_row_with_entry_conn};
use super::moved_places::{forget_place_conn, place_conn};
use super::over_placeholder::placeholder_is_gone_conn;
use super::*;
use std::collections::{BTreeMap, HashMap};

/// `sync_state`: the list of shares was taken in once in this database.
const LISTED_KEY: &str = "shares_listed";

/// `sync_state`: the folders of several shares ([`StateDb::shares_together`]).
const TOGETHER_KEY: &str = "shares_together";

/// The folders in the container that several shares have or had, each by the item it names, or by its place when it names
/// none. `false`: it is not known yet whether that is so.
pub(crate) type SharesTogether = BTreeMap<String, bool>;

/// An entry in the folder of several shares: the item it names, the item its folder names, and its name there. Without a
/// folder of one of those shares `name` is its whole path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EntryHere {
    pub file_id: String,
    pub folder_id: Option<String>,
    pub name: String,
}

/// An item of a share: its status, whether it is a folder, and the folder its row is in.
struct Item {
    status: String,
    is_folder: bool,
    parent_id: Option<String>,
}

/// The rows of the shared folders `shares`, themselves too, with what is in them. `None`: one of them, or something in it,
/// is not at rest: an operation of it is in the queue, or its row says that one is.
fn at_rest_conn(conn: &Connection, shares: &[&str]) -> Result<Option<HashMap<String, Item>>> {
    let mut items = HashMap::new();
    let mut inside = conn.prepare_cached(
        "WITH RECURSIVE inside(id) AS (
             SELECT ?1
             UNION SELECT file_id FROM files WHERE shared_root_id = ?1
             UNION SELECT f.file_id FROM inside CROSS JOIN files AS f ON f.parent_id = inside.id)
         SELECT f.file_id, f.status, f.item_kind = 'folder', f.parent_id
         FROM inside CROSS JOIN files AS f ON f.file_id = inside.id",
    )?;
    for share in shares {
        let mut rows = inside.query(params![share])?;
        while let Some(row) = rows.next()? {
            let item = Item { status: row.get(1)?, is_folder: row.get(2)?, parent_id: row.get(3)? };
            // One whose download failed is at rest too; a failed upload is in the queue.
            if !matches!(item.status.as_str(), "local" | "cloud_only" | "error" | "trashing") {
                return Ok(None);
            }
            items.insert(row.get::<_, String>(0)?, item);
        }
    }
    let mut queue = conn.prepare_cached("SELECT DISTINCT file_id, parent_id FROM operation_queue")?;
    let mut queue = queue.query([])?;
    while let Some(op) = queue.next()? {
        let ids: [Option<String>; 2] = [op.get(0)?, op.get(1)?];
        if ids.iter().flatten().any(|id| items.contains_key(id)) {
            return Ok(None);
        }
    }
    Ok(Some(items))
}

/// Whether the live row `share` is at `place` ([`crate::shared_container::place_of`]).
fn is_at_conn(conn: &Connection, share: &str, place: &str) -> Result<Option<String>> {
    let path: Option<String> = conn
        .prepare_cached("SELECT path FROM files WHERE file_id = ?1 AND item_kind = 'folder' AND status != 'trashing'")?
        .query_row(params![share], |row| row.get(0))
        .optional()?;
    Ok(path.filter(|path| path.trim_matches('/').to_lowercase() == place))
}

/// Whether the entry of the item `id` would be in a folder outside the one that was read: it, or a folder it is in, has a
/// line and is not among the entries found (`here`).
fn is_elsewhere_conn(conn: &Connection, id: &str, items: &HashMap<String, Item>, here: &HashSet<&str>) -> Result<bool> {
    let mut at = Some(id);
    // Not without end when rows name each other as their folder.
    for _ in 0..=items.len() {
        let Some(id) = at.filter(|id| !here.contains(id)) else {
            return Ok(false);
        };
        if place_conn(conn, id)?.is_some() {
            return Ok(true);
        }
        at = items.get(id).and_then(|item| item.parent_id.as_deref());
    }
    Ok(false)
}

impl StateDb {
    /// Whether nothing of the shared folders `shares`, or of what is in them, waits in the queue.
    pub(crate) fn shares_at_rest(&self, shares: &[&str]) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(at_rest_conn(&conn, shares)?.is_some())
    }

    /// The live shared folders, each with the place of its row ([`crate::shared_container::place_of`]).
    pub(crate) fn share_folder_places(&self) -> Result<Vec<(String, String)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        // Shared rows without a folder: few, where an index on the namespace would read all that is shared.
        let mut top = conn.prepare_cached(
            "SELECT file_id, path FROM files WHERE parent_id IS NULL AND +namespace = ?1 AND +status != 'trashing'
               AND +item_kind = 'folder'",
        )?;
        top.query_map(params![Namespace::SharedWithMe.as_str()], |row| {
            Ok((row.get(0)?, row.get::<_, String>(1)?.trim_matches('/').to_lowercase()))
        })?
        .collect()
    }

    /// The folders several shares have or had. One stays among them, whatever becomes of the rows, until it was looked
    /// through and has nothing in it that could be of either share.
    pub(crate) fn shares_together(&self) -> Result<SharesTogether> {
        if !super::moved_places::FOLLOWS_PLACES {
            return Ok(SharesTogether::new());
        }
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let text: Option<String> = conn
            .prepare_cached("SELECT value FROM sync_state WHERE key = ?1")?
            .query_row(params![TOGETHER_KEY], |row| row.get(0))
            .optional()?;
        // A text that cannot be read is an error: nothing new in a shared folder is sent on it.
        text.map_or(Ok(SharesTogether::new()), |text| {
            serde_json::from_str(&text)
                .map_err(|error| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error)))
        })
    }

    /// Change [`Self::shares_together`], one at a time. Nothing is written when `change` changes nothing.
    pub(crate) fn change_shares_together(&self, change: impl FnOnce(&mut SharesTogether)) -> Result<()> {
        if !super::moved_places::FOLLOWS_PLACES {
            return Ok(());
        }
        // One at a time: two of them would each write what the other did not read.
        static CHANGING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _changing = CHANGING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = self.shares_together()?;
        let mut after = before.clone();
        change(&mut after);
        if after == before {
            return Ok(());
        }
        let text = serde_json::to_string(&after).map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![TOGETHER_KEY, text],
        )?;
        Ok(())
    }

    /// The shared folders `keeper` and `others` have their rows at `place`: `keeper` stays, and each of `others` goes to the
    /// path given with it. Without a keeper the folder there is of none of them. `entries`: what is in the folder on disk of
    /// their items; one whose folder on disk is not its row's gets a line. Rows and lines in one transaction. `false`:
    /// nothing was written, as the rows are not as the caller read them any more, or something of one of them waits in the
    /// queue.
    pub(crate) fn separate_shares(
        &self,
        place: &str,
        keeper: Option<&str>,
        others: &[(String, String)],
        entries: &[EntryHere],
    ) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let shares: Vec<&str> = keeper.into_iter().chain(others.iter().map(|(id, _)| id.as_str())).collect();
        let Some(items) = at_rest_conn(&tx, &shares)? else {
            return Ok(false);
        };
        let live = |id: &str| items.get(id).is_some_and(|item| item.status != "trashing");
        let entry_is_live = |entry: &EntryHere| live(&entry.file_id) && entry.folder_id.as_deref().is_none_or(live);
        if !entries.iter().all(entry_is_live) {
            return Ok(false);
        }
        if let Some(keeper) = keeper
            && is_at_conn(&tx, keeper, place)?.is_none()
        {
            return Ok(false);
        }
        for (share, path) in others {
            let Some(was) = is_at_conn(&tx, share, place)? else {
                return Ok(false);
            };
            // An entry of its own somewhere else goes to the new place, with what is in it.
            let elsewhere = place_conn(&tx, share)?.is_some();
            move_row_with_entry_conn(&tx, share, &was, path, None)?;
            if !elsewhere {
                // The folder on disk is not this one's: it gets a new one.
                forget_place_conn(&tx, share)?;
            }
        }
        let mut here: HashSet<&str> = keeper.into_iter().collect();
        for entry in entries {
            here.insert(&entry.file_id);
            let line = place_conn(&tx, &entry.file_id)?;
            let at = entry.folder_id.as_deref();
            let in_its_folder = at.is_some() && items.get(&entry.file_id).and_then(|item| item.parent_id.as_deref()) == at;
            let said = line.as_ref().is_some_and(|line| line.parent_id.as_deref() == at && line.name == entry.name);
            // By its folder's id, never by a path: that folder can be one that moves too.
            if !said && (line.is_some() || !in_its_folder) {
                entry_is_at_conn(&tx, &entry.file_id, at, &entry.name, 0)?;
            }
        }
        // What has no entry is only online, so that it gets one at its row's place. A folder of its own somewhere else was
        // not read: what is in that one stays as it is.
        for (id, item) in &items {
            if matches!(item.status.as_str(), "local" | "error") && !here.contains(id.as_str()) && !is_elsewhere_conn(&tx, id, &items, &here)? {
                tx.prepare_cached("UPDATE files SET status = 'cloud_only' WHERE file_id = ?1 AND status IN ('local', 'error')")?
                    .execute(params![id])?;
                if !item.is_folder {
                    placeholder_is_gone_conn(&tx, id)?;
                }
            }
        }
        tx.commit()?;
        Ok(true)
    }

    /// The list of shares was taken in, each with its row, and what is in those with a folder here.
    pub(crate) fn note_shares_listed(&self) -> Result<()> {
        if self.shares_were_listed()? {
            return Ok(());
        }
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, '1') ON CONFLICT(key) DO NOTHING",
            params![LISTED_KEY],
        )?;
        Ok(())
    }

    /// Whether [`Self::note_shares_listed`] was called once on this database. Nothing waits for it where rows and entries
    /// have one place.
    pub(crate) fn shares_were_listed(&self) -> Result<bool> {
        if !super::moved_places::FOLLOWS_PLACES {
            return Ok(true);
        }
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM sync_state WHERE key = ?1)")?
            .query_row(params![LISTED_KEY], |row| row.get(0))
    }
}
