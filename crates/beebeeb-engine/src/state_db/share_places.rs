//! 0.9.7: two folders others shared with this person whose rows have one place in the container
//! ([`crate::shared_container`]). One keeps it; the other gets a place of its own, and its entries follow as after any
//! move ([`crate::follow_places`]). Which one keeps it, and what is in the folder, the caller read from the disk
//! (`engine_bridge::share_places`).
//!
//! And whether the list of shares was taken in once in this database: before that, a folder in the container has no row
//! to be judged by. And which folders two shares have, or had: the rows can say so no longer once one of the shares ended or
//! has another name, while what was put in the folder is still there. That list is also in a small file beside the database
//! ([`StateDb::keep_shares_together_beside`]), so a database that is made anew begins with it.

use super::conn::{entry_is_at_conn, move_row_with_entry_conn};
use super::moved_places::{forget_place_conn, place_conn};
use super::over_placeholder::placeholder_is_gone_conn;
use super::*;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// `sync_state`: the list of shares was taken in once in this database.
const LISTED_KEY: &str = "shares_listed";

/// `sync_state`: the folders of several shares ([`StateDb::shares_together`]).
const TOGETHER_KEY: &str = "shares_together";

/// The folders in the container that several shares have or had, each by the item it names, or by its place when it names
/// none. `false`: it is not known yet whether that is so.
pub(crate) type SharesTogether = BTreeMap<String, bool>;

/// What the file beside the database is called after it: `state.db.shares-together`. It holds the text of
/// [`TOGETHER_KEY`] letter for letter: ids of items, and for a folder that names no item its place, as in the database.
const BESIDE: &str = ".shares-together";

/// How long after a first try the file is read once more.
const READ_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_millis(50);

/// One change of the list at a time, in the database and in the file: two of them would each write what the other did not
/// read. Taken before the connection.
fn changing() -> MutexGuard<'static, ()> {
    static CHANGING: Mutex<()> = Mutex::new(());
    CHANGING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The file beside the database of `conn`, and the one it is written to first. `None`: a database in memory.
fn beside_conn(conn: &Connection) -> Option<(PathBuf, PathBuf)> {
    let path = conn.path().filter(|path| !path.is_empty())?;
    Some((format!("{path}{BESIDE}").into(), format!("{path}{BESIDE}.tmp").into()))
}

/// The text of the file beside the database. `None`: it is not there, or holds no such list.
fn read_beside_conn(conn: &Connection) -> std::io::Result<Option<String>> {
    let Some((file, _)) = beside_conn(conn) else {
        return Ok(None);
    };
    let read = || match std::fs::read(&file) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        read => read.map(Some),
    };
    let bytes = read().or_else(|_| {
        std::thread::sleep(READ_AGAIN_AFTER);
        read()
    })?;
    Ok(bytes.and_then(|bytes| String::from_utf8(bytes).ok()).filter(|text| list_in(text).is_ok()))
}

/// The file beside the database holds `text`. One that cannot be written now is written by the next refresh.
fn write_beside_conn(conn: &Connection, text: &str) {
    let Some((file, tmp)) = beside_conn(conn) else {
        return;
    };
    if let Err(error) = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &file)) {
        tracing::warn!(kind = ?error.kind(), "the folders of several shares could not be written beside the database");
    }
}

/// The list is of the account that leaves: the file beside the database goes with its rows. Never an error of the sign-out.
pub(super) fn forget_beside_conn(conn: &Connection) {
    let Some((file, tmp)) = beside_conn(conn) else {
        return;
    };
    for path in [file, tmp] {
        if let Err(error) = std::fs::remove_file(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(kind = ?error.kind(), "the folders of several shares beside the database could not be removed");
        }
    }
}

/// A text that cannot be read is an error: nothing new in a shared folder is sent on it.
fn list_in(text: &str) -> Result<SharesTogether> {
    serde_json::from_str(text)
        .map_err(|error| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error)))
}

