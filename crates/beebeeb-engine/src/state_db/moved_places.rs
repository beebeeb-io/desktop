//! 0.9.4: the items whose entry in the sync folder is not where their row says.
//!
//! A row says where the ACCOUNT has an item; a placeholder's identity says WHICH item an entry is. This table holds
//! where the entry is, and only while that is not the row's place: **no line means the entry is at the row's place.**
//!
//! - The trigger writes the line, with the old parent and name, in the transaction that changes an item's name or
//!   parent, so no writer of a row can forget it. The first old place wins: that is where the entry is.
//! - A line holds a folder id and a name, never a path: a renamed folder has one line and what is in it has none.
//!   (`parent_id` NULL: `name` is the whole path from the sync folder, which for a top-level item is its name.)
//! - A rename made on this PC moves the row to where its entry is and removes the line in the same transaction
//!   ([`forget_place_conn`]).
//!
//! Only Windows has entries that can be cut off this way, so only Windows (and test builds) has the trigger: elsewhere
//! the table stays empty and every question here gives back the path it was asked with, after one lookup.

use super::*;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether this build follows the entries of moved items (the trigger exists).
pub const FOLLOWS_PLACES: bool = cfg!(any(target_os = "windows", test, feature = "test-support"));

/// How many folders deep a place is followed; a deeper one, or a loop, reads as the row's own path.
const MAX_DEPTH: usize = 64;

/// `sync_state`: a full walk of the sync folder ended under a version that keeps this table, so an entry at another
/// place than its row's, without a line, was renamed on this PC.
const PLACES_KNOWN_KEY: &str = "places_known";

/// This run's first full walk of the sync folder is still owed (a library synced by an earlier run only).
static FIRST_WALK_OWED: AtomicBool = AtomicBool::new(false);

/// Why an entry is still at its old place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceWait {
    /// Windows does not allow the new name (or a folder's on its path).
    NameRefused,
    /// Something else has the new name.
    NameTaken,
    /// The entry, or something in the folder, is open in another program.
    InUse,
    /// The entry is at neither place: the walk may still find it.
    Missing,
}

impl PlaceWait {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NameRefused => "name_refused",
            Self::NameTaken => "name_taken",
            Self::InUse => "in_use",
            Self::Missing => "missing",
        }
    }
    fn from_str(text: &str) -> Option<Self> {
        match text {
            "name_refused" => Some(Self::NameRefused),
            "name_taken" => Some(Self::NameTaken),
            "in_use" => Some(Self::InUse),
            "missing" => Some(Self::Missing),
            _ => None,
        }
    }
}

/// One line of the table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedPlace {
    pub file_id: String,
    /// The folder the entry is in; `None`: `name` is its whole path.
    pub parent_id: Option<String>,
    pub name: String,
    pub wait: Option<PlaceWait>,
    pub attempts: u32,
    /// Unix seconds: not tried again before.
    pub retry_at: i64,
}

/// `path`'s last part, in SQL. `path` must not end in a slash.
fn leaf_sql(path: &str) -> String {
    format!("substr({path}, length(rtrim({path}, replace({path}, '/', ''))) + 1)")
}

