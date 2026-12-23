//! What the Uploads panel needs beyond the list: the sizes of the files it names, and the cancel of an upload of a
//! NEW file (one never in Beebeeb): its queued change and its row go, and its copy goes to the Recycle Bin, in ONE
//! write transaction ([`StateDb::cancel_new_upload`]). Nothing is sent. Task: bind-all, files-uploads; review of
//! desktop#423, P1 #2.

use super::*;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// The new files whose upload was cancelled in this run. The row of each is gone, and Windows still reports that its file
/// went to the Recycle Bin: read by its place alone, that would be the delete of another item with the same name.
static CANCELLED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Whether the upload of the new file `file_id` was cancelled in this run ([`StateDb::cancel_new_upload`]).
pub fn was_cancelled(file_id: &str) -> bool {
    CANCELLED.lock().unwrap_or_else(PoisonError::into_inner).contains(file_id)
}

fn not_cancelled(file_id: &str) {
    CANCELLED.lock().unwrap_or_else(PoisonError::into_inner).remove(file_id);
}

/// What the decision of [`StateDb::cancel_new_upload`] says of a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelNew {
    /// A new file's upload, not being sent, with nothing else queued for its row: `file_id`'s row.
    Ready { file_id: String },
    /// No such change (sent meanwhile, or never there).
    Unknown,
    /// Not the upload of a new file (an edit, a rename, a backup, a folder, a download): it is never cancelled here.
    NotNew,
    /// Being sent right now, or something else is queued for the same file: left as it is.
    Busy,
}

