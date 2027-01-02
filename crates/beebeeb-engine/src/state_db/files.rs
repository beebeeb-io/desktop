//! File rows: upsert, lookup, status, content versions and contract state (split out of `state_db.rs`).

use super::*;

/// 0.9.4: a rename that waits holds the item's name against the server's rows and no folder, so a move made elsewhere
/// is followed under the held name. Not on macOS, where a rename or move of the window holds both until it is gone.
pub(crate) const RENAME_HOLDS_THE_NAME_ONLY: bool = cfg!(any(
    target_os = "windows",
    all(not(target_os = "macos"), any(test, feature = "test-support"))
));

/// Whether the queued `local_rename` ops of an item hold its folder too: one of them is a move, or the server puts it in
/// a folder this device does not know (never read as the top level).
fn rename_holds_folder_conn(conn: &Connection, file_id: &str, server_parent: Option<&str>) -> Result<bool> {
    if !RENAME_HOLDS_THE_NAME_ONLY {
        return Ok(true);
    }
    let moved: bool = conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM operation_queue WHERE file_id = ?1 AND kind = 'move_file'
               AND CASE WHEN json_valid(metadata_json) THEN json_extract(metadata_json, '$.local_rename') END = 1)",
        )?
        .query_row(params![file_id], |r| r.get(0))?;
    Ok(match server_parent.filter(|parent| !parent.is_empty()) {
        Some(parent) => moved || get_file_conn(&conn, parent)?.is_none(),
        None => moved,
    })
}

/// The rows at one place, as [`StateDb::file_row_seen_by_path`] read them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowSeen {
    /// Another one after any write to any of them. Valid within this process only.
    pub stamp: u64,
    /// The size, when the one row here is a live, online-only file that no fetch wrote into.
    pub online_only: Option<i64>,
}

/// [`StateDb::shared_item_waits`] of the item `?1`.
const SHARED_ITEM_WAITS_SQL: &str = "(EXISTS (SELECT 1 FROM operation_queue WHERE file_id = ?1)
    OR EXISTS (
        WITH RECURSIVE above(id) AS (
            SELECT parent_id FROM files WHERE file_id = ?1
            UNION
            SELECT folder.parent_id FROM above CROSS JOIN files AS folder ON folder.file_id = above.id)
        SELECT 1 FROM above CROSS JOIN operation_queue AS trash ON trash.file_id = above.id
         WHERE trash.kind = 'trash_file'))";

/// The statuses of a shared file with nothing of the person's own in it. On a Mac also one that did not open: no bytes of
/// it are at a place of ours.
const SHARED_FILE_SETTLED: &str =
    if cfg!(target_os = "macos") { "'cloud_only', 'local', 'error'" } else { "'cloud_only', 'local'" };

/// Whether something of the shared item `?1` is open besides [`SHARED_ITEM_WAITS_SQL`]: something on its way into it, a
/// held edit, an unsettled landing or save, a placeholder set aside.
const SHARED_ITEM_OPEN_SQL: &str = "(EXISTS (SELECT 1 FROM operation_queue WHERE parent_id = ?1)
    OR EXISTS (SELECT 1 FROM held_edits WHERE file_id = ?1)
    OR EXISTS (SELECT 1 FROM upload_finalizations WHERE local_file_id = ?1 OR server_file_id = ?1)
    OR EXISTS (SELECT 1 FROM place_writes WHERE file_id = ?1)
    OR EXISTS (SELECT 1 FROM cf_poison WHERE file_id = ?1))";

/// What is in `folder`, of the shared folder `root`, what is in a folder before that folder. `None`: not all of it is in
/// `deleted`, still deleted here and with nothing open.
fn only_deleted_in_conn(
    conn: &Connection,
    root: &str,
    folder: &str,
    deleted: &HashSet<String>,
) -> Result<Option<Vec<PrunedRow>>> {
    let (mut rows, mut folders) = (Vec::new(), vec![folder.to_string()]);
    while let Some(id) = folders.pop() {
        let inside: Vec<String> = conn
            .prepare_cached("SELECT file_id FROM files WHERE parent_id = ?1")?
            .query_map(params![id], |row| row.get(0))?
            .collect::<Result<_>>()?;
        for item in inside {
            let goes = deleted.contains(&item)
                && conn
                    .prepare_cached(&format!(
                        "SELECT EXISTS (SELECT 1 FROM files WHERE file_id = ?1 AND shared_root_id = ?2
                                          AND namespace = 'shared_with_me' AND status = 'trashing')
                            AND NOT {SHARED_ITEM_WAITS_SQL} AND NOT {SHARED_ITEM_OPEN_SQL}"
                    ))?
                    .query_row(params![item, root], |row| row.get(0))?;
            if !goes {
                return Ok(None);
            }
            rows.extend(super::removals::pruned_row_conn(conn, &item)?);
            folders.push(item);
        }
    }
    rows.reverse();
    Ok(Some(rows))
}

/// The held name of `held` (a row's path) in `folder`; `held` as it is stored while that is its folder already.
pub(crate) fn held_name_in(held: &str, folder: &str) -> String {
    let own = held.trim_matches('/');
    let folder = folder.trim_matches('/');
    let (own_folder, leaf) = own.rsplit_once('/').unwrap_or(("", own));
    match folder {
        _ if own_folder == folder || leaf.is_empty() => held.to_string(),
        "" => leaf.to_string(),
        folder => format!("{folder}/{leaf}"),
    }
}

/// The pull took `file_id` from the folder `was_in` to `now_in`, whose path is `folder`, while renames made here wait.
/// They say where the item goes back to when one is folded or refused: its old name in the new folder. Its entry is still
/// in the old one on disk, which the op keeps as `vacated_line` (a folder id and a name, as a line of `moved_places`).
fn waiting_renames_follow_conn(
    conn: &Connection,
    file_id: &str,
    was_in: Option<&str>,
    now_in: Option<&str>,
    folder: &str,
) -> Result<()> {
    let ops: Vec<(String, String)> = conn
        .prepare_cached(
            "SELECT op_id, metadata_json FROM operation_queue WHERE file_id = ?1 AND kind = 'rename_file'
               AND CASE WHEN json_valid(metadata_json) THEN json_extract(metadata_json, '$.local_rename') END = 1",
        )?
        .query_map(params![file_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_>>()?;
    for (op_id, metadata) in ops {
        let Ok(mut metadata) = serde_json::from_str::<serde_json::Value>(&metadata) else {
            continue;
        };
        let Some(vacated) = metadata["vacated_path"].as_str().map(|path| path.trim_matches('/').to_string()) else {
            continue;
        };
        let back = held_name_in(&vacated, folder);
        // Another id for the folder the path names already is no move.
        if was_in != now_in && back != vacated {
            let leaf = path_leaf(&vacated);
            if !metadata["vacated_line"].is_object() {
                let name = if was_in.is_some() { leaf } else { vacated.as_str() };
                metadata["vacated_line"] = serde_json::json!({ "parent_id": was_in, "name": name });
            }
            // Back in the folder its entry is in: that is the row's place, which has no line.
            let line = &metadata["vacated_line"];
            if line["parent_id"].as_str() == now_in && line["name"].as_str() == Some(leaf) {
                metadata["vacated_line"] = serde_json::Value::Null;
            }
        }
        metadata["vacated_path"] = back.into();
        metadata["vacated_parent_id"] = now_in.into();
        conn.execute(
            "UPDATE operation_queue SET parent_id = ?2, metadata_json = ?3 WHERE op_id = ?1",
            params![op_id, now_in, metadata.to_string()],
        )?;
    }
    Ok(())
}

/// The row `file_id` was just made live again: its change says it left the Trash (the system's Trash container is the
/// folder it was shown in), so Finder takes it out of there whatever folder it goes to. Not for what is in a folder that is
/// in the Trash itself (a folder's rows leave after what is in it): that is shown in its folder all along.
pub(super) fn record_out_of_trash_conn(conn: &Connection, file_id: &str) -> Result<()> {
    let in_a_trashed_folder: bool = conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM files f JOIN files p ON p.file_id = f.parent_id
                            WHERE f.file_id = ?1 AND p.status = 'trashing')",
        )?
        .query_row(params![file_id], |row| row.get(0))?;
    if in_a_trashed_folder {
        record_file_change_conn(&conn, file_id, FpChangeKind::Modified, None)
    } else {
        record_file_change_conn(&conn, file_id, FpChangeKind::Reparented, Some(FP_LOG_TRASH.to_string()))
    }
}

