//! 0.9.4: one item in the Trash. A folder deleted in Explorer arrives as one delete per thing in it, and then the
//! folder. The server takes a folder and what is in it as one item only when nothing in it was trashed before, so a
//! trash made in the sync folder waits a moment (`watcher/trash_hold.rs`), and a folder's trash takes the place of the
//! trashes of what is in it that nobody sent yet.
//!
//! While it waits the delete can be taken back ([`StateDb::undo_unsent_trash`]): Ctrl+Z, a restore from the Recycle Bin,
//! or a program that saves by delete and write. Also when it was tried and failed: the server may have
//! it all the same, so a restore is queued then. A new delete drops that restore. An item somebody else shared cannot be
//! restored from here: its delete is taken back only while no try of it reached the server ([`NO_CONNECTION`]).

use super::new_in_share::{PlaceOfNew, place_of_new_conn};
use super::removals::{PRUNED_ROW_COLUMNS, pruned_row, with_places_conn};
use super::*;
use std::collections::HashSet;

/// The trashes that wait for the deletes to end: never tried, and due after `?1`. A trash that failed has an attempt.
const HELD_TRASH_SQL: &str =
    "kind = 'trash_file' AND attempts = 0 AND claim_id IS NULL AND paused_reason IS NULL AND next_retry_at > ?1";

/// 0.9.5: what a folder deleted here needs to be put back with what went with it after its delete reached the account.
pub(super) fn create_table(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS trash_undo_folders (
            folder_id TEXT PRIMARY KEY,
            trashed_at INTEGER NOT NULL,
            trashed_before TEXT NOT NULL DEFAULT '[]',
            restores TEXT NOT NULL DEFAULT '[]'
        );",
    )?;
    // A test build of 0.9.5 made it without.
    ensure_column(conn, "trash_undo_folders", "restores", "TEXT NOT NULL DEFAULT '[]'")?;
    // 0.9.6: the number the folder has on the disk, as decimal text; empty while it is not known.
    ensure_column(conn, "trash_undo_folders", "disk_id", "TEXT NOT NULL DEFAULT ''")
}

/// The trash `op` was queued in this transaction. When it is a folder's, the trashes of what is in it leave the queue:
/// their rows stay in the Trash with the folder. Only those never sent, tried, claimed or paused; and the
/// restores that wait: `op` keeps those in mind, for when it is taken back itself ([`ask_again_conn`]). Found by
/// `parent_id`, never by path (another folder can have the same path, backlog 1898). Kept, with all that is in it: an item whose
/// move to another folder was not sent (its own trash may have ended that move), because the server still has it where it
/// was, outside this folder perhaps. And
/// a trash whose item has another operation on its way: that one's landing asks for it. Windows only: elsewhere the
/// system deletes a folder as one item.
pub(super) fn drop_trashes_inside_conn(tx: &Connection, op: &PendingOperation) -> Result<usize> {
    if op.kind != OperationKind::TrashFile || !cfg!(any(target_os = "windows", test)) {
        return Ok(0);
    }
    let Some(folder_id) = op.file_id.as_deref() else {
        return Ok(0);
    };
    let mut restores = HashSet::new();
    let own = tx.execute(
        "DELETE FROM operation_queue WHERE file_id = ?1 AND kind = 'restore_file' AND claim_id IS NULL",
        params![folder_id],
    )?;
    if own != 0 {
        restores.insert(folder_id.to_string());
        note_restores_conn(tx, &op.op_id, &restores)?;
    }
    // What an earlier trash of it ended is over, unless that one is still in the queue.
    tx.execute(
        "DELETE FROM sync_state WHERE key = ?1 || ?2
            AND NOT EXISTS (SELECT 1 FROM operation_queue WHERE file_id = ?2 AND kind = 'trash_file' AND op_id != ?3)",
        params![super::new_in_share::ENDED_MOVES_KEY, folder_id, op.op_id],
    )?;
    // Also a folder someone shared with this person: its owner's Trash takes it in the same way. Only what is in it by the
    // account's list is of the same kind.
    let kind: Option<String> = tx
        .query_row(
            "SELECT namespace FROM files WHERE file_id = ?1 AND item_kind = 'folder'
                AND EXISTS(SELECT 1 FROM operation_queue WHERE kind IN ('trash_file', 'restore_file') AND op_id != ?2)",
            params![folder_id, op.op_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(kind) = kind else {
        return Ok(0);
    };
    const MOVE_UNSENT: &str = "EXISTS (SELECT 1 FROM operation_queue m WHERE m.file_id = f.file_id
                AND (m.kind = 'move_file'
                     OR CASE WHEN json_valid(m.metadata_json)
                         THEN json_extract(m.metadata_json, '$.parent_changed') END = 1))";
    // `CROSS JOIN` and `+` fix the plan: by `parent_id`, never all rows of the account once per item in the folder.
    let dropped: Vec<(String, String, String)> = tx
        .prepare(&format!(
            "WITH RECURSIVE inside(file_id) AS (
                 SELECT f.file_id FROM files f
                  WHERE f.parent_id = ?1 AND +f.namespace = ?3 AND NOT {MOVE_UNSENT}
                 UNION
                 SELECT f.file_id FROM inside CROSS JOIN files f ON f.parent_id = inside.file_id
                  WHERE +f.namespace = ?3 AND NOT {MOVE_UNSENT}
             )
             DELETE FROM operation_queue
              WHERE (kind = 'restore_file' OR (kind = 'trash_file' AND attempts = 0)) AND op_id != ?2 AND file_id != ?1
                AND claim_id IS NULL AND claimed_at IS NULL AND paused_reason IS NULL
                AND file_id IN (SELECT file_id FROM inside)
                AND NOT EXISTS (SELECT 1 FROM operation_queue o
                                 WHERE o.file_id = operation_queue.file_id AND o.claim_id IS NOT NULL)
                AND NOT EXISTS (SELECT 1 FROM sync_state WHERE key = ?4 || operation_queue.file_id)
              RETURNING kind, file_id, {RESTORES_SQL}"
        ))?
        .query_map(params![folder_id, op.op_id, kind, super::new_in_share::ENDED_MOVES_KEY], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<Result<_>>()?;
    let known = restores.len();
    for (kind, file_id, kept) in &dropped {
        restores.extend(ids_of(kept));
        if kind == OperationKind::RestoreFile.as_str() {
            restores.insert(file_id.clone());
        }
    }
    if restores.len() != known {
        note_restores_conn(tx, &op.op_id, &restores)?;
    }
    Ok(dropped.len())
}

/// The items a queued trash took a waiting restore from, a JSON list of ids.
const RESTORES_SQL: &str = "COALESCE(CASE WHEN json_valid(metadata_json)
                                      THEN json_extract(metadata_json, '$.restores') END, '[]')";

fn ids_of(list: &str) -> Vec<String> {
    serde_json::from_str(list).unwrap_or_default()
}

fn note_restores_conn(tx: &Connection, op_id: &str, restores: &HashSet<String>) -> Result<()> {
    tx.execute(
        "UPDATE operation_queue SET metadata_json = json_set(COALESCE(metadata_json, '{}'), '$.restores', json(?2))
          WHERE op_id = ?1",
        params![op_id, serde_json::json!(restores).to_string()],
    )?;
    Ok(())
}

/// What the waiting trash of `file_id` took a restore from ([`drop_trashes_inside_conn`]).
fn restores_of_trash_conn(tx: &Connection, file_id: &str) -> Result<Vec<String>> {
    let lists: Vec<String> = tx
        .prepare_cached(&format!(
            "SELECT {RESTORES_SQL} FROM operation_queue WHERE file_id = ?1 AND kind = 'trash_file'"
        ))?
        .query_map(params![file_id], |row| row.get(0))?
        .collect::<Result<_>>()?;
    Ok(lists.iter().flat_map(|list| ids_of(list)).collect())
}