/// The text of the list in the database. `None`: there is none, which is not an empty list.
fn together_text_conn(conn: &Connection) -> Result<Option<String>> {
    conn.prepare_cached("SELECT value FROM sync_state WHERE key = ?1")?
        .query_row(params![TOGETHER_KEY], |row| row.get(0))
        .optional()
}

fn set_together_text_conn(conn: &Connection, text: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![TOGETHER_KEY, text],
    )?;
    Ok(())
}

/// [`together_text_conn`]; a database without a list takes the one of the file beside it. A file that cannot be read is an
/// error then: whether it has a list is not known.
fn together_text_or_beside_conn(conn: &Connection) -> Result<Option<String>> {
    if let Some(text) = together_text_conn(conn)? {
        return Ok(Some(text));
    }
    let text = read_beside_conn(conn)
        .map_err(|error| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error)))?;
    if let Some(text) = &text {
        set_together_text_conn(conn, text)?;
    }
    Ok(text)
}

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
        together_text_conn(&conn)?.map_or(Ok(SharesTogether::new()), |text| list_in(&text))
    }

    /// The list of [`Self::shares_together`] is in the database and in the file beside it: a database without one takes the
    /// file's, and else the file gets the text of the database. A refresh of the shares begins with this, before it writes
    /// a row: until a share has its row nothing in its folder is sent.
    ///
    /// Whether the list is known: it was in one of the two, and has no folder of which it is not known. An error when the
    /// database has none and the file cannot be read.
    pub(crate) fn keep_shares_together_beside(&self) -> Result<bool> {
        if !super::moved_places::FOLLOWS_PLACES {
            return Ok(true);
        }
        let _changing = changing();
        // Held for both: a sign-out in between would find the list of its account written again.
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let Some(text) = together_text_conn(&conn)? else {
            let text = together_text_or_beside_conn(&conn)?;
            return text.map_or(Ok(false), |text| Ok(list_in(&text)?.values().all(|known| *known)));
        };
        let together = list_in(&text)?;
        // One that cannot be read now is left for the next refresh.
        if read_beside_conn(&conn).is_ok_and(|beside| beside.as_ref() != Some(&text)) {
            write_beside_conn(&conn, &text);
        }
        Ok(together.values().all(|known| *known))
    }

    /// Every share was looked at: without a list by now no folder has several, and an empty one says so from here on.
    pub(crate) fn note_shares_together_known(&self) -> Result<()> {
        if !super::moved_places::FOLLOWS_PLACES {
            return Ok(());
        }
        let _changing = changing();
        let conn = self.0.lock().expect("state_db mutex poisoned");
        if together_text_or_beside_conn(&conn)?.is_none() {
            let none = "{}";
            set_together_text_conn(&conn, none)?;
            write_beside_conn(&conn, none);
        }
        Ok(())
    }

    /// Change [`Self::shares_together`], one at a time: in the database, then in the file beside it. Nothing is written when
    /// `change` changes nothing.
    pub(crate) fn change_shares_together(&self, change: impl FnOnce(&mut SharesTogether)) -> Result<()> {
        if !super::moved_places::FOLLOWS_PLACES {
            return Ok(());
        }
        let _changing = changing();
        // With the file's list when the database has none: it would be written over here.
        let before = {
            let conn = self.0.lock().expect("state_db mutex poisoned");
            together_text_or_beside_conn(&conn)?.map_or(Ok(SharesTogether::new()), |text| list_in(&text))?
        };
        let mut after = before.clone();
        change(&mut after);
        if after == before {
            return Ok(());
        }
        let text = serde_json::to_string(&after).map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        // Held for both, as in [`Self::keep_shares_together_beside`].
        let conn = self.0.lock().expect("state_db mutex poisoned");
        set_together_text_conn(&conn, &text)?;
        write_beside_conn(&conn, &text);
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
