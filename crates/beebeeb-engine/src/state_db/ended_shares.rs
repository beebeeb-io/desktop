//! 0.9.4: what stays of a share that ended (its owner took the access away, it ran out, it is not in the list of shares
//! any more).
//!
//! Everything of the share goes, but for a change made in the app that was not sent yet: its only bytes are in its staged
//! copy, which nobody finds without it. It rests as a change this account may not make (`permission_denied`) until
//! `engine_bridge/share_home.rs` made an own file of it, in the same refresh. When that could not be done it stays listed
//! under "Not sent" with its two ways out (Keep both and Keep the other, `parked_exit`). Its file and the folders that file
//! is in keep their rows until then, so that it keeps its place and is never taken for an item of the account's own top
//! level (`rehome_orphaned_writes_conn`). The purge after that takes them too.
//!
//! A new file or folder made here in the share stays too, with the folders it is in: the owner's list does not name it, so
//! its row and its change are all that is known of it. Its change waits as it did.
//!
//! A change of a file of the share made in the sync folder needs none of this: the file with its bytes is copied to the top
//! of the sync folder when its entry goes, and the scan sends it as a new own file. But beside a save made in the app both
//! rest, and when the file is only online again (its folder was deleted here and came back), the staged copy is
//! the only one that has the change: it is kept as a save made in the app is. After an attempt that failed, or once the file
//! was opened again, the row does not say so any more; the caller looks at the file's place then
//! ([`StateDb::edits_of_ended_shares_to_look_at`]).

use super::files::{ended_shared_rows_conn, purge_shared_rows_conn};
use super::parked_exit::staged_copy_here;
use super::*;

/// What [`StateDb::purge_ended_shares`] did.
#[derive(Debug, Default)]
pub struct EndedShares {
    /// The rows that went.
    pub removed: Vec<RevokedSharedCache>,
    /// The changes that rest from now on.
    pub kept_changes: usize,
    /// The files whose changes rest here, from now on or already: none that is being sent.
    pub at_rest: Vec<String>,
    /// How many of `entries` hold a change made in the sync folder.
    pub edited: usize,
    /// Those of `removed` whose entries in the sync folder go too, what is in a folder before the folder. One with a change
    /// made in the sync folder names no hash, so its file is copied first; one with a change that is being sent, or with
    /// any other in the queue, is not among them. All rows of a share go at once: after a
    /// stop before the entries are removed they stay in the sync folder without a row, and open nothing.
    pub entries: Vec<PrunedRow>,
}

impl EndedShares {
    /// What a second look right after this one took too.
    pub(crate) fn take_in(&mut self, again: EndedShares) {
        self.removed.extend(again.removed);
        self.entries.extend(again.entries);
        self.edited += again.edited;
        deepest_first(&mut self.entries);
    }
}

/// What a share that ended has of a file with changes that were not sent.
enum Kept {
    /// One is being sent, or something else still holds it: the next refresh sees how that ended.
    SentNow,
    /// They rest, so many of them from now on.
    Rest(usize),
}