/// A trash was taken back that had dropped the restores of `items`. The account still has those in its Trash, from the
/// delete before, and they are live here: it is asked for them again, or they would leave this PC with its next list.
/// Also for a file whose row is still in the Trash while its folder is live: its folder's delete dropped its restore.
fn ask_again_conn(tx: &Connection, items: &[String]) -> Result<()> {
    for file_id in items {
        let owed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM files f WHERE f.file_id = ?1
                              AND (f.status != 'trashing'
                                   OR (f.item_kind = 'file'
                                       AND EXISTS(SELECT 1 FROM files p
                                                   WHERE p.file_id = f.parent_id AND p.status != 'trashing'))))
                AND NOT EXISTS(SELECT 1 FROM operation_queue
                                WHERE file_id = ?1 AND kind IN ('restore_file', 'trash_file'))",
            params![file_id],
            |row| row.get(0),
        )?;
        if !owed {
            continue;
        }
        let now = now_secs();
        insert_operation_conn(
            tx,
            &PendingOperation {
                op_id: uuid::Uuid::new_v4().to_string(),
                kind: OperationKind::RestoreFile,
                file_id: Some(file_id.clone()),
                parent_id: None,
                target_path: None,
                metadata_json: Some(serde_json::json!({ "operation": "restore_file" }).to_string()),
                payload_path: None,
                base_version: None,
                base_object_version_id: None,
                attempts: 0,
                max_attempts: 25,
                next_retry_at: now,
                last_error: None,
                backup_source_key: None,
                created_at: now,
                updated_at: now,
            },
        )?;
    }
    Ok(())
}

/// The create `c` of a file, in the queue, that no attempt has sent: its folder is not made yet, or it is in a folder
/// somebody else shared. Then it is all the same whether the app made the file (a write id) or the sync folder.
const UNSENT_CREATE_SQL: &str = "(c.last_error IS 'item_key_not_here'
      OR EXISTS (SELECT 1 FROM operation_queue above WHERE above.kind = 'create_folder' AND above.file_id = c.parent_id))";

/// Whether the item of the trash `op` was made here and its create is still in the queue, in any state: sent now, the
/// trash names an item the server does not know, and the create that lands later makes it live again there. Also one that
/// Finder or the app made (a write id).
pub(super) fn trash_waits_for_its_create_conn(tx: &Connection, op: &PendingOperation) -> Result<bool> {
    if op.kind != OperationKind::TrashFile {
        return Ok(false);
    }
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM operation_queue c
          WHERE c.file_id = ?1 AND c.op_id != ?2
            AND (c.kind = 'create_folder'
                 OR (c.kind IN ('upload_version', 'upload_file')
                     AND CASE WHEN json_valid(c.metadata_json)
                         THEN json_extract(c.metadata_json, '$.operation') END = 'create_file')))",
        params![op.file_id, op.op_id],
        |row| row.get(0),
    )
}

/// A first upload of a new file the account had no room for, or took no changes for, that is in the Trash here with its
/// delete still in the queue: the change of the file in `files`, the queue row in `operation_queue` as `c`. A Mac keeps
/// the only copy for a put back ([`is_last_copy_in_trash_conn`]). Never once its completion is recorded: the account has
/// the file then. Selected with `FROM` and `WHERE` together, to be joined with conditions of its own.
pub(super) const REFUSED_IN_TRASH_SQL: &str = "FROM operation_queue c JOIN files f ON f.file_id = c.file_id
          WHERE c.kind IN ('upload_version', 'upload_file')
            AND CASE WHEN json_valid(c.metadata_json)
                THEN json_extract(c.metadata_json, '$.operation') END = 'create_file'
            AND c.last_error IN ('quota_exceeded', 'account_refused')
            AND f.status = 'trashing' AND f.namespace = 'my_files'
            AND f.current_version <= 0 AND f.remote_updated_at <= 0
            AND EXISTS (SELECT 1 FROM operation_queue t WHERE t.file_id = c.file_id AND t.kind = 'trash_file')
            AND NOT EXISTS (SELECT 1 FROM upload_resume r
                             WHERE r.op_id = c.op_id AND r.completed_version IS NOT NULL)";

/// Whether the change `op_id` is the first upload of a new file the account had no room for, or took no changes for, that is
/// in the Trash here with its delete still in the queue ([`REFUSED_IN_TRASH_SQL`]).
pub(super) fn is_refused_new_file_in_trash_conn(conn: &Connection, op_id: &str) -> Result<bool> {
    conn.prepare_cached(&format!("SELECT EXISTS(SELECT 1 {REFUSED_IN_TRASH_SQL} AND c.op_id = ?1)"))?
        .query_row(params![op_id], |row| row.get(0))
}

/// What was in the Trash already in the folder `folder_id`, before its own delete marks the rest: each item (nothing of
/// what is in it) and whether a trash of it was in the queue. Of a folder whose trash is, also what that one lists as in
/// the Trash before it: the folder's trash can take its place, and its list goes with it.
pub(super) fn trashed_inside_conn(tx: &Connection, folder_id: &str) -> Result<Vec<(String, bool)>> {
    tx.prepare_cached(
        "WITH RECURSIVE inside(file_id, trashed) AS (
             SELECT ?1, 0
             UNION
             SELECT f.file_id, f.status = 'trashing' FROM inside CROSS JOIN files f ON f.parent_id = inside.file_id
              WHERE inside.trashed = 0
         )
         SELECT file_id, EXISTS(SELECT 1 FROM operation_queue o
                                 WHERE o.file_id = inside.file_id AND o.kind = 'trash_file')
           FROM inside WHERE trashed = 1
         UNION
         SELECT f.file_id, 0
           FROM inside CROSS JOIN operation_queue o ON o.file_id = inside.file_id
           CROSS JOIN json_each(CASE WHEN json_valid(o.metadata_json)
                                     THEN json_extract(o.metadata_json, '$.trashed_before') END) earlier
           CROSS JOIN files f ON f.file_id = earlier.value
          WHERE inside.trashed = 1 AND o.kind = 'trash_file' AND f.status = 'trashing'",
    )?
    .query_map(params![folder_id], |row| Ok((row.get(0)?, row.get(1)?)))?
    .collect()
}

/// `before` ([`trashed_inside_conn`]) are items of their own in the Trash, but for those whose trash the folder's just
/// took over: an undo of the folder's delete leaves them there, so the folder's trash `op` says which they are.
pub(super) fn note_trashed_before_conn(
    tx: &Connection,
    op: &PendingOperation,
    before: Vec<(String, bool)>,
) -> Result<()> {
    let mut own = Vec::new();
    for (file_id, queued) in before {
        if !queued || has_trash_conn(tx, &file_id)? {
            own.push(file_id);
        }
    }
    let listed = serde_json::Value::from(own.clone()).to_string();
    if !own.is_empty() {
        tx.execute(
            "UPDATE operation_queue SET metadata_json = json_set(COALESCE(metadata_json, '{}'), '$.trashed_before', json(?2))
              WHERE op_id = ?1",
            params![op.op_id, listed],
        )?;
    }
    if op.kind == OperationKind::TrashFile
        && let Some(folder_id) = op.file_id.as_deref()
    {
        remember_trash_undo_conn(tx, folder_id, &own)?;
    }
    Ok(())
}

