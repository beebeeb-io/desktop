//! Sync cursor, re-snapshot, the reconcile pass and the File Provider change log (split out of `state_db.rs`).

use super::*;

thread_local! {
    /// RE3-e: set while this thread applies a fetched snapshot ([`StateDb::during_snapshot_apply`]).
    static SNAPSHOT_APPLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Set while a full list is fetched and applied ([`StateDb::list_runs`]).
const LIST_RUNS_KEY: &str = "snapshot_runs";

/// A full list runs. Dropped, it takes its mark away: when the list came, failed, or was stopped with the engine. Only a
/// process that dies (or a panic) inside the list leaves the mark, for [`StateDb::note_list_never_ended`].
#[must_use]
pub struct ListRuns<'a>(&'a StateDb);

impl Drop for ListRuns<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        if let Ok(conn) = self.0.0.lock() {
            let _ = conn.execute("DELETE FROM sync_state WHERE key = ?1", params![LIST_RUNS_KEY]);
        }
    }
}

/// Changes after an anchor, plus the anchor to resume from.
type ChangePage = (Vec<FileChange>, Option<Vec<u8>>);

/// The file beside the database at `db` that says the last run ended because the person quit.
fn quit_note(db: &std::path::Path) -> std::path::PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(".quit");
    name.into()
}

