//! Trashing, pruning, removed folders and the kept copies of a conflict (split out of `state_db.rs`).

use super::trash_fold::{is_put_back_conn, put_back_conn};
use super::*;

/// A `files` row as a [`PrunedRow`]: these columns, through [`pruned_row`].
pub(super) const PRUNED_ROW_COLUMNS: &str = "file_id, path, item_kind, local_hash,
     CASE WHEN fetched_min_version > 0 THEN fetched_hash END, status = 'trashing'";

pub(super) fn pruned_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PrunedRow> {
    Ok(PrunedRow {
        file_id: row.get(0)?,
        path: row.get(1)?,
        is_dir: ItemKind::from_str(&row.get::<_, String>(2)?) == ItemKind::Folder,
        local_hash: row.get(3)?,
        fetched_hash: row.get(4)?,
        was_trashing: row.get(5)?,
        disk: None,
    })
}

/// 0.9.4: say of each of `rows`, not deleted or marked yet, where its entry is ([`PrunedRow::disk`]).
pub(super) fn with_places_conn(conn: &Connection, mut rows: Vec<PrunedRow>) -> rusqlite::Result<Vec<PrunedRow>> {
    for row in &mut rows {
        let disk = super::moved_places::disk_path_conn(conn, &row.file_id, &row.path)?;
        row.disk = Some(disk).filter(|disk| disk.trim_matches('/') != row.path.trim_matches('/'));
    }
    Ok(rows)
}

pub(super) fn pruned_row_conn(conn: &Connection, file_id: &str) -> rusqlite::Result<Option<PrunedRow>> {
    let row = conn
        .prepare_cached(&format!("SELECT {PRUNED_ROW_COLUMNS} FROM files WHERE file_id = ?1"))?
        .query_row(params![file_id], pruned_row)
        .optional()?;
    Ok(with_places_conn(conn, row.into_iter().collect())?.pop())
}

/// Which rows in a folder [`subtree_conn`] gives.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Inside {
    OfItsKind,
    /// The folder is gone for good: nothing in it has a place any more.
    All,
}

