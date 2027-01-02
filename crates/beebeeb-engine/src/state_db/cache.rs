//! Pinning, cache accounting, eviction and dehydration (split out of `state_db.rs`).

use super::*;

/// Win-16: a row the downloaded figure counts. The same rule as the lists Free up space and the limit pick from:
/// a file whose row says it is on this computer (`local`), with its bytes counted. A row that left `local` (made
/// online only, a fetch that did not land whole) is not counted, whatever `cache_bytes` it still holds.
const DOWNLOADED_FILE: &str = "cache_bytes > 0 AND cache_path IS NOT NULL AND status = 'local' AND item_kind = 'file'";

/// A row kept on this computer: its own pin, or the pin it inherits.
const PINNED_SQL: &str = "pin_state = 'pinned' OR (pin_state = 'inherit' AND inherited_pin_state = 'pinned')";

/// At most this many rows are written in one settlement transaction. A larger settlement goes in parts, a folder's
/// level after its parent's, so another user of the database waits no longer than a part.
pub(super) const SETTLE_PART: usize = 5_000;

/// How many ids one statement names (an `IN (...)` list).
pub(super) const SETTLE_IN: usize = 500;

/// [`PINNED_SQL`] of the row called `row`. The plus keeps SQLite from the indexes of the kept rows: these statements
/// look at a few rows by id or by folder, never at everything that is kept.
fn kept_sql(row: &str) -> String {
    format!("(+{row}.pin_state = 'pinned' OR (+{row}.pin_state = 'inherit' AND +{row}.inherited_pin_state = 'pinned'))")
}

/// Of these rows (`count` ids) the ones that do not follow their folder. `keep`: in a kept folder and not kept. Else kept
/// through a folder that is not kept, or kept through none: at the top, or a share itself, which is in no folder of this
/// account. A row whose folder has no row is not among them: it stays as it is.
pub(super) fn settle_rows_sql(count: usize, keep: bool) -> String {
    let marks = vec!["?"; count].join(",");
    let kept = kept_sql("p");
    if keep {
        format!(
            "SELECT f.file_id FROM files f CROSS JOIN files p ON p.file_id = f.parent_id
              WHERE f.file_id IN ({marks}) AND +f.pin_state = 'inherit' AND +f.inherited_pin_state != 'pinned' AND {kept}"
        )
    } else {
        format!(
            "SELECT f.file_id FROM files f
              WHERE f.file_id IN ({marks}) AND +f.pin_state = 'inherit' AND +f.inherited_pin_state = 'pinned'
                AND (EXISTS (SELECT 1 FROM files p WHERE p.file_id = f.parent_id AND NOT {kept})
                     OR (f.parent_id IS NULL AND (instr(trim(f.path, '/'), '/') = 0 OR f.shared_root_id = f.file_id)))"
        )
    }
}

/// The rows directly in these folders (`count` ids) that do not follow them, at most [`SETTLE_PART`]. `keep`: not kept in
/// one that is kept; else kept through one that is not. Read by folder (`idx_files_parent_id`).
pub(super) fn settle_below_sql(count: usize, keep: bool) -> String {
    let marks = vec!["?"; count].join(",");
    let kept = kept_sql("p");
    let differs = if keep {
        format!("+c.inherited_pin_state != 'pinned' AND {kept}")
    } else {
        format!("+c.inherited_pin_state = 'pinned' AND NOT {kept}")
    };
    format!(
        "SELECT c.file_id FROM files p CROSS JOIN files c ON c.parent_id = p.file_id
          WHERE p.file_id IN ({marks}) AND +c.pin_state = 'inherit' AND {differs}
          LIMIT {SETTLE_PART}"
    )
}

/// The rows with a mark of their own that keeps them, above the row number `?1`, at most [`SETTLE_PART`].
pub(super) fn kept_by_a_mark_page_sql() -> String {
    format!(
        "SELECT rowid, file_id FROM files INDEXED BY idx_files_pinned
          WHERE pin_state = 'pinned' AND rowid > ?1 ORDER BY rowid LIMIT {SETTLE_PART}"
    )
}