impl StateDb {
    // ── /sync delta-engine cursor + prune (task 0789) ──────────────────────────
    //
    // The `sync_state` kv table holds the `/sync/ops` cursor (the highest
    // `seq_id` we have applied). On boot the cursor is unset → the engine pulls
    // a full `/sync/snapshot` (authoritative tree + seq_id), then advances the
    // cursor by `seq_id` as it applies each delta op. This replaces the old
    // per-tick full-tree `/files` re-walk and is what fixes the silent
    // deletion-reconciliation bug (the snapshot path prunes server-deleted
    // rows; the ops path applies trash/delete ops).
    pub(super) const SYNC_CURSOR_KEY: &'static str = "sync_ops_cursor";
    pub(super) const NEEDS_RESNAPSHOT_KEY: &'static str = "sync_needs_resnapshot";
    /// mac-250: the key tag the unreadable names were last tried under.
    pub(super) const UNREADABLE_TRIED_KEY: &'static str = "unreadable_names_tried_key";
    /// mac-250: who first asked for the pending re-snapshot (call site), kept across a restart so the log names why.
    pub(super) const RESNAPSHOT_REASON_KEY: &'static str = "sync_resnapshot_reason";
    /// Read the persisted `/sync/ops` cursor (highest applied `seq_id`).
    /// `Ok(None)` when unset (fresh DB / never bootstrapped) — the caller treats
    /// that as "needs a full snapshot". A stored-but-unparseable value is also
    /// reported as `None` (forces a safe re-bootstrap rather than a panic).
    pub fn get_sync_cursor(&self) -> Result<Option<i64>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let raw: Option<String> = conn
            .prepare_cached("SELECT value FROM sync_state WHERE key = ?1")?
            .query_row(params![Self::SYNC_CURSOR_KEY], |row| row.get(0))
            .optional()?;
        Ok(raw.and_then(|s| s.parse::<i64>().ok()))
    }
    /// Persist the `/sync/ops` cursor (highest applied `seq_id`). Stored as TEXT
    /// so the kv table stays type-agnostic; idempotent upsert on the fixed key.
    pub fn set_sync_cursor(&self, seq_id: i64) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![Self::SYNC_CURSOR_KEY, seq_id.to_string()],
        )?;
        Ok(())
    }
    /// Mark that the next `sync_tick` must re-bootstrap from a fresh
    /// `/sync/snapshot` regardless of the cursor. Used by gap-recovery cases the
    /// delta path cannot reconcile from the op alone — notably `file_restore`,
    /// whose op payload is only `{ id }`, so the row it un-trashes cannot be
    /// rebuilt without the authoritative snapshot. Persisted so the request
    /// survives a restart between ticks. Each call increments a request
    /// counter (spec §6.3.2, I-2(b)).
    #[track_caller]
    pub fn request_resnapshot(&self) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Self::request_resnapshot_conn(&conn)
    }
    /// RE3-e: run `apply` (the apply of a snapshot just fetched) on this thread with the re-snapshot requests it
    /// raises itself counted as served. Such a request asks for the list again to learn what this very list just
    /// told (a name it could not read stays unreadable under the same keys), so it only cost a large account a second
    /// full snapshot right after start. Requests from other threads still land. Not on macOS: there a
    /// request raised during a snapshot means it must run again (spec §6.3.2).
    pub fn during_snapshot_apply<R>(apply: impl FnOnce() -> R) -> R {
        struct Reset(bool);
        impl Drop for Reset {
            fn drop(&mut self) {
                SNAPSHOT_APPLY.with(|on| on.set(self.0));
            }
        }
        let _reset = Reset(SNAPSHOT_APPLY.with(|on| on.replace(true)));
        apply()
    }
    /// [`Self::request_resnapshot`] inside the caller's connection or transaction.
    /// The value counts the requests, so a request made while a snapshot runs is
    /// still pending after that snapshot clears the one it read.
    #[track_caller]
    pub(super) fn request_resnapshot_conn(conn: &Connection) -> Result<()> {
        // RE3-e: who asked, by call site (the caller logs why), so a second snapshot is traceable. Info once (when
        // none is pending); debug after: on macOS a waiting upload asks on every pass.
        let at = std::panic::Location::caller();
        #[cfg(not(target_os = "macos"))]
        if SNAPSHOT_APPLY.with(std::cell::Cell::get) {
            tracing::info!(%at, "re-snapshot not requested: the snapshot being applied is the fresh list");
            return Ok(());
        }
        let pending: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sync_state WHERE key = ?1)",
                params![Self::NEEDS_RESNAPSHOT_KEY],
                |row| row.get(0),
            )
            .unwrap_or(true);
        if pending {
            tracing::debug!(%at, "re-snapshot requested");
        } else {
            tracing::info!(%at, "re-snapshot requested");
            Self::note_resnapshot_reason(conn, at)?;
        }
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = CAST(CAST(value AS INTEGER) + 1 AS TEXT)",
            params![Self::NEEDS_RESNAPSHOT_KEY],
        )?;
        Ok(())
    }
    /// mac-250: keep the call site of the request that starts a pending re-snapshot, so the tick that serves it
    /// (maybe after a restart) can say why a gap was declared. The first asker stays until the request is served.
    fn note_resnapshot_reason(conn: &Connection, at: &std::panic::Location<'_>) -> Result<()> {
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![Self::RESNAPSHOT_REASON_KEY, format!("{}:{}", at.file(), at.line())],
        )?;
        Ok(())
    }
    /// Test helper: drop the pending request, whatever the platform.
    #[cfg(test)]
    pub fn take_needs_resnapshot_for_test(&self) -> Result<()> {
        if let Some(seen) = self.peek_resnapshot_request()? {
            self.clear_resnapshot_request(seen)?;
        }
        Ok(())
    }
    /// mac-250: who asked for the pending re-snapshot (a call site), or `None` for a request from before this was kept.
    pub fn resnapshot_reason(&self) -> Result<Option<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT value FROM sync_state WHERE key = ?1",
            params![Self::RESNAPSHOT_REASON_KEY],
            |row| row.get(0),
        )
        .optional()
    }
    /// Tests only: atomically read and clear the request. The tick reads it with
    /// [`Self::peek_resnapshot_request`] and clears it only after the snapshot succeeded.
    #[cfg(all(test, not(target_os = "macos")))]
    pub fn take_needs_resnapshot(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let present: Option<String> = conn
            .query_row(
                "SELECT value FROM sync_state WHERE key = ?1",
                params![Self::NEEDS_RESNAPSHOT_KEY],
                |row| row.get(0),
            )
            .optional()?;
        if present.is_some() {
            conn.execute(
                "DELETE FROM sync_state WHERE key = ?1",
                params![Self::NEEDS_RESNAPSHOT_KEY],
            )?;
        }
        Ok(present.is_some())
    }
    /// The pending request's counter, or `None`. Read at the start of a tick; the
    /// request is cleared only after the snapshot succeeded (§6.3.2, I-2(b)).
    pub fn peek_resnapshot_request(&self) -> Result<Option<i64>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT CAST(value AS INTEGER) FROM sync_state WHERE key = ?1",
            params![Self::NEEDS_RESNAPSHOT_KEY],
            |row| row.get(0),
        )
        .optional()
    }
    /// Clear the request the tick read; a request made meanwhile survives.
    pub fn clear_resnapshot_request(&self, seen: i64) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let n = conn.execute(
            "DELETE FROM sync_state WHERE key = ?1 AND CAST(value AS INTEGER) = ?2",
            params![Self::NEEDS_RESNAPSHOT_KEY, seen],
        )?;
        if n == 1 {
            conn.execute(
                "DELETE FROM sync_state WHERE key = ?1",
                params![Self::RESNAPSHOT_REASON_KEY],
            )?;
        }
        Ok(n == 1)
    }
    /// A File Provider write (an upload with a write id) of this file is queued or parked.
    pub fn has_finder_write(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        super::conn::has_finder_write_conn(&conn, file_id)
    }
    /// Task 1640: a sync-folder upload of this file's content (no write id: Windows) is
    /// queued, in any state, parked included. Its bytes are not sent until it lands.
    pub fn sync_folder_upload_queued(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_queue
                            WHERE file_id = ?1 AND write_id IS NULL
                              AND kind IN ('upload_version', 'upload_file'))",
            params![file_id],
            |row| row.get(0),
        )
    }
    /// The ids of every file with a Beebeeb-queued upload that has not parked, in one read: what
    /// [`Self::sync_folder_upload_queued`] answers per id (a folder's listing asks once, not once per row).
    pub fn sync_folder_upload_queued_ids(&self) -> Result<std::collections::HashSet<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT file_id FROM operation_queue
              WHERE file_id IS NOT NULL AND write_id IS NULL AND kind IN ('upload_version', 'upload_file')",
        )?;
        stmt.query_map([], |r| r.get::<_, String>(0))?.collect()
    }
    /// Clear transient transfer states left behind by a previous process.
    ///
    /// `Uploading` and `Downloading` mean "the current engine is actively moving
    /// bytes". After a crash, abort, logout, or process kill there is no active
    /// transfer owning those rows anymore, so startup must reconcile them before
    /// tray/status snapshots count them as live work:
    /// - `Downloading` falls back to `CloudOnly`; a later open/pin can rehydrate.
    /// - `Uploading` becomes `Error`; the durable operation queue still carries
    ///   any staged upload retry, but the row is not reported as in-flight.
    /// - Except a row with a Finder upload that has not parked (spec §9.2): it stays
    ///   `Uploading`, because that upload resumes after the relaunch and the item stays
    ///   writable and not evictable meanwhile. Only a Finder upload carries a write id.
    ///
    /// Returns the ids of the rows it reset: their count is what the engine-start line reports,
    /// and the first tick's working-set signal carries them. A row it keeps `Uploading` is not
    /// touched, so not returned. Each reset changes how the item is presented, so it is recorded
    /// for the system, as every status change is; without the record the system kept showing
    /// the item as it was until the item changed again.
    pub fn reconcile_stale_in_flight_on_startup(&self) -> Result<Vec<String>> {
        const STALE: &str = "status = 'downloading'
                OR (status = 'uploading' AND NOT EXISTS (
                        SELECT 1 FROM operation_queue q
                        WHERE q.file_id = files.file_id AND q.write_id IS NOT NULL
                          AND q.kind IN ('upload_version', 'upload_file') AND q.attempts < q.max_attempts))";
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let reset = {
            let mut stmt = tx.prepare(&format!("SELECT file_id FROM files WHERE {STALE} ORDER BY file_id"))?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>>>()?
        };
        // Task 1640 (review F1): a download cut off by the stop may have written some bytes.
        let downloading = {
            let mut stmt = tx.prepare("SELECT file_id FROM files WHERE status = 'downloading'")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>>>()?
        };
        tx.execute(
            &format!(
                "UPDATE files SET status = CASE status WHEN 'downloading' THEN 'cloud_only' ELSE 'error' END
                 WHERE {STALE}"
            ),
            [],
        )?;
        for file_id in &downloading {
            poison_local_content_conn(&tx, file_id)?;
        }
        for file_id in &reset {
            record_file_change_conn(&tx, file_id, FpChangeKind::Modified, None)?;
        }
        tx.commit()?;
        Ok(reset)
    }
    /// Apply a batch of native-Explorer-derived state deltas in ONE
    /// transaction. Each tuple is `(file_id, status_opt, pin_opt)` where a
    /// `Some` means "the on-disk placeholder disagrees with the DB, write this";
    /// a `None` means "leave that column untouched".
    ///
    /// Drives the Windows per-tick reconcile pass
    /// ([`crate::windows_cf`]'s `reconcile_placeholder_state`): a NATIVE pin /
    /// free-up the user did in Explorer (not through the in-app pin path) shows
    /// up here as a delta and is written back so the app's view matches reality.
    /// Callers pass DELTAS ONLY — the reconcile pass compares each desired value
    /// to the live row and never enqueues a no-op — so this method stays churn-
    /// free in steady state. The in-app pin path writes DB + OS together, so the
    /// next reconcile sees no delta for those files.
    ///
    /// - A `Some(status)` updates `status` and re-stamps `last_sync_at = now`.
    /// - A `Some(pin)` updates `pin_state` only (inheritance/effective resolution
    ///   is unchanged — we only persist the explicit per-file pin the OS reports).
    ///
    /// Returns the number of rows touched (a row updated for both status and pin
    /// counts the affected-row total across both statements). Empty input is a
    /// fast `Ok(0)` with no transaction opened.
    #[cfg(any(target_os = "windows", target_os = "macos", test, feature = "test-support"))]
    pub fn reconcile_os_state(
        &self,
        deltas: &[(String, Option<FileStatus>, Option<PinState>)],
        now: i64,
    ) -> Result<usize> {
        if deltas.is_empty() {
            return Ok(0);
        }
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;
        let mut touched = 0usize;
        for (file_id, status_opt, pin_opt) in deltas {
            if let Some(status) = status_opt {
                touched += tx
                    .prepare_cached("UPDATE files SET status = ?1, last_sync_at = ?2 WHERE file_id = ?3")?
                    .execute(params![status.as_str(), now, file_id])?;
            }
            if let Some(pin) = pin_opt {
                touched += tx
                    .prepare_cached("UPDATE files SET pin_state = ?1 WHERE file_id = ?2")?
                    .execute(params![pin.as_str(), file_id])?;
            }
        }
        tx.commit()?;
        Ok(touched)
    }
    /// §6.3.2: a snapshot node's version, applied to the row in one transaction (S1.5).
    /// The fill (the row is at 0) and the raise (the node is newer) set `current_version`
    /// in any status but `Trashing` and `Conflict`; a node still uploading is skipped and
    /// the snapshot request stays. Nothing else of the row changes here.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub fn apply_snapshot_version(
        &self,
        file_id: &str,
        node_version: i64,
        node_size: i64,
        node_is_uploading: impl Into<SnapshotNodeState>,
    ) -> Result<SnapshotVersion> {
        let node_is_uploading: SnapshotNodeState = node_is_uploading.into();
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        // Every item of a full list comes here, and nearly none has another version: a read, and no transaction.
        if Self::version_a_node_moves_conn(&conn, file_id, node_version)?.is_none() {
            return Ok(SnapshotVersion::Unchanged);
        }
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some(current) = Self::version_a_node_moves_conn(&tx, file_id, node_version)? else {
            return Ok(SnapshotVersion::Unchanged);
        };
        let fill = current == 0;
        let raise = !fill;
        if node_is_uploading.as_bool() {
            // The clear at the end of this tick then matches no row: the request stays.
            Self::request_resnapshot_conn(&tx)?;
            tx.commit()?;
            return Ok(SnapshotVersion::SkippedUploading);
        }
        let write_queued: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_queue WHERE file_id = ?1 AND write_id IS NOT NULL
                            AND kind IN ('upload_version', 'upload_file'))",
            params![file_id],
            |r| r.get(0),
        )?;
        // §6.3.2 sets `current_version` and the size, and writes `local_base_version` in
        // neither branch: it is the stale marker. On a row with a queued write the raise
        // changes `current_version` only: the size is that write's, and the object id and
        // `version_filled` stay.
        if write_queued {
            tx.execute(
                "UPDATE files SET current_version = ?2 WHERE file_id = ?1",
                params![file_id, node_version],
            )?;
        } else {
            tx.execute(
                "UPDATE files SET current_version = ?2, size_bytes = ?3 WHERE file_id = ?1",
                params![file_id, node_version, node_size],
            )?;
            if raise {
                // The snapshot carries no object version id; the old one is no longer current.
                tx.execute(
                    "UPDATE files SET current_object_version_id = NULL, version_filled = 0 WHERE file_id = ?1",
                    params![file_id],
                )?;
            }
        }
        let outcome = if fill {
            tx.execute(
                "UPDATE files SET version_filled = 1 WHERE file_id = ?1",
                params![file_id],
            )?;
            let resolved_ops = {
                let mut stmt = tx.prepare(
                    "SELECT op_id FROM operation_queue WHERE file_id = ?1 AND base_pending > 0 ORDER BY rowid",
                )?;
                let rows = stmt.query_map(params![file_id], |r| r.get::<_, String>(0))?;
                rows.collect::<Result<Vec<_>>>()?
            };
            tx.execute(
                "UPDATE operation_queue SET base_version = ?2, base_pending = 0
                 WHERE file_id = ?1 AND base_pending > 0",
                params![file_id, node_version],
            )?;
            SnapshotVersion::Filled { resolved_ops }
        } else {
            SnapshotVersion::Raised {
                old: current,
                new: node_version,
            }
        };
        record_file_change_conn(&tx, file_id, FpChangeKind::Modified, None)?;
        tx.commit()?;
        Ok(outcome)
    }
    /// The version the row of `file_id` holds, when a snapshot node of `node_version` fills it (0) or raises it. `None`:
    /// it does neither.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    fn version_a_node_moves_conn(conn: &Connection, file_id: &str, node_version: i64) -> Result<Option<i64>> {
        let row: Option<(String, i64)> = conn
            .prepare_cached("SELECT status, current_version FROM files WHERE file_id = ?1")?
            .query_row(params![file_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        // A Conflict row owns its transitions; a Trashing row is leaving.
        Ok(row
            .filter(|(status, _)| status != FileStatus::Trashing.as_str() && status != FileStatus::Conflict.as_str())
            .map(|(_, current)| current)
            .filter(|current| *current >= 0 && node_version > *current))
    }
    pub(super) fn sync_state_i64(conn: &Connection, key: &str) -> Result<Option<i64>> {
        conn.query_row(
            "SELECT CAST(value AS INTEGER) FROM sync_state WHERE key = ?1",
            params![key],
            |r| r.get(0),
        )
        .optional()
    }
    pub(super) fn set_sync_state_i64(conn: &Connection, key: &str, value: i64) -> Result<()> {
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value.to_string()],
        )?;
        Ok(())
    }
    /// dm-110: seconds a failed snapshot keeps the next one away: 1 min, doubling to 30 min.
    pub const SNAPSHOT_BACKOFF_MIN_SECS: i64 = 60;
    pub const SNAPSHOT_BACKOFF_MAX_SECS: i64 = 1800;
    /// dm-110: at most one snapshot per this many seconds for uploads waiting on their base.
    pub const BASE_PENDING_SNAPSHOT_EVERY_SECS: i64 = 600;
    /// dm-110: is a snapshot allowed at `now` (no failure back-off running)?
    pub fn snapshot_backoff_until(&self) -> Result<i64> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(Self::sync_state_i64(&conn, "snapshot_backoff_until")?.unwrap_or(0))
    }
    /// dm-110: does a failed snapshot's back-off hold the next one at `now`? An end further ahead than the longest wait
    /// was written by a clock that has since been set back: it is not believed.
    pub fn snapshot_is_held(&self, now: i64) -> Result<bool> {
        let until = self.snapshot_backoff_until()?;
        Ok(until > now && until <= now.saturating_add(Self::SNAPSHOT_BACKOFF_MAX_SECS))
    }
    /// dm-110: a snapshot failed at `now`: back off (doubling, from `retry_after` at least).
    /// Returns the seconds the next one waits.
    pub fn note_snapshot_failed(&self, now: i64, retry_after_secs: Option<i64>) -> Result<i64> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let prev = Self::sync_state_i64(&conn, "snapshot_backoff_step")?.unwrap_or(0);
        // Never below the first step: a step the first list's fast ladder left (2 s, 5 s) is not doubled from.
        let doubled = prev.saturating_mul(2).max(Self::SNAPSHOT_BACKOFF_MIN_SECS);
        let step = doubled.min(Self::SNAPSHOT_BACKOFF_MAX_SECS);
        let wait = step.max(retry_after_secs.unwrap_or(0));
        Self::set_sync_state_i64(&conn, "snapshot_backoff_step", step)?;
        Self::set_sync_state_i64(&conn, "snapshot_backoff_until", now.saturating_add(wait))?;
        Ok(wait)
    }
    /// 0.9.3: a full list starts now; its mark stays until the returned value is dropped.
    pub fn list_runs(&self) -> Result<ListRuns<'_>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Self::set_sync_state_i64(&conn, LIST_RUNS_KEY, 1)?;
        Ok(ListRuns(self))
    }
    /// 0.9.3: the person quits. A list the quit cuts short did not fail, which the next start reads from this note.
    /// A file, not a row: the quit may not wait for the write lock.
    pub(crate) fn note_quit(db: &std::path::Path) -> std::io::Result<()> {
        std::fs::write(quit_note(db), [])
    }
    /// 0.9.3, at the start of an engine run: when the last run's process died inside a full list, that list counts as a
    /// failed one, once. Its request is kept, so each start asked for it again at once. Returns the seconds the
    /// next list waits.
    pub fn note_list_never_ended(&self, now: i64) -> Result<Option<i64>> {
        let (left, quit) = {
            let conn = self.0.lock().expect("state_db mutex poisoned");
            // Taken at every start, so an old note never excuses a later crash.
            let quit = conn.path().is_some_and(|db| std::fs::remove_file(quit_note(db.as_ref())).is_ok());
            let left = conn.execute("DELETE FROM sync_state WHERE key = ?1", params![LIST_RUNS_KEY])? > 0;
            if left && quit {
                Self::trash_list_was_cut_conn(&conn)?;
            }
            (left, quit)
        };
        if !left || quit {
            return Ok(None);
        }
        self.note_snapshot_failed(now, None).map(Some)
    }
    /// Fix-all 2 (row 04-first-sync): the account's FIRST list failed at `now` because the line or the server did not
    /// answer. The next try waits the next rung of [`crate::first_list_retry::LADDER_SECS`] (2 s, 5 s, 10 s, 20 s, 40 s,
    /// then 60 s), with the jitter `jitter_permille` (0..=1000) picks, and never less than the server's `retry_after_secs`.
    /// The back-off is the one every snapshot honours (`snapshot_backoff_until`); a good snapshot clears it
    /// ([`Self::note_snapshot_ok`]). Returns the seconds the next try waits.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub fn note_first_list_failed(&self, now: i64, retry_after_secs: Option<i64>, jitter_permille: u32) -> Result<i64> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let prev = Self::sync_state_i64(&conn, "snapshot_backoff_step")?.unwrap_or(0);
        let step = crate::first_list_retry::next_step(prev);
        let wait = crate::first_list_retry::wait_secs(step, retry_after_secs, jitter_permille);
        Self::set_sync_state_i64(&conn, "snapshot_backoff_step", step)?;
        Self::set_sync_state_i64(&conn, "snapshot_backoff_until", now.saturating_add(wait))?;
        Ok(wait)
    }
    /// Nothing is waited for any more and the steps start over: a person pressed Try again, or a new engine run
    /// starts with no list. The time of the last good snapshot stays (it spaces the base-pending uploads' requests).
    pub fn reset_snapshot_backoff(&self) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "DELETE FROM sync_state WHERE key IN ('snapshot_backoff_step', 'snapshot_backoff_until')",
            [],
        )?;
        Ok(())
    }
    /// dm-110: a snapshot landed at `now`: clears the back-off, stamps the time.
    pub fn note_snapshot_ok(&self, now: i64) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "DELETE FROM sync_state WHERE key IN ('snapshot_backoff_step', 'snapshot_backoff_until')",
            [],
        )?;
        Self::set_sync_state_i64(&conn, "snapshot_last_ok_at", now)
    }
    /// Tests only: move the snapshot clock past the back-off and the 10-minute spacing (as if the time had passed).
    #[cfg(test)]
    pub fn rewind_snapshot_clock(&self) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "DELETE FROM sync_state WHERE key IN ('snapshot_backoff_step', 'snapshot_backoff_until', 'snapshot_last_ok_at')",
            [],
        )?;
        Ok(())
    }
    /// Tests only: the wait of a failed snapshot is over (as if its time had passed), and the step it was on stays: the
    /// next failure is the next rung of the ladder, not the first.
    #[cfg(test)]
    pub fn expire_snapshot_hold_for_test(&self) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Self::set_sync_state_i64(&conn, "snapshot_backoff_until", 0)
    }
    /// dm-110: may an upload waiting for its base ask for a snapshot at `now`? Once per 10 minutes.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub fn base_pending_snapshot_due(&self, now: i64) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let last = Self::sync_state_i64(&conn, "snapshot_last_ok_at")?.unwrap_or(0);
        Ok(now.saturating_sub(last) >= Self::BASE_PENDING_SNAPSHOT_EVERY_SECS)
    }
    /// dm-111: the account's own tree as the local mirror holds it, with the op cursor it is current to:
    /// `(cursor, rows)`, a row being `(file_id, path, parent_id, is_folder, size_bytes, remote_updated_at_secs)`.
    /// `None` when the mirror was never bootstrapped (no cursor): it says nothing about the tree then.
    /// Rows of other namespaces and a delete still pending (`trashing`) are left out.
    #[allow(clippy::type_complexity)]
    pub fn backup_tree_rows(&self) -> Result<Option<(i64, Vec<(String, String, Option<String>, bool, i64, i64)>)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let Some(cursor) = Self::sync_state_i64(&conn, Self::SYNC_CURSOR_KEY)? else {
            return Ok(None);
        };
        let mut stmt = conn.prepare(
            "SELECT file_id, path, parent_id, item_kind, size_bytes, remote_updated_at FROM files
             WHERE namespace = 'my_files' AND status != 'trashing' AND parent_id IS NOT NULL",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)? == "folder",
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>>>()?;
        Ok(Some((cursor, rows)))
    }
    /// An upload waits for a snapshot to learn its base (spec §6.3.3).
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub fn has_base_pending_uploads(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_queue WHERE base_pending > 0)",
            [],
            |r| r.get(0),
        )
    }
    /// After a successful snapshot: one more miss for every op still waiting for its base;
    /// at the 10th it parks `base_unknown` with its bytes (§6.3.3), through the same park
    /// statement the claim uses. Returns the ops it parked: `(op_id, file_id)`.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub fn note_snapshot_for_base_pending(&self, now: i64) -> Result<Vec<(String, Option<String>)>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE operation_queue SET base_pending = base_pending + 1 WHERE base_pending > 0",
            [],
        )?;
        let counted_out = {
            let mut stmt =
                tx.prepare("SELECT op_id, file_id FROM operation_queue WHERE base_pending >= ?1 ORDER BY rowid")?;
            let rows = stmt.query_map(params![BASE_PENDING_PARK_AT], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })?;
            rows.collect::<Result<Vec<_>>>()?
        };
        let mut parked = Vec::new();
        for (op_id, file_id) in counted_out {
            // No longer waiting, so no pass asks a snapshot for it any more.
            tx.execute(
                "UPDATE operation_queue SET base_pending = 0 WHERE op_id = ?1",
                params![op_id],
            )?;
            // A recorded completion is never parked (§8.6 rule 6).
            if park_unclaimed_conn(&tx, &op_id, ParkReason::BaseUnknown, now)? == 1 {
                if let Some(file_id) = file_id.as_deref() {
                    settle_status_after_park_conn(&tx, file_id)?;
                }
                parked.push((op_id, file_id));
            }
        }
        tx.commit()?;
        Ok(parked)
    }
    /// A content op, a landing or a restore touched the row: its version no longer came
    /// from a snapshot fill (spec §6.1, `version_filled`).
    #[cfg(target_os = "macos")]
    pub fn clear_version_filled(&self, file_id: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE files SET version_filled = 0 WHERE file_id = ?1",
            params![file_id],
        )?;
        Ok(())
    }
    /// Changes after `since_anchor`, ALL of them, with the anchor to persist
    /// afterwards. The daemon RPC adds paging on top of this (see
    /// [`Self::list_file_changes_paged`]); this all-at-once form is the unit
    /// level the change-log tests pin.
    ///
    /// Returns `(changes, Some(next_anchor))` — or `(vec![], Some(anchor))`
    /// unchanged when the caller is already up to date — and `None` (no rows)
    /// never happens for the default domain: a fresh, empty log reports an
    /// empty anchor. `next_anchor` moves only when changes were delivered.
    #[cfg(any(test, feature = "test-support"))]
    pub fn list_file_changes(&self, since_anchor: Option<&[u8]>) -> Result<Option<ChangePage>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let since: i64 = match since_anchor {
            None => 0,
            Some(bytes) => std::str::from_utf8(bytes)
                .ok()
                .and_then(|text| text.parse::<i64>().ok())
                .ok_or_else(|| {
                    rusqlite::Error::InvalidParameterName(
                        "fp sync anchor is not a recognisable cursor (expired)".into(),
                    )
                })?,
        };
        let tip: i64 = conn.query_row("SELECT COALESCE((SELECT MAX(seq) FROM fp_changes), 0)", [], |row| {
            row.get(0)
        })?;
        check_anchor_not_ahead(&conn, since, tip)?;
        if tip <= since {
            // Up to date: echo the caller's anchor and deliver nothing. A caller with no place starts from the list's
            // first number (the seeded anchor), never from nil, so its next question is on the same list. The anchor
            // must not move — a stable anchor on a no-op poll is what tells the system `moreComing: false` is honest.
            let anchor = match since_anchor {
                Some(bytes) => Some(bytes.to_vec()),
                None => conn
                    .query_row(
                        "SELECT last_anchor FROM fp_sync_anchor WHERE domain_id = '__default__'",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .optional()?
                    .map(anchor_bytes),
            };
            return Ok(Some((Vec::new(), anchor)));
        }
        let mut stmt = conn.prepare(
            "SELECT seq, file_id, kind, old_parent_id, new_parent_id, kept
             FROM fp_changes WHERE seq > ?1 ORDER BY seq ASC",
        )?;
        let changes = stmt
            .query_map(params![since], |row| {
                Ok(FileChange {
                    seq: row.get(0)?,
                    file_id: row.get(1)?,
                    kind: FpChangeKind::from_stored(&row.get::<_, String>(2)?, row.get(5)?),
                    old_parent_id: row.get(3)?,
                    new_parent_id: row.get(4)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let next_anchor = anchor_bytes(tip);
        Ok(Some((changes, Some(next_anchor))))
    }
    /// Paged variant of [`Self::list_file_changes`]: at most `limit` changes
    /// per call; `next_anchor` is `Some(next_cursor_bytes)` while MORE changes
    /// remain (resume token for the next page) and `None` when the batch
    /// completes the change window. The resume token IS the anchor: paging
    /// consumes the same monotonic cursor, so a client that stops mid-window
    /// resumes exactly where it stopped, and a client that never resumes
    /// cannot lose data (the anchor only advances when it re-polls from nil).
    pub fn list_file_changes_paged(&self, since_anchor: Option<&[u8]>, limit: usize) -> Result<Option<ChangePage>> {
        let limit = limit.max(1);
        let since = anchor_number(since_anchor)?;
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let tip_now: i64 = conn.query_row("SELECT COALESCE((SELECT MAX(seq) FROM fp_changes), 0)", [], |row| {
            row.get(0)
        })?;
        check_anchor_not_ahead(&conn, since, tip_now)?;
        let mut stmt = conn.prepare(
            "SELECT seq, file_id, kind, old_parent_id, new_parent_id, kept
             FROM fp_changes WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
        )?;
        let changes = stmt
            .query_map(params![since, limit as i64], |row| {
                Ok(FileChange {
                    seq: row.get(0)?,
                    file_id: row.get(1)?,
                    kind: FpChangeKind::from_stored(&row.get::<_, String>(2)?, row.get(5)?),
                    old_parent_id: row.get(3)?,
                    new_parent_id: row.get(4)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if changes.len() < limit {
            // Short page. It is a COMPLETED batch when it reaches the log tip
            // (or the tip is at/below the caller's cursor) — otherwise the
            // caller still needs a resume token to fetch the rest.
            let tip: i64 = conn.query_row("SELECT COALESCE((SELECT MAX(seq) FROM fp_changes), 0)", [], |row| {
                row.get(0)
            })?;
            let reached_tip = changes.last().map(|change| change.seq >= tip).unwrap_or(tip <= since);
            if reached_tip {
                // Up to date AND the batch ends here: the anchor is the log
                // tip — "you are now current as of tip". A question without a
                // place on a list that has counted no change yet goes on from
                // the list's first number; only a list with no anchor at all
                // reports None.
                let anchor = if tip > 0 {
                    Some(anchor_bytes(tip))
                } else if let Some(bytes) = since_anchor {
                    Some(bytes.to_vec())
                } else {
                    conn.query_row(
                        "SELECT last_anchor FROM fp_sync_anchor WHERE domain_id = '__default__'",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .optional()?
                    .map(anchor_bytes)
                };
                return Ok(Some((changes, anchor)));
            }
            let next = changes.last().map(|change| change.seq).unwrap_or(since);
            return Ok(Some((changes, Some(anchor_bytes(next)))));
        }
        // Full page: there may be more — resume from the last delivered seq.
        let next = changes.last().map(|change| change.seq).unwrap_or(since);
        Ok(Some((changes, Some(anchor_bytes(next)))))
    }
    /// The newest line that is gone or expired (0: none): only an anchor from it or later is good.
    fn fp_dropped_to(&self) -> Result<i64> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let line: Option<i64> = conn
            .prepare_cached("SELECT dropped_to FROM fp_sync_anchor WHERE domain_id = '__default__'")?
            .query_row([], |row| row.get(0))
            .optional()?;
        Ok(line.unwrap_or(0))
    }
    /// [`Self::list_file_changes_paged`] for the working set, the one question by which Finder follows the account. Where it
    /// asks from is how far it read: noted, so the sweep keeps what came after, and a start sees whether something waits. An
    /// anchor from before a dropped line is expired: only a new listing can tell what that line said.
    pub fn list_working_set_changes(&self, since_anchor: Option<&[u8]>, limit: usize) -> Result<Option<ChangePage>> {
        // Without an anchor the system starts over and lists every item itself. It goes on from the newest line that is
        // gone or expired: from before it, its next question would be expired again.
        let start_over = match since_anchor {
            Some(_) => None,
            None => Some(self.fp_dropped_to()?).filter(|line| *line > 0).map(anchor_bytes),
        };
        let since_anchor = since_anchor.or(start_over.as_deref());
        // Read first: a sweep between the two steps can only give "expired", never a hole.
        let page = self.list_file_changes_paged(since_anchor, limit)?;
        let since = anchor_number(since_anchor)?;
        if since < self.fp_dropped_to()? {
            return Err(rusqlite::Error::InvalidParameterName(
                "fp changes after this anchor are gone (expired)".into(),
            ));
        }
        // Only a note: one that cannot be written (a full disk, a lock) never takes the answer. An older place keeps
        // lines longer.
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let _ = conn
            .prepare_cached(
                "UPDATE fp_sync_anchor SET read_to = ?1 WHERE domain_id = '__default__' AND read_to IS NOT ?1",
            )
            .and_then(|mut note| note.execute(params![since]));
        Ok(page)
    }
    /// Whether the change log holds a line Finder has not asked past yet.
    pub fn finder_has_unread_changes(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT COALESCE((SELECT MAX(seq) FROM fp_changes), 0)
                    > COALESCE((SELECT read_to FROM fp_sync_anchor WHERE domain_id = '__default__'), 0)",
            [],
            |row| row.get(0),
        )
    }
    /// Every anchor handed out before now is expired: Finder lists again, once.
    pub fn finder_lists_anew(&self) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE fp_sync_anchor SET dropped_to = last_anchor WHERE domain_id = '__default__'",
            [],
        )?;
        Ok(())
    }
    /// Fix-all 2, item 12: the newest change in the working-set log (0: none). An edit that tells Finder takes it before
    /// it writes, and reads only what it logged after ([`Self::fp_signal_parents`]).
    #[cfg(any(target_os = "macos", test, feature = "test-support"))]
    pub fn fp_change_tip(&self) -> Result<i64> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row("SELECT COALESCE((SELECT MAX(seq) FROM fp_changes), 0)", [], |row| {
            row.get(0)
        })
    }
    /// Fix-all 2, item 12: the folders a working-set signal for `ids` concerns, each as the parent column names it
    /// (`None`: the top level, which Finder always holds): where each item is now, and the folder each of its latest
    /// MOVES (and deletes) left. A move names BOTH ends: the old parent is the folder whose listing shows the item
    /// until Finder is told, and a signal read from the new parent alone (what this used to read) was skipped for a
    /// move into a folder Finder never listed. Only a parent a writer KNEW is read from the log (a folder's id, or
    /// [`FP_LOG_TOP`] for the top level): the log's `None` also means "no parent known" (a new row is logged before its
    /// parent is written), and reading it as the top would tell Finder of every new row in a folder it never listed.
    /// An id with no row (a delete) names `None`: its change is always told.
    ///
    /// `since` is the log position the reading starts after: an edit passes the tip it took before it wrote (only its
    /// own moves are read), a tick passes 0 (the latest few of each item).
    #[cfg(any(target_os = "macos", test, feature = "test-support"))]
    pub fn fp_signal_parents(&self, ids: &[String], since: i64) -> Result<Vec<Option<String>>> {
        /// The latest changes of one item that are read: enough to hold a move and what followed it.
        const LATEST_PER_ITEM: i64 = 4;
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut row = conn.prepare_cached("SELECT parent_id FROM files WHERE file_id = ?1")?;
        let mut log = conn.prepare_cached(
            "SELECT old_parent_id FROM fp_changes
             WHERE file_id = ?1 AND seq > ?3 AND kind IN ('reparented', 'deleted') AND old_parent_id IS NOT NULL
             ORDER BY seq DESC LIMIT ?2",
        )?;
        let mut parents: Vec<Option<String>> = Vec::with_capacity(ids.len());
        for id in ids {
            parents.push(
                row.query_row(params![id], |r| r.get::<_, Option<String>>(0))
                    .optional()?
                    .flatten(),
            );
            for left in log.query_map(params![id, LATEST_PER_ITEM, since], |r| r.get::<_, String>(0))? {
                parents.push(Some(left?));
            }
        }
        Ok(parents)
    }
    /// dm-41: one `Modified` change for every cloud-only row that has no change in the log yet, so a
    /// replica that re-lists (or a fresh state.db) hears about the whole remote tree, not just what changed
    /// after its anchor. Idempotent: rows already in the log are skipped. Returns how many rows it wrote.
    #[cfg(any(target_os = "macos", test, feature = "test-support"))]
    pub fn record_first_listing_changes(&self) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let ids: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT file_id FROM files WHERE status = 'cloud_only'
                 AND file_id NOT IN (SELECT file_id FROM fp_changes)",
            )?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for id in &ids {
            record_file_change_conn(&tx, id, FpChangeKind::Modified, None)?;
        }
        tx.commit()?;
        Ok(ids.len())
    }
    /// Drop the change rows that are older than `before_epoch` and that Finder read past
    /// ([`Self::list_working_set_changes`]); one it has not read stays, up to [`UNREAD_LINES_KEPT`] of them. The newest
    /// line dropped is noted (`dropped_to`), so an anchor from before it is expired. NEVER touches `last_anchor`: the
    /// replica's cursor position must survive even after the changes it points past are gone.
    ///
    /// Asked after every signal: it reads the log from its oldest row to the first one that stays, never a line that was
    /// not read, and a long list (a row per item of the account after a first one) goes in parts, a part per signal.
    #[cfg(any(target_os = "macos", test, feature = "test-support"))]
    pub fn sweep_file_changes(&self, before_epoch: i64) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // First what needs no walk: a part per signal, and never past what was read. The age is looked at only below that.
        let below: Option<i64> = tx
            .prepare_cached(
                "SELECT MIN((SELECT id FROM fp_changes ORDER BY id LIMIT 1) + 20000,
                            MAX(COALESCE((SELECT read_to FROM fp_sync_anchor WHERE domain_id = '__default__'), 0) + 1,
                                (SELECT id FROM fp_changes ORDER BY id DESC LIMIT 1) - ?1))",
            )?
            .query_row(params![UNREAD_LINES_KEPT], |row| row.get(0))?;
        let newest_to_go: Option<i64> = tx
            .prepare_cached(
                "SELECT (SELECT id FROM fp_changes
                          WHERE id < MIN(?2, COALESCE((SELECT id FROM fp_changes
                                                        WHERE id < ?2 AND recorded_at >= ?1 ORDER BY id LIMIT 1),
                                                      9223372036854775807))
                          ORDER BY id DESC LIMIT 1)",
            )?
            .query_row(params![before_epoch, below], |row| row.get(0))?;
        let Some(newest_to_go) = newest_to_go else {
            return Ok(0);
        };
        let dropped = tx
            .prepare_cached("DELETE FROM fp_changes WHERE id <= ?1")?
            .execute(params![newest_to_go])?;
        tx.prepare_cached(
            "UPDATE fp_sync_anchor SET dropped_to = MAX(dropped_to, ?1) WHERE domain_id = '__default__'",
        )?
        .execute(params![newest_to_go])?;
        tx.commit()?;
        Ok(dropped)
    }
    /// The persistent anchor cursor (per domain; one default domain today).
    /// `currentSyncAnchor` is served from here after extension process death.
    pub fn fp_last_anchor(&self) -> Result<Option<Vec<u8>>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let value: Option<i64> = conn
            .query_row(
                "SELECT last_anchor FROM fp_sync_anchor WHERE domain_id = '__default__'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value.map(anchor_bytes))
    }
    /// Record the materialized containers the system reported. Idempotent; the
    /// full set is written each time the extension reports it.
    pub fn set_materialized_containers(&self, container_ids: &[String]) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.unchecked_transaction()?;
        tx.execute("DELETE FROM fp_materialized", [])?;
        for id in container_ids {
            tx.execute(
                "INSERT OR IGNORE INTO fp_materialized (container_id, updated_at) VALUES (?1, 0)",
                params![id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    pub fn materialized_containers(&self) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare("SELECT container_id FROM fp_materialized ORDER BY container_id ASC")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.collect()
    }
    /// Tasks 1888 + 2226 (spec D1-D4, D8, D14; I1-I4): the reconcile pass. Plans over the whole queue and applies the
    /// plan in transactions of at most [`RECONCILE_UNITS_PER_TX`] whole units, re-planning after each, until the plan
    /// has no unit left or a round applied nothing. Returns the first round's counts: the plan the dry run shows.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    /// `disk_has_file` says whether a sync-root-relative directory holds any file (D5); see [`tree_holds_a_file`].
    pub fn reconcile_held_queue(
        &self,
        opts: &crate::held_queue::Options,
        now: i64,
        disk_has_file: &dyn Fn(&str) -> bool,
    ) -> Result<crate::held_queue::Counts> {
        self.reconcile_in_batches(opts, now, RECONCILE_UNITS_PER_TX, disk_has_file, &mut |_, _| {})
    }
    /// The pass with its batch size, and `between` called after each committed batch (its 1-based number) while no
    /// lock is held: the tests' seam for a change made between two batches.
    pub fn reconcile_in_batches(
        &self,
        opts: &crate::held_queue::Options,
        now: i64,
        per_tx: usize,
        disk_has_file: &dyn Fn(&str) -> bool,
        between: &mut dyn FnMut(&StateDb, usize),
    ) -> Result<crate::held_queue::Counts> {
        let per_tx = per_tx.max(1);
        let mut first: Option<(usize, crate::held_queue::Counts)> = None;
        let mut batch = 0;
        loop {
            let applied = {
                let mut conn = self.0.lock().expect("state_db mutex poisoned");
                let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let (units, counts) = reconcile_plan_conn(&tx, opts, disk_has_file)?;
                let rounds_allowed = first.get_or_insert((units.len(), counts)).0 / per_tx + 2;
                // Every unit removes its own cause, so the plan shrinks each round; a plan that does not is a bug, and
                // the pass stops rather than loop.
                if batch >= rounds_allowed {
                    return Err(rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISUSE),
                        Some("reconcile: the plan did not shrink".into()),
                    ));
                }
                let take = units.len().min(per_tx);
                for unit in &units[..take] {
                    apply_reconcile_unit_conn(&tx, unit, now)?;
                }
                tx.commit()?;
                take
            };
            if applied == 0 {
                break;
            }
            batch += 1;
            between(self, batch);
        }
        Ok(first.map(|(_, counts)| counts).unwrap_or_default())
    }
    /// Spec D14: the plan's counts, from one read transaction; writes nothing.
    #[cfg(any(test, feature = "test-support"))]
    pub fn reconcile_dry_run(
        &self,
        opts: &crate::held_queue::Options,
        disk_has_file: &dyn Fn(&str) -> bool,
    ) -> Result<crate::held_queue::Counts> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;
        let (_, counts) = reconcile_plan_conn(&tx, opts, disk_has_file)?;
        tx.rollback()?;
        Ok(counts)
    }
    /// Engine start: no runner survives a restart, so every claim is cleared (S3), and
    /// aliases older than [`ALIAS_MAX_AGE_SECS`] are swept (§7.1).
    /// It also lists the journalled payloads marked released that nothing references any more,
    /// for the caller to unlink (S6).
    pub fn engine_start_repair(&self) -> Result<EngineStartRepair> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        // Spec 2026-10-10 §15 question 3: an engine that starts takes Finder writes again, whatever a stopped
        // sign-out left closed. A statement of its own, before the repair's transaction: a repair that fails rolls
        // back only its own work, and the runner serves Finder writes after a failed repair too.
        conn.execute(
            "DELETE FROM sync_state WHERE key = ?1",
            params![FINDER_ACCEPTS_CLOSED_KEY],
        )?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // 0.9.4 (0.9.5: on a Mac too): the request of a trash that was being sent may have reached the server, its answer
        // never written: it counts as tried, so an undo does not take it for one that was never sent (`trash_fold.rs`).
        tx.execute(
            "UPDATE operation_queue SET attempts = MAX(attempts, 1), last_error = NULLIF(last_error, ?1)
              WHERE claim_id IS NOT NULL AND kind = 'trash_file'",
            params![NO_CONNECTION],
        )?;
        // 0.9.5: nor is a create that was being sent refused any more, whatever the try before it was told: the server may
        // have the item by now, so a delete of it waits until the create was asked again (`drop_never_sent_conn`).
        tx.execute(
            "UPDATE operation_queue SET last_error = NULL, last_error_class = NULL
              WHERE claim_id IS NOT NULL AND kind IN ('upload_version', 'upload_file', 'create_folder')
                AND last_error IN ('quota_exceeded', 'account_refused')",
            [],
        )?;
        let claims_cleared = tx.execute(
            "UPDATE operation_queue SET claim_id = NULL, claimed_at = NULL WHERE claim_id IS NOT NULL",
            [],
        )?;
        // 0.9.8: what waited for the line is tried at once: the line is another one by now, or it fails once and waits again. Its count stays.
        let now = now_secs();
        tx.execute(
            "UPDATE operation_queue SET next_retry_at = ?1
              WHERE next_retry_at > ?1 AND attempts > 0 AND attempts < max_attempts AND paused_reason IS NULL
                AND last_error IN (?2, ?3)",
            params![now, WAITS_FOR_LINE, NO_CONNECTION],
        )?;
        if cfg!(target_os = "macos") {
            super::local_moves::resume_paused_renames_conn(&tx, now_secs())?;
        }
        settling::shorten_waits_conn(&tx, now_secs())?;
        // §7.1: an alias is kept 30 days; the daily sweep is the runner's.
        tx.execute(
            "DELETE FROM id_aliases WHERE created_at < ?1",
            params![now_secs() - ALIAS_MAX_AGE_SECS],
        )?;
        // 0.9.4: on every system: an operation's end marks its copy released everywhere, and a stop before the unlink left
        // it, plaintext, for good. Not one the sync folder's own place is still served from (`place_writes`, Windows).
        let released_payloads = {
            let mut stmt = tx.prepare(
                "SELECT path FROM staged_payloads
                 WHERE completed = 1
                   AND path NOT IN (SELECT payload_path FROM operation_queue WHERE payload_path IS NOT NULL)
                   AND path NOT IN (SELECT payload_path FROM upload_resume)
                   AND path NOT IN (SELECT payload_path FROM upload_finalizations)
                   AND path NOT IN (SELECT payload_path FROM place_writes)
                 ORDER BY path",
            )?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>>>()?
        };
        // §6.3.2: a server-known file row at version 0 asks for a snapshot to learn its
        // version. A provisional row (its create is queued) has no server version yet. A
        // malformed metadata row must not fail the start, so it is read as no create.
        #[cfg(target_os = "macos")]
        let resnapshot_requested = {
            let version_zero: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM files f
                  WHERE f.current_version = 0 AND f.item_kind = 'file' AND +f.namespace = 'my_files'
                    AND +f.status != 'trashing'
                    AND NOT EXISTS (SELECT 1 FROM operation_queue q
                                    WHERE q.file_id = f.file_id
                                      AND CASE WHEN json_valid(q.metadata_json)
                                               THEN json_extract(q.metadata_json, '$.operation')
                                          END = 'create_file'))",
                [],
                |r| r.get(0),
            )?;
            if version_zero {
                Self::request_resnapshot_conn(&tx)?;
            }
            version_zero
        };
        #[cfg(not(target_os = "macos"))]
        let resnapshot_requested = false;
        tx.commit()?;
        drop(conn);
        // Of its own: a failure here must not undo the repair above.
        if cfg!(target_os = "macos")
            && let Err(error) = self.put_back_given_up_renames()
        {
            tracing::warn!(%error, "a refused rename or move could not be put back at the start");
        }
        Ok(EngineStartRepair {
            claims_cleared,
            released_payloads,
            resnapshot_requested,
        })
    }
    /// §10.2–§10.3: every upload an earlier build queued gets a write id and is marked
    /// earlier-build; its base is left as it is. First (m-4c) the held columns of its file
    /// are cleared: a re-upgrade must not revive a token the system no longer holds.
    /// Nothing else changes: a pause, the attempts and the staged copy's path stay as they are.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub fn mark_earlier_build_uploads(&self) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE files SET held_write_id = NULL, held_base = NULL, held_version = NULL, held_object_version_id = NULL
             WHERE file_id IN (SELECT file_id FROM operation_queue
                               WHERE write_id IS NULL AND file_id IS NOT NULL
                                 AND kind IN ('upload_version', 'upload_file'))",
            [],
        )?;
        let ops: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT op_id FROM operation_queue
                 WHERE write_id IS NULL AND kind IN ('upload_version', 'upload_file') ORDER BY rowid",
            )?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>>>()?
        };
        for op_id in &ops {
            tx.execute(
                "UPDATE operation_queue SET write_id = ?2, write_origin = ?3 WHERE op_id = ?1",
                params![
                    op_id,
                    crate::write_token::mint_write_id(),
                    WriteOrigin::EarlierBuild.as_str()
                ],
            )?;
        }
        tx.commit()?;
        Ok(ops.len())
    }
}