impl StateDb {
    /// dc-163: open a write batch on this thread: the rows written on it commit together, every
    /// `every` rows (see [`super::WriteBatch`]). Other threads wait while a batch is open, so keep
    /// the work between two commits free of anything that waits on another thread.
    pub fn write_batch(&self, every: usize) -> Result<super::WriteBatch<'_>> {
        super::WriteBatch::open(&self.0, every)
    }
    /// dc-163: [`Self::put_owned_key_record_at_revision`] for many rows in ONE transaction: all of
    /// them, or (the account changed, or a write failed) none.
    pub fn put_owned_key_records_at_revision(
        &self,
        rows: &[crate::owner_keys::OwnedKeyRecord],
        revision: u64,
    ) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        if self.1.load(std::sync::atomic::Ordering::Acquire) != revision {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO owned_key_records (file_id, record) VALUES (?1, ?2)
                 ON CONFLICT(file_id) DO UPDATE SET record = excluded.record WHERE record IS NOT excluded.record",
            )?;
            for row in rows {
                let record =
                    serde_json::to_string(row).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
                stmt.execute(params![row.file_id, record])?;
            }
        }
        tx.commit()
    }
    /// dc-163 test hook: stop SQLite's automatic checkpoints, so every commit stays in the WAL
    /// file and [`Self::wal_commits_for_test`] can count them.
    #[cfg(test)]
    pub(crate) fn keep_wal_for_test(&self) {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    }
    /// dc-163 test hook: the commits in the WAL file (its frames that end a transaction, of the
    /// WAL's current generation), so a test counts what the disk saw, autocommit writes included.
    #[cfg(test)]
    pub(crate) fn wal_commits_for_test(&self) -> usize {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let wal = std::fs::read(format!("{}-wal", conn.path().expect("a file database"))).unwrap_or_default();
        if wal.len() < 32 {
            return 0;
        }
        let be = |at: usize| u32::from_be_bytes(wal[at..at + 4].try_into().unwrap());
        let page = be(8) as usize;
        let salts = &wal[16..24];
        let mut commits = 0;
        let mut at = 32;
        while at + 24 + page <= wal.len() {
            if &wal[at + 8..at + 16] != salts {
                break;
            }
            if be(at + 4) != 0 {
                commits += 1;
            }
            at += 24 + page;
        }
        commits
    }
    /// Insert or update a row keyed by `file_id`. ON CONFLICT replaces
    /// the entire row except the primary key.
    ///
    /// The row and its line in the change log are one commit here, as in every writer below: one write to the disk in place
    /// of four, and a stop in between never leaves a change that Finder is not told of.
    pub fn upsert_file(&self, e: &FileEntry) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        upsert_file_conn(&tx, e)?;
        tx.commit()
    }
    /// Spec 2026-10-09 §7.2 (final review): insert or update a row and write its contract
    /// (parent, namespace, kind and the rest) in ONE transaction. Where a row is listed is
    /// decided by its parent alone, and a new row's columns default to no parent and the
    /// person's own namespace, so no reader may see a new row between the two writes. `update`
    /// gets the row's contract as it is after the upsert (a new row's: the column defaults);
    /// it runs under the database lock and must not call back into the database.
    pub fn upsert_file_with_contract(
        &self,
        entry: &FileEntry,
        update: impl FnOnce(&mut FileContractState),
    ) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        upsert_file_conn(&tx, entry)?;
        let mut contract =
            get_file_contract_state_conn(&tx, &entry.file_id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        update(&mut contract);
        set_file_contract_state_conn(&tx, &contract)?;
        tx.commit()
    }
    /// Task 2204 S0.3 (review-155): the pull's write of a server row, as
    /// [`Self::upsert_file_with_contract`], with the rename hold decided in the same
    /// transaction: while a `local_rename` op of the item (a file or a folder) is queued, the row keeps its current
    /// path and parent whatever `entry` and `update` say (fix-all 2, item 17: a folder too, as the Mac window's
    /// `enqueue_app_rename` and, from 0.9.4, a rename on Windows moves one). 0.9.4, not on macOS: a rename holds only the
    /// name; the row goes to the server's folder (`entry.parent_id`, the folder of `entry.path`) under it, and what the
    /// queued rename says about where it came from follows. Returns the path written.
    pub fn upsert_server_file_row(
        &self,
        entry: &FileEntry,
        update: impl FnOnce(&mut FileContractState),
    ) -> Result<String> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Only `handle_rename` (Windows) and the Mac window's own rename (`enqueue_app_rename`) queue these ops, so other builds skip the query.
        let held: Option<(String, Option<String>)> = if cfg!(any(target_os = "windows", target_os = "macos", test, feature = "test-support"))
        {
            tx.prepare_cached(
                "SELECT path, parent_id FROM files
                 WHERE file_id = ?1
                   AND EXISTS(SELECT 1 FROM operation_queue
                     WHERE file_id = ?1 AND kind IN ('rename_file', 'move_file')
                       AND CASE WHEN json_valid(metadata_json)
                           THEN json_extract(metadata_json, '$.local_rename') END = 1)",
            )?
            .query_row(params![entry.file_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
        } else {
            None
        };
        let mut entry = entry.clone();
        let mut holds_folder = false;
        if let Some((path, _)) = &held {
            holds_folder = rename_holds_folder_conn(&tx, &entry.file_id, entry.parent_id.as_deref())?;
            entry.path = if holds_folder {
                path.clone()
            } else {
                held_name_in(path, entry.path.trim_matches('/').rsplit_once('/').map_or("", |(folder, _)| folder))
            };
        }
        upsert_file_conn(&tx, &entry)?;
        let mut contract =
            get_file_contract_state_conn(&tx, &entry.file_id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        update(&mut contract);
        match held {
            Some((_, parent_id)) if holds_folder => contract.parent_id = parent_id,
            Some((path, parent_id)) if path != entry.path || parent_id != contract.parent_id => {
                let folder = entry.path.trim_matches('/').rsplit_once('/').map_or("", |(folder, _)| folder);
                waiting_renames_follow_conn(
                    &tx,
                    &entry.file_id,
                    parent_id.as_deref(),
                    contract.parent_id.as_deref(),
                    folder,
                )?;
            }
            _ => {}
        }
        set_file_contract_state_conn(&tx, &contract)?;
        tx.commit()?;
        Ok(entry.path)
    }
    /// The write of a row shared with this person. 0.9.4, not on macOS: a rename or move made here holds against what the
    /// owner's list still says, as [`Self::upsert_server_file_row`] does for an own row; before it was sent the entry on
    /// disk went back. Returns the path written.
    pub(crate) fn upsert_shared_file_row(
        &self,
        entry: &FileEntry,
        update: impl FnOnce(&mut FileContractState),
    ) -> Result<String> {
        if RENAME_HOLDS_THE_NAME_ONLY {
            return self.upsert_server_file_row(entry, update);
        }
        self.upsert_file_with_contract(entry, update)?;
        Ok(entry.path.clone())
    }
    /// Whether the create of `file_id` is still queued, as the kinds a sync folder queues it with.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(crate) fn has_unsent_create(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM operation_queue WHERE file_id = ?1
               AND (kind = 'create_folder' OR (kind IN ('upload_version', 'upload_file')
                    AND CASE WHEN json_valid(metadata_json)
                        THEN json_extract(metadata_json, '$.operation') END = 'create_file')))",
        )?
        .query_row(params![file_id], |r| r.get(0))
    }
    /// Whether a queued `local_rename` of `file_id` holds its folder against the server's (`server_parent`) as well as its
    /// name, as [`Self::upsert_server_file_row`] decides it.
    pub fn rename_holds_folder(&self, file_id: &str, server_parent: Option<&str>) -> Result<bool> {
        rename_holds_folder_conn(&self.0.lock().expect("state_db mutex poisoned"), file_id, server_parent)
    }
    /// Audit S12: the server's name (`leaf`; `None`: it could not be read) and folder (`parent_id`, at `parent_rel`) for
    /// a row whose content this device still has to send or settle (`Uploading`, `Error`, `Conflict`). Only its place
    /// changes: status, size, version, times and the agreed content stay. What this device itself still has to send of
    /// it, a rename or a move, keeps the row as it is until that is sent, each on its own ([`own_place_unsent_conn`]);
    /// so does a create that did not land. Decided in the write's transaction, as [`Self::upsert_server_file_row`]
    /// does. A folder this device does not know is never read as the top level: nothing is written.
    ///
    /// The queued edits name the new folder too: the server refuses an upload into one that went to the Trash.
    /// Returns the path written, `None` when nothing changed.
    pub fn follow_server_place(
        &self,
        file_id: &str,
        leaf: Option<&str>,
        parent_id: Option<&str>,
        parent_rel: &str,
    ) -> Result<Option<String>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some(row) = get_file_conn(&tx, file_id)? else {
            return Ok(None);
        };
        let own = row.path.trim_matches('/');
        if own.is_empty() || !matches!(row.status, FileStatus::Uploading | FileStatus::Error | FileStatus::Conflict) {
            return Ok(None);
        }
        let (own_name, own_folder) = own_place_unsent_conn(&tx, file_id)?;
        let leaf = leaf.map(|leaf| leaf.trim_matches('/')).filter(|leaf| !leaf.is_empty() && !own_name);
        let (parent_id, parent_rel) = if own_folder {
            (row.parent_id.as_deref(), own.rsplit_once('/').map_or("", |(folder, _)| folder))
        } else {
            (parent_id, parent_rel.trim_matches('/'))
        };
        if !own_folder
            && let Some(parent) = parent_id
            && get_file_conn(&tx, parent)?.is_none()
        {
            return Ok(None);
        }
        let leaf = leaf.unwrap_or_else(|| path_leaf(own));
        let path = match parent_rel {
            "" => leaf.to_string(),
            folder => format!("{folder}/{leaf}"),
        };
        let moved = row.parent_id.as_deref() != parent_id;
        if path == own && !moved {
            return Ok(None);
        }
        tx.execute(
            "UPDATE files SET path = ?2, parent_id = ?3 WHERE file_id = ?1",
            params![file_id, path, parent_id],
        )?;
        tx.execute(
            "UPDATE operation_queue SET target_path = ?2
             WHERE file_id = ?1 AND kind = 'hydrate_file' AND target_path IS NOT NULL",
            params![file_id, path],
        )?;
        if moved {
            tx.execute(
                "UPDATE operation_queue SET parent_id = ?2
                 WHERE file_id = ?1 AND kind IN ('upload_version', 'upload_file')",
                params![file_id, parent_id],
            )?;
        }
        waiting_renames_follow_conn(&tx, file_id, row.parent_id.as_deref(), parent_id, parent_rel)?;
        // The top level is named as the folder left, as `apply_save_name_and_parent_conn` does.
        let left = match row.parent_id {
            None if moved => Some(FP_LOG_TOP.to_string()),
            parent => parent,
        };
        record_file_change_conn(&tx, file_id, FpChangeKind::Reparented, left)?;
        tx.commit()?;
        Ok(Some(path))
    }
    /// Task 2191: `file_id` is a file of unknown content, whatever its status (the guarded set).
    pub fn is_unknown_content(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM files WHERE file_id = ?1 AND {GUARDED_SQL})"),
            params![file_id],
            |r| r.get(0),
        )
    }
    /// Win-20 (2191 S2, D7): the check found the bytes of a file of unknown content equal to version
    /// `version` (`> 0`), whose plaintext hashes to `hash`: that becomes its agreed content. Written
    /// only while the row is still unknown, in the population (`local`, `cloud_only`), at the `path`
    /// that was hashed, with no content write since `content_seq` was read before the hash.
    /// `Ok(true)`: recorded.
    pub fn record_checked_baseline(
        &self,
        file_id: &str,
        path: &str,
        content_seq: i64,
        version: i64,
        hash: &str,
    ) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn.execute(
            &format!(
                "UPDATE files SET local_base_version = ?4, local_hash = ?5, fetched_min_version = 0, fetched_hash = NULL
                 WHERE file_id = ?1 AND path = ?2 AND content_seq = ?3 AND ?4 > 0
                   AND status IN ('local', 'cloud_only') AND {GUARDED_SQL}"
            ),
            params![file_id, path, content_seq, version, hash],
        )? == 1)
    }
    /// Task 2191 (review-157 F7): `file_id` has agreed content recorded (`local_hash`).
    pub fn has_agreed_content(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM files WHERE file_id = ?1 AND local_hash IS NOT NULL)",
            params![file_id],
            |r| r.get(0),
        )
    }
    /// Task 2191: a file of unknown content that is `local` or `cloud_only` (the population the
    /// check resolves; a conflict or an error is the person's to resolve).
    pub fn is_unknown_population(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM files WHERE file_id = ?1 AND {GUARDED_SQL}
                   AND status IN ('local', 'cloud_only'))"
            ),
            params![file_id],
            |r| r.get(0),
        )
    }
    /// Task 2191: every file of unknown content (the start-up guard walks them all).
    pub fn list_guarded(&self) -> Result<Vec<GuardedRow>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&format!(
            "SELECT file_id, path, status, fetched_min_version FROM files WHERE {GUARDED_SQL} ORDER BY rowid"
        ))?;
        let rows = stmt.query_map([], guarded_row)?;
        rows.collect()
    }
    /// Task 2191: a "not in sync" mark of `file_id` is still to be made (`true`) or done.
    pub fn set_mark_pending(&self, file_id: &str, pending: impl Into<MarkPending>) -> Result<()> {
        let pending: MarkPending = pending.into();
        let conn = self.0.lock().expect("state_db mutex poisoned");
        if pending.as_bool() {
            conn.execute(
                "INSERT INTO unknown_checks(file_id, mark_pending, updated_at)
                 VALUES (?1, 1, CAST(strftime('%s', 'now') AS INTEGER))
                 ON CONFLICT(file_id) DO UPDATE SET mark_pending = 1, updated_at = excluded.updated_at",
                params![file_id],
            )?;
        } else {
            // A cleared flag writes only a row that has one (no row per guarded file, self-review).
            conn.execute(
                "UPDATE unknown_checks SET mark_pending = 0 WHERE file_id = ?1 AND mark_pending = 1",
                params![file_id],
            )?;
        }
        Ok(())
    }
    /// Desktop 0.8.15: the files whose "not in sync" mark is pending now. The start-up pass reads
    /// them once, so a row that needs nothing gets no write.
    pub fn mark_pending_ids(&self) -> Result<HashSet<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare("SELECT file_id FROM unknown_checks WHERE mark_pending = 1")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect()
    }
    /// A mark pending since `at` or earlier: not tried since (a try that fails renews `updated_at`).
    pub fn marks_wait_since(&self, at: i64) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM unknown_checks WHERE mark_pending = 1 AND updated_at <= ?1)",
            params![at],
            |r| r.get(0),
        )
    }
    /// Task 2191: [`Self::mark_no_fetched_content`] for many rows, in one transaction (the
    /// start-up guard's empty placeholders). Returns how many were marked.
    pub fn mark_no_fetched_content_many(&self, file_ids: &[String]) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;
        let mut marked = 0;
        for file_id in file_ids {
            marked += tx.execute(
                "UPDATE files SET fetched_min_version = 0, fetched_hash = NULL
                 WHERE file_id = ?1 AND fetched_min_version = -1 AND local_hash IS NULL",
                params![file_id],
            )?;
        }
        tx.commit()?;
        Ok(marked)
    }
    /// Task 2191: the guarded rows whose mark is still to be made, at most `limit`, oldest first.
    /// A flag left on a row that is no longer guarded is cleared here. `CROSS JOIN` keeps the pending marks as the outer
    /// loop: with `idx_files_unknown` SQLite would walk every file of unknown content on each tick instead.
    pub fn list_mark_pending(&self, limit: usize) -> Result<Vec<GuardedRow>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            &format!(
                "UPDATE unknown_checks SET mark_pending = 0
                 WHERE mark_pending = 1 AND NOT EXISTS (
                     SELECT 1 FROM files AS f WHERE f.file_id = unknown_checks.file_id AND {})",
                GUARDED_SQL
                    .replace("item_kind", "f.item_kind")
                    .replace("local_hash", "f.local_hash")
                    .replace("fetched_min_version", "f.fetched_min_version")
            ),
            [],
        )?;
        let mut stmt = conn.prepare(&format!(
            "SELECT f.file_id, f.path, f.status, f.fetched_min_version
             FROM unknown_checks AS u CROSS JOIN files AS f ON f.file_id = u.file_id
             WHERE u.mark_pending = 1 AND {}
             ORDER BY u.updated_at, u.file_id LIMIT ?1",
            GUARDED_SQL
                .replace("item_kind", "f.item_kind")
                .replace("local_hash", "f.local_hash")
                .replace("fetched_min_version", "f.fetched_min_version")
        ))?;
        let rows = stmt.query_map(params![limit as i64], guarded_row)?;
        rows.collect()
    }
    /// Task 2191 (D12): record a placeholder at `path` whose identity is `file_id`, a file of
    /// unknown content now at another path; `mark_pending` until its "not in sync" mark is made.
    pub fn put_unknown_orphan(&self, path: &str, file_id: &str, mark_pending: impl Into<MarkPending>) -> Result<()> {
        let mark_pending: MarkPending = mark_pending.into();
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO unknown_orphans(path, file_id, mark_pending, updated_at)
             VALUES (?1, ?2, ?3, CAST(strftime('%s', 'now') AS INTEGER))
             ON CONFLICT(path) DO UPDATE SET file_id = ?2, mark_pending = ?3, updated_at = excluded.updated_at",
            params![path, file_id, mark_pending.as_bool()],
        )?;
        Ok(())
    }
    /// R3: record an untracked placeholder at `path` once. A row already there (pending, or verified
    /// and `mark_pending = 0`) is left exactly as it is: the scan never puts a verified row back to pending.
    pub fn note_untracked_orphan(&self, path: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT OR IGNORE INTO unknown_orphans(path, file_id, mark_pending, updated_at)
             VALUES (?1, '', 1, CAST(strftime('%s', 'now') AS INTEGER))",
            params![path],
        )?;
        Ok(())
    }
    /// R3: the recorded orphans whose mark is still pending, oldest first, at most `limit`.
    pub fn list_pending_unknown_orphans(&self, limit: usize) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT path FROM unknown_orphans WHERE mark_pending = 1 ORDER BY updated_at, path LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| r.get(0))?;
        rows.collect()
    }
    /// R3: whether an orphan is recorded at `path`.
    pub fn has_unknown_orphan(&self, path: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn
            .prepare_cached("SELECT 1 FROM unknown_orphans WHERE path = ?1")?
            .query_row(params![path], |_| Ok(()))
            .optional()?
            .is_some())
    }
    /// Task 2191 (D12): every recorded orphan: (path, the identity's file id, mark still pending).
    pub fn list_unknown_orphans(&self) -> Result<Vec<(String, String, bool)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare("SELECT path, file_id, mark_pending FROM unknown_orphans ORDER BY path")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect()
    }
    /// Task 2191 (D12): forget the orphan at `path` (its placeholder is gone, or holds nothing).
    pub fn forget_unknown_orphan(&self, path: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute("DELETE FROM unknown_orphans WHERE path = ?1", params![path])?;
        Ok(())
    }
    /// Fetch a single row by `file_id`. `Ok(None)` if absent.
    pub fn get_file(&self, file_id: &str) -> Result<Option<FileEntry>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        get_file_conn(&conn, file_id)
    }
    /// Fetch a single row by its path inside the sync root. `Ok(None)`
    /// if absent. Used by OS virtual-filesystem layers that receive
    /// path/inode callbacks instead of server UUIDs.
    /// Look up a file row by its server-relative path.
    ///
    /// Stored `files.path` values come from `resolve_relative_path`, which can
    /// yield EITHER a leading-slash form (`/leaf`, e.g. when the row falls
    /// through to a server-provided plaintext `path` field) OR a bare relative
    /// form (`docs/a.txt`). The upload watcher (`watcher::relative_db_path`)
    /// always queries the bare form. An exact-only match would therefore MISS a
    /// row stored as `/leaf` when the watcher asks for `leaf`, causing the
    /// watcher to treat an already-tracked server file as brand-new and
    /// re-upload it. To stay robust to that shape mismatch we try the path as
    /// given first, then the leading-slash-toggled variant. This is a read-only
    /// defense-in-depth lookup — it never mutates state.
    ///
    /// 0.9.3: an item in the Trash keeps its row and its old path, so its row answers only when no other row holds
    /// the path in either slash shape: a caller that finds a `Trashing` row knows the name is free.
    pub fn get_file_by_path(&self, path: &str) -> Result<Option<FileEntry>> {
        // One lock and one prepared statement for both slash shapes; the path as given wins.
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(FILE_BY_PATH_SQL)?;
        let mut trashed = None;
        for candidate in [path.to_string(), toggled_slash(path)] {
            let mut rows = stmt.query(params![candidate])?;
            while let Some(row) = rows.next()? {
                let entry = file_entry_from_path_row(row)?;
                if entry.status != FileStatus::Trashing {
                    return Ok(Some(entry));
                }
                trashed.get_or_insert(entry);
            }
        }
        Ok(trashed)
    }
    /// The rows of `ids`, by id, in as few queries as the variable limit allows (rows that are not there are absent).
    pub fn get_files_by_ids(&self, ids: &[&str]) -> Result<std::collections::HashMap<String, FileEntry>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut out = std::collections::HashMap::with_capacity(ids.len());
        for chunk in ids.chunks(500) {
            let marks = vec!["?"; chunk.len()].join(",");
            let mut stmt = conn.prepare(&format!(
                "SELECT file_id, path, status, size_bytes, modified_at, content_hash, remote_updated_at,
                        parent_id, item_kind
                 FROM files WHERE file_id IN ({marks})"
            ))?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), file_entry_from_path_row)?;
            for row in rows {
                let entry = row?;
                out.insert(entry.file_id.clone(), entry);
            }
        }
        Ok(out)
    }
    /// Task 2229: a stamp of the rows [`Self::file_rows_at_path`] finds at `path`, over every column,
    /// so any write to any of them changes it; `None` without a row. Valid within this process only.
    /// Task 2271: every row, not only the first: when several share a path the scan may judge the
    /// bytes by another one.
    /// 0.9.3: of both slash shapes, as [`Self::file_rows_at_path`] reads them: a live row in one hides nothing in it, and
    /// with trashed rows only, every one counts.
    pub fn file_row_stamp_by_path(&self, path: &str) -> Result<Option<u64>> {
        Ok(self.file_row_seen_by_path(path)?.map(|seen| seen.stamp))
    }
    /// [`Self::file_row_stamp_by_path`], and from the same rows whether an online-only file alone is there ([`RowSeen`]).
    pub fn file_row_seen_by_path(&self, path: &str) -> Result<Option<RowSeen>> {
        use rusqlite::types::ValueRef;
        use std::hash::{Hash, Hasher};
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(FILE_ROW_BY_PATH_SQL)?;
        let status_at = stmt.column_index("status")?;
        let kind_at = stmt.column_index("item_kind")?;
        let fetched_at = stmt.column_index("fetched_min_version")?;
        let size_at = stmt.column_index("size_bytes")?;
        let mut trashed = std::collections::hash_map::DefaultHasher::new();
        let mut found_trashed = false;
        for candidate in [path.to_string(), toggled_slash(path)] {
            let mut rows = stmt.query(params![candidate])?;
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            let (mut found, mut live) = (false, false);
            let mut online_only = None;
            while let Some(row) = rows.next()? {
                let status = row.get_ref(status_at)?.as_str().ok();
                let alone = !found && !found_trashed;
                online_only = if alone
                    && status == Some(FileStatus::CloudOnly.as_str())
                    && row.get_ref(kind_at)?.as_str().ok() == Some(ItemKind::File.as_str())
                    && row.get_ref(fetched_at)?.as_i64().ok() == Some(0)
                {
                    row.get_ref(size_at)?.as_i64().ok()
                } else {
                    None
                };
                found = true;
                live |= status != Some(FileStatus::Trashing.as_str());
                for column in 0..row.as_ref().column_count() {
                    match row.get_ref(column)? {
                        ValueRef::Null => 0u8.hash(&mut hasher),
                        ValueRef::Integer(i) => (1u8, i).hash(&mut hasher),
                        ValueRef::Real(f) => (2u8, f.to_bits()).hash(&mut hasher),
                        ValueRef::Text(t) => (3u8, t).hash(&mut hasher),
                        ValueRef::Blob(b) => (4u8, b).hash(&mut hasher),
                    }
                }
            }
            if live {
                return Ok(Some(RowSeen {
                    stamp: hasher.finish(),
                    online_only,
                }));
            }
            if found {
                found_trashed = true;
                hasher.finish().hash(&mut trashed);
            }
        }
        Ok(found_trashed.then(|| RowSeen {
            stamp: trashed.finish(),
            online_only: None,
        }))
    }
    /// The places (path without its outer slashes, and whether it is a folder) that more than one live row holds, in one
    /// read: a row at any other place cannot share its exact path (`case_place::shares_its_exact_path`), so a listing
    /// asks the rows one by one only for these. "Live": not being trashed, and the server has the row.
    pub fn doubled_live_places(&self) -> Result<std::collections::HashSet<(String, bool)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(
            "SELECT TRIM(path, '/'), item_kind = 'folder' FROM files
              WHERE status != 'trashing' AND remote_updated_at > 0 AND TRIM(path, '/') != ''
              GROUP BY TRIM(path, '/'), item_kind = 'folder' HAVING COUNT(*) > 1",
        )?;
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))?
            .collect()
    }
    /// Task 2271: every row at `path`, in the order [`Self::get_file_by_path`] meets them (its first
    /// is that one), in the stored slash shape it finds; empty without a row. 0.9.3: the live rows come before the
    /// trashed ones, and a shape that holds trashed rows only hides no live row in the other.
    pub fn file_rows_at_path(&self, path: &str) -> Result<Vec<FileEntry>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(FILE_BY_PATH_SQL)?;
        let mut trashed = Vec::new();
        for candidate in [path.to_string(), toggled_slash(path)] {
            let mut entries = stmt
                .query_map(params![candidate], file_entry_from_path_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            // Stable: the order within each half is the table's.
            entries.sort_by_key(|entry| entry.status == FileStatus::Trashing);
            if entries.first().is_some_and(|first| first.status != FileStatus::Trashing) {
                return Ok(entries);
            }
            trashed.append(&mut entries);
        }
        Ok(trashed)
    }
    /// Update just the `status` column for a known file. No-op if
    /// `file_id` doesn't exist; callers should pair with `upsert_file`
    /// when they want create-or-update semantics.
    pub fn set_status(&self, file_id: &str, status: FileStatus) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Task 1697: a status flip changes the item's metadata (isUploaded
        // gating etc.) — record it so the replica's metadata version moves.
        // A no-op flip records nothing (compare first).
        let old_status: Option<String> = tx
            .prepare_cached("SELECT status FROM files WHERE file_id = ?1")?
            .query_row(params![file_id], |row| row.get(0))
            .optional()?;
        // Win-16: a row made online only has no bytes here, so its counted bytes go with it (the size-mismatch fix
        // and a streamed fetch that did not land whole flip rows back this way). Any other flip keeps them: an edit's
        // upload leaves the bytes on disk, and its landing puts the row back to `local` without counting them again.
        tx.prepare_cached(
            "UPDATE files SET status = ?1,
                 cache_path = CASE WHEN ?1 = 'cloud_only' THEN NULL ELSE cache_path END,
                 cache_bytes = CASE WHEN ?1 = 'cloud_only' THEN 0 ELSE cache_bytes END
             WHERE file_id = ?2",
        )?
        .execute(params![status.as_str(), file_id])?;
        if old_status.as_deref() != Some(status.as_str()) {
            record_file_change_conn(&tx, file_id, FpChangeKind::Modified, None)?;
        }
        tx.commit()
    }
    /// [`Self::set_status`], only while the row's status is `expected`: a writer that set the
    /// status itself (a hydrate's `Downloading`) never writes over a status another writer set
    /// meanwhile (spec §9.2). One statement. A flip is recorded for the system. Returns whether
    /// the row changed.
    pub fn set_status_if(&self, file_id: &str, expected: FileStatus, status: FileStatus) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Win-16: as [`Self::set_status`], a row made online only loses its counted bytes.
        let changed = tx
            .prepare_cached(
                "UPDATE files SET status = ?3,
                     cache_path = CASE WHEN ?3 = 'cloud_only' THEN NULL ELSE cache_path END,
                     cache_bytes = CASE WHEN ?3 = 'cloud_only' THEN 0 ELSE cache_bytes END
                 WHERE file_id = ?1 AND status = ?2",
            )?
            .execute(params![file_id, expected.as_str(), status.as_str()])?
            == 1;
        if changed && expected != status {
            record_file_change_conn(&tx, file_id, FpChangeKind::Modified, None)?;
        }
        tx.commit()?;
        Ok(changed)
    }
    /// Whether a change of the shared item `file_id` waits here, or a trash of a folder it is in: what is in a folder that
    /// goes to the Trash can be marked as deleted without an operation of its own.
    pub(crate) fn shared_item_waits(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(&format!("SELECT {SHARED_ITEM_WAITS_SQL}"))?
            .query_row(params![file_id], |row| row.get(0))
    }
    /// Every item at any depth in the folder `folder` by `parent_id`, not the folder itself, in the order of
    /// [`Self::list_files`]. Read through `idx_files_parent_id`: a small folder of a large account is a short read.
    pub(crate) fn rows_inside(&self, folder: &str) -> Result<Vec<FileEntry>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "WITH RECURSIVE inside(file_id) AS (
                 SELECT ?1
                 UNION
                 SELECT f.file_id FROM inside CROSS JOIN files f ON f.parent_id = inside.file_id
             )
             SELECT f.file_id, f.path, f.status, f.size_bytes, f.modified_at, f.content_hash, f.remote_updated_at,
                    f.parent_id, f.item_kind
             FROM inside CROSS JOIN files f ON f.file_id = inside.file_id
             WHERE f.file_id != ?1
             ORDER BY f.path ASC",
        )?
        .query_map(params![folder], file_entry_from_path_row)?
        .collect()
    }
    /// The items at any depth in the shared folder `folder` that are on this PC by their rows.
    pub(crate) fn shared_items_here_in(&self, folder: &str) -> Result<Vec<FileEntry>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "WITH RECURSIVE inside(file_id) AS (
                 SELECT ?1
                 UNION
                 SELECT f.file_id FROM inside CROSS JOIN files f ON f.parent_id = inside.file_id
             )
             SELECT f.file_id, f.path, f.status, f.size_bytes, f.modified_at, f.content_hash, f.remote_updated_at,
                    f.parent_id, f.item_kind
             FROM inside CROSS JOIN files f ON f.file_id = inside.file_id
             WHERE f.file_id != ?1 AND f.namespace = 'shared_with_me' AND f.status = 'local'",
        )?
        .query_map(params![folder], file_entry_from_path_row)?
        .collect()
    }
    /// A shared item whose entry is gone from this PC (`row`, as it was read) is online only again, so the placeholder
    /// pass makes the entry. Only while the row still says the same and nothing of the item is open: nothing that
    /// [`Self::shared_item_waits`] names, no held edit, unsettled landing or save, no placeholder set aside. Returns
    /// whether the row changed.
    pub(crate) fn shared_item_back_online(&self, row: &FileEntry) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Its entry is at another place than its row says: not gone.
        if super::missing_files::placed_elsewhere_conn(&tx, &row.file_id)? {
            return Ok(false);
        }
        // As `set_status`: a row made online only has no bytes here.
        let changed = tx.execute(
            &format!(
                "UPDATE files SET status = 'cloud_only', content_hash = NULL, cache_path = NULL, cache_bytes = 0
                 WHERE file_id = ?1 AND path = ?2 AND status = ?3 AND namespace = 'shared_with_me'
                   AND NOT {SHARED_ITEM_WAITS_SQL}
                   AND NOT EXISTS (SELECT 1 FROM held_edits WHERE file_id = ?1)
                   AND NOT EXISTS (SELECT 1 FROM upload_finalizations WHERE local_file_id = ?1 OR server_file_id = ?1)
                   AND NOT EXISTS (SELECT 1 FROM place_writes WHERE file_id = ?1)
                   AND NOT EXISTS (SELECT 1 FROM cf_poison WHERE file_id = ?1)"
            ),
            params![row.file_id, row.path, row.status.as_str()],
        )? == 1;
        if changed {
            record_file_change_conn(&tx, &row.file_id, FpChangeKind::Modified, None)?;
        }
        tx.commit()?;
        Ok(changed)
    }
    /// The files in the shared folder `root` that are online only or on this PC as they are online, as far as their rows
    /// say ([`SHARED_FILE_SETTLED`]), and the folders in it that are not in the Trash.
    pub(crate) fn shared_items_settled_in(&self, root: &str) -> Result<Vec<FileEntry>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(&format!(
            "SELECT file_id, path, status, size_bytes, modified_at, content_hash, remote_updated_at, parent_id, item_kind
             FROM files
             WHERE shared_root_id = ?1 AND file_id != ?1 AND +namespace = 'shared_with_me'
               AND (status IN ({SHARED_FILE_SETTLED})
                    OR (item_kind = 'folder' AND status NOT IN ('trashing', 'uploading')))"
        ))?
        .query_map(params![root], file_entry_from_path_row)?
        .collect()
    }
    /// The items in the shared folder `root` that were deleted here.
    pub(crate) fn shared_items_deleted_in(&self, root: &str) -> Result<Vec<FileEntry>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "SELECT file_id, path, status, size_bytes, modified_at, content_hash, remote_updated_at, parent_id, item_kind
             FROM files
             WHERE shared_root_id = ?1 AND file_id != ?1 AND +namespace = 'shared_with_me' AND status = 'trashing'",
        )?
        .query_map(params![root], file_entry_from_path_row)?
        .collect()
    }
    /// `items`, which the list of the shared folder `root` does not name any more, lose their rows. Each only while it is
    /// still one of [`Self::shared_items_settled_in`], nothing of it is open ([`Self::shared_item_back_online`]'s rule),
    /// and nothing is in it or on its way into it. One that is kept offline goes too. What is in `deleted` does not keep a
    /// folder: it was deleted here before, and goes with it. Returns the rows that went, what is in a folder before the
    /// folder.
    pub(crate) fn forget_left_out_shared_items(
        &self,
        root: &str,
        items: &[FileEntry],
        deleted: &HashSet<String>,
    ) -> Result<Vec<PrunedRow>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut rows = Vec::new();
        for item in items {
            rows.extend(super::removals::pruned_row_conn(&tx, &item.file_id)?);
        }
        rows.sort_by_key(|row| std::cmp::Reverse(row.path.trim_matches('/').split('/').count()));
        let mut gone = Vec::new();
        // Named as the folder they left, so that the log says they were somebody else's ([`Self::fp_was_shared`]).
        let left = || Some(super::fp_shared::FP_SHARED_WITH_ME.to_string());
        for row in rows {
            let Some(inside) = only_deleted_in_conn(&tx, root, &row.file_id, deleted)? else {
                continue;
            };
            let went = tx
                .prepare_cached(&format!(
                    "DELETE FROM files
                     WHERE file_id = ?1 AND shared_root_id = ?2 AND namespace = 'shared_with_me'
                       AND (status IN ({SHARED_FILE_SETTLED})
                            OR (item_kind = 'folder' AND status NOT IN ('trashing', 'uploading')))
                       AND NOT {SHARED_ITEM_WAITS_SQL} AND NOT {SHARED_ITEM_OPEN_SQL}"
                ))?
                .execute(params![row.file_id, root])?;
            if went == 1 {
                for item in inside {
                    tx.prepare_cached("DELETE FROM files WHERE file_id = ?1")?
                        .execute(params![item.file_id])?;
                    record_file_change_conn(&tx, &item.file_id, FpChangeKind::Deleted, left())?;
                    gone.push(item);
                }
                record_file_change_conn(&tx, &row.file_id, FpChangeKind::Deleted, left())?;
                gone.push(row);
            }
        }
        tx.commit()?;
        Ok(gone)
    }
    /// The version the service names for a file shared on its own: the list of shares names none. Only a newer version
    /// (or the missing id of the same one) is written, and only on a row with nothing on its way: a change that is
    /// still to be sent, or a delete, has its own way to the version it needs. Returns whether the row changed.
    pub(crate) fn shared_version_told(
        &self,
        file_id: &str,
        version: i64,
        object_version_id: Option<&str>,
        size: Option<i64>,
    ) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE files SET current_version = ?2, current_object_version_id = ?3,
                              size_bytes = COALESCE(?4, size_bytes)
             WHERE file_id = ?1 AND namespace = 'shared_with_me' AND item_kind = 'file'
               AND status IN ('local', 'cloud_only', 'downloading')
               AND (current_version < ?2
                    OR (current_version = ?2 AND current_object_version_id IS NULL AND ?3 IS NOT NULL))",
            params![file_id, version, object_version_id, size],
        )? == 1;
        if changed {
            record_file_change_conn(&tx, file_id, FpChangeKind::Modified, None)?;
        }
        tx.commit()?;
        Ok(changed)
    }
    /// §9.1 (m-8): a Finder write's attempt marks its row `Uploading`, except a `Trashing` row,
    /// which keeps its trash presentation. One statement, so a trash applied meanwhile is never
    /// overwritten. A flip is recorded for the system, as [`Self::set_status`] does.
    pub fn set_uploading_unless_trashing(&self, file_id: &str) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let flipped = tx
            .prepare_cached(
                "UPDATE files SET status = 'uploading' WHERE file_id = ?1 AND status NOT IN ('uploading', 'trashing')",
            )?
            .execute(params![file_id])?;
        if flipped == 1 {
            record_file_change_conn(&tx, file_id, FpChangeKind::Modified, None)?;
        }
        tx.commit()
    }
    /// Task 1640 (review F1): bytes of a version nobody can name are (or may be) on disk: a
    /// download that named no version. The file's content is not known: never agreed, never sent.
    pub fn mark_content_unknown(&self, file_id: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE files SET content_seq = content_seq + 1, local_hash = NULL, fetched_min_version = -2, fetched_hash = NULL
             WHERE file_id = ?1",
            params![file_id],
        )?;
        Ok(())
    }
    /// Task 1640 (review F1): the file's placeholder was just created where nothing was: no
    /// fetched bytes. Only a row whose content is not known and was never fetched into since
    /// (`-1`; a fetch makes it `-2` before it transfers) is marked, so a fetch on the new
    /// placeholder is never forgotten. `true`: marked.
    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    pub fn mark_no_fetched_content(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn.execute(
            "UPDATE files SET fetched_min_version = 0, fetched_hash = NULL
             WHERE file_id = ?1 AND fetched_min_version = -1 AND local_hash IS NULL",
            params![file_id],
        )? == 1)
    }
    /// Task 1640 (review N1): the file's candidate, `(version, hash)`; `hash` is `None` when
    /// mixed. `None`: no candidate.
    pub fn fetched_content(&self, file_id: &str) -> Result<Option<(i64, Option<String>)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn
            .query_row(
                "SELECT fetched_min_version, fetched_hash FROM files WHERE file_id = ?1",
                params![file_id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()?
            .filter(|(version, _)| *version > 0))
    }
    /// Task 2199 (dc-103b): the row's content sequence, read BEFORE a dehydrate whose candidate wipe
    /// ([`Self::wipe_fetched_content_if_unchanged`]) it guards. `None`: no such row.
    pub fn content_seq(&self, file_id: &str) -> Result<Option<i64>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn
            .query_row(
                "SELECT content_seq FROM files WHERE file_id = ?1",
                params![file_id],
                |row| row.get(0),
            )
            .optional()
    }
    /// Task 2199 (dc-103b; design 1640 "Not done" (a)): the file's placeholder was dehydrated whole, so nothing
    /// fetched is on disk: its agreed content and its fetch candidate are wiped to empty (`0`), so the next range
    /// fetch records a one-version candidate instead of mixing it with versions whose bytes are gone (a false
    /// park). Only while `content_seq` still reads `seq_before`, the value read before the dehydrate: a fetch
    /// recorded since (an opener after the oplock broke) moved it on, and its bytes may be landing, so nothing is
    /// wiped (I2). A row whose content is not known (`-1`, `-2`) is left as it is. `true`: wiped.
    pub fn wipe_fetched_content_if_unchanged(&self, file_id: &str, seq_before: i64) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn.execute(
            "UPDATE files SET local_hash = NULL, fetched_min_version = 0, fetched_hash = NULL
             WHERE file_id = ?1 AND content_seq = ?2 AND item_kind = 'file'
               AND (local_hash IS NOT NULL OR fetched_min_version > 0)",
            params![file_id, seq_before],
        )? == 1)
    }
    /// Task 1640 (review F1): the placeholder's bytes may have changed in part without a fetch (a
    /// resize, a download cut off by a stop): its agreed content joins the candidate, which is then
    /// mixed: never agreed, a change sent on its version. Its version is kept (never reset).
    #[cfg(any(target_os = "windows", target_os = "macos", test, feature = "test-support"))]
    pub fn poison_local_content(&self, file_id: &str) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;
        poison_local_content_conn(&tx, file_id)?;
        tx.commit()?;
        Ok(())
    }
    /// Task 1640 (review F1): the file moved on the server; its bytes did not. Its candidate is
    /// never promoted at the new place (it becomes mixed, its version kept); agreed content stays.
    pub fn poison_fetched_content(&self, file_id: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE files SET fetched_hash = NULL WHERE file_id = ?1",
            params![file_id],
        )?;
        Ok(())
    }
    /// Task 1640 (review N1, condition 2): make the candidate the agreed content, only while the
    /// row is still `Local` with no agreed content and the candidate is still exactly
    /// `(version, hash)`, all in one statement. `false`: something changed; nothing was written.
    pub fn promote_fetched_content(&self, file_id: &str, version: i64, hash: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn.execute(
            "UPDATE files SET local_base_version = ?2, local_hash = ?3, fetched_min_version = 0, fetched_hash = NULL
             WHERE file_id = ?1 AND status = 'local' AND local_hash IS NULL
               AND fetched_min_version = ?2 AND fetched_hash = ?3",
            params![file_id, version, hash],
        )? == 1)
    }
    /// Task 1640: the `Local` files the stamp pass may mark in sync: a recorded
    /// agreed content and no sync-folder upload queued. Everything else is never marked, so it is
    /// filtered here, before the pass's per-tick cap.
    #[cfg(windows)]
    pub fn list_stamp_candidates(&self) -> Result<Vec<(String, String)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT file_id, path FROM files
             WHERE status = 'local' AND item_kind = 'file' AND (local_hash IS NOT NULL OR fetched_hash IS NOT NULL)
               AND file_id NOT IN (SELECT file_id FROM operation_queue
                                   WHERE file_id IS NOT NULL AND write_id IS NULL
                                     AND kind IN ('upload_version', 'upload_file'))
             ORDER BY file_id",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect()
    }
    /// The full relative path of the item `name` under `parent_id` (spec §7.2; see
    /// `relative_path_under_conn`).
    pub fn relative_path_under(&self, parent_id: Option<&str>, name: &str) -> Result<String> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        relative_path_under_conn(&conn, parent_id, name)
    }
    /// Correct the logical plaintext `size_bytes` for a known file row.
    ///
    /// Used by the Windows Cloud Files hydration resolve-or-error path
    /// (task 0783): when a placeholder's recorded `size_bytes` (mirrored
    /// from the server) disagrees with the AES-256-GCM-authenticated
    /// decrypted plaintext length, the decrypted length is ground truth —
    /// so we rewrite the row to the true plaintext size. The next
    /// placeholder (re)creation then mints an aligned size and hydration
    /// succeeds. Returns the number of rows affected (0 if `file_id` is
    /// absent). A negative size is clamped to 0: a caller should never
    /// pass a negative length, but clamping keeps a pathological value
    /// from corrupting the column.
    #[cfg(any(target_os = "windows", target_os = "macos", test, feature = "test-support"))]
    pub fn set_size_bytes(&self, file_id: &str, size_bytes: i64) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE files SET size_bytes = ?1 WHERE file_id = ?2",
            params![size_bytes.max(0), file_id],
        )?;
        // Task 1697: a size change moves the metadata version — record it.
        if updated > 0 {
            record_file_change_conn(&tx, file_id, FpChangeKind::Modified, None)?;
        }
        tx.commit()?;
        Ok(updated)
    }
    /// How many rows (files and folders) have `status`, counted in `idx_status` alone (task 2243). The windows poll it
    /// every few seconds; loading the rows to count them read the whole set from disk each time.
    pub fn count_by_status(&self, status: FileStatus) -> Result<u32> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let count: i64 = conn
            .prepare_cached("SELECT COUNT(*) FROM files WHERE status = ?1")?
            .query_row(params![status.as_str()], |row| row.get(0))?;
        Ok(u32::try_from(count.max(0)).unwrap_or(u32::MAX))
    }
    /// Return every row whose `status` matches. Used by the conflict
    /// resolution UI (status = Conflict) and the daemon's
    /// "what still needs uploading?" sweep (status = Uploading).
    pub fn list_by_status(&self, status: FileStatus) -> Result<Vec<FileEntry>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT file_id, path, status, size_bytes, modified_at, content_hash, remote_updated_at,
                    parent_id, item_kind
             FROM files WHERE status = ?1",
        )?;
        let rows = stmt.query_map(params![status.as_str()], |row| {
            #[cfg(test)]
            note_file_rows_read(1);
            Ok(FileEntry {
                file_id: row.get(0)?,
                path: row.get(1)?,
                status: FileStatus::from_str(&row.get::<_, String>(2)?),
                size_bytes: row.get(3)?,
                modified_at: row.get(4)?,
                content_hash: row.get(5)?,
                remote_updated_at: row.get(6)?,
                parent_id: row.get(7)?,
                item_kind: ItemKind::from_str(&row.get::<_, String>(8)?),
            })
        })?;
        rows.collect()
    }
    /// Return every tracked file. Used by virtual filesystem directory
    /// enumeration to expose known cloud-only and local files.
    /// The database file this handle is on (empty for an in-memory one): which engine's queue an op id belongs to.
    pub(crate) fn file_key(&self) -> String {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.path().unwrap_or_default().to_string()
    }

    pub fn list_files(&self) -> Result<Vec<FileEntry>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT file_id, path, status, size_bytes, modified_at, content_hash, remote_updated_at,
                    parent_id, item_kind
             FROM files ORDER BY path ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            #[cfg(test)]
            note_file_rows_read(1);
            Ok(FileEntry {
                file_id: row.get(0)?,
                path: row.get(1)?,
                status: FileStatus::from_str(&row.get::<_, String>(2)?),
                size_bytes: row.get(3)?,
                modified_at: row.get(4)?,
                content_hash: row.get(5)?,
                remote_updated_at: row.get(6)?,
                parent_id: row.get(7)?,
                item_kind: ItemKind::from_str(&row.get::<_, String>(8)?),
            })
        })?;
        rows.collect()
    }
    /// Return every tracked file paired with its **effective-pinned** flag —
    /// the per-PC sync-state lens behind the in-app "Files" tab
    /// (`account_dto::compute_file_overview`).
    ///
    /// This exists alongside [`Self::list_files`] because `FileEntry` does not
    /// carry pin state: pinning lives on the `pin_state` / `inherited_pin_state`
    /// columns owned by [`FileContractState`]. Rather than widen `FileEntry`
    /// (and every caller of it), this method SELECTs those two extra columns and
    /// computes `pinned` with the SAME predicate as
    /// [`FileContractState::effective_pin_state`]: the row's own `pin_state` if
    /// it is set (`pinned` / `unpinned`), otherwise the `inherited_pin_state` —
    /// pinned only when that resolves to [`PinState::Pinned`].
    pub fn file_overview_rows(&self) -> Result<Vec<(FileEntry, bool)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&format!("SELECT {FILE_OVERVIEW_COLUMNS} FROM files ORDER BY path ASC"))?;
        let rows = stmt.query_map([], file_overview_row)?;
        rows.collect()
    }
    /// The newest `limit` files (folders left out), newest first and ties by path, in the row shape of
    /// [`StateDb::file_overview_rows`]: the tray's recent list (task 2243). `compute_file_overview` sorts by the same
    /// keys, so its newest `limit` files are among these. Read through `idx_files_modified_at`, not by loading every row.
    pub fn newest_file_rows(&self, limit: usize) -> Result<Vec<(FileEntry, bool)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(&newest_file_rows_sql())?;
        let rows = stmt.query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], file_overview_row)?;
        rows.collect()
    }
    /// Tests only (spec §7.2, final review): production writes a row's contract together with
    /// the row, through [`StateDb::upsert_file_with_contract`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_file_contract_state(&self, state: &FileContractState) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        set_file_contract_state_conn(&conn, state)
    }
    pub fn get_file_contract_state(&self, file_id: &str) -> Result<Option<FileContractState>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        get_file_contract_state_conn(&conn, file_id)
    }
    /// The predicate's inputs and the status override's, from one locked read
    /// (spec §5.3 "One read", §8.7 S1.9).
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub fn item_presentation(&self, file_id: &str) -> Result<Option<ItemPresentation>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;
        let Some(contract) = get_file_contract_state_conn(&tx, file_id)? else {
            return Ok(None);
        };
        let (held, _version_filled) = held_write_conn(&tx, file_id)?;
        let held_write_queued = match &held {
            Some(held) => tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM operation_queue WHERE write_id = ?1)",
                params![held.write_id],
                |row| row.get(0),
            )?,
            None => false,
        };
        let (unparked_finder_upload, parked_finder_upload): (bool, bool) = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_queue
                            WHERE file_id = ?1 AND write_id IS NOT NULL
                              AND kind IN ('upload_version', 'upload_file')
                              AND attempts < max_attempts),
                    EXISTS(SELECT 1 FROM operation_queue
                            WHERE file_id = ?1 AND write_id IS NOT NULL
                              AND kind IN ('upload_version', 'upload_file')
                              AND attempts >= max_attempts)",
            params![file_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let name_unreadable: bool = tx.query_row(
            "SELECT COALESCE(name_unreadable, 0) <> 0 FROM files WHERE file_id = ?1",
            params![file_id],
            |row| row.get(0),
        )?;
        tx.commit()?;
        Ok(Some(ItemPresentation {
            contract,
            held,
            held_write_queued,
            unparked_finder_upload,
            parked_finder_upload,
            name_unreadable,
            #[cfg(any(test, feature = "test-support"))]
            version_filled: _version_filled,
        }))
    }
    /// Task 2190 (plan §3.3, D4): the leaf names of the rows in `parent_id`'s folder (the root when
    /// `None`), lowercased: a Mac compares names case-insensitively. A create that has not landed
    /// has its row already (the accept inserts it), so it counts. 0.9.3: an item in the Trash keeps its row, and its
    /// name is free.
    pub fn child_names_lowercase(&self, parent_id: Option<&str>) -> Result<std::collections::HashSet<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare("SELECT path FROM files WHERE parent_id IS ?1 AND status != 'trashing'")?;
        let names = stmt
            .query_map(params![parent_id], |row| row.get::<_, String>(0))?
            .filter_map(|path| path.ok())
            .map(|path| path.rsplit('/').next().unwrap_or_default().to_lowercase())
            .collect();
        Ok(names)
    }
    // ── File Provider change log + sync anchor (task 1697) ────────────────────
    //
    // The replica's enumerator (`NSFileProviderReplicatedExtension`) needs a
    // daemon-side change cursor to answer `enumerateChanges(for:from:)` and
    // `currentSyncAnchor`. Every mutating row operation funnels through
    // `record_file_change`, which appends to `fp_changes` and advances the
    // persistent `fp_sync_anchor` cursor. Anchors are the change-log rowid:
    // strictly ascending, compact (decimal ASCII ≤ 500 bytes for any realistic
    // history), stable across a no-op poll, and durable across process death
    // (they live in state.db, next to the log they point into).
    /// Append one change to the log and advance the persistent anchor cursor.
    /// `old_parent_id` is only meaningful for [`FpChangeKind::Reparented`] (and
    /// informational elsewhere); the NEW parent is read from the current
    /// `files` row when it exists (for `Deleted` it was captured by the caller
    /// BEFORE `delete_file` — see `delete_file_for_fp`).
    #[cfg(any(target_os = "macos", test, feature = "test-support"))]
    pub fn record_file_change(&self, file_id: &str, kind: FpChangeKind, old_parent_id: Option<String>) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        record_file_change_conn(&conn, file_id, kind, old_parent_id)
    }
    /// Fix-all 2, item 12: `file_id`, held at the top level, was placed in a folder by the server (a move made on
    /// another device). Logged as a move out of the top ([`FP_LOG_TOP`]), because the change the write itself logs
    /// reads the same as a new row's and names no parent it left.
    pub(crate) fn record_move_from_the_top(&self, file_id: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        record_file_change_conn(&conn, file_id, FpChangeKind::Reparented, Some(FP_LOG_TOP.to_string()))
    }
    /// Number of live rows whose contract parent is `folder_id` (task 1697:
    /// the File Provider `childItemCount`). Counts every row regardless of
    /// status — a folder's cloud-only children still show in Finder.
    pub fn child_item_count(&self, folder_id: &str) -> Result<i64> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT COUNT(*) FROM files WHERE parent_id = ?1",
            params![folder_id],
            |row| row.get(0),
        )
    }
    /// Task 2445: the children of `parent_id` (or root when `None`), not trashing,
    /// as `(FileEntry, pinned)` pairs, using `idx_files_parent_id`. Replaces the
    /// `live_rows` full-table scan for `model::list`.
    pub fn children_of(&self, parent_id: Option<&str>) -> Result<Vec<(FileEntry, bool)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {FILE_OVERVIEW_COLUMNS} FROM files
             WHERE parent_id IS ?1 AND status != 'trashing'
             ORDER BY item_kind ASC, path ASC"
        ))?;
        let rows = stmt.query_map(params![parent_id], file_overview_row)?;
        rows.collect()
    }
    /// P2-5 (task 2445): a paged listing with contract joined in SQL. Returns
    /// `(entry, contract, child_count)` for the children of `parent_id`, with
    /// LIMIT/OFFSET paging, plus the total count. Child counts for folders are
    /// joined with a correlated subquery so no per-row query is needed.
    #[allow(clippy::type_complexity)] // the row triple is the return shape callers destructure
    pub fn children_paged(
        &self,
        parent_id: Option<&str>,
        offset: i64,
        limit: i64,
    ) -> Result<(Vec<(FileEntry, FileContractState, i64)>, i64)> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(
            "SELECT file_id, path, status, size_bytes, modified_at, content_hash, remote_updated_at,
                    parent_id, item_kind, pin_state, inherited_pin_state,
                    namespace, shared_root_id, share_id, permission_bits,
                    content_type, current_version, current_object_version_id,
                    local_base_version, local_hash, cache_path, cache_bytes,
                    last_sync_at, owner_email,
                    COALESCE(k.n, 0),
                    COUNT(*) OVER ()
             FROM files
             LEFT JOIN (
                 SELECT parent_id AS pid, COUNT(*) AS n FROM files
                 WHERE status != 'trashing'
                   AND parent_id IN (SELECT file_id FROM files WHERE parent_id IS ?1 AND item_kind = 'folder')
                 GROUP BY parent_id
             ) AS k ON k.pid = files.file_id
             WHERE files.parent_id IS ?1 AND files.status != 'trashing'
             ORDER BY files.item_kind ASC, files.path ASC
             LIMIT ?2 OFFSET ?3",
        )?;
        let mut window_total: Option<i64> = None;
        let rows = stmt.query_map(params![parent_id, limit, offset], |row| {
            let entry = FileEntry {
                file_id: row.get(0)?,
                path: row.get(1)?,
                status: FileStatus::from_str(&row.get::<_, String>(2)?),
                size_bytes: row.get(3)?,
                modified_at: row.get(4)?,
                content_hash: row.get(5)?,
                remote_updated_at: row.get(6)?,
                parent_id: row.get(7)?,
                item_kind: ItemKind::from_str(&row.get::<_, String>(8)?),
            };
            let pin_state = PinState::from_str(&row.get::<_, String>(9)?);
            let inherited_pin_state = PinState::from_str(&row.get::<_, String>(10)?);
            let contract = FileContractState {
                file_id: entry.file_id.clone(),
                namespace: Namespace::from_str(&row.get::<_, String>(11)?),
                parent_id: entry.parent_id.clone(),
                shared_root_id: row.get(12)?,
                share_id: row.get(13)?,
                owner_email: row.get(23)?,
                permission_bits: row.get(14)?,
                item_kind: entry.item_kind.clone(),
                content_type: row.get(15)?,
                current_version: row.get(16)?,
                current_object_version_id: row.get(17)?,
                local_base_version: row.get(18)?,
                local_hash: row.get(19)?,
                cache_path: row.get(20)?,
                cache_bytes: row.get(21)?,
                pin_state,
                inherited_pin_state,
                last_sync_at: row.get(22)?,
            };
            let child_count: i64 = row.get(24)?;
            let all: i64 = row.get(25)?;
            Ok((entry, contract, child_count, all))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (entry, contract, child_count, all) = row?;
            window_total = Some(all);
            out.push((entry, contract, child_count));
        }
        // A page past the end (or a zero limit) has no row to carry the total: count then.
        let total = match window_total {
            Some(total) => total,
            None => conn.query_row(
                "SELECT COUNT(*) FROM files WHERE parent_id IS ?1 AND status != 'trashing'",
                params![parent_id],
                |r| r.get(0),
            )?,
        };
        Ok((out, total))
    }
    pub fn list_contract_states_by_namespace(&self, namespace: Namespace) -> Result<Vec<FileContractState>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT file_id, namespace, parent_id, shared_root_id, share_id, permission_bits,
                    item_kind, content_type, current_version, current_object_version_id,
                    local_base_version, local_hash, cache_path, cache_bytes, pin_state,
                    inherited_pin_state, last_sync_at, owner_email
             FROM files WHERE namespace = ?1 ORDER BY path ASC",
        )?;
        let rows = stmt.query_map(params![namespace.as_str()], |row| {
            Ok(FileContractState {
                file_id: row.get(0)?,
                namespace: Namespace::from_str(&row.get::<_, String>(1)?),
                parent_id: row.get(2)?,
                shared_root_id: row.get(3)?,
                share_id: row.get(4)?,
                owner_email: row.get(17)?,
                permission_bits: row.get(5)?,
                item_kind: ItemKind::from_str(&row.get::<_, String>(6)?),
                content_type: row.get(7)?,
                current_version: row.get(8)?,
                current_object_version_id: row.get(9)?,
                local_base_version: row.get(10)?,
                local_hash: row.get(11)?,
                cache_path: row.get(12)?,
                cache_bytes: row.get(13)?,
                pin_state: PinState::from_str(&row.get::<_, String>(14)?),
                inherited_pin_state: PinState::from_str(&row.get::<_, String>(15)?),
                last_sync_at: row.get(16)?,
            })
        })?;
        rows.collect()
    }
    /// For tests: everything that is here of the shares that are not in `active_shared_root_ids` goes, the changes that were
    /// not sent too. The refresh calls `purge_ended_shares`, which keeps those.
    #[cfg(test)]
    pub fn purge_revoked_shared_content(&self, active_shared_root_ids: &[String]) -> Result<Vec<RevokedSharedCache>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let revoked = ended_shared_rows_conn(&tx, active_shared_root_ids)?;
        purge_shared_rows_conn(&tx, &revoked)?;
        tx.commit()?;
        Ok(revoked)
    }
    /// Every `files` row as [`TreeRow`], for the Selective sync tree (0.8.15). Changes nothing.
    pub fn list_tree_rows(&self) -> Result<Vec<TreeRow>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT file_id, path, status, size_bytes, parent_id, item_kind, current_version, remote_updated_at
             FROM files ORDER BY path ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(TreeRow {
                file_id: row.get(0)?,
                path: row.get(1)?,
                status: FileStatus::from_str(&row.get::<_, String>(2)?),
                size_bytes: row.get(3)?,
                parent_id: row.get(4)?,
                item_kind: ItemKind::from_str(&row.get::<_, String>(5)?),
                current_version: row.get(6)?,
                remote_updated_at: row.get(7)?,
            })
        })?;
        rows.collect()
    }
}