/// Everything in the folder `root`, deepest path first (children before parents), without `root` itself.
///
/// Backlog 1898: found by walking `parent_id` from the root's id, never by path alone. After a rename/move race, or
/// once a trashed folder's name is used again (0.9.3), another folder can carry the same path; a path-prefix sweep
/// would take its files too. A row with no `parent_id` (older rows) still falls back to the path prefix, but only
/// while no other folder row holds the root's path: with two, a parentless row cannot be placed. Both ends of a path
/// are trimmed: a folder row can be stored leading-slash-first (`/docs`) on the degraded-decrypt path while its
/// children are stored leading-slash-free (task 0806 review, high).
///
/// [`Inside::OfItsKind`]: what went to the Trash or comes back with the folder, so the person's own files in an own folder,
/// and in a shared one the files of that share. A row found by its path alone is always of the folder's kind.
pub(super) fn subtree_conn(conn: &Connection, root: &PrunedRow, inside: Inside) -> rusqlite::Result<Vec<PrunedRow>> {
    let root_path = root.path.trim_matches('/');
    if root_path.is_empty() {
        return Ok(Vec::new());
    }
    let (namespace, share): (String, Option<String>) = conn
        .prepare_cached("SELECT namespace, shared_root_id FROM files WHERE file_id = ?1")?
        .query_row(params![root.file_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?
        .unwrap_or_else(|| ("my_files".to_string(), None));
    // `+`: never through the namespace's index, which holds every row of the account. What is in the folder is found by
    // its parent, and a row without one among the rows that have none.
    const OF_ITS_KIND: &str = "(+namespace = ?4 AND (namespace = 'my_files' OR shared_root_id IS ?5))";
    let by_its_path = format!(
        "{OF_ITS_KIND}
         AND substr(ltrim(path, '/'), 1, length(?1) + 1) = ?1 || '/'
         AND NOT EXISTS (
             SELECT 1 FROM files o
             WHERE o.file_id != ?2 AND o.item_kind = 'folder'
               AND trim(o.path, '/') = ?1)"
    );
    let mut stmt = conn.prepare_cached(&format!(
        "WITH RECURSIVE sub(file_id) AS (
             SELECT file_id FROM files WHERE parent_id = ?2
             UNION
             SELECT f.file_id FROM files f JOIN sub ON f.parent_id = sub.file_id
         )
         SELECT {PRUNED_ROW_COLUMNS} FROM files
         WHERE file_id != ?2
           AND ((file_id IN (SELECT file_id FROM sub) AND (?3 OR {OF_ITS_KIND}))
                OR (parent_id IS NULL AND {by_its_path})
                OR (parent_id = '' AND {by_its_path}))
         ORDER BY length(path) DESC, path DESC"
    ))?;
    let rows = stmt
        .query_map(
            params![root_path, root.file_id, inside == Inside::All, namespace, share],
            pruned_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    with_places_conn(conn, rows)
}

/// The folder the row `file_id` is in now, read before its delete: the change log names it.
fn old_parent_of(conn: &Connection, file_id: &str) -> Option<String> {
    conn.prepare_cached("SELECT parent_id FROM files WHERE file_id = ?1")
        .and_then(|mut stmt| {
            stmt.query_row(params![file_id], |row| row.get::<_, Option<String>>(0))
                .optional()
        })
        .ok()
        .flatten()
        .flatten()
}

/// Delete the row `file_id` alone. A folder's items go one by one, and each prepare of a delete prepares every trigger of
/// `files` with it, so the statement is kept.
fn delete_row_conn(conn: &Connection, file_id: &str) -> Result<()> {
    conn.prepare_cached("DELETE FROM files WHERE file_id = ?1")?
        .execute(params![file_id])?;
    Ok(())
}

/// Mark the row `file_id` `Trashing`, with its change-log row. `false`: it is already, or there is no such row. A no-op
/// mints no change row (same contract as `set_status`).
pub(super) fn mark_trashing_conn(conn: &Connection, file_id: &str) -> Result<bool> {
    let marked = conn
        .prepare_cached("UPDATE files SET status = 'trashing' WHERE file_id = ?1 AND status != 'trashing'")?
        .execute(params![file_id])?
        == 1;
    if marked {
        record_file_change_conn(&conn, file_id, FpChangeKind::Modified, None)?;
    }
    Ok(marked)
}

/// [`StateDb::mark_subtree_trashing`] inside the caller's transaction.
pub(super) fn mark_subtree_trashing_conn(conn: &Connection, file_id: &str) -> Result<Vec<PrunedRow>> {
    // The row itself, plus (for a folder) everything in it (`subtree_conn`).
    // Deepest-first ordering keeps the returned rows in the
    // children-before-parent order the placeholder remover expects.
    let Some(root) = pruned_row_conn(conn, file_id)? else {
        return Ok(Vec::new());
    };
    let mut marked: Vec<PrunedRow> = Vec::new();
    if root.is_dir {
        note_own_trash_of_moved_folders_conn(conn, file_id)?;
        for d in subtree_conn(conn, &root, Inside::OfItsKind)? {
            if mark_trashing_conn(conn, &d.file_id)? {
                marked.push(d);
            }
        }
    }
    if mark_trashing_conn(conn, &root.file_id)? {
        marked.push(root);
    }
    Ok(marked)
}

/// `row` is live again, with its change-log row. `false`: it was not `Trashing`.
pub(super) fn flip_out_of_trash_conn(conn: &Connection, row: &PrunedRow) -> Result<bool> {
    // Flip only Trashing rows: the restore must not touch live rows
    // that happen to sit in the subtree (e.g. a child the local
    // flow never parked), and a no-op must not mint a change row.
    let status: String = conn
        .prepare_cached("SELECT status FROM files WHERE file_id = ?1")?
        .query_row(params![row.file_id], |r| r.get(0))
        .optional()?
        .unwrap_or_default();
    if status != FileStatus::Trashing.as_str() {
        return Ok(false);
    }
    // 0.9.3: a new file that was not sent yet is an upload again, never an item that is only online.
    conn.prepare_cached(
        "UPDATE files SET status = CASE
             WHEN item_kind != 'folder' AND current_version <= 0 AND remote_updated_at <= 0
                  AND EXISTS (SELECT 1 FROM operation_queue o
                              WHERE o.file_id = files.file_id AND o.kind IN ('upload_version', 'upload_file')
                                AND o.write_id IS NULL AND o.origin != 'backup')
             THEN ?3 ELSE ?1 END
         WHERE file_id = ?2",
    )?
    .execute(params![
        FileStatus::CloudOnly.as_str(),
        row.file_id,
        FileStatus::Uploading.as_str()
    ])?;
    // Moved to the Trash again it is a new trash, not one of an older version.
    conn.prepare_cached("DELETE FROM settling_trash WHERE file_id = ?1")?
        .execute(params![row.file_id])?;
    conn.prepare_cached("DELETE FROM trash_undo_folders WHERE folder_id = ?1")?
        .execute(params![row.file_id])?;
    super::files::record_out_of_trash_conn(conn, &row.file_id)?;
    Ok(true)
}

/// The folder `file_id` is live again, and something in it stays in the Trash. That is an item at the top of the Trash now,
/// no longer in the folder: a change-log row each, or Finder keeps the ones it knew and shows them in the live folder.
pub(super) fn log_what_stays_in_trash_conn(conn: &Connection, file_id: &str) -> Result<()> {
    let stay: Vec<String> = conn
        .prepare_cached(
            "WITH RECURSIVE live(id) AS (
                 SELECT file_id FROM files WHERE file_id = ?1 AND status != 'trashing'
                 UNION
                 SELECT f.file_id FROM live CROSS JOIN files f ON f.parent_id = live.id WHERE f.status != 'trashing'
             )
             SELECT f.file_id FROM live CROSS JOIN files f ON f.parent_id = live.id WHERE f.status = 'trashing'",
        )?
        .query_map(params![file_id], |row| row.get(0))?
        .collect::<Result<_>>()?;
    for id in stay {
        record_file_change_conn(&conn, &id, FpChangeKind::Modified, None)?;
    }
    Ok(())
}

/// 0.9.4: the folder `file_id` did not go to the Trash after all: it and what went with it are live again, but for what
/// has a trash of its own waiting.
pub(super) fn untrash_folder_conn(conn: &Connection, file_id: &str) -> Result<()> {
    let Some(root) = pruned_row_conn(conn, file_id)? else {
        return Ok(());
    };
    let mut own_trash = conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM operation_queue WHERE file_id = ?1 AND kind = 'trash_file')",
    )?;
    for row in subtree_conn(conn, &root, Inside::OfItsKind)?.iter().chain(std::iter::once(&root)) {
        if !own_trash.query_row(params![row.file_id], |r| r.get::<_, bool>(0))? {
            flip_out_of_trash_conn(conn, row)?;
        }
    }
    Ok(())
}

