//! 0.9.5: an item the person takes out of the Trash, here at once and in the account when its restore is sent.
//!
//! The account restores an item with what went to the Trash with it, and leaves in the Trash what was put there on its
//! own. So do the rows: what is known to be there on its own stays ([`apart_conn`]). What that was is kept only for a
//! folder deleted from here (`trash_undo_folders`); for any other the account's own list says it, after the restore
//! ([`StateDb::mark_still_trashed`]).

use super::removals::{
    Inside, flip_out_of_trash_conn, log_what_stays_in_trash_conn, mark_trashing_conn, pruned_row_conn, subtree_conn,
};
use super::*;
use std::collections::HashSet;

/// The key in a queued restore's metadata that says nobody here knows what was in the Trash in the folder on its own.
pub(crate) const ASK_WHAT_STAYS_KEY: &str = "ask_what_stays";

/// What [`StateDb::put_back_from_trash`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PutBack {
    /// The rows are live again and the restore is queued.
    Asked,
    /// Nothing was written: the item is not in the Trash.
    NotInTrash,
    /// Nothing was written: a sign-out takes no changes any more.
    AcceptsClosed,
}

/// What was in the Trash in the folder `folder_id` before its own delete, a JSON list of ids. `None`: not known here.
fn trashed_before_conn(conn: &Connection, folder_id: &str) -> Result<Option<String>> {
    conn.prepare_cached("SELECT trashed_before FROM trash_undo_folders WHERE folder_id = ?1")?
        .query_row(params![folder_id], |row| row.get(0))
        .optional()
}

/// What stays in the Trash when `file_id` leaves it: the items of `known` (a JSON list of ids), those with a delete of
/// their own in the queue, and what is in either.
fn apart_conn(conn: &Connection, file_id: &str, known: &str) -> Result<HashSet<String>> {
    conn.prepare_cached(
        "WITH RECURSIVE apart(id) AS (
             SELECT value FROM json_each(?2) WHERE value != ?1
             UNION
             SELECT file_id FROM operation_queue WHERE kind = 'trash_file' AND file_id IS NOT NULL AND file_id != ?1
             UNION
             SELECT f.file_id FROM apart CROSS JOIN files f ON f.parent_id = apart.id WHERE f.file_id != ?1
         )
         SELECT id FROM apart",
    )?
    .query_map(params![file_id, known], |row| row.get(0))?
    .collect()
}

/// `file_id` is live again, a folder with what is in it but for what stays ([`apart_conn`]). The rows that left the
/// Trash, children before their folder.
fn leave_trash_conn(conn: &Connection, file_id: &str, known: &str) -> Result<Vec<PrunedRow>> {
    let Some(root) = pruned_row_conn(conn, file_id)? else {
        return Ok(Vec::new());
    };
    let mut left = Vec::new();
    if root.is_dir {
        let apart = apart_conn(conn, file_id, known)?;
        for row in subtree_conn(conn, &root, Inside::OfItsKind)? {
            if !apart.contains(&row.file_id) && flip_out_of_trash_conn(conn, &row)? {
                left.push(row);
            }
        }
    }
    if flip_out_of_trash_conn(conn, &root)? {
        left.push(root);
    }
    log_what_stays_in_trash_conn(conn, file_id)?;
    Ok(left)
}