impl StateDb {
    /// Remove what is here of the shares that are not in `active_shared_root_ids`, but for the changes that were not sent
    /// (the module's doc). `only_staged`: the files of [`Self::edits_of_ended_shares_to_look_at`] whose change is not in the
    /// sync folder.
    pub fn purge_ended_shares(
        &self,
        active_shared_root_ids: &[String],
        only_staged: &[String],
        now: i64,
    ) -> Result<EndedShares> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if super::new_items_home::a_share_ended_conn(&tx, active_shared_root_ids)? {
            items_go_by_their_own_share_conn(&tx, active_shared_root_ids)?;
        }
        let mut ended = ended_shared_rows_conn(&tx, active_shared_root_ids)?;
        let ids: HashSet<String> = ended.iter().map(|row| row.file_id.clone()).collect();
        // Nearly always no share ended.
        let mut kept: HashSet<String> = HashSet::new();
        let mut waiting = Vec::new();
        if !ids.is_empty() {
            kept = with_new_items_conn(&tx, &ids)?;
            waiting = files_with_saves_conn(&tx)?;
            for file_id in only_staged {
                if !waiting.contains(file_id) {
                    waiting.push(file_id.clone());
                }
            }
        }
        // A row that stays for its own create keeps every change it has.
        waiting.retain(|file_id| ids.contains(file_id) && !kept.contains(file_id));
        let mut kept_changes = 0;
        let mut at_rest = Vec::new();
        for file_id in waiting {
            let above = folders_above_conn(&tx, &file_id)?;
            let edits_too = only_staged.contains(&file_id);
            if let Some(its) = keep_its_saves_conn(&tx, &file_id, &above, &ids, edits_too, now)? {
                if let Kept::Rest(rest) = its {
                    kept_changes += rest;
                    at_rest.push(file_id.clone());
                }
                kept.extend(above);
                kept.insert(file_id);
            }
        }
        ended.retain(|row| !kept.contains(&row.file_id));
        let (entries, edited) = entries_to_remove_conn(&tx, &ended)?;
        purge_shared_rows_conn(&tx, &ended)?;
        tx.commit()?;
        Ok(EndedShares {
            removed: ended,
            kept_changes,
            at_rest,
            edited,
            entries,
        })
    }

    /// The files of the shares that are not in `active_shared_root_ids` with a queued edit from the sync folder whose row
    /// does not say that the file is only online, each with its path: an attempt that failed leaves it `error` or
    /// `uploading`, and opening the file since makes it `local` with the account's bytes. The caller looks at its place.
    /// Nearly always there is no edit in the queue, or no share ended.
    pub fn edits_of_ended_shares_to_look_at(&self, active_shared_root_ids: &[String]) -> Result<Vec<(String, String)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        // The kind alone is in an index: a long queue of new files is not read here.
        let edits: bool = conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM operation_queue WHERE kind = 'upload_version')")?
            .query_row([], |row| row.get(0))?;
        if !edits {
            return Ok(Vec::new());
        }
        let ended = ended_shared_rows_conn(&conn, active_shared_root_ids)?;
        let mut with_edit = conn.prepare_cached(&format!(
            "SELECT path FROM files WHERE file_id = ?1 AND status NOT IN ('cloud_only', 'trashing')
               AND EXISTS (SELECT 1 FROM operation_queue
                           WHERE operation_queue.file_id = files.file_id AND {SYNC_FOLDER_EDIT_SQL})"
        ))?;
        let mut found = Vec::new();
        for row in ended {
            if let Some(path) = with_edit.query_row(params![row.file_id], |r| r.get(0)).optional()? {
                found.push((row.file_id, path));
            }
        }
        Ok(found)
    }
}

/// The rows of `ended` without a change in the queue, and those with one made in the sync folder that is not being sent
/// ([`EndedShares::entries`]), read before they go; and how many are of the second kind.
fn entries_to_remove_conn(conn: &Connection, ended: &[RevokedSharedCache]) -> Result<(Vec<PrunedRow>, usize)> {
    let mut entries = Vec::new();
    let mut edited = 0;
    for row in ended {
        let (queued, edits, others): (i64, i64, i64) = conn
            .prepare_cached(&format!(
                "SELECT COUNT(*), COALESCE(SUM(edit), 0), COALESCE(SUM(claimed OR NOT (edit OR passing)), 0)
                 FROM (SELECT ({SYNC_FOLDER_EDIT_SQL}) AS edit, claim_id IS NOT NULL AS claimed,
                              kind IN ('hydrate_file', 'pin_tree', 'rename_file', 'move_file') AS passing
                       FROM operation_queue WHERE file_id = ?1)"
            ))?
            .query_row(params![row.file_id], |found| Ok((found.get(0)?, found.get(1)?, found.get(2)?)))?;
        if queued == 0 {
            entries.extend(super::removals::pruned_row_conn(conn, &row.file_id)?);
        } else if edits > 0
            && others == 0
            && let Some(entry) = super::removals::pruned_row_conn(conn, &row.file_id)?
        {
            // Its file is always copied, never compared: what is agreed is not what is there.
            entries.push(PrunedRow {
                local_hash: None,
                fetched_hash: None,
                ..entry
            });
            edited += 1;
        }
    }
    deepest_first(&mut entries);
    Ok((entries, edited))
}