impl StateDb {
    /// The runner deletes rows only inside a transaction (`delete_file_conn`, the landing);
    /// tests set up states with this.
    #[cfg(any(test, feature = "test-support"))]
    pub fn delete_file(&self, file_id: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        delete_file_conn(&conn, file_id)
    }
    /// Delete the row `file_id` AND — when it is a FOLDER — its whole descendant
    /// subtree by PATH-PREFIX, returning every removed row as a [`PrunedRow`]
    /// ordered CHILDREN-BEFORE-PARENT (deepest path first, then the root last).
    /// Task 0806: the OPS reconcile path (`apply_sync_op` for `file_trash` /
    /// `file_delete`) uses this so a remotely-trashed FOLDER also prunes its
    /// orphaned children (the server trash is NOT recursive — task 0807 — so a
    /// `file_trash` op for a folder is the ONLY signal its children are gone) and
    /// so the Windows caller can remove each on-disk placeholder, leaves first.
    ///
    /// The descendant match is the same metacharacter-safe `substr(path,…) = R || '/'`
    /// prefix equality used by [`Self::prune_absent`] and
    /// [`Self::cloud_only_file_descendants`] — `parent_id` is universally empty on
    /// live rows, so the hierarchy is path-based. A FILE row (or an unknown id)
    /// simply removes the single row. Returns an empty vec if the id is unknown.
    /// One transaction so a concurrent reader never sees a half-pruned subtree.
    /// Task 1698 (trash ruling — full sync): mark `file_id` and, for a folder,
    /// everything in it (`subtree_conn`) as `Trashing` — the local mirror of the
    /// server's trash (`DELETE /files/{id}` sets `is_trashed=TRUE`; the
    /// server trash is the ONE trash model). Every flipped row records a
    /// `Modified` change so the replica moves it into the trash container
    /// (the payload builder parents top-of-trash rows there). Rows already
    /// `Trashing` are left untouched (no duplicate changes). Returns the
    /// affected rows (path + kind, `PrunedRow` shape) so the caller can still
    /// remove on-disk placeholders the way the delete path did.
    pub fn mark_subtree_trashing(&self, file_id: &str) -> Result<Vec<PrunedRow>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let marked = mark_subtree_trashing_conn(&tx, file_id)?;
        tx.commit()?;
        Ok(marked)
    }
    /// PR #100 review (Codex P1): the trash view's inverse of
    /// [`Self::mark_subtree_trashing`] — a restored FOLDER must take its
    /// whole held subtree out of the trash view, not just the root row (the
    /// authoritative re-snapshot preserves `Trashing` rows by design, so it
    /// can never repair the descendants). Flips every `Trashing` row in the
    /// subtree (the row itself plus, for a folder, everything in it, found by
    /// `subtree_conn` as `mark_subtree_trashing` does) to `CloudOnly`,
    /// records a change per actual flip (`files::record_out_of_trash_conn`), and returns the flipped
    /// rows deepest-first (children before parent). Rows not in `Trashing`
    /// are left untouched; a no-op flip records no change row. Same subtree
    /// matching contract as `mark_subtree_trashing` (children always stored
    /// leading-slash-free, the folder possibly leading-slash-first, task
    /// 0806), and the same caller contract: the caller removes on-disk
    /// placeholders and reports the returned ids for the working-set signal.
    pub fn untrash_subtree(&self, file_id: &str) -> Result<Vec<PrunedRow>> {
        self.untrash(file_id, false)
    }
    /// 0.9.3: [`Self::untrash_subtree`] for a restore the server just accepted: an item whose own folder is in the Trash
    /// here comes back at the top level, where the server puts it, with everything in it. The rows returned say where
    /// each item was, for the entries it may have left there.
    pub fn untrash_restored(&self, file_id: &str) -> Result<Vec<PrunedRow>> {
        self.untrash(file_id, true)
    }
    fn untrash(&self, file_id: &str, out_of_a_trashed_folder: bool) -> Result<Vec<PrunedRow>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        let Some(root) = pruned_row_conn(&tx, file_id)? else {
            tx.rollback()?;
            return Ok(Vec::new());
        };

        let mut flipped: Vec<PrunedRow> = Vec::new();

        if root.is_dir {
            for d in subtree_conn(&tx, &root, Inside::OfItsKind)? {
                if flip_out_of_trash_conn(&tx, &d)? {
                    flipped.push(d);
                }
            }
        }
        let folder_is_trashed: bool = out_of_a_trashed_folder
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM files f JOIN files p ON p.file_id = f.parent_id
                               WHERE f.file_id = ?1 AND p.status = 'trashing')",
                params![root.file_id],
                |row| row.get(0),
            )?;
        if folder_is_trashed {
            // The leading part of each path goes; the rows keep their own slash form, as a rename's do.
            let old = root.path.trim_matches('/');
            let leaf = old.rsplit('/').next().unwrap_or(old);
            for row in flipped.iter().chain(std::iter::once(&root)) {
                tx.prepare_cached(
                    "UPDATE files SET path = (CASE WHEN substr(path, 1, 1) = '/' THEN '/' ELSE '' END)
                                             || ?3 || substr(TRIM(path, '/'), length(?2) + 1)
                     WHERE file_id = ?1
                       AND (TRIM(path, '/') = ?2 OR substr(TRIM(path, '/'), 1, length(?2) + 1) = ?2 || '/')",
                )?
                .execute(params![row.file_id, old, leaf])?;
            }
            tx.execute("UPDATE files SET parent_id = NULL WHERE file_id = ?1", params![root.file_id])?;
        }
        if flip_out_of_trash_conn(&tx, &root)? {
            flipped.push(root);
        }
        if out_of_a_trashed_folder {
            // A restore made here: a list asked for before it does not know it (`prune_absent`'s freshness cutoff). A
            // row the server never had keeps its 0.
            for row in &flipped {
                tx.prepare_cached(
                    "UPDATE files SET remote_updated_at = MAX(remote_updated_at, CAST(strftime('%s', 'now') AS INTEGER))
                     WHERE file_id = ?1 AND remote_updated_at > 0",
                )?
                .execute(params![row.file_id])?;
            }
        }
        tx.commit()?;
        Ok(flipped)
    }
    /// 0.9.3: the person's items that are in the Trash with no change of theirs queued, deepest path first.
    pub fn settled_trashed_rows(&self) -> Result<Vec<PrunedRow>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&format!(
            "SELECT {PRUNED_ROW_COLUMNS} FROM files
             WHERE status = 'trashing' AND +namespace = 'my_files'
               AND NOT EXISTS (SELECT 1 FROM operation_queue o WHERE o.file_id = files.file_id)
             ORDER BY length(path) DESC, path DESC"
        ))?;
        let rows = stmt.query_map([], pruned_row)?.collect::<Result<Vec<_>>>()?;
        with_places_conn(&conn, rows)
    }
    /// [`Self::delete_file_subtree_once_kept`] without that look: the queued changes go with the rows.
    pub fn delete_file_subtree(&self, file_id: &str) -> Result<Vec<PrunedRow>> {
        match self.delete_subtree(file_id, None)? {
            SubtreeDelete::Done(rows) => Ok(rows),
            SubtreeDelete::Unsent(_) => Ok(Vec::new()),
        }
    }
    /// 0.9.4: the item `file_id` was deleted for good: its row, everything in it and their queued changes go, but only
    /// when no file among them has an upload that was not sent and whose staged copy is not in `kept`. Both in one transaction,
    /// so a save that comes in between is seen.
    pub fn delete_file_subtree_once_kept(&self, file_id: &str, kept: &HashSet<String>) -> Result<SubtreeDelete> {
        self.delete_subtree(file_id, Some(kept))
    }
    fn delete_subtree(&self, file_id: &str, kept: Option<&HashSet<String>>) -> Result<SubtreeDelete> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        // Look up the row to delete (its path + kind drives the subtree prune).
        let Some(mut root) = pruned_row_conn(&tx, file_id)? else {
            tx.rollback()?;
            return Ok(SubtreeDelete::Done(Vec::new()));
        };
        let inside = if root.is_dir {
            moves_into_deleted_go_back_conn(&tx, &root.file_id)?;
            subtree_conn(&tx, &root, Inside::All)?
        } else {
            Vec::new()
        };
        if let Some(kept) = kept {
            let rows: Vec<&PrunedRow> = inside.iter().chain(std::iter::once(&root)).collect();
            let unsent = super::unsent_before_delete::unsent_files_conn(&tx, &rows, kept)?;
            if !unsent.is_empty() {
                tx.rollback()?;
                return Ok(SubtreeDelete::Unsent(unsent));
            }
        }

        // 0.9.5: a folder put back here is live before the account restored it. Its rows are returned as items of the Trash,
        // so its files stay on this PC, as new ones: they can be the last copies. Read before the queue forgets it.
        let all_put_back = is_put_back_conn(&tx, &root.file_id)?;
        let put_back = if root.is_dir && !all_put_back {
            put_back_conn(&tx, false)?
        } else {
            HashSet::new()
        };

        let mut removed: Vec<PrunedRow> = Vec::new();
        // Task 1697: capture each removed row's parent BEFORE its delete —
        // the change log must tell the replica's materialized filter where
        // each deleted item lived. (parent_id read per row inside the tx.)
        // Slice 58: a removed row must not be named by a queued operation any more. The
        // reconcile path enforces the same invariant (nothing names a dropped row); a
        // terminal-failed op would otherwise keep the row in `waiting_rows` forever.
        let drop_ops = |tx: &Connection, file_id: &str| -> rusqlite::Result<()> {
            tx.prepare_cached(
                "DELETE FROM upload_resume WHERE op_id IN (SELECT op_id FROM operation_queue WHERE file_id = ?1)",
            )?
            .execute(params![file_id])?;
            tx.prepare_cached("DELETE FROM operation_queue WHERE file_id = ?1")?
                .execute(params![file_id])?;
            Ok(())
        };
        for mut d in inside {
            // Spec §7.2 (final review): a row with a queued or parked Finder write is
            // kept; it is re-homed below only if its own folder is gone.
            if has_finder_write_conn(&tx, &d.file_id)? {
                continue;
            }
            let old_parent = old_parent_of(&tx, &d.file_id);
            delete_row_conn(&tx, &d.file_id)?;
            drop_ops(&tx, &d.file_id)?;
            record_file_change_conn(&tx, &d.file_id, FpChangeKind::Deleted, old_parent)?;
            d.was_trashing = d.was_trashing || all_put_back || put_back.contains(&d.file_id);
            removed.push(d);
        }

        // Spec §7.2 (final review): the deleted item itself, with a queued or parked Finder write,
        // is kept where it is: the edit wins, and the save re-creates the file under its id.
        if !has_finder_write_conn(&tx, &root.file_id)? {
            let root_old_parent = old_parent_of(&tx, &root.file_id);
            delete_row_conn(&tx, &root.file_id)?;
            drop_ops(&tx, &root.file_id)?;
            record_file_change_conn(&tx, &root.file_id, FpChangeKind::Deleted, root_old_parent)?;
            root.was_trashing = root.was_trashing || all_put_back;
            removed.push(root);
        }
        rehome_orphaned_writes_conn(&tx)?;
        tx.commit()?;
        Ok(SubtreeDelete::Done(removed))
    }
    /// Append a local-only activity event and prune old rows. This table is the
    /// durable recent-activity surface for events whose canonical file row may
    /// legitimately disappear from `files` during sync convergence.
    /// Task 1640 (review N9, N13): record a kept copy; its id.
    pub fn record_kept_copy(&self, copy: &KeptCopyInput<'_>) -> Result<i64> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO kept_copies (original_file_id, original_path, copy_path, copied_hash, original_removed, reason, kept_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                copy.original_file_id,
                copy.original_path,
                copy.copy_path,
                copy.copied_hash,
                copy.original_removed,
                copy.reason.as_str(),
                copy.kept_at
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }
    /// Task 1640 (review F6): kept copy `id` now says `copy` (the retry resolved it): one entry
    /// per file, updated where it is.
    pub fn update_kept_copy(&self, id: i64, copy: &KeptCopyInput<'_>) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE kept_copies SET original_file_id = ?2, original_path = ?3, copy_path = ?4, copied_hash = ?5,
                                    original_removed = ?6, reason = ?7, kept_at = ?8
             WHERE id = ?1",
            params![
                id,
                copy.original_file_id,
                copy.original_path,
                copy.copy_path,
                copy.copied_hash,
                copy.original_removed,
                copy.reason.as_str(),
                copy.kept_at
            ],
        )?;
        Ok(())
    }
    /// Task 1640 (review F6): kept entry `id` is resolved with nothing kept (the file was removed
    /// with no copy): its entry goes.
    pub fn delete_kept_copy(&self, id: i64) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute("DELETE FROM kept_copies WHERE id = ?1", params![id])?;
        Ok(())
    }
    /// Task 1640: every kept copy not dismissed, newest first.
    pub fn list_kept_copies(&self) -> Result<Vec<KeptCopy>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&format!(
            "SELECT {KEPT_COPY_COLUMNS} FROM kept_copies WHERE dismissed = 0 ORDER BY kept_at DESC, id DESC"
        ))?;
        let rows = stmt.query_map([], kept_copy_from_row)?;
        rows.collect()
    }
    /// Task 1640 (review F3): folder `rel_path` was deleted elsewhere but stays on disk for what
    /// it still holds. It is never created again on the server from this PC.
    pub fn record_removed_folder(&self, rel_path: &str, now: i64) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO removed_folders (path, removed_at) VALUES (?1, ?2) ON CONFLICT(path) DO NOTHING",
            params![rel_path, now],
        )?;
        Ok(())
    }
    /// Task 1640 (review F3): every folder deleted elsewhere that is still on disk, deepest first.
    pub fn list_removed_folders(&self) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare("SELECT path FROM removed_folders ORDER BY length(path) DESC, path DESC")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.collect()
    }
    /// Task 1640 (review F3): folder `rel_path` is gone from disk, or the server lists it again.
    pub fn forget_removed_folder(&self, rel_path: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute("DELETE FROM removed_folders WHERE path = ?1", params![rel_path])?;
        Ok(())
    }
    /// Task 1640 (review F3): `rel_path` is a folder deleted elsewhere that stays on disk.
    pub fn is_removed_folder(&self, rel_path: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM removed_folders WHERE path = ?1)",
            params![rel_path],
            |row| row.get(0),
        )
    }
    /// Task 1640 (review F3): the outermost folder deleted elsewhere that is `rel_path` or holds it.
    pub fn outermost_removed_folder(&self, rel_path: &str) -> Result<Option<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT path FROM removed_folders
             WHERE path = ?1 OR substr(?1, 1, length(path) + 1) = path || '/'
             ORDER BY length(path) LIMIT 1",
            params![rel_path],
            |row| row.get(0),
        )
        .optional()
    }
    /// Task 1640 (review N9, F7): the person dismissed kept copy `id` (its review entry). The copy
    /// itself stays, and so does a file kept where it is. `false`: no such entry, or its original
    /// still waits to be removed by a later tick ([`KeptCopy::dismissable`]).
    pub fn dismiss_kept_copy(&self, id: i64) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let kept = conn
            .query_row(
                &format!("SELECT {KEPT_COPY_COLUMNS} FROM kept_copies WHERE id = ?1 AND dismissed = 0"),
                params![id],
                kept_copy_from_row,
            )
            .optional()?;
        let Some(kept) = kept.filter(KeptCopy::dismissable) else {
            return Ok(false);
        };
        // Review-151d P2-1: a file still kept where it is leaves a tombstone: its folder stays the
        // server's deletion (never created again from this PC while it holds only that file).
        let changed = if kept.original_removed {
            conn.execute("DELETE FROM kept_copies WHERE id = ?1", params![id])?
        } else {
            conn.execute("UPDATE kept_copies SET dismissed = 1 WHERE id = ?1", params![id])?
        };
        Ok(changed == 1)
    }
    /// Sweep and delete every descendant of `folder_id` from the DB when the
    /// folder's OWN row is ABSENT (the "ghost children" bug, task 0828).
    ///
    /// ## When is this needed?
    ///
    /// `delete_file_subtree` (used by the normal `file_trash`/`file_delete`
    /// reconcile path) first looks up the folder's own row to obtain its `path`,
    /// then prunes descendants via a PATH-PREFIX query.  When the folder row is
    /// absent — because the folder was already trashed on the server when this
    /// desktop's snapshot was taken, so the snapshot excluded it, but its
    /// CHILDREN were already ingested (stored with bare leaf-name paths) — there
    /// is no path to start from, so `delete_file_subtree` returns an empty vec
    /// and the children are never removed.  They then show as permanent ghost
    /// placeholders in Explorer.
    ///
    /// ## How this fixes it
    ///
    /// The snapshot ingest path (`apply_metadata_file_row`) calls
    /// `set_file_contract_state` right after `upsert_file`, which writes the
    /// server's `parent_id` into `files.parent_id`.  So even when the parent
    /// FOLDER row is absent, its children carry `files.parent_id = folder_id`
    /// and can be found by a direct column scan — which is exactly what this
    /// function does.
    ///
    /// For any found child that is itself a folder we additionally remove its
    /// descendants via the same PATH-PREFIX sweep `delete_file_subtree` uses,
    /// so multi-level subtrees are fully pruned.
    ///
    /// All removals happen in a SINGLE transaction so a concurrent reader
    /// never sees a half-pruned subtree.  Returns the removed rows ordered
    /// CHILDREN-BEFORE-PARENTS (deepest path first) so the Windows caller can
    /// remove leaf placeholders before their containing directory placeholder.
    /// Returns an empty vec if no children are found (idempotent).
    ///
    /// ## Scope guarantee
    ///
    /// Only rows whose `parent_id` column equals `folder_id` (and their
    /// path-prefix descendants) are ever touched.  No broader match is possible:
    /// the query is `WHERE parent_id = ?1` with a single bound parameter.
    pub fn delete_orphaned_children_of_absent_folder(&self, folder_id: &str) -> Result<Vec<PrunedRow>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        // Find every direct child whose parent_id matches the absent folder.
        // Using `parent_id` (not path-prefix) because we have no path to start
        // from — that is precisely the condition that triggered this call.
        // Task 1698: `Trashing` children are NOT swept — they are the server
        // trash's content (each has its own `file_trash` op converging it
        // into the trash view); deleting them would erase trash-view rows.
        let direct_children: Vec<PrunedRow> = {
            let mut stmt =
                tx.prepare(&format!("SELECT {PRUNED_ROW_COLUMNS} FROM files WHERE parent_id = ?1 AND status != 'trashing'"))?;
            let rows = stmt.query_map(params![folder_id], pruned_row)?;
            with_places_conn(&tx, rows.collect::<Result<Vec<_>>>()?)?
        };

        if direct_children.is_empty() {
            tx.rollback()?;
            return Ok(Vec::new());
        }

        // For the children-before-parents ordering we collect: deep descendants
        // first (for each child folder, via path-prefix), then the direct
        // children themselves (folders after their leaves).
        let mut removed: Vec<PrunedRow> = Vec::new();

        for child in &direct_children {
            if child.is_dir {
                // Remove the folder's descendants first (children-before-parent
                // ordering within this subtree), as `delete_file_subtree` finds them.
                for d in subtree_conn(&tx, child, Inside::All)? {
                    // Spec §7.2 (final review): kept, as in the other sweeps.
                    if has_finder_write_conn(&tx, &d.file_id)? {
                        continue;
                    }
                    let old_parent = old_parent_of(&tx, &d.file_id);
                    delete_row_conn(&tx, &d.file_id)?;
                    record_file_change_conn(&tx, &d.file_id, FpChangeKind::Deleted, old_parent)?;
                    removed.push(d);
                }
            }
        }

        // Delete the direct children and append them last (after their own
        // descendants) to maintain children-before-parent ordering. Spec §7.2 (final
        // review): a child with a queued or parked Finder write is kept, then re-homed at the
        // top level with every write whose folder is gone.
        for child in direct_children {
            if has_finder_write_conn(&tx, &child.file_id)? {
                continue;
            }
            delete_row_conn(&tx, &child.file_id)?;
            record_file_change_conn(&tx, &child.file_id, FpChangeKind::Deleted, Some(folder_id.to_string()))?;
            removed.push(child);
        }
        rehome_orphaned_writes_conn(&tx)?;

        tx.commit()?;
        Ok(removed)
    }
    /// Reconcile a fresh `/sync/snapshot` against the local mirror: delete every
    /// OWN-tree row whose `file_id` is NOT in `seen_file_ids` (the snapshot is
    /// authoritative for the user's non-trashed tree, so an absent row was
    /// deleted/trashed server-side). Returns the deleted rows as [`PrunedRow`]s
    /// (file_id + path + is_dir) so the caller can locate and remove each row's
    /// on-disk Cloud Files placeholder + cache — NOT just the bare file_ids
    /// (task 0806: the snapshot path used to only LOG the pruned ids, leaving the
    /// placeholder ghosting in Explorer).
    ///
    /// ## Orphan-subtree removal (no recursive server trash — task 0807)
    ///
    /// The server's trash is NOT recursive: trashing a FOLDER removes only the
    /// folder node from the snapshot; its CHILDREN remain present in `seen`. So a
    /// pruned folder's descendants are NOT caught by the snapshot-absence test
    /// above — they'd be left orphaned (rows + placeholders pointing at a deleted
    /// parent). For every pruned FOLDER row we therefore additionally remove its
    /// DESCENDANTS by PATH-PREFIX (the hierarchy is path-based — `parent_id` is
    /// universally empty on live rows, see [`Self::cloud_only_file_descendants`]),
    /// using the same metacharacter-safe `substr(path,…) = R || '/'` prefix
    /// equality. Descendants are returned in the result too, ordered
    /// CHILDREN-BEFORE-PARENTS (deepest path first) so the Windows caller can
    /// remove leaf placeholders before their containing directory placeholder.
    /// Descendants are removed even if they appear in `seen` (an orphan whose
    /// trashed parent is gone is itself gone).
    ///
    /// ## What is intentionally NEVER pruned
    ///
    /// 1. **Shared rows** (`namespace != 'my_files'`). The snapshot only returns
    ///    the user's OWN tree; shared-with-me content has its own purge path
    ///    ([`Self::purge_revoked_shared_content`]). Pruning here would wrongly
    ///    nuke every shared file on the first snapshot.
    /// 2. **Rows with a pending operation** (`file_id` present in
    ///    `operation_queue`). A locally-created-but-not-yet-uploaded file lives
    ///    in the mirror under a CLIENT-minted UUID (re-keyed to the server id by
    ///    `defer_local_upload_finalization` only AFTER the upload completes),
    ///    and is referenced by its `operation_queue` row. That client UUID is
    ///    NOT in the server snapshot's `seen` set, so without this guard the very
    ///    next snapshot would delete the user's in-flight upload. The
    ///    `operation_queue` join is the authoritative "do not touch" signal.
    /// 3. **Rows still `uploading`** — belt-and-suspenders for the same in-flight
    ///    case, in the narrow window where the queue row was already consumed but
    ///    the re-key hasn't landed.
    ///
    /// 4. **Rows stamped at/after `snapshot_fetched_at`** — a row whose
    ///    `remote_updated_at >= snapshot_fetched_at` was touched locally (e.g. a
    ///    just-completed upload re-keyed to the server id via
    ///    the landing, `apply_landing`, which stamps `remote_updated_at = now`) AT OR
    ///    AFTER the snapshot was taken, so the server snapshot legitimately
    ///    predates it and CANNOT be authoritative about its existence. Pruning it
    ///    would delete a freshly-uploaded file whenever the server snapshot lags
    ///    the upload by a tick. The re-keyed server row is `Local` and no longer
    ///    has an `operation_queue` entry (the queue row is keyed on the old client
    ///    UUID and removed by `process_due_operations`), so guards (2)/(3) miss
    ///    it — this freshness cutoff is what protects it.
    ///
    /// 5. **Rows in a folder that was put back here** while the account still has to restore it (0.9.5): the snapshot
    ///    leaves them out because the folder is in the Trash there. Once that restore is given up they go like any other,
    ///    and are returned as rows of the Trash (`was_trashing`), so their files stay on this PC.
    ///
    /// ## Empty-snapshot safety
    ///
    /// An EMPTY `seen` set against a NON-empty prunable own-tree is treated as a
    /// suspicious/degraded snapshot (server bug, degraded replica, a future
    /// paginated response with no `has_more` contract) and is REFUSED — we return
    /// `Ok(vec![])` without deleting anything. Refusing costs at worst a stale row
    /// for one tick; wrongly pruning on a spurious empty snapshot destroys the
    /// user's whole tree in one transaction. A genuinely-emptied vault converges
    /// the moment the next non-empty snapshot (or the per-row trash/delete ops)
    /// arrives, so this fail-closed choice loses no correctness, only immediacy.
    ///
    /// Done in ONE transaction so a concurrent reader never sees a half-pruned
    /// tree.
    pub fn prune_absent(&self, seen_file_ids: &HashSet<String>, snapshot_fetched_at: i64) -> Result<Vec<PrunedRow>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Candidate set: own-tree rows that are NOT pending an upload/op, not
        // mid-upload, and NOT stamped at/after the snapshot fetch time (a row a
        // recent local completion just touched can't be contradicted by an older
        // snapshot). Everything else is off-limits per the doc above. We now also
        // pull `path` + `item_kind` so the caller can locate the on-disk
        // placeholder and (for a folder) we can prune its orphaned descendants.
        //
        // Task 1698 (trash ruling): `Trashing` rows are the macOS Trash view
        // and the snapshot NEVER lists trashed files — absence is now their
        // steady state, not a convergence signal. Rows whose PARENT row is
        // `Trashing` are that trash view's folder content (same server trash)
        // and are equally protected. Removal converges through the server's
        // `file_delete` (permanent) / `file_restore` ops instead.
        let to_restore = put_back_conn(&tx, true)?;
        let put_back = put_back_conn(&tx, false)?;
        // Counted, and only what the list does not name is held: that is nearly nothing of an account's hundreds of
        // thousands of rows.
        let mut local_prunable = 0usize;
        let mut absent: Vec<PrunedRow> = Vec::new();
        {
            let mut stmt = tx.prepare(&format!(
                "SELECT {PRUNED_ROW_COLUMNS} FROM files
                 WHERE namespace = 'my_files'
                   AND status != 'uploading'
                   AND status != 'trashing'
                   AND remote_updated_at < ?1
                   AND (parent_id IS NULL OR parent_id NOT IN
                        (SELECT file_id FROM files WHERE status = 'trashing'))
                   AND file_id NOT IN (
                       SELECT file_id FROM operation_queue WHERE file_id IS NOT NULL
                   )"
            ))?;
            let mut rows = stmt.query(params![snapshot_fetched_at])?;
            while let Some(row) = rows.next()? {
                local_prunable += 1;
                let file_id = row.get_ref(0)?.as_str()?;
                if !seen_file_ids.contains(file_id) && !to_restore.contains(file_id) {
                    absent.push(pruned_row(row)?);
                }
            }
        }

        // Empty-snapshot guard: if the snapshot says "nothing exists" but we DO
        // have prunable own-tree rows, the snapshot is almost certainly degraded
        // (empty 200, replica lag, or an unannounced pagination cut). Fail closed
        // — refuse to prune the entire tree on a single suspicious empty list.
        if seen_file_ids.is_empty() && local_prunable > 0 {
            tx.rollback()?;
            tracing::warn!(
                local_prunable,
                "prune_absent: refusing to prune — empty snapshot against a non-empty own-tree (suspected degraded snapshot)"
            );
            return Ok(Vec::new());
        }

        // Track everything removed (directly absent + orphaned descendants) so we
        // never delete or return a row twice (a pruned folder and an
        // independently-absent child both reaching the descendant sweep).
        let mut removed_ids: HashSet<String> = HashSet::new();
        let mut pruned: Vec<PrunedRow> = Vec::new();

        for mut row in with_places_conn(&tx, absent)? {
            if !removed_ids.insert(row.file_id.clone()) {
                continue; // already removed as a descendant of an earlier folder
            }

            // ORPHAN SUBTREE (task 0806/0807): a trashed FOLDER leaves its children
            // in the snapshot (no recursive server trash), so they won't be caught
            // by the absence test. Remove the folder's descendants by PATH-PREFIX
            // FIRST (children-before-parent) and emit them ahead of the folder so
            // the Windows caller removes leaf placeholders before the directory.
            if row.is_dir {
                moves_into_deleted_go_back_conn(&tx, &row.file_id)?;
                // Descendants with a pending op / mid-upload are NOT excluded here: their
                // parent is gone server-side, so the orphan must go too — any stale
                // queued op against it is moot. Spec §7.2 (final review): except a queued
                // or parked Finder write, whose bytes are the person's: its row is kept,
                // and re-homed at the top level after the deletes when its own folder is
                // gone. Task 1698: `Trashing` descendants are excluded by STATUS — they are
                // the server trash's content (recoverable), not dead rows; deleting them
                // would erase the trash view's folder contents. 0.9.3: found by their parent
                // (`subtree_conn`), so another folder at the same path keeps what is in it.
                for mut d in subtree_conn(&tx, &row, Inside::OfItsKind)? {
                    if d.was_trashing {
                        continue;
                    }
                    // Spec §7.2 (final review): kept; re-homed below only if its own
                    // folder is gone.
                    if has_finder_write_conn(&tx, &d.file_id)? {
                        continue;
                    }
                    if removed_ids.insert(d.file_id.clone()) {
                        let old_parent = old_parent_of(&tx, &d.file_id);
                        delete_row_conn(&tx, &d.file_id)?;
                        record_file_change_conn(&tx, &d.file_id, FpChangeKind::Deleted, old_parent)?;
                        d.was_trashing = put_back.contains(&d.file_id);
                        pruned.push(d);
                    }
                }
            }

            let old_parent = old_parent_of(&tx, &row.file_id);
            delete_row_conn(&tx, &row.file_id)?;
            record_file_change_conn(&tx, &row.file_id, FpChangeKind::Deleted, old_parent)?;
            row.was_trashing = put_back.contains(&row.file_id);
            pruned.push(row);
        }
        rehome_orphaned_writes_conn(&tx)?;
        tx.commit()?;
        Ok(pruned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(db: &StateDb, file_id: &str, path: &str, parent: Option<&str>, is_dir: bool) {
        db.upsert_file(&FileEntry {
            file_id: file_id.into(),
            path: path.into(),
            status: FileStatus::CloudOnly,
            size_bytes: 1,
            modified_at: 0,
            content_hash: None,
            remote_updated_at: 0,
            parent_id: parent.map(str::to_string),
            item_kind: if is_dir { ItemKind::Folder } else { ItemKind::File },
        })
        .unwrap();
        db.set_file_contract_state(&FileContractState {
            file_id: file_id.into(),
            namespace: Namespace::MyFiles,
            parent_id: parent.map(str::to_string),
            shared_root_id: None,
            share_id: None,
            owner_email: None,
            permission_bits: 0,
            item_kind: if is_dir { ItemKind::Folder } else { ItemKind::File },
            content_type: None,
            current_version: 0,
            current_object_version_id: None,
            local_base_version: 0,
            local_hash: None,
            cache_path: None,
            cache_bytes: 0,
            pin_state: PinState::Inherit,
            inherited_pin_state: PinState::Inherit,
            last_sync_at: 0,
        })
        .unwrap();
    }

    fn ids(rows: &[PrunedRow]) -> HashSet<String> {
        rows.iter().map(|r| r.file_id.clone()).collect()
    }

    /// Backlog 1898: purging a stale "Work" leaves a live "Work" (same path, other id) whole.
    #[test]
    fn removals_folder_purge_keeps_a_same_name_live_folders_files() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        seed(&db, "old-work", "Work", None, true);
        seed(&db, "old-a", "Work/a.txt", Some("old-work"), false);
        seed(&db, "old-sub", "Work/sub", Some("old-work"), true);
        seed(&db, "old-b", "Work/sub/b.txt", Some("old-sub"), false);
        seed(&db, "live-work", "Work", None, true);
        seed(&db, "live-c", "Work/c.txt", Some("live-work"), false);
        seed(&db, "live-d", "Work/sub/d.txt", Some("live-work"), false);
        // A parentless row cannot be placed while two folders hold "Work": it stays.
        seed(&db, "orphan", "Work/e.txt", None, false);

        let removed = db.delete_file_subtree("old-work").unwrap();
        assert_eq!(
            ids(&removed),
            ["old-work", "old-a", "old-sub", "old-b"].iter().map(|s| s.to_string()).collect()
        );
        let pos = |id: &str| removed.iter().position(|r| r.file_id == id).unwrap();
        assert!(pos("old-b") < pos("old-sub") && pos("old-sub") < pos("old-work"));
        for live in ["live-work", "live-c", "live-d", "orphan"] {
            assert!(db.get_file(live).unwrap().is_some(), "{live} must stay");
        }
    }

    /// Backlog 1898: "Work 2" (and "Work 2/…") is a sibling, not a child of "Work".
    #[test]
    fn removals_folder_purge_keeps_a_prefix_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        seed(&db, "work", "Work", None, true);
        seed(&db, "a", "Work/a.txt", Some("work"), false);
        seed(&db, "work2", "Work 2", None, true);
        seed(&db, "b", "Work 2/b.txt", Some("work2"), false);
        seed(&db, "work2-legacy", "Work 2/c.txt", None, false);
        seed(&db, "workfile", "Workbook.xlsx", None, false);

        let removed = db.delete_file_subtree("work").unwrap();
        assert_eq!(ids(&removed), ["work", "a"].iter().map(|s| s.to_string()).collect());
        for kept in ["work2", "b", "work2-legacy", "workfile"] {
            assert!(db.get_file(kept).unwrap().is_some(), "{kept} must stay");
        }
    }

    /// A child moved out of the folder (new parent, path not yet updated) is not purged with it.
    #[test]
    fn removals_folder_purge_follows_parent_not_stale_path() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        seed(&db, "work", "Work", None, true);
        seed(&db, "other", "Other", None, true);
        seed(&db, "moved", "Work/moved.txt", Some("other"), false);
        seed(&db, "inside", "Elsewhere/x.txt", Some("work"), false);

        let removed = db.delete_file_subtree("work").unwrap();
        assert_eq!(ids(&removed), ["work", "inside"].iter().map(|s| s.to_string()).collect());
        assert!(db.get_file("moved").unwrap().is_some());
    }
}