/// 0.9.5: a folder deleted in its own account can be put back within a day of its delete reaching the account, with what
/// went with that delete ([`rows_of_sent_folder_trash_conn`]). Its row, the time, what was in the Trash before it, and what
/// its trash took a waiting restore from ([`restores_of_trash_conn`]; the account has those in its Trash on their own) are
/// kept here; a folder in one somebody else shared is not, as its owner's Trash takes it.
fn remember_trash_undo_conn(conn: &Connection, folder_id: &str, before: &[String]) -> Result<()> {
    conn.execute("DELETE FROM trash_undo_folders WHERE folder_id = ?1", params![folder_id])?;
    let row: Option<(Option<String>, String)> = conn
        .prepare_cached(
            "SELECT parent_id, namespace FROM files
              WHERE file_id = ?1 AND item_kind = 'folder' AND status = 'trashing'",
        )?
        .query_row(params![folder_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let Some((parent, namespace)) = row else {
        return Ok(());
    };
    if namespace != "my_files"
        || !matches!(place_of_new_conn(conn, parent.as_deref())?, PlaceOfNew::OwnDrive)
    {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO trash_undo_folders(folder_id, trashed_at, trashed_before, restores) VALUES (?1, ?2, ?3, ?4)",
        params![
            folder_id,
            now_secs(),
            serde_json::Value::from(before.to_vec()).to_string(),
            serde_json::Value::from(restores_of_trash_conn(conn, folder_id)?).to_string()
        ],
    )?;
    Ok(())
}

/// 0.9.5: how long after a folder's delete reached the account, putting the folder back restores what went with it.
const FOLDER_UNDO_SECS: i64 = 86_400;

/// 0.9.5: the rows putting back the folder `file_id` brings back after its delete reached the account less than a day
/// ago: what went with it, never one that was in the Trash before it, and never one in a folder somebody else shared.
/// `None`: not a folder of its own whose delete was sent from here, it is a day or more ago, or its trash is still to be
/// sent (or was refused).
fn rows_of_sent_folder_trash_conn(conn: &Connection, file_id: &str, now: i64) -> Result<Option<Vec<PrunedRow>>> {
    let row: Option<(i64, String, Option<String>)> = conn
        .prepare_cached(
            "SELECT u.trashed_at, u.trashed_before, f.parent_id
               FROM trash_undo_folders u JOIN files f ON f.file_id = u.folder_id
              WHERE u.folder_id = ?1 AND f.item_kind = 'folder' AND f.status = 'trashing'
                AND f.namespace = 'my_files'
                AND NOT EXISTS (SELECT 1 FROM operation_queue o
                                 WHERE o.file_id = ?1 AND o.kind = 'trash_file' AND o.claim_id IS NULL)
              LIMIT 1",
        )?
        .query_row(params![file_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .optional()?;
    let Some((trashed_at, before, parent)) = row else {
        return Ok(None);
    };
    if now.saturating_sub(trashed_at) >= FOLDER_UNDO_SECS
        || !matches!(place_of_new_conn(conn, parent.as_deref())?, PlaceOfNew::OwnDrive)
    {
        return Ok(None);
    }
    let mut mine = Vec::new();
    for row in rows_of_trash_conn(conn, file_id, &before)? {
        let parent: Option<(Option<String>,)> = conn
            .prepare_cached("SELECT parent_id FROM files WHERE file_id = ?1 AND namespace = 'my_files'")?
            .query_row(params![row.file_id], |r| Ok((r.get(0)?,)))
            .optional()?;
        if let Some((parent,)) = parent
            && matches!(place_of_new_conn(conn, parent.as_deref())?, PlaceOfNew::OwnDrive)
        {
            mine.push(row);
        }
    }
    Ok(Some(mine))
}

/// [`StateDb::undo_unsent_trash`] in the caller's transaction. `false`: nothing is written.
fn undo_one_conn(tx: &Connection, file_id: &str, here: &HashSet<String>) -> Result<bool> {
    let Some(rows) = rows_to_take_back_conn(tx, file_id)? else {
        return Ok(false);
    };
    let restores = restores_of_trash_conn(tx, file_id)?;
    // The trash that may have been sent becomes the restore, due at once.
    tx.execute(
        "UPDATE operation_queue
            SET kind = 'restore_file', attempts = 0, next_retry_at = CAST(strftime('%s', 'now') AS INTEGER),
                last_error = NULL, metadata_json = '{\"operation\":\"restore_file\"}',
                base_version = NULL, base_object_version_id = NULL
          WHERE file_id = ?1 AND kind = 'trash_file' AND attempts != 0 AND last_error IS NOT ?2",
        params![file_id, NO_CONNECTION],
    )?;
    tx.execute(
        "DELETE FROM operation_queue WHERE file_id = ?1 AND kind = 'trash_file'",
        params![file_id],
    )?;
    for row in &rows {
        take_back_conn(tx, row, here.contains(&row.file_id), true)?;
    }
    super::removals::log_what_stays_in_trash_conn(tx, file_id)?;
    ask_again_conn(tx, &restores)?;
    Ok(true)
}

/// 0.9.6: the items in the folder `folder_id` whose own trash still waits for the deletes to end, the ones nearest to the
/// folder first. None when the folder is in the Trash itself, or is not in the account's own drive. A trash is one that
/// waits while it was never tried, claimed or paused and is due after `now`, at most `longest` seconds later. An item that
/// has another trash which is not is left out: an undo takes all trashes of an item.
fn held_trashes_inside_conn(conn: &Connection, folder_id: &str, now: i64, longest: i64) -> Result<Vec<String>> {
    let parent: Option<Option<String>> = conn
        .prepare_cached(
            "SELECT parent_id FROM files
              WHERE file_id = ?1 AND item_kind = 'folder' AND status != 'trashing' AND namespace = 'my_files'",
        )?
        .query_row(params![folder_id], |row| row.get(0))
        .optional()?;
    let Some(parent) = parent else {
        return Ok(Vec::new());
    };
    if !matches!(place_of_new_conn(conn, parent.as_deref())?, PlaceOfNew::OwnDrive) {
        return Ok(Vec::new());
    }
    // `CROSS JOIN` and `+` fix the plan: down by `parent_id`, then the operations of each item.
    conn.prepare_cached(
        "WITH RECURSIVE inside(file_id, depth) AS (
             SELECT ?1, 0
             UNION
             SELECT f.file_id, inside.depth + 1 FROM inside CROSS JOIN files f ON f.parent_id = inside.file_id
              WHERE inside.depth < 512 AND +f.namespace = 'my_files'
         )
         SELECT inside.file_id FROM inside CROSS JOIN operation_queue o ON o.file_id = inside.file_id
          WHERE inside.file_id != ?1
            AND o.kind = 'trash_file' AND o.attempts = 0 AND o.claim_id IS NULL AND o.claimed_at IS NULL
            AND o.paused_reason IS NULL AND o.next_retry_at > ?2 AND o.next_retry_at <= ?3
            AND NOT EXISTS (SELECT 1 FROM operation_queue t
                             WHERE t.file_id = o.file_id AND t.kind = 'trash_file'
                               AND (t.attempts != 0 OR t.claim_id IS NOT NULL OR t.claimed_at IS NOT NULL
                                    OR t.paused_reason IS NOT NULL OR t.next_retry_at <= ?2 OR t.next_retry_at > ?3))
          GROUP BY inside.file_id ORDER BY MIN(inside.depth)",
    )?
    .query_map(params![folder_id, now, now.saturating_add(longest)], |row| row.get(0))?
    .collect()
}

fn has_trash_conn(conn: &Connection, file_id: &str) -> Result<bool> {
    conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM operation_queue WHERE file_id = ?1 AND kind = 'trash_file')")?
        .query_row(params![file_id], |row| row.get(0))
}

/// Whether the queue has a request of `kind` for the item `file_id` or for a folder it is in. `waiting`: only one that is
/// still tried.
pub(super) fn is_asked_conn(conn: &Connection, file_id: &str, kind: OperationKind, waiting: bool) -> Result<bool> {
    // `CROSS JOIN` fixes the plan: up by the key of each row.
    conn.prepare_cached(
        "WITH RECURSIVE above(id, depth) AS (
             SELECT ?1, 0
             UNION ALL
             SELECT f.parent_id, above.depth + 1 FROM above CROSS JOIN files f ON f.file_id = above.id
              WHERE above.depth < 512 AND COALESCE(f.parent_id, '') != ''
         )
         SELECT EXISTS(SELECT 1 FROM above CROSS JOIN operation_queue o ON o.file_id = above.id
                        WHERE o.kind = ?2 AND (NOT ?3 OR o.attempts < o.max_attempts))",
    )?
    .query_row(params![file_id, kind.as_str(), waiting], |row| row.get(0))
}

/// Whether the item `file_id`, or a folder it is in, was put back on this PC and the account was not told yet, or refused
/// to restore it: what is here of it can be the last copy.
pub(super) fn is_put_back_conn(conn: &Connection, file_id: &str) -> Result<bool> {
    is_asked_conn(conn, file_id, OperationKind::RestoreFile, false)
}

/// All items of which [`is_put_back_conn`] is true. `waiting`: only while their restore is still tried.
pub(super) fn put_back_conn(conn: &Connection, waiting: bool) -> Result<HashSet<String>> {
    conn.prepare_cached(
        "WITH RECURSIVE back(id) AS (
             SELECT file_id FROM operation_queue
              WHERE kind = 'restore_file' AND file_id IS NOT NULL AND (NOT ?1 OR attempts < max_attempts)
             UNION
             SELECT f.file_id FROM back CROSS JOIN files f ON f.parent_id = back.id
         )
         SELECT id FROM back",
    )?
    .query_map(params![waiting], |row| row.get(0))?
    .collect()
}