/// The rows of the shares that are not in `active_shared_root_ids`.
pub(super) fn ended_shared_rows_conn(
    conn: &Connection,
    active_shared_root_ids: &[String],
) -> Result<Vec<RevokedSharedCache>> {
    let active: HashSet<&str> = active_shared_root_ids.iter().map(String::as_str).collect();
    let mut stmt = conn.prepare(
        "SELECT file_id, shared_root_id, cache_path
         FROM files
         WHERE namespace = 'shared_with_me'",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    })?;
    let mut ended = Vec::new();
    for row in rows {
        let (file_id, shared_root_id, cache_path) = row?;
        if !active.contains(shared_root_id.as_deref().unwrap_or(file_id.as_str())) {
            ended.push(RevokedSharedCache { file_id, cache_path });
        }
    }
    // Nearly always no share ended. A folder can be shared on its own and lie in another shared folder: what is in it can
    // carry the other share's name until its own list comes, and is still shared.
    if !ended.is_empty() {
        let shared = items_in_conn(conn, &active)?;
        ended.retain(|row| !shared.contains(&row.file_id));
    }
    Ok(ended)
}

/// The rows in the folders `roots`, at any depth.
fn items_in_conn(conn: &Connection, roots: &HashSet<&str>) -> Result<HashSet<String>> {
    let mut inside_of = conn.prepare(
        "WITH RECURSIVE inside(id) AS (
             SELECT file_id FROM files WHERE parent_id = ?1
             UNION
             SELECT item.file_id FROM inside CROSS JOIN files AS item ON item.parent_id = inside.id)
         SELECT id FROM inside",
    )?;
    let mut inside = HashSet::new();
    for root in roots {
        for id in inside_of.query_map(params![root], |row| row.get::<_, String>(0))? {
            inside.insert(id?);
        }
    }
    Ok(inside)
}