pub(super) fn create_table(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS moved_places (
             file_id TEXT PRIMARY KEY,
             parent_id TEXT,
             name TEXT NOT NULL,
             wait TEXT,
             attempts INTEGER NOT NULL DEFAULT 0,
             retry_at INTEGER NOT NULL DEFAULT 0,
             since INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS idx_moved_places_at ON moved_places(parent_id, name);",
    )?;
    if !FOLLOWS_PLACES {
        return Ok(());
    }
    let (old, new) = ("TRIM(OLD.path, '/')", "TRIM(NEW.path, '/')");
    let (old_leaf, new_leaf) = (leaf_sql(old), leaf_sql(new));
    // A path that changed only because a folder above it did is no new place (its parent id and its name stay). A row
    // that never learned its parent is placed by its whole path. A parent that becomes unknown while the path stays
    // in a folder is lost knowledge, not a move.
    conn.execute_batch(&format!(
        "CREATE TRIGGER IF NOT EXISTS files_moved_place_follows_change
         AFTER UPDATE OF path, parent_id ON files
         WHEN OLD.status != 'trashing' AND {old} != '' AND {new} != ''
          AND ({old_leaf} IS NOT {new_leaf}
               OR (OLD.parent_id IS NULL AND {old} IS NOT {new})
               OR (OLD.parent_id IS NOT NULL AND OLD.parent_id IS NOT NEW.parent_id
                   AND (NEW.parent_id IS NOT NULL OR instr({new}, '/') = 0)))
         BEGIN
             INSERT OR IGNORE INTO moved_places(file_id, parent_id, name, since)
             VALUES (NEW.file_id, OLD.parent_id, CASE WHEN OLD.parent_id IS NULL THEN {old} ELSE {old_leaf} END,
                     CAST(strftime('%s', 'now') AS INTEGER));
         END;
         CREATE TRIGGER IF NOT EXISTS files_moved_place_follows_delete
         AFTER DELETE ON files
         BEGIN
             DELETE FROM moved_places WHERE file_id = OLD.file_id;
         END;"
    ))
}

/// The row of `file_id` is where its entry is, or its entry is gone: no line.
pub(super) fn forget_place_conn(conn: &Connection, file_id: &str) -> Result<()> {
    conn.prepare_cached("DELETE FROM moved_places WHERE file_id = ?1")?
        .execute(params![file_id])?;
    Ok(())
}

/// A landing swapped `provisional` for `server`: lines of the item, and of what is in it, follow.
pub(super) fn move_place_id_conn(conn: &Connection, provisional: &str, server: &str) -> Result<()> {
    conn.execute(
        "UPDATE OR REPLACE moved_places SET file_id = ?2 WHERE file_id = ?1",
        params![provisional, server],
    )?;
    conn.execute(
        "UPDATE moved_places SET parent_id = ?2 WHERE parent_id = ?1",
        params![provisional, server],
    )?;
    Ok(())
}

fn any_conn(conn: &Connection) -> Result<bool> {
    conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM moved_places)")?
        .query_row([], |r| r.get(0))
}

fn place_from_row(row: &rusqlite::Row<'_>) -> Result<MovedPlace> {
    Ok(MovedPlace {
        file_id: row.get(0)?,
        parent_id: row.get(1)?,
        name: row.get(2)?,
        wait: row.get::<_, Option<String>>(3)?.as_deref().and_then(PlaceWait::from_str),
        attempts: row.get(4)?,
        retry_at: row.get(5)?,
    })
}

const PLACE_COLUMNS: &str = "m.file_id, m.parent_id, m.name, m.wait, m.attempts, m.retry_at";

fn place_conn(conn: &Connection, file_id: &str) -> Result<Option<MovedPlace>> {
    conn.prepare_cached(&format!("SELECT {PLACE_COLUMNS} FROM moved_places AS m WHERE m.file_id = ?1"))?
        .query_row(params![file_id], place_from_row)
        .optional()
}

/// The live row at `rel` (row side): its id and whether it has a line. One without a line comes first.
fn row_at_conn(conn: &Connection, rel: &str) -> Result<Option<(String, bool)>> {
    conn.prepare_cached(
        "SELECT f.file_id, EXISTS(SELECT 1 FROM moved_places AS m WHERE m.file_id = f.file_id) AS moved
         FROM files AS f WHERE f.path IN (?1, ?2) AND f.status != 'trashing' ORDER BY moved, f.file_id LIMIT 1",
    )?
    .query_row(params![rel, toggled_slash(rel)], |r| Ok((r.get(0)?, r.get(1)?)))
    .optional()
}

