//! Pinning, cache accounting, eviction and dehydration (split out of `state_db.rs`).

use super::*;

/// Win-16: a row the downloaded figure counts. The same rule as the lists Free up space and the limit pick from:
/// a file whose row says it is on this computer (`local`), with its bytes counted. A row that left `local` (made
/// online only, a fetch that did not land whole) is not counted, whatever `cache_bytes` it still holds.
const DOWNLOADED_FILE: &str = "cache_bytes > 0 AND cache_path IS NOT NULL AND status = 'local' AND item_kind = 'file'";

/// A row kept on this computer: its own pin, or the pin it inherits.
const PINNED_SQL: &str = "pin_state = 'pinned' OR (pin_state = 'inherit' AND inherited_pin_state = 'pinned')";

/// Every row without a pin of its own follows the folder it is in now, folder by folder down. A row whose folder has no
/// row stays as it is. One statement per level of folders. The kept rows are found by indexes of their own
/// (`kept_marks::create_table`), so each step reads what is kept and what is in a kept folder, never the whole account.
/// A share itself is in no folder of this account: it is kept only by its own mark.
fn settle_inherited_conn(conn: &Connection) -> Result<()> {
    let kept = format!(
        "UPDATE files SET inherited_pin_state = 'pinned'
         WHERE pin_state = 'inherit' AND inherited_pin_state != 'pinned'
           AND parent_id IN (SELECT file_id FROM files WHERE {PINNED_SQL})"
    );
    let not_kept = format!(
        "UPDATE files SET inherited_pin_state = 'unpinned'
         WHERE pin_state = 'inherit' AND inherited_pin_state = 'pinned'
           AND (EXISTS (SELECT 1 FROM files p WHERE p.file_id = files.parent_id AND NOT ({PINNED_SQL}))
                OR (parent_id IS NULL AND (instr(trim(path, '/'), '/') = 0 OR shared_root_id = file_id)))"
    );
    for step in [kept, not_kept] {
        while conn.execute(&step, [])? > 0 {}
    }
    Ok(())
}

/// One change row for each row whose keep is not what the log last said of it (`files.kept_told`; NULL: nothing yet, as of
/// a row that is not kept); their ids. Whoever changed the keep: a version before 0.9.4 writes only the pins.
fn log_kept_changes_conn<C: std::ops::Deref<Target = Connection>>(tx: &C) -> Result<Vec<String>> {
    // Kept, or said to be: only such a row can differ, and both are read by index.
    let untold = format!("({PINNED_SQL} OR kept_told = 1) AND ({PINNED_SQL}) IS NOT COALESCE(kept_told, 0)");
    let changed: Vec<String> = tx
        .prepare_cached(&format!("SELECT file_id FROM files WHERE {untold} ORDER BY file_id"))?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_>>()?;
    if changed.is_empty() {
        return Ok(changed);
    }
    for id in &changed {
        record_file_change_conn(tx, id, FpChangeKind::Kept, None)?;
    }
    tx.execute(&format!("UPDATE files SET kept_told = ({PINNED_SQL}) WHERE {untold}"), [])?;
    Ok(changed)
}