/// `rows` ([`ended_shared_rows_conn`]) and their operations go, in the caller's transaction. The change log names the
/// folder "Shared with me" as the one each of them left: Finder has listed it before anything in it, so the line gets
/// through, and [`StateDb::fp_was_shared`] reads it.
pub(super) fn purge_shared_rows_conn(conn: &Connection, rows: &[RevokedSharedCache]) -> Result<()> {
    for RevokedSharedCache { file_id, .. } in rows {
        // The ops' staged copies are released in this transaction, so the next start's
        // release path unlinks them (spec §8.7 S6). Before, the op went and its plaintext
        // copy stayed until a sign-out. macOS only: elsewhere the copy can be all that is left of an edit.
        #[cfg(target_os = "macos")]
        conn.execute(
            "INSERT INTO staged_payloads(path, completed)
             SELECT payload_path, 1 FROM operation_queue WHERE file_id = ?1 AND payload_path IS NOT NULL
             ON CONFLICT(path) DO UPDATE SET completed = 1",
            params![file_id],
        )?;
        conn.prepare_cached("DELETE FROM operation_queue WHERE file_id = ?1")?
            .execute(params![file_id])?;
        let went = conn
            .prepare_cached("DELETE FROM files WHERE file_id = ?1")?
            .execute(params![file_id])?;
        if went == 1 {
            let left = Some(super::fp_shared::FP_SHARED_WITH_ME.to_string());
            record_file_change_conn(&conn, file_id, FpChangeKind::Deleted, left)?;
        }
    }
    drop_orphaned_upload_resumes(conn)?;
    Ok(())
}