/// The rows in the Trash with `file_id`, itself last: not an item with a trash of its own, one of `before` (a JSON list
/// of ids), or what is in either.
fn rows_of_trash_conn(conn: &Connection, file_id: &str, before: &str) -> Result<Vec<PrunedRow>> {
    let rows = conn
        .prepare_cached(&format!(
            "WITH RECURSIVE inside(file_id, depth) AS (
                 SELECT ?1, 0
                 UNION
                 SELECT f.file_id, inside.depth + 1 FROM inside CROSS JOIN files f ON f.parent_id = inside.file_id
                  WHERE inside.depth < 512 AND +f.status = 'trashing'
                    AND NOT EXISTS (SELECT 1 FROM operation_queue o
                                     WHERE o.file_id = f.file_id AND o.kind = 'trash_file')
                    AND f.file_id NOT IN (SELECT value FROM json_each(?2))
             ), once(id, depth) AS (SELECT file_id, MAX(depth) FROM inside GROUP BY file_id)
             SELECT {PRUNED_ROW_COLUMNS} FROM once CROSS JOIN files ON files.file_id = once.id
              WHERE files.status = 'trashing' ORDER BY once.depth DESC"
        ))?
        .query_map(params![file_id, before], pruned_row)?
        .collect::<Result<Vec<_>>>()?;
    with_places_conn(conn, rows)
}

/// The rows an undo of `file_id`'s delete brings back. `None`: its trash is not one that waits (it is being sent, or was
/// refused), or the folder it was in is not live. Nor for an item someone shared with this person once its trash may
/// have reached the server: it may be in its owner's Trash by then.
fn rows_to_take_back_conn(conn: &Connection, file_id: &str) -> Result<Option<Vec<PrunedRow>>> {
    let before: Option<String> = conn
        .prepare_cached(
            "SELECT COALESCE(CASE WHEN json_valid(o.metadata_json)
                                  THEN json_extract(o.metadata_json, '$.trashed_before') END, '[]')
               FROM operation_queue o JOIN files f ON f.file_id = o.file_id
              WHERE o.file_id = ?1 AND o.kind = 'trash_file' AND f.status = 'trashing'
                AND (f.namespace = 'my_files'
                     OR NOT EXISTS (SELECT 1 FROM operation_queue t
                                     WHERE t.file_id = ?1 AND t.kind = 'trash_file' AND t.attempts != 0
                                        AND t.last_error IS NOT ?2))
                AND (COALESCE(f.parent_id, '') = ''
                     OR EXISTS (SELECT 1 FROM files p WHERE p.file_id = f.parent_id AND p.status != 'trashing'))
                AND NOT EXISTS (SELECT 1 FROM operation_queue t WHERE t.file_id = ?1 AND t.kind = 'trash_file'
                                   AND (t.claim_id IS NOT NULL OR t.claimed_at IS NOT NULL
                                        OR t.paused_reason IS NOT NULL))
              LIMIT 1",
        )?
        .query_row(params![file_id, NO_CONNECTION], |row| row.get(0))
        .optional()?;
    before.map(|before| rows_of_trash_conn(conn, file_id, &before)).transpose()
}

/// `row` is live again. `here`: its bytes are wholly on this PC, so a later change of it is an edit (a row that is only
/// online is never looked at for one). A file with an upload in the queue is that upload's again. `with_its_entry`: its
/// entry came back too, so the version its placeholder was made from is known again (`over_placeholder`).
fn take_back_conn(conn: &Connection, row: &PrunedRow, here: bool, with_its_entry: bool) -> Result<()> {
    let number = if with_its_entry {
        super::over_placeholder::number_back_sql()
    } else {
        "minted_version_number".to_string()
    };
    let back = conn.execute(
        &format!("UPDATE files SET minted_version_number = {number}, status = CASE
             WHEN item_kind = 'folder'
                 THEN CASE WHEN current_version <= 0 AND remote_updated_at <= 0 THEN 'local' ELSE 'cloud_only' END
             WHEN (?2 OR (current_version <= 0 AND remote_updated_at <= 0))
                  AND EXISTS (SELECT 1 FROM operation_queue o
                               WHERE o.file_id = files.file_id AND o.kind IN ('upload_version', 'upload_file')
                                 AND o.write_id IS NULL AND o.origin != 'backup')
                 THEN 'uploading'
             WHEN ?2 THEN 'local' ELSE 'cloud_only' END
         WHERE file_id = ?1 AND status = 'trashing'"),
        params![row.file_id, here],
    )?;
    if back == 1 {
        // As `flip_out_of_trash_conn`: moved to the Trash again it is a new trash.
        conn.execute("DELETE FROM settling_trash WHERE file_id = ?1", params![row.file_id])?;
        conn.execute("DELETE FROM trash_undo_folders WHERE folder_id = ?1", params![row.file_id])?;
        super::files::record_out_of_trash_conn(conn, &row.file_id)?;
        super::new_in_share::queue_ended_moves_again_conn(conn, &row.file_id)?;
    }
    Ok(())
}

/// The trash `op_id` of `file_id` is not sent: it leaves the queue, and its item is live again, only online, with what
/// went to the Trash with it. An item whose folder is in the Trash by now stays there with it, and is not listed: it comes
/// back with its folder ([`goes_with_its_folder_conn`]).
pub(super) fn end_trash_conn(
    tx: &Connection,
    op_id: &str,
    file_id: &str,
    listed: Option<super::DeleteEnd>,
) -> Result<()> {
    let before: String = tx.query_row(
        "SELECT COALESCE(CASE WHEN json_valid(metadata_json)
                              THEN json_extract(metadata_json, '$.trashed_before') END, '[]')
           FROM operation_queue WHERE op_id = ?1",
        params![op_id],
        |row| row.get(0),
    )?;
    let restores = restores_of_trash_conn(tx, file_id)?;
    tx.execute("DELETE FROM operation_queue WHERE op_id = ?1", params![op_id])?;
    let goes_with_its_folder: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM files f JOIN files p ON p.file_id = f.parent_id
                        WHERE f.file_id = ?1 AND p.status = 'trashing')",
        params![file_id],
        |row| row.get(0),
    )?;
    if has_trash_conn(tx, file_id)? {
        return Ok(());
    }
    if goes_with_its_folder {
        return goes_with_its_folder_conn(tx, file_id);
    }
    for row in rows_of_trash_conn(tx, file_id, &before)? {
        take_back_conn(tx, &row, false, false)?;
    }
    ask_again_conn(tx, &restores)?;
    if let Some(end) = listed {
        super::refused_deletes::note_refused_delete_conn(tx, file_id, end)?;
    }
    Ok(())
}