impl StateDb {
    /// The size in bytes of each of these files this account holds (one query). A file with no row is left out.
    pub fn sizes_of(&self, file_ids: &[String]) -> Result<HashMap<String, i64>> {
        if file_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let marks = vec!["?"; file_ids.len()].join(",");
        let mut stmt = conn.prepare(&format!(
            "SELECT file_id, size_bytes FROM files WHERE file_id IN ({marks})"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(file_ids.iter()), |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        rows.collect()
    }

    /// Cancel the upload of a NEW file, in ONE write transaction (the lock the engine's own claim of a change takes,
    /// `BEGIN IMMEDIATE`): the change is decided cancellable, its change, its resume row and the file's row are
    /// dropped, its staged copy is released to the journal, THEN `recycle` moves the file at the path `path_of`
    /// makes of the row's path; the transaction is committed only when the move worked. A refused move rolls it all
    /// back: every row is as it was and the change is still queued. No claim can come between the decision and the
    /// move, since a claim waits for this transaction and then finds the change gone.
    ///
    /// 0.9.3: a file that went to the Trash with its folder is not at its row's path any more (what is there may be
    /// another file): its staged copy, the only one, goes to the Recycle Bin instead. So does that of a file whose
    /// folder was restored and that was not put back at its place. When what is at the place cannot be told, nothing is
    /// moved ([`CancelDone::NotMoved`]).
    ///
    /// `recycle` runs while the write lock is held: it must be one move of one file, and must not touch this
    /// database. A commit that fails after the move leaves the change queued for a file in the Recycle Bin (the
    /// upload then stops on a missing file; nothing is lost).
    pub fn cancel_new_upload(
        &self,
        op_id: &str,
        path_of: impl FnOnce(&str) -> Option<PathBuf>,
        recycle: impl FnOnce(&Path) -> std::io::Result<()>,
    ) -> Result<CancelDone> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let file_id = match decide_conn(&tx, op_id)? {
            CancelNew::Ready { file_id } => file_id,
            left => return Ok(CancelDone::Left(left)),
        };
        let row: Option<(String, bool)> = tx
            .query_row(
                "SELECT path, status = 'trashing' FROM files WHERE file_id = ?1",
                params![file_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let payload: Option<String> = tx
            .query_row(
                "SELECT payload_path FROM operation_queue WHERE op_id = ?1",
                params![op_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let copy = match row {
            Some((_, true)) => payload.as_deref().map(PathBuf::from),
            // Where its entry is: a folder above it may still wait to be moved.
            Some((rel, false)) => {
                let staged = payload.as_deref().map(PathBuf::from).filter(|staged| staged.is_file());
                match (path_of(&super::moved_places::disk_path_conn(&tx, &file_id, &rel)?), staged) {
                    (Some(place), Some(staged)) => match holds_the_copy(&tx, &rel, &file_id, &place)? {
                        Some(true) => Some(place),
                        Some(false) => Some(staged),
                        None => return Ok(CancelDone::NotMoved),
                    },
                    (place, _) => place,
                }
            }
            None => None,
        };
        let Some(path) = copy else {
            return Ok(CancelDone::NoPath);
        };
        tx.execute(
            "DELETE FROM operation_queue WHERE op_id = ?1 OR (file_id = ?2 AND kind = 'trash_file')",
            params![op_id, file_id],
        )?;
        tx.execute("DELETE FROM upload_resume WHERE op_id = ?1", params![op_id])?;
        if let Some(path) = payload {
            tx.execute(
                "INSERT INTO staged_payloads(path, completed) VALUES (?1, 1)
                 ON CONFLICT(path) DO UPDATE SET completed = 1",
                params![path],
            )?;
        }
        delete_file_conn(&tx, &file_id)?;
        // Before the move: its events can be handled before the commit.
        CANCELLED.lock().unwrap_or_else(PoisonError::into_inner).insert(file_id.clone());
        if recycle(&path).is_err() {
            not_cancelled(&file_id);
            tx.rollback()?;
            return Ok(CancelDone::NotMoved);
        }
        tx.commit().inspect_err(|_| not_cancelled(&file_id))?;
        Ok(CancelDone::Cancelled)
    }
}

/// What [`StateDb::cancel_new_upload`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelDone {
    /// The copy was moved, and the change, its resume row and the file's row are gone: committed together.
    Cancelled,
    /// Not cancellable ([`CancelNew::Unknown`], [`CancelNew::NotNew`] or [`CancelNew::Busy`]): nothing was asked of
    /// the file, nothing was changed.
    Left(CancelNew),
    /// The file's row names no path that can be moved: nothing was changed.
    NoPath,
    /// The move was refused, or it cannot be told whose file is at the place: every row is as it was.
    NotMoved,
}

/// Whether the entry at `place` (the row's path `rel`) is the copy of `file_id`'s own upload. `None`: it cannot be
/// told.
fn holds_the_copy(conn: &Connection, rel: &str, file_id: &str, place: &Path) -> Result<Option<bool>> {
    use crate::unknown_check::{EntryIdentity, entry_identity_at};
    if std::fs::symlink_metadata(place).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) {
        return Ok(Some(false));
    }
    match entry_identity_at(place) {
        EntryIdentity::Names(id) => Ok(Some(id == file_id)),
        EntryIdentity::Unreadable => Ok(None),
        EntryIdentity::NotPlaceholder | EntryIdentity::Nameless => {
            // It names no item: it is this row's only while no other live item has the place or the folder's.
            let rel = rel.trim_matches('/');
            let folder = rel.rsplit_once('/').map_or("", |(folder, _)| folder);
            let shared: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM files
                                WHERE path IN (?1, '/' || ?1) AND file_id <> ?2 AND status <> 'trashing')
                     OR (SELECT COUNT(*) FROM files
                          WHERE ?3 <> '' AND path IN (?3, '/' || ?3) AND item_kind = 'folder'
                            AND status <> 'trashing') > 1",
                params![rel, file_id, folder],
                |row| row.get(0),
            )?;
            Ok(if shared { None } else { Some(true) })
        }
    }
}

fn decide_conn(conn: &Connection, op_id: &str) -> Result<CancelNew> {
    type OpRow = (String, Option<String>, Option<String>, Option<String>, Option<String>);
    let row: Option<OpRow> = conn
        .query_row(
            &format!(
                "SELECT kind, metadata_json, origin, claim_id, file_id FROM operation_queue
                 WHERE op_id = ?1 AND {UNSENT_KINDS_SQL}"
            ),
            params![op_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()?;
    let Some((kind, metadata, origin, claim, file_id)) = row else {
        return Ok(CancelNew::Unknown);
    };
    if origin.as_deref() == Some("backup") || super::unsent::change_kind(&kind, metadata.as_deref()) != "new_file" {
        return Ok(CancelNew::NotNew);
    }
    let Some(file_id) = file_id else {
        return Ok(CancelNew::NotNew);
    };
    if claim.is_some() {
        return Ok(CancelNew::Busy);
    }
    // 0.9.4: not the trash of this very file, which waits for this upload (`trash_waits_for_its_create_conn`): it goes
    // with it.
    let others: i64 = conn.query_row(
        "SELECT COUNT(*) FROM operation_queue
         WHERE file_id = ?1 AND op_id <> ?2 AND NOT (kind = 'trash_file' AND claim_id IS NULL)",
        params![file_id, op_id],
        |row| row.get(0),
    )?;
    Ok(if others > 0 {
        CancelNew::Busy
    } else {
        CancelNew::Ready { file_id }
    })
}