/// Where the entry of `rel` (a path as rows store it, trimmed) is on disk. `own`: the item asked about, whose line
/// counts though another row has the same path.
fn disk_rel_conn(conn: &Connection, rel: &str, own: Option<&str>, depth: usize) -> Result<String> {
    let mut end = rel.len();
    let mut own = own;
    while depth < MAX_DEPTH {
        let at = &rel[..end];
        let id = match own.take() {
            Some(id) => Some(id.to_string()),
            None => row_at_conn(conn, at)?.and_then(|(id, moved)| moved.then_some(id)),
        };
        if let Some(place) = id.map(|id| place_conn(conn, &id)).transpose()?.flatten() {
            let above = match &place.parent_id {
                None => None,
                Some(parent) => {
                    let path: Option<String> = conn
                        .prepare_cached("SELECT path FROM files WHERE file_id = ?1")?
                        .query_row(params![parent], |r| r.get(0))
                        .optional()?;
                    match path {
                        Some(path) => Some(disk_rel_conn(conn, path.trim_matches('/'), Some(parent), depth + 1)?),
                        // Its old folder is gone from the account, and nothing says where that was.
                        None => return Ok(rel.to_string()),
                    }
                }
            };
            let here = above.map_or(place.name.clone(), |above| format!("{above}/{}", place.name));
            return Ok(format!("{here}{}", &rel[end..]));
        }
        match at.rfind('/') {
            Some(up) => end = up,
            None => break,
        }
    }
    Ok(rel.to_string())
}