/// The delete of `file_id` ended, and it is in a folder that is in the Trash: the waiting trash of that folder, the nearest
/// above that has one, does not count it as in the Trash before any more ([`note_trashed_before_conn`]).
fn goes_with_its_folder_conn(tx: &Connection, file_id: &str) -> Result<()> {
    // `CROSS JOIN` fixes the plan: up by the key of each row.
    tx.prepare_cached(
        "WITH RECURSIVE above(id, depth) AS (
             SELECT parent_id, 1 FROM files WHERE file_id = ?1
             UNION ALL
             SELECT f.parent_id, above.depth + 1 FROM above CROSS JOIN files f ON f.file_id = above.id
              WHERE above.depth < 512 AND f.status = 'trashing'
         )
         UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.trashed_before', json(
                (SELECT json_group_array(value) FROM json_each(operation_queue.metadata_json, '$.trashed_before')
                  WHERE value != ?1)))
          WHERE op_id = (SELECT o.op_id FROM above CROSS JOIN operation_queue o ON o.file_id = above.id
                          WHERE o.kind = 'trash_file' ORDER BY above.depth LIMIT 1)
            AND CASE WHEN json_valid(metadata_json) THEN json_type(metadata_json, '$.trashed_before') END = 'array'",
    )?
    .execute(params![file_id])?;
    Ok(())
}

/// The create, in the queue as `q`, was refused: by the account, for lack of permission or space, or it is out of tries. Or
/// it is not sent at all: a new item in a folder somebody else shared.
const REFUSED_CREATE_SQL: &str = "(COALESCE(q.paused_reason, '') IN ('permission', 'quota') OR q.attempts >= q.max_attempts
      OR COALESCE(q.last_error, '') IN ('quota_exceeded', 'account_refused', 'item_key_not_here'))";

/// The key in a queued trash's metadata that says the person deleted the item for good, not to the system's Trash.
pub(crate) const FOR_GOOD_KEY: &str = "for_good";

/// Whether dropping the item `item` with what is in it loses bytes the person can still put back: a Mac's Trash shows the
/// item, but its only copy is the staged one here, so that goes only once the person deleted it for good. Elsewhere the
/// system's own Trash has the bytes.
fn is_last_copy_in_trash_conn(conn: &Connection, item: &str) -> Result<bool> {
    if !cfg!(target_os = "macos") {
        return Ok(false);
    }
    conn.prepare_cached(&format!(
        "WITH RECURSIVE inside(file_id) AS (
             SELECT ?1
             UNION
             SELECT f.file_id FROM inside CROSS JOIN files f ON f.parent_id = inside.file_id
         )
         SELECT NOT EXISTS (SELECT 1 FROM operation_queue t
                             WHERE t.file_id = ?1 AND t.kind = 'trash_file'
                               AND CASE WHEN json_valid(t.metadata_json)
                                   THEN json_extract(t.metadata_json, '$.{FOR_GOOD_KEY}') END = 1)
            AND EXISTS (SELECT 1 FROM inside CROSS JOIN operation_queue q ON q.file_id = inside.file_id
                         WHERE q.kind IN ('upload_version', 'upload_file') AND q.payload_path IS NOT NULL)"
    ))?
    .query_row(params![item], |row| row.get(0))
}

/// The trash `op` waits for the create of an item the server never had, and that create is not on its way: both go, with
/// the item's row, and nothing is sent. Returns the staged copies released, to unlink after the commit. `None`: not so,
/// nothing is written; the trash waits.
///
/// - Asked as the trash is claimed, so after the time in which an undo still finds the row.
/// - A file: its create has no upload session, or was refused; never once its completion is recorded. One that Finder or
///   the app made (a write id) only when no attempt could send it, or it was refused (no space, for one): else it is sent,
///   and the trash after it, so the account's Trash has it.
/// - A folder: only one whose create was refused, or waits for a folder that is not made yet (so it was never sent). One
///   whose answer was lost may be on the server and is waited for. And only when all that is in it is new and in the
///   Trash too, with nothing else queued into it: a file moved out keeps the folder its create names.
/// - On a Mac never with the last copy of a file that the person can still put back ([`is_last_copy_in_trash_conn`]).
pub(super) fn drop_never_sent_conn(tx: &Connection, op: &PendingOperation) -> Result<Option<Vec<String>>> {
    let Some(item) = op.file_id.as_deref().filter(|_| op.kind == OperationKind::TrashFile) else {
        return Ok(None);
    };
    // The item first: for one the server has, what is in it is not read.
    let new_here: bool = tx.query_row(
        &format!(
            "SELECT EXISTS(
                 SELECT 1 FROM files f WHERE f.file_id = ?1 AND f.status = 'trashing' AND f.namespace = 'my_files'
                    AND f.current_version <= 0 AND f.remote_updated_at <= 0
                    AND (f.item_kind != 'folder' OR EXISTS (
                        SELECT 1 FROM operation_queue q WHERE q.file_id = f.file_id AND q.kind = 'create_folder'
                           AND ({REFUSED_CREATE_SQL}
                                OR EXISTS (SELECT 1 FROM operation_queue p
                                            WHERE p.file_id = q.parent_id AND p.kind = 'create_folder')))))"
        ),
        params![item],
        |row| row.get(0),
    )?;
    if !new_here || is_last_copy_in_trash_conn(tx, item)? {
        return Ok(None);
    }
    let refused_create = REFUSED_CREATE_SQL.replace("q.", "c.");
    const INSIDE: &str = "WITH RECURSIVE inside(file_id) AS (
             SELECT ?1
             UNION
             SELECT f.file_id FROM inside CROSS JOIN files f ON f.parent_id = inside.file_id
         )";
    let kept: bool = tx.query_row(
        &format!(
            "{INSIDE}
             SELECT EXISTS(SELECT 1 FROM inside CROSS JOIN files f ON f.file_id = inside.file_id
                            WHERE NOT (f.status = 'trashing' AND f.namespace = 'my_files'
                                       AND f.current_version <= 0 AND f.remote_updated_at <= 0))
                 OR EXISTS(SELECT 1 FROM inside CROSS JOIN operation_queue q ON q.file_id = inside.file_id
                            WHERE q.claim_id IS NOT NULL OR q.origin = 'backup'
                               OR (q.write_id IS NOT NULL
                                   AND NOT EXISTS (SELECT 1 FROM operation_queue c
                                                    WHERE c.file_id = q.file_id
                                                      AND CASE WHEN json_valid(c.metadata_json)
                                                          THEN json_extract(c.metadata_json, '$.operation') END = 'create_file'
                                                      AND ({UNSENT_CREATE_SQL} OR {refused_create})))
                               OR q.kind NOT IN ('create_folder', 'upload_version', 'upload_file', 'rename_file',
                                                 'move_file', 'trash_file')
                               OR EXISTS (SELECT 1 FROM upload_resume r WHERE r.op_id = q.op_id
                                             AND (r.completed_version IS NOT NULL OR NOT {REFUSED_CREATE_SQL})))
                 OR EXISTS(SELECT 1 FROM inside CROSS JOIN operation_queue q ON q.parent_id = inside.file_id
                            WHERE q.file_id IS NULL OR q.file_id NOT IN (SELECT file_id FROM inside))"
        ),
        params![item],
        |row| row.get(0),
    )?;
    if kept {
        return Ok(None);
    }
    let items: Vec<String> = tx
        .prepare(&format!("{INSIDE} SELECT file_id FROM inside"))?
        .query_map(params![item], |row| row.get(0))?
        .collect::<Result<_>>()?;
    let mut released = Vec::new();
    for item in &items {
        let staged: Vec<String> = tx
            .prepare_cached("SELECT payload_path FROM operation_queue WHERE file_id = ?1 AND payload_path IS NOT NULL")?
            .query_map(params![item], |row| row.get(0))?
            .collect::<Result<_>>()?;
        released.extend(staged);
        tx.execute(
            "INSERT INTO staged_payloads(path, completed)
             SELECT payload_path, 1 FROM operation_queue WHERE file_id = ?1 AND payload_path IS NOT NULL
             ON CONFLICT(path) DO UPDATE SET completed = 1",
            params![item],
        )?;
        tx.execute(
            "DELETE FROM upload_resume WHERE op_id IN (SELECT op_id FROM operation_queue WHERE file_id = ?1)",
            params![item],
        )?;
        tx.execute("DELETE FROM operation_queue WHERE file_id = ?1", params![item])?;
        delete_file_conn(&tx, item)?;
    }
    tracing::info!(items = items.len(), "a delete of items that were never sent: removed from the queue, nothing is sent");
    Ok(Some(released))
}

