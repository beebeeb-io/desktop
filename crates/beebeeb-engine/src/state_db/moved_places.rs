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
//! How a line ends: the entry is at its row's place (`follow_places` moved it, or found it there, also when the row came
//! back to the line's place); the row is gone (the trigger); the item is in the Trash and nothing of it is at the
//! line's place; or the entry is nowhere (`wait` = missing, and `follow_places` found nothing at a second look, right
//! before it drops the line). An ordinary file at the line's place is the item's newest save: its line stays.
//!
//! Every writer of `files.path` or `files.parent_id`, and what the trigger makes of it:
//! - `upsert_file_conn` then `set_file_contract_state_conn` (the pull, a folder's descendants after its rename, shared
//!   rows, a landing, a create here): one transaction, the path first and the parent second. A new row gets its parent
//!   while its path stays: no line. A rename: a line from the first write. A move: a line from the second, whose old
//!   parent is another folder than the one its path names. Below a renamed folder only the leading part changes: none.
//!   A shared row was made in the folder like any other, so its rename is followed.
//! - A first name after an unreadable one: the old path is empty, nothing was on disk, no line.
//! - `rehome_op`, the reconcile's remap and `ResolveParent`: another parent id for the same folder. The path stays and
//!   the old parent's path is the one it names: no line.
//! - `rehome_kept_row_conn` (its folder is gone): a line. `take_back_unsent_move`, `untrash` of the root: the row is in
//!   the Trash as it is written, and nothing of it is on disk: none.
//! - `enqueue_local_rename` (a file, or a folder with what is in it), `fold_local_rename`: the entry is at the new
//!   place already, so they have to call [`forget_place_conn`]; a line left there ends at the next look, which finds
//!   the entry at its row's place.
//! - `enqueue_app_rename` (Mac; Windows only for names it allows no file), `put_back_refused_rename` (Mac; Windows when
//!   the server refuses a change): a line, as for a pull.
//!
//! Only Windows has entries that can be cut off this way, so only Windows (and test builds) has the trigger: elsewhere
//! the table stays empty and every question here gives back the path it was asked with, after one lookup.