/// What is in a folder before the folder.
fn deepest_first(entries: &mut [PrunedRow]) {
    entries.sort_by_key(|row| std::cmp::Reverse(row.path.trim_matches('/').split('/').count()));
}

/// An edit from the sync folder, on an `operation_queue` row.
const SYNC_FOLDER_EDIT_SQL: &str = "write_id IS NULL AND kind = 'upload_version' AND origin IS NOT 'backup'
    AND backup_source_key IS NULL AND payload_path IS NOT NULL";

/// The file of an `operation_queue` row is only online: the bytes of an edit are in its staged copy.
const ONLY_ONLINE_SQL: &str =
    "EXISTS (SELECT 1 FROM files WHERE files.file_id = operation_queue.file_id AND files.status = 'cloud_only')";

/// The files with an upload whose bytes may be nowhere else on this PC: a save made in the app, or an edit
/// ([`SYNC_FOLDER_EDIT_SQL`]) whose file is only online.
fn files_with_saves_conn(conn: &Connection) -> Result<Vec<String>> {
    conn.prepare_cached(&format!(
        "SELECT DISTINCT file_id FROM operation_queue
         WHERE file_id IS NOT NULL
           AND ((write_id IS NOT NULL AND kind IN ('upload_version', 'upload_file')) OR ({SYNC_FOLDER_EDIT_SQL} AND {ONLY_ONLINE_SQL}))"
    ))?
    .query_map([], |row| row.get(0))?
    .collect()
}

/// The items made here in a share that ended (`ended`: the rows of those shares) whose create or change is in the queue,
/// with the folders they are in. Such an item reads as this account's own until the owner's list names it, so it is found
/// by the folders above it. Each folder is walked once, however many items are in it.
fn with_new_items_conn(conn: &Connection, ended: &HashSet<String>) -> Result<HashSet<String>> {
    let items: Vec<(String, Option<String>)> = conn
        .prepare_cached(
            "SELECT item.file_id, item.parent_id FROM operation_queue AS q CROSS JOIN files AS item ON item.file_id = q.file_id
             WHERE q.origin != 'backup'
               AND (q.kind = 'create_folder'
                    OR (q.kind IN ('upload_version', 'upload_file')
                        AND (item.namespace = 'my_files'
                             OR CASE WHEN json_valid(q.metadata_json)
                                     THEN json_extract(q.metadata_json, '$.operation') END = 'create_file')))",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_>>()?;
    let mut kept = HashSet::new();
    let mut seen = HashSet::new();
    for (file_id, folder) in items {
        if ended.contains(&file_id) {
            kept.insert(file_id);
        }
        let Some(folder) = folder.filter(|folder| !folder.is_empty() && !seen.contains(folder)) else {
            continue;
        };
        let above = folders_above_conn(conn, &folder)?;
        seen.insert(folder.clone());
        if ended.contains(&folder) || above.iter().any(|id| ended.contains(id)) {
            kept.insert(folder);
            kept.extend(above);
        }
    }
    Ok(kept)
}

/// What is in a folder of `active`, but names a share that ended, is of that folder's share from here on: its next list
/// says whether it is still there.
fn items_go_by_their_own_share_conn(conn: &Connection, active: &[String]) -> Result<()> {
    let shares = serde_json::json!(active).to_string();
    for root in active {
        conn.execute(
            "WITH RECURSIVE inside(id) AS (
                 SELECT file_id FROM files WHERE parent_id = ?1
                 UNION
                 SELECT item.file_id FROM inside CROSS JOIN files AS item ON item.parent_id = inside.id)
             UPDATE files SET (shared_root_id, share_id, owner_email, permission_bits) =
                    (SELECT share.file_id, share.share_id, share.owner_email, share.permission_bits
                       FROM files AS share WHERE share.file_id = ?1)
              WHERE file_id IN (SELECT id FROM inside) AND namespace = 'shared_with_me'
                AND EXISTS (SELECT 1 FROM files AS share WHERE share.file_id = ?1)
                AND shared_root_id NOT IN (SELECT value FROM json_each(?2))",
            params![root, shares],
        )?;
    }
    Ok(())
}