/// The most lines that wait for a Finder that does not ask (turned off in System Settings). Past this the oldest go, and
/// Finder lists again when it is back.
#[cfg(any(target_os = "macos", test, feature = "test-support"))]
const UNREAD_LINES_KEPT: i64 = 100_000;

/// The number an anchor stands for; none is the beginning of the log.
fn anchor_number(since_anchor: Option<&[u8]>) -> Result<i64> {
    match since_anchor {
        None => Ok(0),
        Some(bytes) => std::str::from_utf8(bytes)
            .ok()
            .and_then(|text| text.parse::<i64>().ok())
            .ok_or_else(|| {
                rusqlite::Error::InvalidParameterName("fp sync anchor is not a recognisable cursor (expired)".into())
            }),
    }
}

/// dm-41: an anchor ahead of everything this database ever issued came from another database (a replica left
/// over from 0.8.x, or a state.db made fresh): answer "sync anchor expired" so the system lists again. The
/// high-water mark is the larger of the log tip and the persistent cursor, so a swept log never expires a
/// current anchor. An anchor from before the number this list began at is of an earlier list: the same answer.
fn check_anchor_not_ahead(conn: &rusqlite::Connection, since: i64, tip: i64) -> Result<()> {
    let (cursor, starts_at): (i64, i64) = conn
        .query_row(
            "SELECT last_anchor, starts_at FROM fp_sync_anchor WHERE domain_id = '__default__'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .unwrap_or((0, 0));
    if since > 0 && since < starts_at {
        return Err(rusqlite::Error::InvalidParameterName(
            "fp sync anchor is of an earlier list (expired)".into(),
        ));
    }
    if since > tip.max(cursor) {
        return Err(rusqlite::Error::InvalidParameterName(
            "fp sync anchor is ahead of this database (expired)".into(),
        ));
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
mod resnapshot_served_tests {
    use super::*;

    /// dm-52: the request seen after the list arrived is cleared once it is applied (no second bootstrap);
    /// one made during the apply raises the counter past it and survives.
    #[test]
    fn a_request_during_the_listing_is_served_and_one_during_apply_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        // Tick start: nothing pending. The request lands during the listing.
        assert_eq!(db.peek_resnapshot_request().unwrap(), None);
        db.request_resnapshot().unwrap();
        // After the fetch, before the ingest: this list serves it.
        let served = db.peek_resnapshot_request().unwrap().unwrap();
        // A second request during the apply.
        db.request_resnapshot().unwrap();
        db.clear_resnapshot_request(served).unwrap();
        assert!(
            db.peek_resnapshot_request().unwrap().is_some(),
            "a request made during apply survives"
        );

        // Without one during apply, the clear leaves nothing: no second bootstrap.
        let db2 = StateDb::open(dir.path().join("state2.db")).unwrap();
        db2.request_resnapshot().unwrap();
        let served = db2.peek_resnapshot_request().unwrap().unwrap();
        db2.clear_resnapshot_request(served).unwrap();
        assert_eq!(db2.peek_resnapshot_request().unwrap(), None);
    }
}

/// dm-110/dm-111: the rules that keep the engine from fetching the whole `/sync/snapshot` again and again.
#[cfg(test)]
mod resnapshot_rules_tests {
    use super::super::*;

    fn db() -> (tempfile::TempDir, StateDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        (dir, db)
    }

    /// A base-pending upload asks for at most one snapshot per 10 minutes: due at first, not for 10 minutes after
    /// one landed, due again at the 10th.
    #[test]
    fn resnapshot_base_pending_asks_at_most_once_per_ten_minutes() {
        let (_d, db) = db();
        assert!(db.base_pending_snapshot_due(1_000).unwrap(), "never snapshotted: due");
        db.note_snapshot_ok(1_000).unwrap();
        assert!(!db.base_pending_snapshot_due(1_001).unwrap());
        assert!(!db.base_pending_snapshot_due(1_000 + 599).unwrap());
        assert!(db.base_pending_snapshot_due(1_000 + 600).unwrap());
    }

    /// A failed snapshot backs the next one off, doubling from 1 minute to 30 minutes; a good one clears it.
    #[test]
    fn resnapshot_failure_backs_off_doubling_from_one_to_thirty_minutes() {
        let (_d, db) = db();
        let mut waits = Vec::new();
        for i in 0..7 {
            let now = 10_000 + i;
            let wait = db.note_snapshot_failed(now, None).unwrap();
            assert_eq!(db.snapshot_backoff_until().unwrap(), now + wait);
            waits.push(wait);
        }
        assert_eq!(waits, vec![60, 120, 240, 480, 960, 1800, 1800]);
        db.note_snapshot_ok(20_000).unwrap();
        assert_eq!(
            db.snapshot_backoff_until().unwrap(),
            0,
            "a good snapshot clears the back-off"
        );
        assert_eq!(
            db.note_snapshot_failed(30_000, None).unwrap(),
            60,
            "and the steps start over"
        );
    }

    /// A 429's Retry-After is honoured: the wait is never shorter than it (even when longer than the step).
    #[test]
    fn resnapshot_429_retry_after_is_honoured() {
        let (_d, db) = db();
        assert_eq!(db.note_snapshot_failed(5_000, Some(900)).unwrap(), 900);
        assert_eq!(db.snapshot_backoff_until().unwrap(), 5_900);
        // A short Retry-After does not shorten the doubled step (120 s next).
        assert_eq!(db.note_snapshot_failed(6_000, Some(30)).unwrap(), 120);
    }

    /// dm-111: the backup pass's tree comes from the mirror: nothing before the first bootstrap, then the rows with
    /// the cursor they are current to.
    #[test]
    fn resnapshot_backup_tree_rows_come_from_the_local_mirror() {
        let (_d, db) = db();
        assert!(db.backup_tree_rows().unwrap().is_none(), "never bootstrapped: no tree");
        db.set_sync_cursor(42).unwrap();
        let folder = FileEntry {
            file_id: "f0000000-0000-4000-8000-000000000001".into(),
            path: "Backups/dev".into(),
            status: FileStatus::CloudOnly,
            size_bytes: 0,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 7,
            parent_id: Some("f0000000-0000-4000-8000-000000000000".into()),
            item_kind: ItemKind::Folder,
        };
        db.upsert_file_with_contract(&folder, |c| {
            c.parent_id = folder.parent_id.clone();
            c.item_kind = ItemKind::Folder;
        })
        .unwrap();
        let (cursor, rows) = db.backup_tree_rows().unwrap().unwrap();
        assert_eq!(cursor, 42);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1, "Backups/dev");
        assert!(rows[0].3, "a folder");
    }
}