use super::*;
use std::collections::{BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Whether this build follows the entries of moved items (the trigger exists).
pub const FOLLOWS_PLACES: bool = cfg!(any(target_os = "windows", test, feature = "test-support"));

/// How many folders deep a place is followed; a deeper one, or a loop, reads as the row's own path.
const MAX_DEPTH: usize = 64;

/// `sync_state`: a full walk of the sync folder ended under a version that keeps this table, so an entry at another
/// place than its row's, without a line, was renamed on this PC.
const PLACES_KNOWN_KEY: &str = "places_known";

/// The first full walk of the sync folder this run owes (a library synced by an earlier run only).
#[derive(Debug, Clone, Copy)]
struct FirstWalk {
    /// Since when it can end: the account's list is in. `None`: it is not, so no walk that counts has begun.
    since: Option<Instant>,
    /// The newest row (its rowid) of the runs before this one. A later one is of an item that came in since, which has no
    /// entry anywhere. `None`: not known.
    last_known: Option<i64>,
}

static FIRST_WALK_OWED: Mutex<Option<FirstWalk>> = Mutex::new(None);

/// The walk may never end (a folder that keeps taking in new files, a disk that fails): new items are not kept out of
/// the sync folder for longer than this. An entry the walk has not found by then gets a second one at its row's place;
/// the older one is then a leftover, which nothing deletes.
const FIRST_WALK_WAIT: Duration = Duration::from_secs(15 * 60);

/// 0.9.5: the items whose own entry was deleted at an old place while the first walk is owed ([`note_entry_gone`]).
static ENTRY_GONE: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Something the placeholder pass was waiting for ended outside a tick ([`take_places_freed`]).
static PLACES_FREED: AtomicBool = AtomicBool::new(false);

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

/// The folder part of `path`, in SQL ('' at the top level).
fn folder_sql(path: &str) -> String {
    format!("rtrim(rtrim({path}, replace({path}, '/', '')), '/')")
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
    let (old_folder, new_folder) = (folder_sql(old), folder_sql(new));
    // A path that changed only because a folder above it did is no new place (its parent id and its name stay). A row
    // that never learned its parent is placed by its whole path; when the folder of that path is gone and the new one
    // is there, the folder was renamed, not the row. Another parent id for the folder the path names already is no
    // move, and a parent that becomes unknown while the path stays in a folder is lost knowledge.
    // A changed row is worth another look at once. One that is back at the line's own place keeps the line until that look,
    // which ends it once the rows of what is in it are back too, so that their numbers count again (`over_placeholder`).
    // A purged folder with entries still in it: their lines say where it was on disk (its own line, else its folder's
    // row and its name), so a name there can have more than one part.
    let own = "EXISTS (SELECT 1 FROM moved_places AS own WHERE own.file_id = OLD.file_id)";
    let up = "EXISTS (SELECT 1 FROM files AS up WHERE up.file_id = OLD.parent_id)";
    conn.execute_batch(&format!(
        "CREATE TRIGGER IF NOT EXISTS files_moved_place_follows_change
         AFTER UPDATE OF path, parent_id ON files
         WHEN OLD.status != 'trashing' AND {old} != '' AND {new} != ''
          AND ({old} IS NOT {new} OR OLD.parent_id IS NOT NEW.parent_id)
         BEGIN
             UPDATE moved_places SET wait = NULL, attempts = 0, retry_at = 0
             WHERE file_id = NEW.file_id AND (wait IS NOT NULL OR attempts != 0 OR retry_at != 0);
             INSERT INTO moved_places(file_id, parent_id, name, since)
             SELECT NEW.file_id, OLD.parent_id, CASE WHEN OLD.parent_id IS NULL THEN {old} ELSE {old_leaf} END,
                    CAST(strftime('%s', 'now') AS INTEGER)
             WHERE NOT EXISTS (SELECT 1 FROM moved_places WHERE file_id = NEW.file_id)
               AND ({old_leaf} IS NOT {new_leaf}
                    OR (OLD.parent_id IS NULL AND {old} IS NOT {new}
                        AND NOT ({old_folder} != '' AND {new_folder} != ''
                                 AND NOT EXISTS (SELECT 1 FROM files AS was
                                                 WHERE was.path IN ({old_folder}, '/' || {old_folder})
                                                   AND was.status != 'trashing')
                                 AND EXISTS (SELECT 1 FROM files AS now_at
                                             WHERE now_at.path IN ({new_folder}, '/' || {new_folder})
                                               AND now_at.item_kind = 'folder')))
                    OR (OLD.parent_id IS NOT NULL AND OLD.parent_id IS NOT NEW.parent_id
                        AND (NEW.parent_id IS NOT NULL OR instr({new}, '/') = 0)
                        AND NOT EXISTS (SELECT 1 FROM files AS was
                                        WHERE was.file_id = OLD.parent_id AND TRIM(was.path, '/') = {new_folder})));
         END;
         CREATE TRIGGER IF NOT EXISTS files_moved_place_follows_delete
         AFTER DELETE ON files
         BEGIN
             UPDATE moved_places SET
                 parent_id = CASE WHEN {own} THEN (SELECT own.parent_id FROM moved_places AS own WHERE own.file_id = OLD.file_id)
                                  WHEN {up} THEN OLD.parent_id END,
                 name = CASE WHEN {own} THEN (SELECT own.name FROM moved_places AS own WHERE own.file_id = OLD.file_id)
                             WHEN {up} THEN {old_leaf} ELSE {old} END || '/' || name
             WHERE parent_id = OLD.file_id AND ({old} != '' OR {own});
             DELETE FROM moved_places WHERE file_id = OLD.file_id;
         END;"
    ))?;
    super::shared_container::place_own_folders_beside(conn)
}

/// The row of `file_id` is where its entry is, or its entry is gone: no line.
pub(super) fn forget_place_conn(conn: &Connection, file_id: &str) -> Result<()> {
    conn.prepare_cached("DELETE FROM moved_places WHERE file_id = ?1")?
        .execute(params![file_id])?;
    Ok(())
}

/// A folder renamed here went from `was_at` to `is_at` on disk: the lines that hold a whole path in it follow.
pub(super) fn move_whole_paths_conn(conn: &Connection, was_at: &str, is_at: &str) -> Result<()> {
    conn.prepare_cached(
        "UPDATE moved_places SET name = ?2 || substr(name, length(?1) + 1)
         WHERE parent_id IS NULL AND substr(name, 1, length(?1) + 1) = ?1 || '/'",
    )?
    .execute(params![was_at.trim_matches('/'), is_at.trim_matches('/')])?;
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

/// `read`, or `empty` when this database has no such table: one opened for reading only that no 0.9.4 has opened yet
/// (such an open migrates nothing). Every other error stays one.
fn or_empty<T>(conn: &Connection, read: Result<T>, empty: T) -> Result<T> {
    match read {
        Err(_) if !conn.table_exists(None, "moved_places")? => Ok(empty),
        read => read,
    }
}

fn any_conn(conn: &Connection) -> Result<bool> {
    let any = conn
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM moved_places)")
        .and_then(|mut any| any.query_row([], |r| r.get(0)));
    or_empty(conn, any, false)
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

/// A line (`m`, its row `f`) a person is told about. An entry in use is no news on the first try: most are free again
/// within a minute.
const SHOWN_WAIT_SQL: &str = "f.status != 'trashing' AND (m.wait IN ('name_refused', 'name_taken')
     OR (m.wait = 'in_use' AND m.attempts >= 2 AND m.since <= CAST(strftime('%s', 'now') AS INTEGER) - 60))";

/// The problem id of the row that stands for every waiting entry with no row of its own ([`StateDb::retry_waiting_place`]).
pub const WAITING_PLACES_REST: &str = "more";

/// An entry that waits for something a person can see ([`StateDb::waiting_places`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingPlace {
    pub file_id: String,
    /// The row's path: what the account calls it.
    pub path: String,
    pub is_dir: bool,
    pub wait: PlaceWait,
    pub since: i64,
    /// What its entry is still called here, when that is another name than the row's (`None`: it was moved only).
    pub old_name: Option<String>,
}

