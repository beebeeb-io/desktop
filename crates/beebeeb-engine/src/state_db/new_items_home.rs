//! New items in a folder whose share ended go to the account's own top level, with what is in them and with what is queued
//! for them (`engine_bridge::share_home` gives them their place and their name).
//!
//! An item keeps its row and its id until it is sent: a create in an own folder gets an own id then. Only the topmost new
//! item of a branch moves; the rest follows it.
//!
//! Must not: log a name or a path; move an item that is being sent, or one in the Trash; touch the sync folder. The entry
//! stays where it is, and `follow_places` brings it over.

use super::files::ended_shared_rows_conn;
use super::moved_places::{disk_path_conn, forget_place_conn};
use super::new_in_share::new_item_follows_its_row_conn;
use super::*;

/// What one refresh looks at; the files of a folder are never cut in two, so it can be more.
const MOST_ITEMS: usize = 200;
/// More folders above one another than an account can have: a walk up the rows always ends.
const MOST_FOLDERS_UP: usize = 256;

/// The items with a create or a change in the queue that may be new ones: the list of `with_new_items_conn`
/// (`ended_shares.rs`), which keeps the rows of those that stay.
const MAYBE_NEW_SQL: &str =
    "SELECT item.file_id, item.parent_id FROM operation_queue AS q CROSS JOIN files AS item ON item.file_id = q.file_id
     WHERE q.origin != 'backup'
       AND (q.kind = 'create_folder'
            OR (q.kind IN ('upload_version', 'upload_file')
                AND (item.namespace = 'my_files'
                     OR CASE WHEN json_valid(q.metadata_json)
                             THEN json_extract(q.metadata_json, '$.operation') END = 'create_file')))";

/// A new item, the topmost one there, in a folder that is not shared with this account any more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewItemToTake {
    pub file_id: String,
    pub path: String,
    pub folder_id: String,
    pub is_dir: bool,
    pub content_type: Option<String>,
}

/// Where it goes: `parent_id` `None` is the own top level. `name_encrypted`: its name, sealed for its id.
#[derive(Debug, Clone)]
pub struct NewItemHome {
    pub file_id: String,
    /// The folder and the path it was read with: moved or renamed since, it is left out.
    pub was_in: String,
    pub was_at: String,
    pub parent_id: Option<String>,
    pub path: String,
    pub name_encrypted: String,
}

/// The row of a new item.
struct NewRow {
    path: String,
    folder_id: Option<String>,
    is_dir: bool,
    content_type: Option<String>,
}

impl StateDb {
    /// The new items to take out of the shares that are not in `active`, in the order of their paths. Not one with
    /// something in it that is being sent, nor one under a folder in the Trash: the next refresh asks again.
    pub fn new_items_of_ended_shares(&self, active: &[String]) -> Result<Vec<NewItemToTake>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        // Nearly always none did: one look in an index for each share, before the queue is read.
        if !a_share_ended_conn(&conn, active)? {
            return Ok(Vec::new());
        }
        let maybe: Vec<(String, Option<String>)> = conn
            .prepare_cached(MAYBE_NEW_SQL)?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_>>()?;
        // Nearly always: before any row of a share is read.
        if maybe.is_empty() {
            return Ok(Vec::new());
        }
        let ended: HashSet<String> =
            ended_shared_rows_conn(&conn, active)?.into_iter().map(|row| row.file_id).collect();
        if ended.is_empty() {
            return Ok(Vec::new());
        }
        // Each item and each new folder is looked at once, however many items are in it.
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        for (file_id, _) in maybe {
            let mut id = file_id;
            for _ in 0..MOST_FOLDERS_UP {
                if !seen.insert(id.clone()) {
                    break;
                }
                let Some(row) = new_row_conn(&conn, &id)? else {
                    break;
                };
                let Some(folder_id) = row.folder_id else {
                    break;
                };
                if !ended.contains(&folder_id) {
                    id = folder_id;
                    continue;
                }
                if may_move_conn(&conn, &id)? {
                    found.push(NewItemToTake {
                        file_id: id,
                        path: row.path,
                        folder_id,
                        is_dir: row.is_dir,
                        content_type: row.content_type,
                    });
                }
                break;
            }
        }
        found.sort_by(|a, b| a.path.cmp(&b.path));
        if found.len() > MOST_ITEMS {
            let rest = found.split_off(MOST_ITEMS);
            let folders: HashSet<String> = found.iter().map(|item| item.folder_id.clone()).collect();
            found.extend(rest.into_iter().filter(|item| !item.is_dir && folders.contains(&item.folder_id)));
        }
        Ok(found)
    }

    /// The items of `homes` go to their new places, all in one transaction, each with what is in it: the rows, the queued
    /// creates and the lines of the change log. One that is no longer as it was read is left out. How many went.
    pub fn take_new_items_home(&self, homes: &[NewItemHome], now: i64) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if finder_accepts_closed_conn(&tx)? {
            return Ok(0);
        }
        let mut went = 0;
        for home in homes {
            if is_as_read_conn(&tx, home)? {
                take_home_conn(&tx, home, now)?;
                went += 1;
            }
        }
        tx.commit()?;
        Ok(went)
    }

    /// The new folder called `name` at the own top level that was not sent yet and has nothing in it, and is not in `given`.
    pub fn empty_new_folder_at_the_top(&self, name: &str, given: &[&str]) -> Result<Option<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(
            "SELECT item.file_id, item.path FROM operation_queue AS q CROSS JOIN files AS item ON item.file_id = q.file_id
             WHERE q.kind = 'create_folder' AND q.origin != 'backup'
               AND NULLIF(item.parent_id, '') IS NULL AND TRIM(item.path, '/') NOT LIKE '%/%'
               AND item.item_kind = 'folder' AND item.namespace = 'my_files' AND item.status != 'trashing'
               AND item.current_version <= 0 AND item.remote_updated_at <= 0
               AND NOT EXISTS (SELECT 1 FROM files AS inside WHERE inside.parent_id = item.file_id)",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
        for row in rows {
            let (file_id, path) = row?;
            if path_leaf(&path).to_lowercase() == name.to_lowercase() && !given.contains(&file_id.as_str()) {
                return Ok(Some(file_id));
            }
        }
        Ok(None)
    }
}

