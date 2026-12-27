//! 0.9.7: two folders others shared with this person whose rows have one place in the container
//! ([`crate::shared_container`]). One keeps it; the other gets a place of its own, and its entries follow as after any
//! move ([`crate::follow_places`]). Which one keeps it, and what is in the folder, the caller read from the disk
//! (`engine_bridge::share_places`).
//!
//! And whether the list of shares was taken in once in this database: before that, a folder in the container has no row
//! to be judged by.

use super::conn::{entry_is_at_conn, move_row_with_entry_conn};
use super::moved_places::{forget_place_conn, place_conn};
use super::over_placeholder::placeholder_is_gone_conn;
use super::*;
use std::collections::HashMap;

/// `sync_state`: the list of shares was taken in once in this database.
const LISTED_KEY: &str = "shares_listed";

/// An entry in the folder of several shares: the item it names, the item its folder names, and its name there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EntryHere {
    pub file_id: String,
    pub folder_id: String,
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
            if !matches!(item.status.as_str(), "local" | "cloud_only" | "trashing") {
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

    /// How many live shared folders have their row at `place` ([`crate::shared_container::place_of`]).
    pub(crate) fn share_folders_at(&self, place: &str) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        // Shared rows without a folder: few, where an index on the namespace would read all that is shared.
        let mut top = conn.prepare_cached(
            "SELECT path FROM files WHERE parent_id IS NULL AND +namespace = ?1 AND +status != 'trashing'
               AND +item_kind = 'folder'",
        )?;
        let mut rows = top.query(params![Namespace::SharedWithMe.as_str()])?;
        let mut found = 0;
        while let Some(row) = rows.next()? {
            found += usize::from(row.get::<_, String>(0)?.trim_matches('/').to_lowercase() == place);
        }
        Ok(found)
    }

    /// The shared folders `keeper` and `others` have their rows at `place`: `keeper` stays, and each of `others` goes to the
    /// path given with it. `entries`: everything in the folder on disk, which is `keeper`'s; one whose folder on disk is
    /// not its row's gets a line. Rows and lines in one transaction. `false`: nothing was written, as the rows are not as
    /// the caller read them any more, or something of one of them waits in the queue.
    pub(crate) fn separate_shares(
        &self,
        place: &str,
        keeper: &str,
        others: &[(String, String)],
        entries: &[EntryHere],
    ) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let shares: Vec<&str> = std::iter::once(keeper).chain(others.iter().map(|(id, _)| id.as_str())).collect();
        let Some(items) = at_rest_conn(&tx, &shares)? else {
            return Ok(false);
        };
        let live = |id: &str| items.get(id).is_some_and(|item| item.status != "trashing");
        if is_at_conn(&tx, keeper, place)?.is_none()
            || !entries.iter().all(|entry| live(&entry.file_id) && live(&entry.folder_id))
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
                // The folder on disk is the keeper's: this one gets a new one.
                forget_place_conn(&tx, share)?;
            }
        }
        let mut here: HashSet<&str> = HashSet::from([keeper]);
        for entry in entries {
            here.insert(&entry.file_id);
            let line = place_conn(&tx, &entry.file_id)?;
            let at = Some(entry.folder_id.as_str());
            let in_its_folder = items.get(&entry.file_id).and_then(|item| item.parent_id.as_deref()) == at;
            let said = line.as_ref().is_some_and(|line| line.parent_id.as_deref() == at && line.name == entry.name);
            // By its folder's id, never by a path: that folder can be one that moves too.
            if !said && (line.is_some() || !in_its_folder) {
                entry_is_at_conn(&tx, &entry.file_id, at, &entry.name, 0)?;
            }
        }
        // What has no entry is only online, so that it gets one at its row's place. A folder of its own somewhere else was
        // not read: what is in that one stays as it is.
        for (id, item) in &items {
            if item.status == "local" && !here.contains(id.as_str()) && !is_elsewhere_conn(&tx, id, &items, &here)? {
                tx.prepare_cached("UPDATE files SET status = 'cloud_only' WHERE file_id = ?1 AND status = 'local'")?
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