/// The folders the row `file_id` is in, up to the top.
fn folders_above_conn(conn: &Connection, file_id: &str) -> Result<Vec<String>> {
    conn.prepare_cached(
        "WITH RECURSIVE above(id) AS (
             SELECT parent_id FROM files WHERE file_id = ?1
             UNION
             SELECT folder.parent_id FROM above CROSS JOIN files AS folder ON folder.file_id = above.id)
         SELECT id FROM above WHERE id IS NOT NULL AND id != ''",
    )?
    .query_map(params![file_id], |row| row.get(0))?
    .collect()
}

/// The saves of `file_id`, a file of a share that ended (`ended`: all its rows), rest with a way out: how many of them do
/// from now on, or that one is being sent. `None`: there is none that the person could still settle (its staged copy is gone or damaged, the file or a
/// folder `above` it was deleted here), so nothing of the file is kept.
/// `edits_too`: its edits from the sync folder are only in their staged copies, whatever its row says.
fn keep_its_saves_conn(
    tx: &super::conn_lock::WriteTx<'_>,
    file_id: &str,
    above: &[String],
    ended: &HashSet<String>,
    edits_too: bool,
    now: i64,
) -> Result<Option<Kept>> {
    let of_the_share: Vec<&str> = std::iter::once(file_id)
        .chain(above.iter().map(String::as_str).filter(|id| ended.contains(*id)))
        .collect();
    // One that is being sent ends by itself first: the next refresh sees how.
    for id in &of_the_share {
        let sent_now: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_queue WHERE file_id = ?1 AND claim_id IS NOT NULL)",
            params![id],
            |row| row.get(0),
        )?;
        if sent_now {
            return Ok(Some(Kept::SentNow));
        }
    }
    for id in &of_the_share {
        let deleted: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM files WHERE file_id = ?1 AND status = 'trashing')",
            params![id],
            |row| row.get(0),
        )?;
        if deleted {
            return Ok(None);
        }
    }
    // A rename or move of an item that is not shared any more is never sent, and nothing of it is fetched any more (a
    // download, "Available offline" switched after the save): each would hold the way out.
    for id in &of_the_share {
        tx.execute(
            "DELETE FROM operation_queue WHERE file_id = ?1
               AND kind IN ('rename_file', 'move_file', 'trash_file', 'pin_tree', 'hydrate_file')",
            params![id],
        )?;
    }
    // An edit whose bytes are only in its staged copy is from here on what a save made in the app is, with its ways out.
    // Beside a save made in the app both rest, and each becomes a file of its own.
    let edits: Vec<String> = tx
        .prepare_cached(&format!(
            "SELECT op_id FROM operation_queue WHERE file_id = ?1 AND {SYNC_FOLDER_EDIT_SQL}
               AND (?2 OR {ONLY_ONLINE_SQL}
                    OR EXISTS (SELECT 1 FROM operation_queue AS app
                               WHERE app.file_id = ?1 AND app.write_id IS NOT NULL
                                 AND app.kind IN ('upload_version', 'upload_file')))"
        ))?
        .query_map(params![file_id, edits_too], |row| row.get(0))?
        .collect::<Result<_>>()?;
    for op_id in &edits {
        tx.execute(
            "UPDATE operation_queue SET write_id = ?2, write_origin = ?3 WHERE op_id = ?1",
            params![op_id, crate::write_token::mint_write_id(), WriteOrigin::EarlierBuild.as_str()],
        )?;
    }
    // One whose bytes the server took already is no change that waits, and a damaged copy is not the person's change.
    let saves: Vec<(String, Option<String>)> = tx
        .prepare_cached(
            "SELECT op_id, payload_path FROM operation_queue
             WHERE file_id = ?1 AND write_id IS NOT NULL AND kind IN ('upload_version', 'upload_file')
               AND last_error_class IS NOT 'payload_damaged'
               AND NOT EXISTS (SELECT 1 FROM upload_resume AS resume
                               WHERE resume.op_id = operation_queue.op_id AND resume.completed_version IS NOT NULL)
             ORDER BY rowid",
        )?
        .query_map(params![file_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_>>()?;
    // The newest one whose staged copy is here has the way out, and the ones before it go or follow with it.
    let Some(newest) = saves.iter().rposition(|(_, copy)| copy.as_deref().is_some_and(staged_copy_here)) else {
        return Ok(None);
    };
    let last = &saves[newest].0;
    // A later one without its bytes here, or that the server has already, would only hold that way out.
    for (op_id, _) in &saves[newest + 1..] {
        tx.execute("DELETE FROM operation_queue WHERE op_id = ?1", params![op_id])?;
    }
    tx.execute(
        "UPDATE staged_payloads SET completed = 1 WHERE path IN (
             SELECT sent.payload_path FROM operation_queue AS sent JOIN upload_resume AS resume ON resume.op_id = sent.op_id
              WHERE sent.file_id = ?1 AND resume.completed_version IS NOT NULL
                AND sent.rowid > (SELECT rowid FROM operation_queue WHERE op_id = ?2))",
        params![file_id, last],
    )?;
    tx.execute(
        "DELETE FROM operation_queue
         WHERE file_id = ?1 AND rowid > (SELECT rowid FROM operation_queue WHERE op_id = ?2)
           AND (last_error_class IS 'payload_damaged'
                OR EXISTS (SELECT 1 FROM upload_resume AS resume
                           WHERE resume.op_id = operation_queue.op_id AND resume.completed_version IS NOT NULL))",
        params![file_id, last],
    )?;
    let mut rest = 0;
    for (op_id, _) in &saves[..=newest] {
        if !keeps_its_bytes_conn(tx, op_id)? {
            rest += rest_unsendable_conn(tx, op_id, now)?;
        }
    }
    // Something else still holds it, as a folder above it that is still to be renamed: the next refresh looks again.
    if !keeps_its_bytes_conn(tx, last)? {
        return Ok(Some(Kept::SentNow));
    }
    settle_status_after_park_conn(tx, file_id)?;
    Ok(Some(Kept::Rest(rest)))
}

/// `op_id` offers a way out that keeps its bytes.
fn keeps_its_bytes_conn(conn: &Connection, op_id: &str) -> Result<bool> {
    Ok(park_exits_conn(conn, op_id)?.contains(&ParkExit::KeepOther))
}

/// The save `op_id` rests as one this account may not make, whatever held it before. One without a version it was made on
/// gets none that exists, so that it never goes over a version of the file. Returns how many changed: 0 when it rests so
/// already.
fn rest_unsendable_conn(conn: &Connection, op_id: &str, now: i64) -> Result<usize> {
    conn.execute(
        "UPDATE operation_queue
         SET attempts = max_attempts, last_error = ?2, last_error_class = ?2, paused_reason = NULL,
             base_version = COALESCE(base_version, 0), updated_at = ?3
         WHERE op_id = ?1
           AND NOT (attempts >= max_attempts AND last_error_class IS ?2 AND paused_reason IS NULL
                    AND base_version IS NOT NULL)",
        params![op_id, ParkReason::PermissionDenied.as_str(), now],
    )
}