/// The rows kept through a folder, above the row number `?1`, at most [`SETTLE_PART`].
pub(super) fn kept_by_a_folder_page_sql() -> String {
    format!(
        "SELECT rowid, file_id FROM files INDEXED BY idx_files_pinned_with_folder
          WHERE inherited_pin_state = 'pinned' AND rowid > ?1 ORDER BY rowid LIMIT {SETTLE_PART}"
    )
}

/// Every row whose keep is not what the log last said of it (`files.kept_told`; NULL: nothing yet, as of a row that is not
/// kept). Whoever changed the keep: a version before 0.9.4 writes only the pins.
fn untold_sql() -> String {
    // Kept, or said to be: only such a row can differ, and both are read by index.
    format!(
        "SELECT file_id FROM files WHERE ({PINNED_SQL} OR kept_told = 1) AND ({PINNED_SQL}) IS NOT COALESCE(kept_told, 0)"
    )
}

/// [`untold_sql`] of `count` rows by id, in order of id.
pub(super) fn untold_of_sql(count: usize) -> String {
    let marks = vec!["?"; count].join(",");
    let kept = kept_sql("f");
    format!(
        "SELECT f.file_id FROM files f
          WHERE f.file_id IN ({marks}) AND {kept} IS NOT COALESCE(+f.kept_told, 0) ORDER BY f.file_id"
    )
}

/// `UPDATE files SET {set}` for these rows, in lots of [`SETTLE_IN`].
fn set_on(conn: &Connection, set: &str, ids: &[String]) -> Result<()> {
    for lot in ids.chunks(SETTLE_IN) {
        let marks = vec!["?"; lot.len()].join(",");
        conn.prepare(&format!("UPDATE files SET {set} WHERE file_id IN ({marks})"))?
            .execute(rusqlite::params_from_iter(lot))?;
    }
    Ok(())
}

/// The folder a switch is about: its path, and what a statement that reads below that path adds to leave out what is not
/// its own. An own folder called "Shared with me" has the paths of what others share under it. `None`: no such row.
fn switched_root_conn(conn: &Connection, root_file_id: &str) -> Result<Option<(String, &'static str)>> {
    conn.query_row(
        "SELECT path, namespace = 'shared_with_me' FROM files WHERE file_id = ?1",
        params![root_file_id],
        |row| {
            let of_a_share: bool = row.get(1)?;
            Ok((row.get(0)?, if of_a_share { "" } else { " AND namespace != 'shared_with_me'" }))
        },
    )
    .optional()
}

fn switch_root_conn(conn: &Connection, root_file_id: &str, state: &str, now: i64) -> Result<()> {
    conn.execute(
        "UPDATE files
         SET pin_state = ?2, inherited_pin_state = ?2, last_sync_at = ?3
         WHERE file_id = ?1",
        params![root_file_id, state, now],
    )?;
    Ok(())
}

/// The databases (by file and account revision) of which every row followed its folder when the settlement last ended, in
/// this run: since then only the rows of `files_touched` can differ.
static SETTLED: std::sync::Mutex<Vec<(String, u64)>> = std::sync::Mutex::new(Vec::new());

fn database_path(conn: &Connection) -> String {
    conn.query_row("SELECT file FROM pragma_database_list WHERE name = 'main'", [], |row| {
        row.get::<_, String>(0)
    })
    .unwrap_or_default()
}

/// Whether [`SETTLED`] names this database. It does not any more after this, until the settlement that asks has ended.
fn take_settled(path: &str, revision: u64) -> bool {
    let mut settled = SETTLED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let found = settled.iter().any(|(p, r)| p == path && *r == revision);
    settled.retain(|(p, _)| p != path);
    found
}