/// What the lines and paths say is at `disk` (a path in the sync folder): the row's path for it, and the item's id
/// when a row is there. A row whose own entry is somewhere else is never at its path.
fn row_side_conn(conn: &Connection, disk: &str) -> Result<(String, Option<String>)> {
    let (mut row_side, mut id) = (String::new(), None::<String>);
    let mut end = 0;
    for part in disk.split('/') {
        end += part.len() + usize::from(end > 0);
        let by_line: Option<(String, String)> = conn
            .prepare_cached(
                "SELECT m.file_id, f.path FROM moved_places AS m JOIN files AS f ON f.file_id = m.file_id
                 WHERE f.status != 'trashing' AND ((m.parent_id IS NULL AND m.name = ?1)
                    OR (m.parent_id = ?2 AND m.name = ?3)) ORDER BY m.parent_id IS NULL LIMIT 1",
            )?
            .query_row(params![&disk[..end], id, part], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if let Some((moved, path)) = by_line {
            (row_side, id) = (path.trim_matches('/').to_string(), Some(moved));
            continue;
        }
        if !row_side.is_empty() {
            row_side.push('/');
        }
        row_side.push_str(part);
        id = row_at_conn(conn, &row_side)?.and_then(|(id, moved)| (!moved).then_some(id));
    }
    Ok((row_side, id))
}

/// Where the entry of the row `file_id` at `path` is, for a writer inside its own transaction.
pub(super) fn disk_path_conn(conn: &Connection, file_id: &str, path: &str) -> Result<String> {
    if !any_conn(conn)? {
        return Ok(path.to_string());
    }
    disk_rel_conn(conn, path.trim_matches('/'), Some(file_id), 0)
}

impl StateDb {
    /// Whether any entry is not at its row's place. The one lookup an idle tick makes.
    pub fn any_moved_place(&self) -> Result<bool> {
        any_conn(&self.0.lock().expect("state_db mutex poisoned"))
    }
    /// The line of `file_id`, if its entry is not at its row's place.
    pub fn moved_place(&self, file_id: &str) -> Result<Option<MovedPlace>> {
        place_conn(&self.0.lock().expect("state_db mutex poisoned"), file_id)
    }
    /// Where the entry of the row `file_id`, stored at `path`, is in the sync folder: `path` itself unless the item,
    /// or a folder above it, is waiting to be moved there.
    pub fn disk_path_of(&self, file_id: &str, path: &str) -> Result<String> {
        disk_path_conn(&self.0.lock().expect("state_db mutex poisoned"), file_id, path)
    }
    /// [`Self::disk_path_of`] for a place no row stands for yet: something at `path` on the row side.
    pub fn disk_path_at(&self, path: &str) -> Result<String> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        if !any_conn(&conn)? {
            return Ok(path.to_string());
        }
        disk_rel_conn(&conn, path.trim_matches('/'), None, 0)
    }
    /// The path a row has, or a new one would get, for what is at `disk` in the sync folder.
    pub fn row_path_at_disk(&self, disk: &str) -> Result<String> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        if !any_conn(&conn)? {
            return Ok(disk.to_string());
        }
        Ok(row_side_conn(&conn, disk.trim_matches('/'))?.0)
    }
    /// The rows whose entry is at `disk` in the sync folder, as [`Self::file_rows_at_path`] gives them: a row whose
    /// entry is somewhere else is not among them, though its path is this one.
    pub fn file_rows_at_disk(&self, disk: &str) -> Result<Vec<FileEntry>> {
        let (row_side, id) = {
            let conn = self.0.lock().expect("state_db mutex poisoned");
            if any_conn(&conn)? {
                row_side_conn(&conn, disk.trim_matches('/'))?
            } else {
                drop(conn);
                return self.file_rows_at_path(disk);
            }
        };
        let mut rows = self.file_rows_at_path(&row_side)?;
        let mut kept = Vec::with_capacity(rows.len());
        for row in rows.drain(..) {
            if Some(&row.file_id) == id.as_ref() || self.moved_place(&row.file_id)?.is_none() {
                kept.push(row);
            }
        }
        Ok(kept)
    }
    /// The row whose entry is at `disk`, a live one before a trashed one ([`Self::file_rows_at_disk`]).
    pub fn get_file_by_disk_path(&self, disk: &str) -> Result<Option<FileEntry>> {
        if !self.any_moved_place()? {
            return self.get_file_by_path(disk);
        }
        Ok(self.file_rows_at_disk(disk)?.into_iter().next())
    }
    /// The lines that are due, folders before what may be in them (shorter row paths first), at most `limit`.
    pub fn due_moved_places(&self, now: i64, limit: usize) -> Result<Vec<(MovedPlace, FileEntry)>> {
        let due: Vec<MovedPlace> = {
            let conn = self.0.lock().expect("state_db mutex poisoned");
            conn.prepare_cached(&format!(
                "SELECT {PLACE_COLUMNS} FROM moved_places AS m JOIN files AS f ON f.file_id = m.file_id
                 WHERE m.retry_at <= ?1
                 ORDER BY length(TRIM(f.path, '/')) - length(replace(TRIM(f.path, '/'), '/', '')), m.since, m.file_id LIMIT ?2"
            ))?
            .query_map(params![now, i64::try_from(limit).unwrap_or(i64::MAX)], place_from_row)?
            .collect::<Result<_>>()?
        };
        let mut out = Vec::with_capacity(due.len());
        for place in due {
            if let Some(row) = self.get_file(&place.file_id)? {
                out.push((place, row));
            }
        }
        Ok(out)
    }
    /// The entry of `file_id` is at its row's place now (or it has none any more): its line goes, but only while it
    /// still says what `seen` said, so a place recorded meanwhile is kept.
    pub fn settle_moved_place(&self, seen: &MovedPlace) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn.execute(
            "DELETE FROM moved_places WHERE file_id = ?1 AND parent_id IS ?2 AND name = ?3",
            params![seen.file_id, seen.parent_id, seen.name],
        )? > 0)
    }
    /// The entry of `file_id` was found (or put) at `name` in `parent_id` (`None`: `name` is the whole path), which is
    /// not its row's place. It is due at once.
    pub fn set_moved_place(&self, file_id: &str, parent_id: Option<&str>, name: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO moved_places(file_id, parent_id, name, since)
             VALUES (?1, ?2, ?3, CAST(strftime('%s', 'now') AS INTEGER))
             ON CONFLICT(file_id) DO UPDATE SET parent_id = ?2, name = ?3, wait = NULL, attempts = 0, retry_at = 0
             WHERE parent_id IS NOT ?2 OR name IS NOT ?3 OR wait = 'missing'",
            params![file_id, parent_id, name],
        )?;
        Ok(())
    }
    /// The entry of `file_id` stays where it is for now: why, and when it is tried again.
    pub fn moved_place_waits(&self, file_id: &str, wait: PlaceWait, retry_at: i64) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE moved_places SET attempts = CASE WHEN wait IS ?2 THEN attempts + 1 ELSE 1 END, wait = ?2, retry_at = ?3
             WHERE file_id = ?1",
            params![file_id, wait.as_str(), retry_at],
        )?;
        Ok(())
    }
    /// The entry of `file_id` is gone, or its row is where it is: no line.
    pub fn forget_moved_place(&self, file_id: &str) -> Result<()> {
        forget_place_conn(&self.0.lock().expect("state_db mutex poisoned"), file_id)
    }
    /// A full walk found nothing more: the entries it was looking for are not in the sync folder, so their rows get a
    /// new entry at their own place.
    pub fn forget_missing_places(&self) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute("DELETE FROM moved_places WHERE wait = 'missing'", [])
    }
    /// The row paths (trimmed) of every item with a line, for a pass over many rows: only a row at or under one of
    /// them needs [`Self::disk_path_of`].
    pub fn moved_row_paths(&self) -> Result<HashSet<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "SELECT TRIM(f.path, '/') FROM moved_places AS m JOIN files AS f ON f.file_id = m.file_id",
        )?
        .query_map([], |r| r.get(0))?
        .collect()
    }
    /// The entries that wait for something a person can see: `(file_id, row path, why, since)`, oldest first.
    pub fn waiting_places(&self, limit: u32) -> Result<Vec<(String, String, PlaceWait, i64)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let rows = conn
            .prepare_cached(
                "SELECT m.file_id, f.path, m.wait, m.since FROM moved_places AS m JOIN files AS f ON f.file_id = m.file_id
                 WHERE m.wait IN ('name_refused', 'name_taken', 'in_use') AND f.status != 'trashing'
                 ORDER BY m.since, m.file_id LIMIT ?1",
            )?
            .query_map(params![limit], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get(3)?))
            })?
            .collect::<Result<Vec<(String, String, String, i64)>>>()?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, path, wait, since)| Some((id, path, PlaceWait::from_str(&wait)?, since)))
            .collect())
    }
    /// Whether an entry at another place than its row's, without a line, was renamed on this PC. Not before the first
    /// full walk under a version that keeps the lines: until then a rename made elsewhere may have left it.
    pub fn places_known(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM sync_state WHERE key = ?1)")?
            .query_row(params![PLACES_KNOWN_KEY], |r| r.get(0))
    }
    /// A full walk of the sync folder ended, reading what it needed to.
    pub fn full_walk_ended(&self) -> Result<()> {
        {
            let conn = self.0.lock().expect("state_db mutex poisoned");
            conn.execute(
                "INSERT INTO sync_state (key, value) VALUES (?1, '1') ON CONFLICT(key) DO NOTHING",
                params![PLACES_KNOWN_KEY],
            )?;
        }
        self.forget_missing_places()?;
        FIRST_WALK_OWED.store(false, Ordering::SeqCst);
        Ok(())
    }
    /// A run of the engine starts on this database: a library synced before is walked once before anything is placed.
    pub fn places_run_starts(&self) {
        let owed = FOLLOWS_PLACES && matches!(self.get_sync_cursor(), Ok(Some(_)) | Err(_));
        FIRST_WALK_OWED.store(owed, Ordering::SeqCst);
    }
}

/// Whether this run's first full walk is still owed: until it ends, an item that is not at its place may be somewhere
/// else in the sync folder, so no entry is made for it.
pub fn first_walk_owed() -> bool {
    FIRST_WALK_OWED.load(Ordering::SeqCst)
}