const PLACE_COLUMNS: &str = "m.file_id, m.parent_id, m.name, m.wait, m.attempts, m.retry_at";

pub(super) fn place_conn(conn: &Connection, file_id: &str) -> Result<Option<MovedPlace>> {
    let place = conn
        .prepare_cached(&format!("SELECT {PLACE_COLUMNS} FROM moved_places AS m WHERE m.file_id = ?1"))
        .and_then(|mut place| place.query_row(params![file_id], place_from_row).optional());
    or_empty(conn, place, None)
}

/// The live row at `rel` (row side): its id and whether it has a line. One without a line comes first, then one in the
/// folder `parent` (two folders may have one name).
fn row_at_conn(conn: &Connection, rel: &str, parent: Option<&str>) -> Result<Option<(String, bool)>> {
    conn.prepare_cached(
        "SELECT f.file_id, EXISTS(SELECT 1 FROM moved_places AS m WHERE m.file_id = f.file_id) AS moved
         FROM files AS f WHERE f.path IN (?1, ?2) AND f.status != 'trashing'
         ORDER BY moved, f.parent_id IS NOT ?3, f.file_id LIMIT 1",
    )?
    .query_row(params![rel, toggled_slash(rel), parent], |r| Ok((r.get(0)?, r.get(1)?)))
    .optional()
}

/// The folder the row `file_id` is in, by id, while its path is still `folder` (what the row's own path says).
fn folder_of_conn(conn: &Connection, file_id: &str, folder: &str) -> Result<Option<String>> {
    conn.prepare_cached(
        "SELECT up.file_id FROM files AS f JOIN files AS up ON up.file_id = f.parent_id
         WHERE f.file_id = ?1 AND TRIM(up.path, '/') = ?2",
    )?
    .query_row(params![file_id, folder], |r| r.get(0))
    .optional()
}