/// [`StateDb::newest_file_rows`]. The plus keeps SQLite from `idx_files_totals`, which holds every file.
pub(super) fn newest_file_rows_sql() -> String {
    format!(
        "SELECT {FILE_OVERVIEW_COLUMNS} FROM files WHERE +item_kind != 'folder'
         ORDER BY modified_at DESC, path ASC LIMIT ?1"
    )
}

/// The sums of [`StateDb::file_totals_since`], per status.
/// TOTAL, not SUM: absurd sizes saturate at the integer's maximum instead of failing the query.
pub(super) const FILE_TOTALS_SQL: &str = "SELECT status, COUNT(*), CAST(TOTAL(MAX(size_bytes, 0)) AS INTEGER)
     FROM files WHERE item_kind <> 'folder' GROUP BY status";

impl super::StateDb {
    /// The heartbeat's numbers, folders left out: `[synced, total, in flight, bytes synced, bytes total]`, summed in
    /// SQL from `idx_files_totals` alone (no row leaves SQLite). `None`: nothing that moves them changed since the call
    /// that wrote `seen` (`files_mark.rs`).
    pub(crate) fn file_totals_since(&self, seen: &mut Option<i64>) -> super::Result<Option<[i64; 5]>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        // Inside an open write batch a rollback would take the number back: answer, but remember nothing.
        let mark = if conn.is_autocommit() {
            super::files_mark::read_conn(&conn)?
        } else {
            None
        };
        if mark.is_some() && mark == *seen {
            return Ok(None);
        }
        let [mut synced, mut total, mut in_flight, mut bytes_synced, mut bytes_total] = [0i64; 5];
        let mut stmt = conn.prepare_cached(FILE_TOTALS_SQL)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let status: String = row.get(0)?;
            let (count, bytes): (i64, i64) = (row.get(1)?, row.get(2)?);
            #[cfg(test)]
            note_file_rows_read(count as usize);
            total += count;
            bytes_total = bytes_total.saturating_add(bytes);
            match super::FileStatus::from_str(&status) {
                super::FileStatus::Local => {
                    synced += count;
                    bytes_synced = bytes_synced.saturating_add(bytes);
                }
                super::FileStatus::Downloading | super::FileStatus::Uploading => in_flight += count,
                _ => {}
            }
        }
        *seen = mark;
        Ok(Some([synced, total, in_flight, bytes_synced, bytes_total]))
    }
}