/// Whether `op` waits for a restore: one of its own item queued before it, or one of a folder its item is in, goes into, or
/// was moved out of by a change that is not sent yet. The account still has the item in its Trash until then and refuses the
/// change (a restore it takes, but puts the item at the top level). A restore that is given up is not waited for.
pub(super) fn waits_for_a_restore_conn(conn: &Connection, op: &PendingOperation) -> Result<bool> {
    let waits = matches!(
        op.kind,
        OperationKind::RenameFile
            | OperationKind::MoveFile
            | OperationKind::UploadFile
            | OperationKind::UploadVersion
            | OperationKind::CreateFolder
            | OperationKind::TrashFile
            | OperationKind::RestoreFile
    );
    if !waits {
        return Ok(false);
    }
    let own: bool = conn
        .prepare_cached(&format!(
            "SELECT EXISTS(
                SELECT 1 FROM operation_queue AS this
                JOIN operation_queue AS earlier ON earlier.file_id = this.file_id AND earlier.op_id != this.op_id
                WHERE this.op_id = ?1 AND earlier.kind = 'restore_file' AND earlier.attempts < earlier.max_attempts
                  AND ({EARLIER_IN_QUEUE_SQL}))"
        ))?
        .query_row(params![op.op_id], |row| row.get(0))?;
    if own {
        return Ok(true);
    }
    let folder: Option<String> = match op.file_id.as_deref() {
        Some(file_id) => conn
            .prepare_cached("SELECT parent_id FROM files WHERE file_id = ?1")?
            .query_row(params![file_id], |row| row.get::<_, Option<String>>(0))
            .optional()?
            .flatten(),
        None => None,
    };
    // Of every change of the file: a later save must not pass the move that waits. Not for a restore: the folder its item
    // left can be in the item by now, and it would wait for itself. The folders its item is in have no such round.
    let left: Vec<String> = if op.kind == OperationKind::RestoreFile {
        Vec::new()
    } else {
        conn.prepare_cached(
            "SELECT DISTINCT gone FROM (
                 SELECT CASE WHEN json_valid(metadata_json)
                             THEN json_extract(metadata_json, '$.vacated_parent_id') END AS gone
                   FROM operation_queue WHERE file_id = ?1 AND attempts < max_attempts)
              WHERE gone IS NOT NULL AND gone != ''",
        )?
        .query_map(params![op.file_id], |row| row.get(0))?
        .collect::<Result<_>>()?
    };
    let near = [folder.as_deref(), op.parent_id.as_deref()].into_iter().flatten();
    for folder in near.chain(left.iter().map(String::as_str)) {
        if super::trash_fold::is_asked_conn(conn, folder, OperationKind::RestoreFile, true)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The ids of the items a listing of the account names.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn ids_of_listed(listed: &[serde_json::Value]) -> HashSet<String> {
    listed.iter().filter_map(|item| item["id"].as_str().map(str::to_string)).collect()
}

impl StateDb {
    /// The person took `file_id` out of the Trash, and its delete is not one that can be taken back unsent
    /// ([`StateDb::undo_unsent_trash`]): it is live here with what went to the Trash with it, and `restore`, which asks
    /// the account for it, is queued in the same transaction. A delete of it that is not being sent now leaves the
    /// queue: the restore is what the person wants. So does an older restore the account refused.
    pub fn put_back_from_trash(&self, file_id: &str, mut restore: PendingOperation) -> Result<PutBack> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if finder_accepts_closed_conn(&tx)? {
            return Ok(PutBack::AcceptsClosed);
        }
        let Some(row) = get_file_conn(&tx, file_id)?.filter(|row| row.status == FileStatus::Trashing) else {
            return Ok(PutBack::NotInTrash);
        };
        let before = trashed_before_conn(&tx, file_id)?;
        if row.is_dir() && before.is_none() {
            restore.metadata_json =
                Some(serde_json::json!({ "operation": "restore_file", ASK_WHAT_STAYS_KEY: true }).to_string());
        }
        tx.execute(
            "DELETE FROM operation_queue
              WHERE file_id = ?1 AND kind IN ('trash_file', 'restore_file') AND claim_id IS NULL AND claimed_at IS NULL",
            params![file_id],
        )?;
        leave_trash_conn(&tx, file_id, before.as_deref().unwrap_or("[]"))?;
        insert_operation_conn(&tx, &restore)?;
        tx.commit()?;
        Ok(PutBack::Asked)
    }

    /// The account restored `file_id`, asked outside the queue: it is live here with what came back with it.
    /// `still_trashed`: what the account's Trash lists after that, for a folder of which it is not known here.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn untrash_what_came_back(&self, file_id: &str, still_trashed: &HashSet<String>) -> Result<Vec<PrunedRow>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut stays = still_trashed.clone();
        if let Some(before) = trashed_before_conn(&tx, file_id)? {
            stays.extend(serde_json::from_str::<Vec<String>>(&before).unwrap_or_default());
        }
        let left = leave_trash_conn(&tx, file_id, &serde_json::json!(stays).to_string())?;
        tx.commit()?;
        Ok(left)
    }

    /// The account restored the folder `folder_id`, and its Trash still lists `still_trashed`: what of that is in the
    /// folder was deleted on its own, and is in the Trash here again. Not an item with a restore of its own in the queue,
    /// nor what is in it. Returns the ids marked.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn mark_still_trashed(&self, folder_id: &str, still_trashed: &HashSet<String>) -> Result<Vec<String>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let inside: Vec<String> = tx
            .prepare_cached(
                "WITH RECURSIVE inside(id) AS (
                     SELECT ?1
                     UNION
                     SELECT f.file_id FROM inside CROSS JOIN files f ON f.parent_id = inside.id
                      WHERE NOT EXISTS (SELECT 1 FROM operation_queue o
                                         WHERE o.file_id = f.file_id AND o.kind = 'restore_file')
                 )
                 SELECT id FROM inside WHERE id != ?1",
            )?
            .query_map(params![folder_id], |row| row.get(0))?
            .collect::<Result<_>>()?;
        let mut marked = Vec::new();
        for id in inside {
            if still_trashed.contains(&id) && mark_trashing_conn(&tx, &id)? {
                marked.push(id);
            }
        }
        tx.commit()?;
        Ok(marked)
    }
}