/// Whether a row names a share that is not in `active`: one look in the index for each share, however much is in it.
pub(super) fn a_share_ended_conn(conn: &Connection, active: &[String]) -> Result<bool> {
    let mut next = conn.prepare_cached("SELECT MIN(shared_root_id) FROM files WHERE shared_root_id > ?1")?;
    let mut at = String::new();
    while let Some(root) = next.query_row(params![at], |row| row.get::<_, Option<String>>(0))? {
        if !active.contains(&root) {
            return Ok(true);
        }
        at = root;
    }
    Ok(false)
}

/// The row of `file_id` when the server never had it, it is not in the Trash and its create is in the queue.
fn new_row_conn(conn: &Connection, file_id: &str) -> Result<Option<NewRow>> {
    conn.prepare_cached(&format!(
        "SELECT path, NULLIF(parent_id, ''), item_kind = 'folder', content_type FROM files
         WHERE file_id = ?1 AND current_version <= 0 AND remote_updated_at <= 0
           AND namespace = 'my_files' AND status != 'trashing'
           AND EXISTS (SELECT 1 FROM operation_queue AS o
                       WHERE o.file_id = files.file_id AND o.origin != 'backup' AND {CREATE_OP_SQL})"
    ))?
    .query_row(params![file_id], |row| {
        Ok(NewRow {
            path: row.get(0)?,
            folder_id: row.get(1)?,
            is_dir: row.get(2)?,
            content_type: row.get(3)?,
        })
    })
    .optional()
}

/// Nothing of `file_id` or of what is in it is being sent or was just sent, and no folder above it is in the Trash.
fn may_move_conn(conn: &Connection, file_id: &str) -> Result<bool> {
    let is_sent_now: bool = conn
        .prepare_cached(
            "WITH RECURSIVE inside(id) AS (
                 SELECT ?1
                 UNION
                 SELECT f.file_id FROM inside CROSS JOIN files AS f ON f.parent_id = inside.id)
             SELECT EXISTS (
                 SELECT 1 FROM inside CROSS JOIN operation_queue AS q ON q.file_id = inside.id
                 WHERE q.claim_id IS NOT NULL
                    OR EXISTS (SELECT 1 FROM upload_resume r WHERE r.op_id = q.op_id AND r.completed_version IS NOT NULL))",
        )?
        .query_row(params![file_id], |row| row.get(0))?;
    if is_sent_now {
        return Ok(false);
    }
    let under_the_trash: bool = conn
        .prepare_cached(
            "WITH RECURSIVE above(id) AS (
                 SELECT parent_id FROM files WHERE file_id = ?1
                 UNION
                 SELECT folder.parent_id FROM above CROSS JOIN files AS folder ON folder.file_id = above.id)
             SELECT EXISTS (SELECT 1 FROM above CROSS JOIN files AS f ON f.file_id = above.id WHERE f.status = 'trashing')",
        )?
        .query_row(params![file_id], |row| row.get(0))?;
    Ok(!under_the_trash)
}

/// The item is still what it was when its home was chosen, and the folder it goes to is there.
fn is_as_read_conn(conn: &Connection, home: &NewItemHome) -> Result<bool> {
    let Some(row) = new_row_conn(conn, &home.file_id)? else {
        return Ok(false);
    };
    if row.folder_id.as_deref() != Some(home.was_in.as_str()) || row.path != home.was_at {
        return Ok(false);
    }
    if let Some(parent_id) = &home.parent_id {
        let is_there: bool = conn
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM files WHERE file_id = ?1 AND item_kind = 'folder'
                                  AND namespace = 'my_files' AND status != 'trashing')",
            )?
            .query_row(params![parent_id], |found| found.get(0))?;
        if !is_there {
            return Ok(false);
        }
    }
    may_move_conn(conn, &home.file_id)
}