/// Where the entry of `rel` (a path as rows store it, trimmed) is on disk. `own`: the item asked about, whose line
/// counts though another row has the same path. The folders above are followed by id while the rows know it, so an item
/// in one of two folders with one name is looked for in its own.
fn disk_rel_conn(conn: &Connection, rel: &str, own: Option<&str>, depth: usize) -> Result<String> {
    if depth >= MAX_DEPTH {
        return Ok(rel.to_string());
    }
    let mut end = rel.len();
    let mut item = own.map(str::to_string);
    loop {
        let at = &rel[..end];
        if item.is_none() {
            item = row_at_conn(conn, at, None)?.map(|(id, _)| id);
        }
        if let Some(place) = item.as_deref().map(|id| place_conn(conn, id)).transpose()?.flatten() {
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
        let Some(up) = at.rfind('/') else { break };
        item = match item {
            Some(id) => folder_of_conn(conn, &id, &at[..up])?,
            None => None,
        };
        end = up;
    }
    Ok(rel.to_string())
}

/// What the lines and paths say is at `disk` (a path in the sync folder): the row's path for it, and the item's id
/// when a row is there. A row whose own entry is somewhere else is never at its path.
fn row_side_conn(conn: &Connection, disk: &str) -> Result<(String, Option<String>)> {
    let (mut row_side, mut id) = (String::new(), None::<String>);
    // The last folder on the way that has a row, and where the names below it start.
    let (mut known, mut below) = (None::<String>, 0);
    let mut end = 0;
    for part in disk.split('/') {
        if id.is_some() {
            (known, below) = (id.take(), end + 1);
        }
        end += part.len() + usize::from(end > 0);
        let by_line: Option<(String, String)> = conn
            .prepare_cached(
                "SELECT m.file_id, f.path FROM moved_places AS m JOIN files AS f ON f.file_id = m.file_id
                 WHERE f.status != 'trashing' AND ((m.parent_id IS NULL AND m.name = ?1)
                    OR (m.parent_id = ?2 AND m.name = ?3)) ORDER BY m.parent_id IS NULL LIMIT 1",
            )?
            .query_row(params![&disk[..end], known, &disk[below..end]], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if let Some((moved, path)) = by_line {
            (row_side, id) = (path.trim_matches('/').to_string(), Some(moved));
            continue;
        }
        if !row_side.is_empty() {
            row_side.push('/');
        }
        row_side.push_str(part);
        let folder = known.as_deref().filter(|_| disk[below..end] == *part);
        id = row_at_conn(conn, &row_side, folder)?.and_then(|(id, moved)| (!moved).then_some(id));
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

/// [`StateDb::has_an_entry_outside`]: the lines of live items in a folder. As the two below it goes from the lines to
/// their rows (`CROSS JOIN` keeps that order).
pub(super) const LIVE_MOVED_PLACES_SQL: &str = "SELECT m.file_id, TRIM(f.path, '/'), f.parent_id
     FROM moved_places AS m CROSS JOIN files AS f ON f.file_id = m.file_id
     WHERE f.status != 'trashing' AND f.parent_id IS NOT NULL";

/// [`StateDb::moved_row_paths`].
pub(super) const MOVED_ROW_PATHS_SQL: &str =
    "SELECT TRIM(f.path, '/') FROM moved_places AS m CROSS JOIN files AS f ON f.file_id = m.file_id";

/// [`StateDb::moved_entries`].
pub(super) const MOVED_ENTRIES_SQL: &str =
    "SELECT m.file_id, TRIM(f.path, '/') FROM moved_places AS m CROSS JOIN files AS f ON f.file_id = m.file_id";

/// [`StateDb::is_the_only_folder_at`]: the live folders in one folder, by `idx_files_parent_id`.
const FOLDERS_IN_SQL: &str =
    "SELECT TRIM(path, '/') FROM files WHERE parent_id IS ?1 AND status != 'trashing' AND item_kind = 'folder'";

impl StateDb {
    /// Whether any entry is not at its row's place. The one lookup an idle tick makes.
    pub fn any_moved_place(&self) -> Result<bool> {
        any_conn(&self.0.lock().expect("state_db mutex poisoned"))
    }
    /// Whether some item's entry is still to be found: its line was not judged since the row changed, or the entry was at
    /// neither place. While every line waits for a name or a program, where each entry is, is known.
    pub fn any_entry_to_find(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let any = conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM moved_places WHERE wait IS NULL OR wait = 'missing')")
            .and_then(|mut any| any.query_row([], |r| r.get(0)));
        or_empty(&conn, any, true)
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
    /// The entry of `row` was put where `row.path` says, by the line `seen`: the line goes. When the row was changed
    /// meanwhile, that place is the old one now, so the line takes it instead: `false`.
    pub fn moved_place_followed(&self, seen: &MovedPlace, row: &FileEntry) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let still_there: bool = tx
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM files WHERE file_id = ?1 AND path = ?2 AND parent_id IS ?3)")?
            .query_row(params![row.file_id, row.path, row.parent_id], |r| r.get(0))?;
        if still_there {
            tx.execute(
                "DELETE FROM moved_places WHERE file_id = ?1 AND parent_id IS ?2 AND name = ?3",
                params![seen.file_id, seen.parent_id, seen.name],
            )?;
        } else {
            let path = row.path.trim_matches('/');
            let name = match row.parent_id {
                Some(_) => path.rsplit('/').next().unwrap_or(path),
                None => path,
            };
            tx.execute(
                "UPDATE moved_places SET parent_id = ?2, name = ?3, wait = NULL, attempts = 0, retry_at = 0 WHERE file_id = ?1",
                params![row.file_id, row.parent_id, name],
            )?;
        }
        tx.commit()?;
        Ok(still_there)
    }
    /// Whether the entry of `row` is, by its line `seen`, in another folder than its row's, and that folder waits to be moved
    /// itself. The entry can be at its row's path all the same (two folders of one name change places); it would go away
    /// with the folder it is in, so its line stays until that one moved.
    pub(crate) fn goes_with_another_folder(&self, seen: &MovedPlace, row: &FileEntry) -> Result<bool> {
        let Some(folder) = seen.parent_id.as_deref().filter(|folder| row.parent_id.as_deref() != Some(*folder)) else {
            return Ok(false);
        };
        let Some(folder) = self.get_file(folder)? else {
            return Ok(false);
        };
        let on_disk = self.disk_path_of(&folder.file_id, &folder.path)?;
        Ok(on_disk.trim_matches('/').to_lowercase() != folder.path.trim_matches('/').to_lowercase())
    }
    /// The entry of `file_id` was found (or put) at `name` in `parent_id` (`None`: `name` is the whole path), which is
    /// not its row's place. It is due at once. Nothing is written for a row that is gone: no trigger would end that line.
    pub fn set_moved_place(&self, file_id: &str, parent_id: Option<&str>, name: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO moved_places(file_id, parent_id, name, since)
             SELECT ?1, ?2, ?3, CAST(strftime('%s', 'now') AS INTEGER)
             WHERE EXISTS (SELECT 1 FROM files WHERE file_id = ?1)
             ON CONFLICT(file_id) DO UPDATE SET parent_id = ?2, name = ?3, wait = NULL, attempts = 0, retry_at = 0
             WHERE parent_id IS NOT ?2 OR name IS NOT ?3 OR wait = 'missing'",
            params![file_id, parent_id, name],
        )?;
        Ok(())
    }
    /// The entry of `file_id` stays where it is for now: why, and when it is tried again. `None`: it waits for something
    /// of our own (its new folder is not made yet, another entry goes first), which nobody has to know.
    pub fn moved_place_waits(&self, file_id: &str, wait: Option<PlaceWait>, retry_at: i64) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE moved_places SET attempts = CASE WHEN wait IS ?2 THEN attempts + 1 ELSE 1 END, wait = ?2, retry_at = ?3
             WHERE file_id = ?1",
            params![file_id, wait.map(PlaceWait::as_str), retry_at],
        )?;
        Ok(())
    }
    /// "Try again" on one waiting entry: it is due at the next tick. `false`: it waits for nothing any more.
    pub fn try_moved_place_now(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn.execute("UPDATE moved_places SET retry_at = 0 WHERE file_id = ?1", params![file_id])? > 0)
    }
    /// Entries were moved: the ones that wait for something of our own are looked at again at the next tick. Not a line
    /// never tried: it waits for its op, so a program that is saving can delete the entry first (`entry_is_at_conn`).
    pub fn wake_quiet_places(&self) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE moved_places SET retry_at = 0 WHERE wait IS NULL AND attempts != 0 AND retry_at != 0",
            [],
        )
    }
    /// The entry of `file_id` is gone, or its row is where it is: no line.
    pub fn forget_moved_place(&self, file_id: &str) -> Result<()> {
        forget_place_conn(&self.0.lock().expect("state_db mutex poisoned"), file_id)
    }
    /// A full walk found nothing more: the entries that were missing are looked for once more at the next tick. Nothing
    /// ends here: a program's save can have put one back since it was missed.
    fn look_again_for_missing_places(&self) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute("UPDATE moved_places SET retry_at = 0 WHERE wait = 'missing' AND retry_at != 0", [])
    }
    /// Whether a live item that the account has in the folder `file_id`, at any depth, has its entry outside that folder
    /// here: trashed now, the folder would take it along.
    pub(crate) fn has_an_entry_outside(&self, file_id: &str) -> Result<bool> {
        if !self.any_moved_place()? {
            return Ok(false);
        }
        let mut folders: HashSet<String> = self.live_folders_inside(file_id)?.into_iter().collect();
        folders.insert(file_id.to_string());
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let Some(path) = get_file_conn(&conn, file_id)?.map(|row| row.path) else {
            return Ok(false);
        };
        let own = disk_rel_conn(&conn, path.trim_matches('/'), Some(file_id), 0)?.to_lowercase() + "/";
        let mut lines = conn.prepare_cached(LIVE_MOVED_PLACES_SQL)?;
        let mut lines = lines.query([])?;
        while let Some(line) = lines.next()? {
            let (id, path, parent): (String, String, String) = (line.get(0)?, line.get(1)?, line.get(2)?);
            if folders.contains(&parent) && !disk_rel_conn(&conn, &path, Some(&id), 0)?.to_lowercase().starts_with(&own) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    /// The row paths (trimmed) of every item with a line, for a pass over many rows: only a row at or under one of
    /// them needs [`Self::disk_path_of`].
    pub fn moved_row_paths(&self) -> Result<HashSet<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let paths = conn
            .prepare_cached(MOVED_ROW_PATHS_SQL)
            .and_then(|mut paths| paths.query_map([], |r| r.get(0))?.collect());
        or_empty(&conn, paths, HashSet::new())
    }
    /// Every item with a line, for a pass over many rows: `(file_id, row path, where its entry is)`, both trimmed.
    pub fn moved_entries(&self) -> Result<Vec<(String, String, String)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let rows: Vec<(String, String)> = conn
            .prepare_cached(MOVED_ENTRIES_SQL)?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_>>()?;
        rows.into_iter()
            .map(|(id, path)| {
                let disk = disk_rel_conn(&conn, &path, Some(&id), 0)?;
                Ok((id, path, disk))
            })
            .collect()
    }
    /// Whether the folder at `disk` in the sync folder is that of one live row, also when case does not count. `false` too
    /// when no row is known for it, or its row does not say which folder it is in. Reads the folders beside it.
    pub(crate) fn is_the_only_folder_at(&self, disk: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let (_, Some(id)) = row_side_conn(&conn, disk.trim_matches('/'))? else {
            return Ok(false);
        };
        let Some(row) = get_file_conn(&conn, &id)? else {
            return Ok(false);
        };
        let path = row.path.trim_matches('/');
        if !row.is_dir() || (row.parent_id.is_none() && path.contains('/')) {
            return Ok(false);
        }
        let place = path.to_lowercase();
        let mut beside = conn.prepare_cached(FOLDERS_IN_SQL)?;
        let mut beside = beside.query(params![row.parent_id])?;
        let mut here = 0;
        while let Some(folder) = beside.next()? {
            here += usize::from(folder.get::<_, String>(0)?.to_lowercase() == place);
        }
        Ok(here == 1)
    }
    /// The entries that wait for something a person can see: the ones that need the person first, then the ones that are
    /// in use, oldest first.
    pub fn waiting_places(&self, limit: u32) -> Result<Vec<WaitingPlace>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let rows = conn
            .prepare_cached(&format!(
                "SELECT m.file_id, f.path, f.item_kind = 'folder', m.wait, m.since, m.name
                 FROM moved_places AS m JOIN files AS f ON f.file_id = m.file_id
                 WHERE {SHOWN_WAIT_SQL} ORDER BY m.wait = 'in_use', m.since, m.file_id LIMIT ?1"
            ))
            .and_then(|mut rows| {
                rows.query_map(params![limit], |r| {
                    let (path, wait, name): (String, String, String) = (r.get(1)?, r.get(3)?, r.get(5)?);
                    let leaf = |path: &str| path.trim_matches('/').rsplit('/').next().unwrap_or_default().to_string();
                    let old = leaf(&name);
                    let (file_id, is_dir, since) = (r.get(0)?, r.get(2)?, r.get(4)?);
                    Ok(PlaceWait::from_str(&wait).map(|wait| WaitingPlace {
                        file_id,
                        is_dir,
                        wait,
                        since,
                        // Never the mover's own name for an entry that swaps places with another.
                        old_name: (old != leaf(&path) && !crate::follow_places::is_temporary_name(&old)).then_some(old),
                        path,
                    }))
                })?
                .collect::<Result<Vec<_>>>()
            });
        Ok(or_empty(&conn, rows, Vec::new())?.into_iter().flatten().collect())
    }
    /// "Try again" on a waiting entry (`which`: its file id, or [`WAITING_PLACES_REST`]: every one a try can help). One
    /// that waits for nothing any more is done: no error, nothing written.
    pub fn retry_waiting_place(&self, which: &str) -> Result<()> {
        if which != WAITING_PLACES_REST {
            return self.try_moved_place_now(which).map(|_| ());
        }
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let tried = conn.execute("UPDATE moved_places SET retry_at = 0 WHERE wait IN ('name_taken', 'in_use')", []);
        or_empty(&conn, tried.map(|_| ()), ())
    }
    /// How many entries wait for something a person can see, per reason (the ones [`Self::waiting_places`] lists).
    pub fn waiting_place_counts(&self) -> Result<Vec<(PlaceWait, u64)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let counts = conn
            .prepare_cached(&format!(
                "SELECT m.wait, COUNT(*) FROM moved_places AS m JOIN files AS f ON f.file_id = m.file_id
                 WHERE {SHOWN_WAIT_SQL} GROUP BY m.wait ORDER BY m.wait"
            ))
            .and_then(|mut counts| {
                counts
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<Vec<(String, i64)>>>()
            });
        Ok(or_empty(&conn, counts, Vec::new())?
            .into_iter()
            .filter_map(|(wait, n)| Some((PlaceWait::from_str(&wait)?, u64::try_from(n).ok()?)))
            .collect())
    }
    /// Whether an entry at another place than its row's, without a line, was renamed on this PC. Not before the first
    /// full walk under a version that keeps the lines: until then a rename made elsewhere may have left it.
    pub fn places_known(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM sync_state WHERE key = ?1)")?
            .query_row(params![PLACES_KNOWN_KEY], |r| r.get(0))
    }
    /// A full walk of the sync folder ended, reading what it needed to, with the account's list in since it began.
    /// Missing entries are given up by the next follow pass, whose ended lines ask for the placeholder pass.
    /// `every_place`: false when it saw folders of shares whose rows are not here yet. New items need not wait any longer
    /// then, but where every entry is, is not known before the walk after that.
    pub fn full_walk_ended(&self, every_place: bool) -> Result<()> {
        if !FOLLOWS_PLACES {
            return Ok(());
        }
        if every_place {
            let conn = self.0.lock().expect("state_db mutex poisoned");
            conn.execute(
                "INSERT INTO sync_state (key, value) VALUES (?1, '1') ON CONFLICT(key) DO NOTHING",
                params![PLACES_KNOWN_KEY],
            )?;
        }
        self.look_again_for_missing_places()?;
        if first_walk().take().is_some() {
            PLACES_FREED.store(true, Ordering::SeqCst);
        }
        Ok(())
    }
    /// A run of the engine starts on this database: a library synced before is walked once before anything is placed.
    /// One that was never synced has nothing to find, so its first population waits for nothing. `rebuilt`: this
    /// database is new, but the sync folder is an earlier one's (`local_state::RebuiltCheck`), with all its entries.
    pub fn places_run_starts(&self, rebuilt: bool) {
        let cursor = self.get_sync_cursor();
        let owed = FOLLOWS_PLACES && (rebuilt || matches!(cursor, Ok(Some(_)) | Err(_)));
        let last_known = if rebuilt { None } else { self.last_row().ok() };
        *first_walk() = owed.then(|| FirstWalk {
            since: (!matches!(cursor, Ok(None))).then(Instant::now),
            last_known,
        });
        entry_gone().clear();
        PLACES_FREED.store(false, Ordering::SeqCst);
    }
    fn last_row(&self) -> Result<i64> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row("SELECT COALESCE(MAX(rowid), 0) FROM files", [], |row| row.get(0))
    }
    /// The items that are only online and may get an entry though the first walk is still owed: the ones that came in since
    /// this run began, and the ones whose entry was deleted in it ([`note_entry_gone`]). `None`: it is not owed, so every one may.
    pub fn placeable_before_the_walk(&self) -> Result<Option<HashSet<String>>> {
        let Some(walk) = (*first_walk()).filter(FirstWalk::is_owed) else {
            entry_gone().clear();
            return Ok(None);
        };
        let gone = entry_gone().clone();
        self.placeable_with(walk.last_known, gone).map(Some)
    }
    /// The online-only items after the row `last_known` (`None`: not known, so none of them), with `gone`.
    pub(crate) fn placeable_with(&self, last_known: Option<i64>, gone: BTreeSet<String>) -> Result<HashSet<String>> {
        let mut placeable: HashSet<String> = gone.into_iter().collect();
        let Some(last_known) = last_known else {
            return Ok(placeable);
        };
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut new = conn.prepare_cached("SELECT file_id FROM files WHERE rowid > ?1 AND +status = 'cloud_only'")?;
        for id in new.query_map(params![last_known], |row| row.get(0))? {
            placeable.insert(id?);
        }
        Ok(placeable)
    }
}