impl StateDb {
    /// The rows [`Self::undo_unsent_trash`] would bring back; `None`: it would do nothing.
    pub fn rows_of_unsent_trash(&self, file_id: &str) -> Result<Option<Vec<PrunedRow>>> {
        rows_to_take_back_conn(&self.0.lock().expect("state_db mutex poisoned"), file_id)
    }

    /// 0.9.5: the rows putting back the folder `file_id` brings back after its delete reached the account less than a day
    /// ago; `None`: it does not ([`Self::take_back_sent_folder_trash`]).
    pub fn rows_of_sent_folder_trash(&self, file_id: &str, now: i64) -> Result<Option<Vec<PrunedRow>>> {
        rows_of_sent_folder_trash_conn(&self.0.lock().expect("state_db mutex poisoned"), file_id, now)
    }

    /// 0.9.5: the folder `file_id` was put back at its place after its delete reached the account less than a day ago: it
    /// is live again with what went with that delete, but for what was in the Trash before it and what is in a folder
    /// somebody else shared. `here`: the files whose bytes are wholly on this PC. `restore`, which asks the account to
    /// restore the folder, is queued in the same transaction: a folder that is live here only because of this is always
    /// one the account is asked for. `None`: nothing is written; it was not such a folder, its delete was too long ago,
    /// its trash waits, or a sign-out takes no changes any more.
    pub fn take_back_sent_folder_trash(
        &self,
        file_id: &str,
        now: i64,
        here: &HashSet<String>,
        restore: &PendingOperation,
    ) -> Result<Option<Vec<PrunedRow>>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if finder_accepts_closed_conn(&tx)? {
            return Ok(None);
        }
        let Some(rows) = rows_of_sent_folder_trash_conn(&tx, file_id, now)? else {
            return Ok(None);
        };
        // Before the rows: with the folder's own row its line goes.
        let restores: String = tx
            .prepare_cached("SELECT restores FROM trash_undo_folders WHERE folder_id = ?1")?
            .query_row(params![file_id], |row| row.get(0))
            .optional()?
            .unwrap_or_default();
        for row in &rows {
            take_back_conn(&tx, row, here.contains(&row.file_id), true)?;
        }
        tx.execute("DELETE FROM trash_undo_folders WHERE folder_id = ?1", params![file_id])?;
        insert_operation_conn(&tx, restore)?;
        // After the folder's own: what is in it is restored into it.
        ask_again_conn(&tx, &ids_of(&restores))?;
        tx.commit()?;
        Ok(Some(rows))
    }

    /// 0.9.5: the delete of the folder `file_id` reached the account at `at` ([`Self::take_back_sent_folder_trash`]).
    pub fn note_folder_trash_sent(&self, file_id: &str, at: i64) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE trash_undo_folders SET trashed_at = MAX(trashed_at, ?2) WHERE folder_id = ?1",
            params![file_id, at],
        )?;
        Ok(())
    }

    /// 0.9.5: whether it is kept what putting back the folder `file_id` needs, however long ago its delete was. Not for one
    /// an older version deleted.
    pub fn has_trash_undo(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM trash_undo_folders WHERE folder_id = ?1)",
            params![file_id],
            |row| row.get(0),
        )
    }

    /// Whether a trash or a restore (`kind`) of the item `file_id`, or of a folder it is in, was asked for here and is still
    /// tried: what the account's log says of the item is older than that.
    pub fn is_still_asked(&self, file_id: &str, kind: OperationKind) -> Result<bool> {
        is_asked_conn(&self.0.lock().expect("state_db mutex poisoned"), file_id, kind, true)
    }

    /// The items that were put back on this PC and that the account did not restore yet ([`is_put_back_conn`]).
    pub fn put_back_here(&self) -> Result<HashSet<String>> {
        put_back_conn(&self.0.lock().expect("state_db mutex poisoned"), false)
    }

    /// Whether the trash of `file_id` in the queue was tried before, or was not sent because what replaces the item waits
    /// itself ([`WAITS_FOR_ITEM_KEY`], no attempt): it can be hours old then.
    pub fn trash_was_tried(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_queue WHERE file_id = ?1 AND kind = 'trash_file'
                              AND (attempts != 0 OR last_error = ?2))",
            params![file_id, WAITS_FOR_ITEM_KEY],
            |row| row.get(0),
        )
    }

    /// Whether something was moved out of the folder `file_id` and the server does not know yet: what a queued trash of the
    /// folder waits for (`claim_operation`), for a trash that does not go through the queue.
    pub fn has_unsent_move_out_of(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM (SELECT ?1 AS file_id) AS this CROSS JOIN operation_queue AS earlier
                                WHERE {MOVE_OUT_BEFORE_TRASH_SQL})"
            ),
            params![file_id],
            |row| row.get(0),
        )
    }

    /// The person took the delete of `file_id` back before its trash was sent: the trash leaves the queue and the item
    /// is live again, a folder with what went with it. `here`: the files whose bytes are wholly on this PC. `false`:
    /// nothing is written; the trash is being sent, was folded into a folder's, or its folder is not live. One that was
    /// tried may have reached the server, its answer lost: a restore goes there then, which does nothing for an item that
    /// is not in the Trash. Not for one of which no try got a connection ([`NO_CONNECTION`]).
    pub fn undo_unsent_trash(&self, file_id: &str, here: &HashSet<String>) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let undone = undo_one_conn(&tx, file_id, here)?;
        if undone {
            tx.commit()?;
        }
        Ok(undone)
    }

    /// 0.9.6: the rows [`Self::take_back_held_trashes_inside`] is about: each item in the live folder `folder_id` with a
    /// delete of its own that waits, and what went to the Trash with it. Writes nothing.
    pub fn rows_of_held_trashes_inside(&self, folder_id: &str, now: i64, longest: i64) -> Result<Vec<PrunedRow>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut rows = Vec::new();
        for id in held_trashes_inside_conn(&conn, folder_id, now, longest)? {
            rows.extend(rows_of_trash_conn(&conn, &id, "[]")?);
        }
        Ok(rows)
    }

    /// 0.9.6: the folder `folder_id` is back, or never left: the deletes of what is in it that still wait are taken back,
    /// all in one transaction, from the folder down. `here`: the files whose bytes are wholly on this PC. The number of
    /// deletes taken back; 0 when a sign-out takes no changes any more.
    ///
    /// What may never happen here:
    /// - it removes nothing but waiting deletes;
    /// - it never takes back a delete that was tried, is being sent, is paused or is already due;
    /// - never one of an item that is not inside this folder by `parent_id`;
    /// - never one in a folder somebody else shared;
    /// - never an item that was in the Trash before: such an item has no waiting delete;
    /// - and nothing at all when the folder itself is in the Trash.
    pub fn take_back_held_trashes_inside(
        &self,
        folder_id: &str,
        now: i64,
        longest: i64,
        here: &HashSet<String>,
    ) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if finder_accepts_closed_conn(&tx)? {
            return Ok(0);
        }
        let mut undone = 0;
        for id in held_trashes_inside_conn(&tx, folder_id, now, longest)? {
            if undo_one_conn(&tx, &id, here)? {
                undone += 1;
            }
        }
        tx.commit()?;
        Ok(undone)
    }

    /// 0.9.6: the deleted folder `folder_id` has the number `disk_id` on the disk, by which it is known again when it is put
    /// back ([`Self::folder_of_trash_disk_id`]). Nothing when its delete is not kept.
    pub fn note_trash_folder_disk_id(&self, folder_id: &str, disk_id: u64) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE trash_undo_folders SET disk_id = ?2 WHERE folder_id = ?1",
            params![folder_id, disk_id.to_string()],
        )?;
        Ok(())
    }

    /// 0.9.6: the folder deleted less than a day ago that has the number `disk_id` on the disk. `None`: there is none, or
    /// more than one.
    pub fn folder_of_trash_disk_id(&self, disk_id: u64, now: i64) -> Result<Option<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut found: Vec<String> = conn
            .prepare_cached("SELECT folder_id FROM trash_undo_folders WHERE disk_id = ?1 AND trashed_at > ?2 LIMIT 2")?
            .query_map(params![disk_id.to_string(), now.saturating_sub(FOLDER_UNDO_SECS)], |row| row.get(0))?
            .collect::<Result<_>>()?;
        Ok(if found.len() == 1 { found.pop() } else { None })
    }

    /// The files in the folder `folder_id` that the server never had and whose bytes wait here. Of a folder that is not in
    /// the Trash itself, not what was put there on its own.
    pub fn never_sent_inside(&self, folder_id: &str) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "WITH RECURSIVE inside(file_id) AS (
                 SELECT file_id FROM files WHERE parent_id = ?1
                 UNION
                 SELECT f.file_id FROM inside CROSS JOIN files f ON f.parent_id = inside.file_id
             )
             SELECT f.file_id FROM inside CROSS JOIN files f ON f.file_id = inside.file_id
              WHERE f.item_kind != 'folder' AND f.namespace = 'my_files'
                AND f.current_version <= 0 AND f.remote_updated_at <= 0
                AND (f.status != 'trashing'
                     OR EXISTS (SELECT 1 FROM files g WHERE g.file_id = ?1 AND g.status = 'trashing'))
                AND EXISTS (SELECT 1 FROM operation_queue q WHERE q.file_id = f.file_id
                               AND q.kind IN ('upload_version', 'upload_file') AND q.payload_path IS NOT NULL)",
        )?
        .query_map(params![folder_id], |row| row.get(0))?
        .collect()
    }

    /// The person deletes the item `file_id`, which is in the Trash, for good (a Mac). Whether a delete that says so is still
    /// to be queued: for an item the server never had, whose own delete is not in the queue. One that is gets the mark, and
    /// is due. For an item the server has nothing is written: that is in the account's Trash.
    pub fn unsent_trash_is_for_good(&self, file_id: &str, now: i64) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let never_sent: bool = conn.query_row(
            // A folder the account just made keeps such a row until the next pull: its create is out of the queue.
            "SELECT EXISTS(SELECT 1 FROM files WHERE file_id = ?1 AND namespace = 'my_files'
                              AND current_version <= 0 AND remote_updated_at <= 0)
                AND EXISTS(SELECT 1 FROM operation_queue c WHERE c.file_id = ?1
                              AND (c.kind = 'create_folder'
                                   OR (c.kind IN ('upload_version', 'upload_file')
                                       AND CASE WHEN json_valid(c.metadata_json)
                                           THEN json_extract(c.metadata_json, '$.operation') END = 'create_file')))",
            params![file_id],
            |row| row.get(0),
        )?;
        if !never_sent {
            return Ok(false);
        }
        let marked = conn.execute(
            &format!(
                "UPDATE operation_queue
                    SET metadata_json = json_set(CASE WHEN json_valid(metadata_json) THEN metadata_json ELSE '{{}}' END,
                                                 '$.{FOR_GOOD_KEY}', json('true')),
                        next_retry_at = MIN(next_retry_at, ?2)
                  WHERE file_id = ?1 AND kind = 'trash_file'"
            ),
            params![file_id, now],
        )?;
        Ok(marked == 0)
    }

    /// The server refused the trash `op`, sent under `claim_id`, for good: it leaves the queue, and the item is live again,
    /// only online, with what went to the Trash with it. What was in the Trash before, or has a trash of its own in the
    /// queue, stays there. So it does with one whose tries are used up. `listed`: how it ended, for the person
    /// ([`StateDb::refused_deletes`]); `None`: it was no delete of theirs. `false`: the queue moved on, nothing is written.
    pub fn drop_refused_trash(
        &self,
        op: &PendingOperation,
        claim_id: &str,
        listed: Option<super::DeleteEnd>,
    ) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let claimed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_queue WHERE op_id = ?1 AND claim_id = ?2 AND kind = 'trash_file')",
            params![op.op_id, claim_id],
            |row| row.get(0),
        )?;
        let Some(file_id) = op.file_id.as_deref().filter(|_| claimed) else {
            return Ok(false);
        };
        end_trash_conn(&tx, &op.op_id, file_id, listed)?;
        tx.commit()?;
        Ok(true)
    }

    /// The person took back a delete made in the app of `file_id`, whose trash waits in the queue and of which no try
    /// reached the server ([`NO_CONNECTION`]): it leaves the queue, and the item is live again, a folder with what
    /// went with it. The app took their entries out of the sync folder itself, but for those of `stays`; `here` are
    /// the files whose bytes are wholly on this PC. `false`: nothing is written; the trash may have reached the
    /// server, was folded into a folder's, or its folder is not live.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(crate) fn take_back_app_trash(
        &self,
        file_id: &str,
        here: &HashSet<String>,
        stays: &HashSet<String>,
    ) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some(rows) = rows_to_take_back_conn(&tx, file_id)? else {
            return Ok(false);
        };
        let restores = restores_of_trash_conn(&tx, file_id)?;
        let taken = tx.execute(
            "DELETE FROM operation_queue
              WHERE file_id = ?1 AND kind = 'trash_file' AND (attempts = 0 OR last_error = ?2) AND claim_id IS NULL",
            params![file_id, NO_CONNECTION],
        )?;
        if taken == 0 || has_trash_conn(&tx, file_id)? {
            return Ok(false);
        }
        for row in &rows {
            take_back_conn(&tx, row, here.contains(&row.file_id), stays.contains(&row.file_id))?;
        }
        ask_again_conn(&tx, &restores)?;
        tx.commit()?;
        Ok(true)
    }

    /// What someone shared with this person, the folder or file `share`, was deleted here as a whole. That is no wish to
    /// delete it for its owner: the trashes in it that nobody sent yet leave the queue, and their items are live again,
    /// only online. So does one of `share` itself. Found by `parent_id`, so with the new files made here that the account
    /// does not list yet. Returns how many trashes there were.
    pub fn keep_what_a_share_holds(&self, share: &str) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let waiting: Vec<(String, String, String)> = tx
            .prepare_cached(
                "WITH RECURSIVE inside(file_id) AS (
                     SELECT ?1
                     UNION
                     SELECT f.file_id FROM inside CROSS JOIN files f ON f.parent_id = inside.file_id
                 )
                 SELECT o.op_id, o.file_id, COALESCE(CASE WHEN json_valid(o.metadata_json)
                                                         THEN json_extract(o.metadata_json, '$.trashed_before') END, '[]')
                   FROM inside CROSS JOIN operation_queue o ON o.file_id = inside.file_id
                  WHERE o.kind = 'trash_file' AND (o.attempts = 0 OR o.last_error = ?2 OR o.file_id = ?1)
                    AND o.claim_id IS NULL AND o.claimed_at IS NULL AND o.paused_reason IS NULL",
            )?
            .query_map(params![share, NO_CONNECTION], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<_>>()?;
        for (_, file_id, before) in &waiting {
            for row in rows_of_trash_conn(&tx, file_id, before)? {
                take_back_conn(&tx, &row, false, false)?;
            }
        }
        for (op_id, ..) in &waiting {
            tx.execute("DELETE FROM operation_queue WHERE op_id = ?1", params![op_id])?;
        }
        tx.commit()?;
        Ok(waiting.len())
    }

    /// The shares, folders and files that others shared with this person, with a trash [`Self::keep_what_a_share_holds`]
    /// would take back. Also when only new items made here wait in it: their rows are own ones, found by the folder.
    pub fn shares_with_waiting_trashes(&self) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut shares: Vec<String> = conn
            .prepare_cached(
                "SELECT DISTINCT f.shared_root_id FROM operation_queue o CROSS JOIN files f ON f.file_id = o.file_id
                  WHERE o.kind = 'trash_file' AND f.namespace = 'shared_with_me' AND f.shared_root_id IS NOT NULL
                    AND (o.attempts = 0 OR o.last_error = ?1 OR f.file_id = f.shared_root_id)
                    AND o.claim_id IS NULL AND o.claimed_at IS NULL AND o.paused_reason IS NULL",
            )?
            .query_map(params![NO_CONNECTION], |row| row.get(0))?
            .collect::<Result<_>>()?;
        let folders_of_new: Vec<String> = conn
            .prepare_cached(
                "SELECT DISTINCT f.parent_id FROM operation_queue o CROSS JOIN files f ON f.file_id = o.file_id
                  WHERE o.kind = 'trash_file' AND f.namespace = 'my_files' AND f.parent_id IS NOT NULL
                    AND f.current_version <= 0 AND f.remote_updated_at <= 0
                    AND (o.attempts = 0 OR o.last_error = ?1)
                    AND o.claim_id IS NULL AND o.claimed_at IS NULL AND o.paused_reason IS NULL",
            )?
            .query_map(params![NO_CONNECTION], |row| row.get(0))?
            .collect::<Result<_>>()?;
        for folder in folders_of_new {
            let PlaceOfNew::Share(shared) = place_of_new_conn(&conn, Some(&folder))? else {
                continue;
            };
            let share: Option<String> = conn
                .prepare_cached("SELECT shared_root_id FROM files WHERE file_id = ?1")?
                .query_row(params![shared], |row| row.get(0))?;
            shares.extend(share.filter(|share| !shares.contains(share)));
        }
        Ok(shares)
    }

    /// The server lists `file_id`, which went to the Trash here with its folder, in the folder `parent` (`None`: the top
    /// level): it was moved out elsewhere before the trash reached the server, which left it alone. It is live again,
    /// with what is in it. `false`: nothing is written; it has a trash or a move of its own that was not sent, `parent`
    /// is not live here, or that is the folder it was in.
    pub fn moved_out_of_the_trash(&self, file_id: &str, parent: Option<&str>) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let moved_out: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM files f
                            WHERE f.file_id = ?1 AND f.status = 'trashing' AND f.namespace = 'my_files'
                              AND COALESCE(f.parent_id, '') != COALESCE(?2, ''))
                AND (?2 IS NULL OR EXISTS (SELECT 1 FROM files p WHERE p.file_id = ?2 AND p.item_kind = 'folder'
                                              AND p.status != 'trashing'))
                AND NOT EXISTS (SELECT 1 FROM operation_queue o WHERE o.file_id = ?1
                                   AND (o.kind IN ('trash_file', 'move_file')
                                        OR CASE WHEN json_valid(o.metadata_json)
                                            THEN json_extract(o.metadata_json, '$.parent_changed') END = 1))",
            params![file_id, parent],
            |row| row.get(0),
        )?;
        if !moved_out {
            return Ok(false);
        }
        // Its entries went with the folder: only online. One that is still here is found by the look at the disk.
        for row in rows_of_trash_conn(&tx, file_id, "[]")? {
            take_back_conn(&tx, &row, false, false)?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// The trashes of `file_ids` that nobody tried yet are due at `due`: the wait of a delete in the app counts from the
    /// moment its entries are gone, and in a press of many items from the last of them.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(crate) fn set_trash_wait(&self, file_ids: &[&str], due: i64) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for file_id in file_ids {
            tx.prepare_cached(
                "UPDATE operation_queue SET next_retry_at = ?2, updated_at = ?3
                  WHERE file_id = ?1 AND kind = 'trash_file' AND attempts = 0 AND claim_id IS NULL
                    AND paused_reason IS NULL",
            )?
            .execute(params![file_id, due, now_secs()])?;
        }
        tx.commit()
    }

    /// The trashes that waited for the deletes to end go now ([`HELD_TRASH_SQL`]); those of items somebody else shared,
    /// and of new items made here in a shared folder, only when `in_shares`. One that is due within
    /// `wait` seconds goes by its own time: a delete in the app, which Undo can take back until then. So does one that is
    /// due more than `longest` seconds from now. Returns how many.
    pub fn release_held_trashes(&self, now: i64, wait: i64, longest: i64, in_shares: bool) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            &format!(
                "UPDATE operation_queue SET next_retry_at = ?3, updated_at = ?3
                  WHERE {HELD_TRASH_SQL} AND next_retry_at <= ?4
                    AND (?2 OR NOT EXISTS (
                        SELECT 1 FROM files f WHERE f.file_id = operation_queue.file_id
                           AND (f.namespace = 'shared_with_me'
                                OR (f.current_version <= 0 AND f.remote_updated_at <= 0 AND EXISTS (
                                    WITH RECURSIVE above(id) AS (
                                        SELECT f.parent_id
                                        UNION
                                        SELECT p.parent_id FROM above CROSS JOIN files p ON p.file_id = above.id
                                    )
                                    SELECT 1 FROM above CROSS JOIN files p ON p.file_id = above.id
                                     WHERE p.namespace = 'shared_with_me')))))"
            ),
            params![now + wait, in_shares, now, now.saturating_add(longest)],
        )
    }
}