/// Test builds: how many file rows this thread's whole-table reads have covered (the heartbeat's guard).
#[cfg(test)]
pub(super) mod file_reads {
    std::thread_local!(static ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });

    pub(super) fn note(rows: usize) {
        ROWS.with(|n| n.set(n.get() + rows));
    }

    pub(super) fn get() -> usize {
        ROWS.with(std::cell::Cell::get)
    }
}
#[cfg(test)]
use file_reads::note as note_file_rows_read;

#[cfg(test)]
impl super::StateDb {
    pub(crate) fn file_rows_read_for_test() -> usize {
        file_reads::get()
    }
}

#[cfg(test)]
mod listing_tests {
    use super::super::*;

    fn row(id: &str, path: &str, parent: Option<&str>, kind: ItemKind) -> FileEntry {
        FileEntry {
            file_id: id.into(),
            path: path.into(),
            status: FileStatus::CloudOnly,
            size_bytes: 1,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: parent.map(Into::into),
            item_kind: kind,
        }
    }

    fn seeded(files: usize) -> (tempfile::TempDir, StateDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        let put = |id: &str, path: &str, parent: Option<&str>, kind: ItemKind| {
            let e = row(id, path, parent, kind.clone());
            let parent = parent.map(str::to_string);
            db.upsert_file_with_contract(&e, |c| {
                c.parent_id = parent;
                c.item_kind = kind;
            })
            .unwrap();
        };
        put("d", "d", None, ItemKind::Folder);
        put("d1", "d/sub", Some("d"), ItemKind::Folder);
        put("g1", "d/sub/x", Some("d1"), ItemKind::File);
        put("g2", "d/sub/y", Some("d1"), ItemKind::File);
        for i in 0..files {
            put(&format!("f{i:05}"), &format!("d/f{i:05}"), Some("d"), ItemKind::File);
        }
        (dir, db)
    }