fn remember_settled(path: String, revision: u64) {
    let mut settled = SETTLED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    settled.retain(|(p, _)| *p != path);
    settled.push((path, revision));
    if settled.len() > 256 {
        settled.remove(0);
    }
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
        let state = if pinned.as_bool() {
            PinState::Pinned
        } else {
            PinState::Unpinned
        };
        let state_str = state.as_str();
        if crate::file_provider_port::local_copies_are_finders() {
            return self.set_recursive_pin_for_finder(root_file_id, state_str, now);
        }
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
        let Some((root_path, own)) = switched_root_conn(&tx, root_file_id)? else {
            tx.commit()?;
            return Ok(Vec::new());
        };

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

        switch_root_conn(&tx, root_file_id, state_str, now)?;
        // Descendants (strict prefix `R || '/'`, excluding the root row itself)
        // get only `inherited_pin_state` — the root keeps its explicit
        // `pin_state` set above. In the root's own transaction: nothing here
        // settles the rest of a folder that was switched half.
        tx.execute(
            &format!(
                "UPDATE files
                 SET inherited_pin_state = ?2, last_sync_at = ?3
                 WHERE path >= ?1 || '/' AND path < ?1 || '0'
                   AND file_id != ?4{own}"
            ),
            params![root_path, state_str, now, root_file_id],
        )?;
        tx.commit()?;
        Ok(ids)
    }

    /// [`Self::set_recursive_pin`] on a Mac, where Finder holds the copies and hears of every item whose keep really
    /// changes. One transaction switches the folder itself, and by path (as there) whatever below it has a mark of its own
    /// or no folder row to follow. The rest follows the folder it is in, in parts, and the log comes last. A switch that
    /// ends in between is finished by [`Self::settle_inherited_pins`]: every row it wrote has its line in `files_touched`.
    fn set_recursive_pin_for_finder(&self, root_file_id: &str, state: &'static str, now: i64) -> Result<Vec<String>> {
        let on = state == PinState::Pinned.as_str();
        let (mut ids, mut below) = (Vec::new(), Vec::new());
        {
            let mut conn = self.0.lock().expect("state_db mutex poisoned");
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let Some((root_path, own)) = switched_root_conn(&tx, root_file_id)? else {
                tx.commit()?;
                return Ok(Vec::new());
            };
            let (mut by_path, mut taken_out) = (Vec::new(), Vec::new());
            {
                let mut stmt = tx.prepare(&format!(
                    "SELECT file_id, path != ?1, pin_state,
                            EXISTS (SELECT 1 FROM files p WHERE p.file_id = files.parent_id)
                       FROM files
                      WHERE path = ?1 OR (path >= ?1 || '/' AND path < ?1 || '0'{own})"
                ))?;
                let mut rows = stmt.query(params![root_path])?;
                while let Some(row) = rows.next()? {
                    let id: String = row.get(0)?;
                    if row.get::<_, bool>(1)? && id != root_file_id {
                        let pin: String = row.get(2)?;
                        // Everything in a kept folder is kept, also what was taken out of an earlier keep of it.
                        if on && pin == "unpinned" {
                            taken_out.push(id.clone());
                        }
                        if pin != "inherit" || !row.get::<_, bool>(3)? {
                            by_path.push(id.clone());
                        }
                        below.push(id.clone());
                    }
                    ids.push(id);
                }
            }
            ids.sort();
            switch_root_conn(&tx, root_file_id, state, now)?;
            set_on(&tx, &format!("inherited_pin_state = '{state}'"), &by_path)?;
            set_on(&tx, "pin_state = 'inherit'", &taken_out)?;
            tx.commit()?;
        }
        self.0.let_one_in();
        // The folder is switched by now, so an error in what follows is no refusal: who hears that nothing changed does
        // not put the switch back. The next [`Self::settle_inherited_pins`] does the rest.
        if let Err(error) = self.follow_the_switch(&ids, &below, now) {
            tracing::warn!(%error, "kept files: the step did not complete; next tick retries");
        }
        Ok(ids)
    }

    /// What [`Self::set_recursive_pin_for_finder`] does once the folder itself is switched.
    fn follow_the_switch(&self, ids: &[String], below: &[String], now: i64) -> Result<()> {
        for part in below.chunks(SETTLE_PART) {
            {
                let mut conn = self.0.lock().expect("state_db mutex poisoned");
                let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                set_on(&tx, &format!("last_sync_at = {now}"), part)?;
                tx.commit()?;
            }
            self.0.let_one_in();
        }
        let mut changed = self.settle_from(ids, true)?;
        changed.extend(self.settle_from(ids, false)?);
        changed.extend(ids.iter().cloned());
        self.log_kept_changes(Some(changed))?;
        Ok(())
    }

    /// A Mac's kept rows made whole: an item that came into a kept folder later (made here, moved in, or from another
    /// device) is kept with it, and one that left it is not. Each row whose keep is not what the log last said gets a
    /// change row in the same transaction, and their ids are the answer, for Finder to be told: also what an older version
    /// switched on or off while it ran. The marks an account switch saved for this account are set again first
    /// (`kept_marks`).
    ///
    /// Only the rows written since it last ended (`files_touched`), and what is below them, are looked at. Every row is,
    /// in parts, once per run of the engine, after one that did not end, and when lines can be missing.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-support")), allow(dead_code))]
    pub(crate) fn settle_inherited_pins(&self) -> Result<Vec<String>> {
        let revision = self.1.load(std::sync::atomic::Ordering::Acquire);
        let (path, restored, work) = {
            let mut conn = self.0.lock().expect("state_db mutex poisoned");
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let restored = kept_marks::put_back_conn(&tx)?;
            // Nothing is kept and nothing was said to be: one read, and no more.
            let work: bool = tx
                .prepare_cached(&format!(
                    "SELECT EXISTS(SELECT 1 FROM files WHERE {PINNED_SQL} OR kept_told = 1)"
                ))?
                .query_row([], |row| row.get(0))?;
            let path = database_path(&tx);
            tx.commit()?;
            (path, restored, work)
        };
        if !work {
            return Ok(Vec::new());
        }
        // Remembered again at the end only: after one that did not end every row is looked at.
        let touched = if take_settled(&path, revision) && !restored {
            self.files_touched()?
        } else {
            None
        };
        let changed = match touched {
            Some(touched) if touched.ids.is_empty() => Vec::new(),
            Some(touched) => {
                let mut of = self.settle_from(&touched.ids, true)?;
                of.extend(self.settle_from(&touched.ids, false)?);
                of.extend(touched.ids);
                let changed = self.log_kept_changes(Some(of))?;
                if !self.forget_touched_with_room(touched.upto)? {
                    // A line can be missing since: the next one looks at every row.
                    return Ok(changed);
                }
                changed
            }
            None => {
                // Before a row is read: one written while this runs keeps its line for the next.
                self.forget_touched(self.files_touched_upto()?)?;
                self.settle_every_row()?;
                self.log_kept_changes(None)?
            }
        };
        remember_settled(path, revision);
        Ok(changed)
    }

    /// Every row without a mark of its own follows the folder it is in now, in parts: what is in a kept folder is kept, from
    /// every kept row down, and then what is kept through a folder that is not is kept no more.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-support")), allow(dead_code))]
    fn settle_every_row(&self) -> Result<()> {
        for (sql, keep) in [
            (kept_by_a_mark_page_sql(), true),
            (kept_by_a_folder_page_sql(), true),
            (kept_by_a_folder_page_sql(), false),
        ] {
            let mut after = i64::MIN;
            loop {
                let page: Vec<(i64, String)> = {
                    let conn = self.0.lock().expect("state_db mutex poisoned");
                    conn.prepare_cached(&sql)?
                        .query_map(params![after], |row| Ok((row.get(0)?, row.get(1)?)))?
                        .collect::<Result<_>>()?
                };
                let Some(last) = page.last() else {
                    break;
                };
                after = last.0;
                let ids: Vec<String> = page.into_iter().map(|(_, id)| id).collect();
                self.settle_from(&ids, keep)?;
            }
        }
        Ok(())
    }

    /// These rows and what is below them follow the folder they are in, a folder's level after its parent's, each part in a
    /// transaction of its own; the ids that changed. `keep`: what is in a kept folder is kept. Else: what is kept through a
    /// folder that is not, or through none, is kept no more. Callers do the first and then the second: a row that stays
    /// kept is then never without its mark between two parts. Each way a row changes once, so it ends.
    fn settle_from(&self, ids: &[String], keep: bool) -> Result<Vec<String>> {
        let mut changed = Vec::new();
        for lot in ids.chunks(SETTLE_IN) {
            changed.extend(self.settle_lot(&settle_rows_sql(lot.len(), keep), lot, keep)?);
        }
        let mut level = ids.to_vec();
        while !level.is_empty() {
            let mut next = Vec::new();
            for lot in level.chunks(SETTLE_IN) {
                let sql = settle_below_sql(lot.len(), keep);
                loop {
                    let found = self.settle_lot(&sql, lot, keep)?;
                    let was_last = found.len() < SETTLE_PART;
                    next.extend(found);
                    if was_last {
                        break;
                    }
                }
            }
            changed.extend(next.iter().cloned());
            level = next;
        }
        Ok(changed)
    }

    /// One part: the rows that `sql` finds for `ids` get the mark, in the transaction that read them.
    fn settle_lot(&self, sql: &str, ids: &[String], keep: bool) -> Result<Vec<String>> {
        let found: Vec<String> = {
            let mut conn = self.0.lock().expect("state_db mutex poisoned");
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let found: Vec<String> = tx
                .prepare(sql)?
                .query_map(rusqlite::params_from_iter(ids), |row| row.get(0))?
                .collect::<Result<_>>()?;
            let set = if keep {
                "inherited_pin_state = 'pinned'"
            } else {
                "inherited_pin_state = 'unpinned'"
            };
            set_on(&tx, set, &found)?;
            tx.commit()?;
            found
        };
        self.0.let_one_in();
        Ok(found)
    }

    /// One change row for each of these rows (`None`: of every row) whose keep is not what the log last said of it, in order
    /// of id, in parts; their ids. After the last part of a settlement: what it says of a row is so.
    fn log_kept_changes(&self, of: Option<Vec<String>>) -> Result<Vec<String>> {
        let mut of = match of {
            Some(ids) => ids,
            None => {
                let conn = self.0.lock().expect("state_db mutex poisoned");
                conn.prepare_cached(&untold_sql())?
                    .query_map([], |row| row.get(0))?
                    .collect::<Result<_>>()?
            }
        };
        of.sort();
        of.dedup();
        let mut told = Vec::new();
        for part in of.chunks(SETTLE_PART) {
            {
                let mut conn = self.0.lock().expect("state_db mutex poisoned");
                let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                for lot in part.chunks(SETTLE_IN) {
                    let changed: Vec<String> = tx
                        .prepare(&untold_of_sql(lot.len()))?
                        .query_map(rusqlite::params_from_iter(lot), |row| row.get(0))?
                        .collect::<Result<_>>()?;
                    for id in &changed {
                        record_file_change_conn(&tx, id, FpChangeKind::Kept, None)?;
                    }
                    set_on(&tx, &format!("kept_told = ({PINNED_SQL})"), &changed)?;
                    told.extend(changed);
                }
                tx.commit()?;
            }
            self.0.let_one_in();
        }
        Ok(told)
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

#[cfg(test)]
mod keep_tests {
    use super::super::*;

    fn put(db: &StateDb, id: &str, path: &str, parent: Option<&str>, kind: ItemKind) {
        let entry = FileEntry {
            file_id: id.into(),
            path: path.into(),
            status: FileStatus::CloudOnly,
            size_bytes: 1,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: parent.map(str::to_string),
            item_kind: kind.clone(),
        };
        db.upsert_file_with_contract(&entry, |contract| {
            contract.parent_id = parent.map(str::to_string);
            contract.item_kind = kind;
        })
        .unwrap();
    }

    /// The folder is switched and what is below it could not follow at once: that is no refusal, and the next look at the
    /// kept items finishes it.
    #[test]
    fn a_keep_whose_second_half_waits_is_no_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        put(&db, "folder", "/Trip", None, ItemKind::Folder);
        put(&db, "inside", "/Trip/plan.pdf", Some("folder"), ItemKind::File);
        let run = |sql: &str| db.0.lock().unwrap().execute_batch(sql).unwrap();
        let kept = || -> Vec<String> { db.kept_rows().unwrap().into_iter().map(|row| row.file_id).collect() };
        crate::file_provider_port::with_finder_copies(Default::default(), || {
            run("CREATE TRIGGER in_the_way BEFORE UPDATE OF last_sync_at ON files WHEN OLD.file_id = 'inside'
                 BEGIN SELECT RAISE(ABORT, 'in the way'); END");
            let mut switched = db.set_recursive_pin("folder", true, 5).expect("the folder is switched");
            switched.sort();
            assert_eq!(switched, ["folder", "inside"]);
            assert!(!kept().contains(&"inside".to_string()), "it could not follow yet");

            run("DROP TRIGGER in_the_way");
            db.settle_inherited_pins().unwrap();
            assert!(kept().contains(&"inside".to_string()));
        });
    }
}