impl StateDb {
    /// Task 2240: sizes this connection's page cache to the DB ([`page_cache_limit_kib`]) and returns the limit in KiB.
    /// Only the Windows scan calls it, on the engine's long-lived connection, at the start of every pass (D1, D3): with
    /// SQLite's default 2,000 KiB, every pass re-read `files` and its path index from disk (~18.5 MB on a 43k-row
    /// vault). The cache is set only when the limit changed. UI commands open their own connections and keep the
    /// default (I2). A commit by another connection still empties this cache; the next pass reads cold once (I4).
    ///
    /// The engine's connection is shared by the sync tick, the transfers and the Cloud Files callbacks too, so the pages
    /// their queries read stay cached as well: this connection's cache can grow to the whole limit (the DB plus an
    /// eighth, at most 32 MiB) and stays there. That is the memory bound D2 accepts.
    pub fn fit_page_cache(&self) -> Result<i64> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let page_count: i64 = conn.query_row("PRAGMA page_count", [], |row| row.get(0))?;
        let page_size: i64 = conn.query_row("PRAGMA page_size", [], |row| row.get(0))?;
        let limit = page_cache_limit_kib(page_count.saturating_mul(page_size));
        let current: i64 = conn.query_row("PRAGMA cache_size", [], |row| row.get(0))?;
        if current != -limit {
            conn.execute_batch(&format!("PRAGMA cache_size = -{limit}"))?;
        }
        Ok(limit)
    }
    pub fn set_recursive_pin(&self, root_file_id: &str, pinned: impl Into<Pinned>, now: i64) -> Result<Vec<String>> {
        let pinned: Pinned = pinned.into();
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        // The subtree is identified by PATH PREFIX, not `parent_id`: live
        // `files` rows leave `parent_id` empty and encode the hierarchy only in
        // `path` (folder "R", child "R/leaf"). A `parent_id` walk would match
        // only the root and never reach descendants, so a folder pin would never
        // propagate. Look up the root's path R first; descendants are
        // `path = R` (the root itself) OR rows whose path starts with `R || '/'`.
        // The prefix test is the range from `R || '/'` up to `R || '0'` ('0' is
        // the character after '/'): metacharacter-safe (NOT `LIKE`, whose `%`/`_`
        // in R would misbehave), and read through the path index, so a pin reads
        // its own folder and not every row of the account. If the root id is
        // unknown, this is a no-op returning [].
        let root = tx
            .query_row(
                "SELECT path, namespace = 'shared_with_me' FROM files WHERE file_id = ?1",
                params![root_file_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
            )
            .optional()?;
        let Some((root_path, of_a_share)) = root else {
            tx.commit()?;
            return Ok(Vec::new());
        };
        // An own folder called "Shared with me" has the paths of what others share under it.
        let own = if of_a_share { "" } else { " AND namespace != 'shared_with_me'" };

        let ids = {
            let mut stmt = tx.prepare(&format!(
                "
                SELECT file_id FROM files
                WHERE path = ?1 OR (path >= ?1 || '/' AND path < ?1 || '0'{own})
                ORDER BY file_id ASC
                "
            ))?;
            let rows = stmt.query_map(params![root_path], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>>>()?
        };

        let state = if pinned.as_bool() {
            PinState::Pinned
        } else {
            PinState::Unpinned
        };
        let state_str = state.as_str();
        tx.execute(
            "UPDATE files
             SET pin_state = ?2, inherited_pin_state = ?2, last_sync_at = ?3
             WHERE file_id = ?1",
            params![root_file_id, state_str, now],
        )?;
        // Descendants (strict prefix `R || '/'`, excluding the root row itself)
        // get only `inherited_pin_state` — the root keeps its explicit
        // `pin_state` set above.
        tx.execute(
            &format!(
                "UPDATE files
                 SET inherited_pin_state = ?2, last_sync_at = ?3
                 WHERE path >= ?1 || '/' AND path < ?1 || '0'
                   AND file_id != ?4{own}"
            ),
            params![root_path, state_str, now, root_file_id],
        )?;
        // On a Mac Finder holds the copies, so it must hear of every item whose keep really changes.
        if crate::file_provider_port::local_copies_are_finders() {
            if pinned.as_bool() {
                // Everything in a kept folder is kept, also what was taken out of an earlier keep of it.
                tx.execute(
                    &format!(
                        "UPDATE files SET pin_state = 'inherit'
                         WHERE path >= ?1 || '/' AND path < ?1 || '0' AND file_id != ?2 AND pin_state = 'unpinned'{own}"
                    ),
                    params![root_path, root_file_id],
                )?;
            }
            settle_inherited_conn(&tx)?;
            log_kept_changes_conn(&tx)?;
        }
        tx.commit()?;
        Ok(ids)
    }

    /// A Mac's kept rows made whole: an item that came into a kept folder later (made here, moved in, or from another
    /// device) is kept with it, and one that left it is not. Each row whose keep is not what the log last said gets a
    /// change row in the same transaction, and their ids are the answer, for Finder to be told: also what an older version
    /// switched on or off while it ran. The marks an account switch saved for this account are set again first
    /// (`kept_marks`).
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-support")), allow(dead_code))]
    pub(crate) fn settle_inherited_pins(&self) -> Result<Vec<String>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        kept_marks::put_back_conn(&tx)?;
        // Nothing is kept and nothing was said to be: one read, and no more.
        let work: bool = tx
            .prepare_cached(&format!(
                "SELECT EXISTS(SELECT 1 FROM files WHERE {PINNED_SQL} OR kept_told = 1)"
            ))?
            .query_row([], |row| row.get(0))?;
        if !work {
            tx.commit()?;
            return Ok(Vec::new());
        }
        settle_inherited_conn(&tx)?;
        let changed = log_kept_changes_conn(&tx)?;
        tx.commit()?;
        Ok(changed)
    }
    /// All cloud-only FILE rows in the subtree rooted at `root_file_id`,
    /// INCLUDING the root itself when the root is a cloud-only file.
    ///
    /// Used by the Windows proactive-hydrate-on-pin path
    /// ([`crate::engine_bridge::EngineBridge::set_recursive_pin`]): after
    /// `CfSetPinState(PINNED)` marks the subtree pinned, Windows does NOT
    /// eagerly download a not-yet-opened placeholder, so we walk the descendants
    /// that are still cloud-only and `CfHydratePlaceholder` each one to make them
    /// genuinely available offline.
    ///
    /// Folders are excluded (`item_kind != 'folder'`): a directory placeholder
    /// has no data stream to hydrate — only its file children do. Zero-byte
    /// files are excluded too (nothing to fetch). The subtree is identified by
    /// PATH PREFIX, not `parent_id`: live `files` rows leave `parent_id` empty
    /// and encode the hierarchy only in `path`, so a `parent_id` walk would
    /// match only the root. We look up the root's path R, then take rows where
    /// `path = R` (the root itself, when it is a cloud-only file) OR
    /// the path is in the range from `R || '/'` up to `R || '0'` (strict
    /// descendants): metacharacter-safe (NOT `LIKE`), and read through the path
    /// index. An unknown root id returns []. The row mapper mirrors
    /// [`Self::list_files`].
    #[cfg(windows)]
    pub fn cloud_only_file_descendants(&self, root_file_id: &str) -> Result<Vec<FileEntry>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let root_path: Option<String> = conn
            .query_row(
                "SELECT path FROM files WHERE file_id = ?1",
                params![root_file_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(root_path) = root_path else {
            return Ok(Vec::new());
        };
        let mut stmt = conn.prepare(
            "
            SELECT file_id, path, status, size_bytes, modified_at, content_hash, remote_updated_at,
                   parent_id, item_kind
            FROM files
            WHERE (path = ?1 OR (path >= ?1 || '/' AND path < ?1 || '0'))
              AND status = 'cloud_only'
              AND item_kind != 'folder'
              AND size_bytes > 0
            ORDER BY path ASC
            ",
        )?;
        let rows = stmt.query_map(params![root_path], |row| {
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
    /// Register hydrated content as cached and stamp the row `local` — EXCEPT
    /// statuses that mean something else right now (`uploading`, `conflict`,
    /// `error`, and since the trash ruling `trashing`: a row opened from the
    /// macOS Trash view keeps its marker even after its content lands).
    pub fn mark_cached(&self, file_id: &str, cache_path: &str, cache_bytes: i64, opened_at: i64) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "UPDATE files
             SET cache_path = ?2,
                 cache_bytes = ?3,
                 last_opened_at = ?4,
                 status = CASE
                    WHEN status IN ('uploading', 'conflict', 'error', 'trashing') THEN status
                    ELSE 'local'
                 END
             WHERE file_id = ?1",
        )?
        .execute(params![file_id, cache_path, cache_bytes.max(0), opened_at])?;
        Ok(())
    }
    /// Win-16: the files the downloaded limit makes online only on Windows, oldest opened first, until what the
    /// unpinned figure ([`Self::cache_bytes_by_effective_pin`]) counts is at most `max_unpinned_cache_bytes`:
    /// `(file_id, path, size_bytes)`, as [`Self::unpinned_local_files_for_dehydration`] gives them. Reads only:
    /// Free up space's own guards decide each file and record what it freed. A file opened at or after
    /// `opened_before` is left out: a fetch may still be writing its bytes. So is one in `left` (it could not be made
    /// online only a moment ago): its bytes still count, so younger files are picked in its place, unless such files are
    /// over the limit by themselves: no other file that goes would bring it under, so none does. `false` in `left`: it
    /// has nothing on disk, so its bytes do not count.
    pub fn unpinned_local_files_over_limit(
        &self,
        max_unpinned_cache_bytes: i64,
        opened_before: i64,
        left: &std::collections::HashMap<String, bool>,
    ) -> Result<Vec<(String, String, i64)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut total: i64 = conn.query_row(
            &format!("SELECT COALESCE(SUM(cache_bytes), 0) FROM files WHERE {DOWNLOADED_FILE} AND NOT ({PINNED_SQL})"),
            [],
            |row| row.get(0),
        )?;
        let max = max_unpinned_cache_bytes.max(0);
        if total <= max {
            return Ok(Vec::new());
        }
        let mut staying: i64 = 0;
        {
            let mut counted = conn.prepare_cached(&format!(
                "SELECT cache_bytes FROM files WHERE file_id = ?1 AND {DOWNLOADED_FILE} AND NOT ({PINNED_SQL})"
            ))?;
            for (file_id, on_disk) in left {
                let bytes: i64 = counted.query_row(params![file_id], |row| row.get(0)).optional()?.unwrap_or(0);
                if *on_disk {
                    staying = staying.saturating_add(bytes);
                } else {
                    total = total.saturating_sub(bytes);
                }
            }
        }
        if staying > max {
            return Ok(Vec::new());
        }
        let mut stmt = conn.prepare(&format!(
            "SELECT file_id, path, size_bytes, cache_bytes FROM files
             WHERE {DOWNLOADED_FILE} AND NOT ({PINNED_SQL}) AND last_opened_at < ?1
             ORDER BY last_opened_at ASC, modified_at ASC, file_id ASC"
        ))?;
        let rows = stmt.query_map(params![opened_before], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        let mut picked = Vec::new();
        for row in rows {
            if total <= max {
                break;
            }
            let (file_id, path, size_bytes, cache_bytes) = row?;
            if left.contains_key(&file_id) {
                continue;
            }
            total = total.saturating_sub(cache_bytes);
            picked.push((file_id, path, size_bytes));
        }
        Ok(picked)
    }
    pub fn cache_bytes_by_effective_pin(&self, pinned: impl Into<Pinned>) -> Result<i64> {
        let pinned: Pinned = pinned.into();
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let predicate = if pinned.as_bool() {
            "pin_state = 'pinned' OR (pin_state = 'inherit' AND inherited_pin_state = 'pinned')"
        } else {
            "NOT (pin_state = 'pinned' OR (pin_state = 'inherit' AND inherited_pin_state = 'pinned'))"
        };
        conn.query_row(
            &format!(
                "
                SELECT COALESCE(SUM(cache_bytes), 0)
                FROM files
                WHERE {DOWNLOADED_FILE}
                  AND ({predicate})
                "
            ),
            [],
            |row| row.get(0),
        )
    }
    pub fn evict_unpinned_cache_until_under(&self, max_unpinned_cache_bytes: i64) -> Result<Vec<String>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut total: i64 = tx.query_row(
            &format!("SELECT COALESCE(SUM(cache_bytes), 0) FROM files WHERE {DOWNLOADED_FILE} AND NOT ({PINNED_SQL})"),
            [],
            |row| row.get(0),
        )?;
        if total <= max_unpinned_cache_bytes.max(0) {
            tx.commit()?;
            return Ok(Vec::new());
        }

        let candidates = {
            let mut stmt = tx.prepare(
                "
                SELECT file_id, cache_bytes
                FROM files
                WHERE cache_bytes > 0
                  AND cache_path IS NOT NULL
                  AND status = 'local'
                  AND NOT (pin_state = 'pinned' OR (pin_state = 'inherit' AND inherited_pin_state = 'pinned'))
                ORDER BY last_opened_at ASC, modified_at ASC, file_id ASC
                ",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?;
            rows.collect::<Result<Vec<_>>>()?
        };

        let mut evicted = Vec::new();
        for (file_id, bytes) in candidates {
            if total <= max_unpinned_cache_bytes.max(0) {
                break;
            }
            // Not `modified_at`: it is the file's date, and an eviction changes no file. The status says what happened.
            tx.prepare_cached(
                "UPDATE files
                 SET cache_path = NULL,
                     cache_bytes = 0,
                     status = 'cloud_only'
                 WHERE file_id = ?1",
            )?
            .execute(params![file_id])?;
            total = total.saturating_sub(bytes);
            evicted.push(file_id);
        }
        tx.commit()?;
        Ok(evicted)
    }
    pub fn disposable_unpinned_cache_paths(&self) -> Result<Vec<String>> {
        Ok(self
            .disposable_unpinned_cache_rows()?
            .into_iter()
            .map(|(_, path, _)| path)
            .collect())
    }
    /// The cache copies of every unpinned, `Local` file, in eviction order, with each row's id and agreed content
    /// (`local_hash`): the reclaim that checks a copy's bytes before it removes it reads these (task 2526).
    pub fn disposable_unpinned_cache_rows(&self) -> Result<Vec<(String, String, Option<String>)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "
            SELECT file_id, cache_path, local_hash
            FROM files
            WHERE cache_bytes > 0
              AND cache_path IS NOT NULL
              AND status = 'local'
              AND NOT (pin_state = 'pinned' OR (pin_state = 'inherit' AND inherited_pin_state = 'pinned'))
            ORDER BY last_opened_at ASC, modified_at ASC, file_id ASC
            ",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        rows.collect()
    }
    /// Unpinned, locally-present files eligible for Windows Cloud Files
    /// dehydration (task 0781). Returns `(file_id, server_relative_path,
    /// size_bytes)` for every row in `local` status that is NOT effectively
    /// pinned.
    ///
    /// Unlike [`Self::disposable_unpinned_cache_paths`], this does NOT key on
    /// `cache_path`: on Windows CF the hydrated bytes live INSIDE the
    /// placeholder in the sync root, and `cache_path` actually records the
    /// transient `%TEMP%` decrypt path the fetch callback already deleted — so
    /// it can never be the dehydration target. The caller reconstructs the real
    /// on-disk placeholder path from `path` joined onto the sync root (exactly
    /// as `windows_cf::populate_placeholders` does) and dehydrates THAT.
    #[cfg(windows)]
    pub fn unpinned_local_files_for_dehydration(&self) -> Result<Vec<(String, String, i64)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "
            SELECT file_id, path, size_bytes
            FROM files
            WHERE status = 'local'
              AND NOT (pin_state = 'pinned' OR (pin_state = 'inherit' AND inherited_pin_state = 'pinned'))
            ORDER BY last_opened_at ASC, modified_at ASC, file_id ASC
            ",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        rows.collect()
    }
    /// Flip specific files to `cloud_only` after a successful Windows
    /// dehydration (task 0781), keyed by `file_id`. Mirrors
    /// [`Self::clear_cache_metadata_for_paths`] but for the Windows path where
    /// the dehydration target is the placeholder (addressed by `file_id` +
    /// reconstructed path), not the stale `cache_path`. Pinned files are
    /// excluded by the predicate so a caller bug can never dehydrate-then-mark
    /// a pinned file. The file itself did not change, so its date stays: it was set to the time of the call, and every
    /// file freed read "changed Today" until its next change on the server.
    pub fn mark_cloud_only_after_dehydrate(&self, file_ids: &[String]) -> Result<usize> {
        if file_ids.is_empty() {
            return Ok(0);
        }
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;
        let mut updated = 0usize;
        for file_id in file_ids {
            updated += tx
                .prepare_cached(
                    "UPDATE files
                     SET cache_path = NULL,
                         cache_bytes = 0,
                         status = 'cloud_only'
                     WHERE file_id = ?1
                       AND status = 'local'
                       AND NOT (pin_state = 'pinned' OR (pin_state = 'inherit' AND inherited_pin_state = 'pinned'))",
                )?
                .execute(params![file_id])?;
        }
        tx.commit()?;
        Ok(updated)
    }
    pub fn clear_cache_metadata_for_paths(&self, cache_paths: &[String], now: i64) -> Result<usize> {
        if cache_paths.is_empty() {
            return Ok(0);
        }

        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;
        let mut updated = 0usize;
        for path in cache_paths {
            updated += tx.execute(
                "UPDATE files
                 SET cache_path = NULL,
                     cache_bytes = 0,
                     status = 'cloud_only',
                     modified_at = ?2
                 WHERE cache_path = ?1
                   AND status = 'local'
                   AND NOT (pin_state = 'pinned' OR (pin_state = 'inherit' AND inherited_pin_state = 'pinned'))",
                params![path, now],
            )?;
        }
        tx.commit()?;
        Ok(updated)
    }
}