impl FirstWalk {
    fn is_owed(&self) -> bool {
        self.since.is_none_or(|since| since.elapsed() < FIRST_WALK_WAIT)
    }
}

/// Rows became online only outside a tick: the placeholder pass is due.
pub fn note_places_freed() {
    PLACES_FREED.store(true, Ordering::SeqCst);
}

/// The entry of `file_id` named the item and was deleted at a place the account does not have it any more: the walk has
/// none to find, so the item need not wait for it. The caller made the row online only.
pub fn note_entry_gone(file_id: &str) {
    if first_walk_owed() {
        entry_gone().insert(file_id.to_string());
    }
    note_places_freed();
}

fn entry_gone() -> std::sync::MutexGuard<'static, BTreeSet<String>> {
    ENTRY_GONE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn first_walk() -> std::sync::MutexGuard<'static, Option<FirstWalk>> {
    FIRST_WALK_OWED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether this run's first full walk is still owed: until it ends, an item that is not at its place may be somewhere
/// else in the sync folder, so no entry is made for it. At most [`FIRST_WALK_WAIT`] once the account's list is in.
pub fn first_walk_owed() -> bool {
    first_walk().as_ref().is_some_and(FirstWalk::is_owed)
}

/// The account's list came in, in this run: a walk from now on says where every entry is, and its time starts.
pub fn first_walk_can_begin() {
    if let Some(walk) = first_walk().as_mut() {
        walk.since.get_or_insert_with(Instant::now);
    }
}

/// Whether, since the last call, the first walk ended (or its time was up), or rows became online only
/// ([`note_places_freed`]): rows that were held back may have an entry made now, though nothing on disk or in the account
/// changed. Which rows, it does not say (`runner::Freed::Unknown`).
pub fn take_places_freed() -> bool {
    let time_is_up = {
        let mut owed = first_walk();
        let up = owed.as_ref().is_some_and(|walk| !walk.is_owed());
        if up {
            *owed = None;
        }
        up
    };
    PLACES_FREED.swap(false, Ordering::SeqCst) || time_is_up
}