    #[test]
    fn paged_listing_has_real_limit_total_and_child_counts() {
        let (_dir, db) = seeded(10);
        let (all, total) = db.children_paged(Some("d"), 0, i64::MAX).unwrap();
        assert_eq!((all.len(), total), (11, 11));
        let folder = all.iter().find(|r| r.0.file_id == "d1").unwrap();
        assert_eq!(folder.2, 2, "a folder's live children, joined in the one query");
        assert!(all.iter().filter(|r| r.0.file_id != "d1").all(|r| r.2 == 0));
        let (page, total) = db.children_paged(Some("d"), 3, 4).unwrap();
        assert_eq!((page.len(), total), (4, 11));
        let (none, total) = db.children_paged(Some("d"), 50, 4).unwrap();
        assert_eq!((none.len(), total), (0, 11), "past the end still reports the total");
    }

    #[test]
    fn path_lookup_prefers_the_given_shape_and_bulk_get_finds_rows() {
        let (_dir, db) = seeded(2);
        assert_eq!(db.get_file_by_path("/d/sub").unwrap().unwrap().file_id, "d1");
        assert_eq!(db.get_file_by_path("d/sub").unwrap().unwrap().file_id, "d1");
        assert!(db.get_file_by_path("nope").unwrap().is_none());
        let got = db.get_files_by_ids(&["d1", "g2", "missing"]).unwrap();
        assert_eq!(got.len(), 2);
    }

    #[test]
    fn five_thousand_rows_list_fast() {
        let (_dir, db) = seeded(5000);
        let t = std::time::Instant::now();
        let (rows, total) = db.children_paged(Some("d"), 0, i64::MAX).unwrap();
        assert_eq!((rows.len(), total), (5001, 5001));
        assert!(t.elapsed().as_millis() < 500, "listed in {:?}", t.elapsed());
    }
}