/// One item and what is in it, in the caller's transaction.
fn take_home_conn(conn: &Connection, home: &NewItemHome, now: i64) -> Result<()> {
    let id = home.file_id.as_str();
    move_row_with_entry_conn(conn, id, &home.was_at, &home.path, home.parent_id.as_deref())?;
    // Its create says the name and the place from now on.
    conn.prepare_cached(
        "DELETE FROM operation_queue
         WHERE file_id = ?1 AND kind IN ('rename_file', 'move_file') AND claim_id IS NULL",
    )?
    .execute(params![id])?;
    create_follows_conn(conn, id, now)?;
    conn.prepare_cached(&format!(
        "UPDATE operation_queue AS o
            SET target_path = ?2,
                metadata_json = json_set(CASE WHEN json_valid(o.metadata_json) THEN o.metadata_json ELSE '{{}}' END,
                                         '$.name_encrypted', ?3)
          WHERE o.file_id = ?1 AND o.origin != 'backup' AND {CREATE_OP_SQL}"
    ))?
    .execute(params![id, home.path, home.name_encrypted])?;
    row_is_an_own_one_conn(conn, id)?;
    if !crate::stored_path::has_place_on_windows(&disk_path_conn(conn, id, &home.path)?) {
        forget_place_conn(conn, id)?;
    }
    record_file_change_conn(&conn, id, FpChangeKind::Reparented, Some(home.was_in.clone()))?;

    // Not through an item of the share: that one goes with the share, and a new item in it has a home of its own.
    let inside: Vec<(String, bool)> = conn
        .prepare_cached(
            "WITH RECURSIVE inside(id, in_trash) AS (
                 SELECT file_id, status = 'trashing' FROM files WHERE parent_id = ?1 AND namespace = 'my_files'
                 UNION
                 SELECT f.file_id, f.status = 'trashing' FROM inside CROSS JOIN files AS f ON f.parent_id = inside.id
                  WHERE f.namespace = 'my_files')
             SELECT id, in_trash FROM inside",
        )?
        .query_map(params![id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_>>()?;
    for (id, in_trash) in inside {
        if !in_trash {
            create_follows_conn(conn, &id, now)?;
        }
        row_is_an_own_one_conn(conn, &id)?;
        record_file_change_conn(&conn, &id, FpChangeKind::Modified, None)?;
    }
    Ok(())
}

/// The create of `file_id`, whose row is in an own folder now, goes to that folder and is due.
fn create_follows_conn(conn: &Connection, file_id: &str, now: i64) -> Result<()> {
    if new_item_follows_its_row_conn(conn, file_id, now)? {
        return Ok(());
    }
    // Its folder did not change, or it was tried before and does not wait for a key.
    create_is_an_own_one_conn(conn, file_id, now)
}

/// The create of `file_id` names no share, says the folder its row is in and is due at once, as
/// [`new_item_follows_its_row_conn`] leaves one. An item without a create is not changed.
fn create_is_an_own_one_conn(conn: &Connection, file_id: &str, now: i64) -> Result<()> {
    let create: Option<String> = conn
        .prepare_cached(&format!(
            "SELECT o.op_id FROM operation_queue AS o
             WHERE o.file_id = ?1 AND o.origin != 'backup' AND {CREATE_OP_SQL} LIMIT 1"
        ))?
        .query_row(params![file_id], |row| row.get(0))
        .optional()?;
    let Some(op_id) = create else {
        return Ok(());
    };
    conn.prepare_cached(
        "UPDATE operation_queue
            SET parent_id = (SELECT NULLIF(parent_id, '') FROM files WHERE file_id = ?2),
                metadata_json = json_remove(CASE WHEN json_valid(metadata_json) THEN metadata_json ELSE '{}' END,
                                            '$.shared_root_id', '$.share_id', '$.permission_bits'),
                attempts = 0, next_retry_at = ?3, last_error = NULL, last_error_class = NULL,
                claim_id = NULL, claimed_at = NULL, updated_at = ?3,
                paused_reason = NULLIF(paused_reason, 'permission')
          WHERE op_id = ?1",
    )?
    .execute(params![op_id, file_id, now])?;
    conn.prepare_cached("DELETE FROM upload_resume WHERE op_id = ?1 AND completed_version IS NULL")?
        .execute(params![op_id])?;
    conn.prepare_cached(
        "UPDATE operation_queue SET parent_id = (SELECT NULLIF(parent_id, '') FROM files WHERE file_id = ?1)
          WHERE file_id = ?1 AND op_id != ?2 AND kind IN ('upload_version', 'upload_file')",
    )?
    .execute(params![file_id, op_id])?;
    Ok(())
}

/// The row of `file_id` names no share, and the account may do everything with it.
fn row_is_an_own_one_conn(conn: &Connection, file_id: &str) -> Result<()> {
    conn.prepare_cached(
        "UPDATE files SET permission_bits = ?2, shared_root_id = NULL, share_id = NULL, owner_email = NULL
         WHERE file_id = ?1",
    )?
    .execute(params![file_id, PERMISSION_READ | PERMISSION_WRITE | PERMISSION_OWNER])?;
    Ok(())
}
