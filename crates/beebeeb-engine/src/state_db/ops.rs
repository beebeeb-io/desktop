//! The operation queue: enqueue, claim, attempts, pauses, upload resume and aliases (split out of `state_db.rs`).

use super::local_moves::MoveOut;
use super::*;

/// The staged copy a held write serves: `(op_id, write_id, payload_path, parked, sealed)`.
pub type FetchSource = (String, String, String, bool, bool);

impl StateDb {
    pub fn enqueue_operation(&self, op: &PendingOperation) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        insert_operation_conn(&conn, op)
    }
    pub fn list_due_operations(&self, now: i64) -> Result<Vec<PendingOperation>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&format!(
            "SELECT op_id, kind, file_id, parent_id, target_path, metadata_json, payload_path,
                    base_version, base_object_version_id, attempts, max_attempts, next_retry_at,
                    last_error, backup_source_key, created_at, updated_at
             FROM operation_queue
             WHERE next_retry_at <= ?1 AND attempts < max_attempts AND paused_reason IS NULL
             {DUE_PARENT_GATE_SQL}
             {DUE_ORDER_SQL}"
        ))?;
        let rows = stmt.query_map(params![now], |row| {
            Ok(PendingOperation {
                op_id: row.get(0)?,
                kind: OperationKind::from_str(&row.get::<_, String>(1)?),
                file_id: row.get(2)?,
                parent_id: row.get(3)?,
                target_path: row.get(4)?,
                metadata_json: row.get(5)?,
                payload_path: row.get(6)?,
                base_version: row.get(7)?,
                base_object_version_id: row.get(8)?,
                attempts: row.get(9)?,
                max_attempts: row.get(10)?,
                next_retry_at: row.get(11)?,
                last_error: row.get(12)?,
                backup_source_key: row.get(13)?,
                created_at: row.get(14)?,
                updated_at: row.get(15)?,
            })
        })?;
        rows.collect()
    }
    /// Whether anything is queued at all (due, waiting, paused or parked). Reads one row.
    pub fn anything_queued(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row("SELECT EXISTS(SELECT 1 FROM operation_queue)", [], |row| row.get(0))
    }
    /// Whether anything is queued (due, waiting, paused or parked) for the item `id`, for an item in the folder `id`, or
    /// into that folder. The folder is matched by path, as the removals match it.
    pub fn has_queued_change_at(&self, id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let own: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_queue WHERE file_id = ?1)",
            params![id],
            |row| row.get(0),
        )?;
        if own {
            return Ok(true);
        }
        let folder: Option<String> = conn
            .query_row(
                "SELECT trim(path, '/') FROM files WHERE file_id = ?1 AND item_kind = 'folder'",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(folder) = folder else {
            return Ok(false);
        };
        conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM operation_queue AS op
                WHERE op.parent_id = ?1
                   OR EXISTS(SELECT 1 FROM files AS f
                             WHERE f.file_id IN (op.file_id, op.parent_id) AND ?2 != ''
                               AND substr(ltrim(f.path, '/'), 1, length(?2) + 1) = ?2 || '/'))",
            params![id, folder],
            |row| row.get(0),
        )
    }
    /// The id of every queued op, due or not.
    pub fn operation_ids(&self) -> Result<HashSet<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare("SELECT op_id FROM operation_queue")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.collect()
    }
    /// The ops queued since `known` was read, oldest first. A new row always gets a rowid above every row there is, so
    /// the rows are read from the newest back to the first known one: the cost is the new rows, not the queue, and a
    /// rowid used a second time (the newest row went) hides nothing.
    pub fn operations_queued_since(&self, known: &HashSet<String>) -> Result<Vec<PendingOperation>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&format!(
            "SELECT {PENDING_OPERATION_COLUMNS} FROM operation_queue ORDER BY rowid DESC"
        ))?;
        let mut rows = stmt.query([])?;
        let mut new = Vec::new();
        while let Some(row) = rows.next()? {
            let op = pending_operation_from_row(row)?;
            if known.contains(&op.op_id) {
                break;
            }
            new.push(op);
        }
        new.reverse();
        Ok(new)
    }
    /// Return operations that need user-visible review. This is broader
    /// than the retry worker's "due now" view: terminal failures whose
    /// attempts hit max_attempts must still appear in the conflict/version
    /// center instead of disappearing from the UI.
    pub fn list_review_operations(&self) -> Result<Vec<PendingOperation>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT op_id, kind, file_id, parent_id, target_path, metadata_json, payload_path,
                    base_version, base_object_version_id, attempts, max_attempts, next_retry_at,
                    last_error, backup_source_key, created_at, updated_at
             FROM operation_queue
             WHERE last_error IS NOT NULL
                OR kind IN ('upload_version', 'restore_version')
             ORDER BY updated_at DESC, created_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(PendingOperation {
                op_id: row.get(0)?,
                kind: OperationKind::from_str(&row.get::<_, String>(1)?),
                file_id: row.get(2)?,
                parent_id: row.get(3)?,
                target_path: row.get(4)?,
                metadata_json: row.get(5)?,
                payload_path: row.get(6)?,
                base_version: row.get(7)?,
                base_object_version_id: row.get(8)?,
                attempts: row.get(9)?,
                max_attempts: row.get(10)?,
                next_retry_at: row.get(11)?,
                last_error: row.get(12)?,
                backup_source_key: row.get(13)?,
                created_at: row.get(14)?,
                updated_at: row.get(15)?,
            })
        })?;
        rows.collect()
    }
    /// Delete every queued operation tagged with the given backup origin
    /// `source_key` (task 0811). Called when a known-folder backup is disabled:
    /// it stops that folder's pending uploads immediately AND prevents them from
    /// resuming on the next boot (they no longer exist in the durable queue).
    ///
    /// Surgical by design: rows with a `NULL` `backup_source_key` (every normal,
    /// user-initiated op) and rows tagged with a DIFFERENT folder's key are never
    /// touched. Returns the number of rows deleted (for the disable log).
    pub fn purge_backup_source_ops(&self, source_key: &str) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;
        let deleted = tx.execute(
            "DELETE FROM operation_queue WHERE backup_source_key = ?1",
            params![source_key],
        )?;
        drop_orphaned_upload_resumes(&tx)?;
        tx.commit()?;
        Ok(deleted)
    }
    /// A finalization row as the landing journals it, with the op and its resume row gone.
    /// Production writes it inside the landing (`apply_landing`); tests set up states with this.
    #[cfg(any(test, feature = "test-support"))]
    pub fn put_upload_finalization(&self, pending: &UploadFinalization) -> Result<()> {
        let mut conn = self.0.lock().unwrap();
        let tx = conn.transaction()?;
        insert_upload_finalization_conn(&tx, pending)?;
        tx.execute("DELETE FROM operation_queue WHERE op_id=?1", params![pending.op_id])?;
        tx.execute("DELETE FROM upload_resume WHERE op_id=?1", params![pending.op_id])?;
        tx.commit()
    }
    pub fn upload_finalizations(&self) -> Result<Vec<UploadFinalization>> {
        let conn = self.0.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT op_id,local_file_id,server_file_id,target_path,payload_path,stamped,review FROM upload_finalizations",
        )?;
        stmt.query_map([], |r| {
            Ok(UploadFinalization {
                op_id: r.get(0)?,
                local_file_id: r.get(1)?,
                server_file_id: r.get(2)?,
                target_path: r.get(3)?,
                payload_path: r.get(4)?,
                stamped: r.get(5)?,
                review: r.get(6)?,
            })
        })?
        .collect()
    }
    #[cfg(any(target_os = "windows", target_os = "macos", test, feature = "test-support"))]
    pub fn mark_upload_finalization_stamped(&self, op_id: &str) -> Result<()> {
        self.0.lock().unwrap().execute(
            "UPDATE upload_finalizations SET stamped=1 WHERE op_id=?1",
            params![op_id],
        )?;
        Ok(())
    }
    /// Task 2270 (spec R2): hold the row for review with a reason label, at `at` (Unix seconds). It is not retried
    /// on every tick after this; the tray counts it as `not_marked_synced`.
    #[cfg(any(target_os = "windows", target_os = "macos", test, feature = "test-support"))]
    pub fn mark_upload_finalization_review(&self, op_id: &str, reason: &str, at: i64) -> Result<()> {
        self.0.lock().unwrap().execute(
            "UPDATE upload_finalizations SET review=?2, review_at=?3 WHERE op_id=?1",
            params![op_id, reason, at],
        )?;
        Ok(())
    }
    /// Task 2270 (spec F8, self-review of #195): a row in review that meets a transient error leaves review, so the
    /// next tick tries it again and the tray stops counting it.
    #[cfg(target_os = "windows")]
    pub fn clear_upload_finalization_review(&self, op_id: &str) -> Result<()> {
        self.0.lock().unwrap().execute(
            "UPDATE upload_finalizations SET review=NULL, review_at=NULL WHERE op_id=?1",
            params![op_id],
        )?;
        Ok(())
    }
    #[cfg(any(target_os = "windows", target_os = "macos", test, feature = "test-support"))]
    pub fn forget_upload_finalization(&self, op_id: &str) -> Result<()> {
        self.0.lock().unwrap().execute(
            "DELETE FROM upload_finalizations WHERE op_id=?1 AND stamped=1",
            params![op_id],
        )?;
        Ok(())
    }
    /// Spec 2026-10-10 §6.2: every live waiting change with `attempts + 2 < max_attempts` is made due now, once;
    /// `attempts` unchanged. Parked, paused, hydrates, pins and completed uploads are not touched.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub fn make_due_for_send_phase(&self, now: i64) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE operation_queue SET next_retry_at = ?1
             WHERE kind NOT IN ('hydrate_file', 'pin_tree')
               AND attempts + 2 < max_attempts
               AND paused_reason IS NULL
               AND op_id NOT IN (SELECT op_id FROM upload_resume WHERE completed_version IS NOT NULL)",
            params![now],
        )
    }
    /// Unguarded; the runner records an attempt with [`Self::record_attempt_claimed`]
    /// (spec §8.7 S2). Kept for tests that set up queue states.
    #[cfg(any(test, feature = "test-support"))]
    pub fn record_operation_attempt(
        &self,
        op_id: &str,
        attempts: i64,
        next_retry_at: i64,
        last_error: Option<&str>,
    ) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE operation_queue
             SET attempts = ?2,
                 next_retry_at = ?3,
                 last_error = ?4,
                 last_error_class = NULL,
                 paused_reason = NULL,
                 updated_at = ?3
             WHERE op_id = ?1",
            params![op_id, attempts, next_retry_at, last_error],
        )?;
        Ok(())
    }
    /// Lead ruling F9 (spec 2026-10-06 R8): make every operation paused because the server refused the session
    /// (`auth`) due again at `now`, keeping its attempts. Operations paused for any other reason stay paused. Returns how
    /// many were resumed.
    pub fn resume_operations_paused_for_auth(&self, now: i64) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE operation_queue
             SET paused_reason = NULL,
                 next_retry_at = ?1,
                 updated_at = ?1
             WHERE paused_reason = ?2",
            params![now, OperationPauseReason::Auth.as_str()],
        )
    }
    /// Lead ruling, F9 review I-1 (spec 2026-10-06 R8, §5.6): the vault key this Mac kept is no longer the account's,
    /// so every operation paused for `auth` (queued with names encrypted under that key) is paused for `key_replaced`
    /// instead: kept, never sent, and never made due by [`Self::resume_operations_paused_for_auth`]. Operations paused
    /// for any other reason are untouched. Returns how many were re-marked. A Mac's re-sign-in path holds them; on
    /// Windows and Linux the engine's key check does, when a queued name does not open under the session's key (spec
    /// D12, task 1888).
    pub fn hold_operations_paused_for_auth_as_key_replaced(&self, now: i64) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE operation_queue
             SET paused_reason = ?2,
                 updated_at = ?1
             WHERE paused_reason = ?3",
            params![
                now,
                OperationPauseReason::KeyReplaced.as_str(),
                OperationPauseReason::Auth.as_str()
            ],
        )
    }
    /// Spec D12 (task 1888): every operation paused for `auth`, for the key check before a resume (Windows and Linux).
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn operations_paused_for_auth(&self) -> Result<Vec<PendingOperation>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&format!(
            "SELECT {PENDING_OPERATION_COLUMNS} FROM operation_queue WHERE paused_reason = ?1 ORDER BY rowid"
        ))?;
        let rows = stmt.query_map(params![OperationPauseReason::Auth.as_str()], pending_operation_from_row)?;
        rows.collect()
    }
    /// Unguarded; the runner records a pause with [`Self::record_pause_claimed`]
    /// (spec §8.7 S2). Kept for tests that set up queue states.
    #[cfg(any(test, feature = "test-support"))]
    pub fn record_operation_pause(
        &self,
        op_id: &str,
        reason: OperationPauseReason,
        last_error: Option<&str>,
        now: i64,
    ) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE operation_queue
             SET paused_reason = ?2,
                 last_error_class = ?2,
                 last_error = ?3,
                 updated_at = ?4
             WHERE op_id = ?1",
            params![op_id, reason.as_str(), last_error.map(redact_diagnostic_error), now],
        )?;
        Ok(())
    }
    /// True while a `TrashFile` operation for `file_id` is still in the queue,
    /// whatever its retry state (due, backing off, paused, or out of attempts).
    /// A queued trash means the user deleted the item; the `files` row stays in
    /// place until the server trash converges, so the row alone does not say so
    /// (task 1684 fix round: the write-dedup guard needs this).
    pub fn has_pending_trash(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let found: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM operation_queue WHERE file_id = ?1 AND kind = 'trash_file' LIMIT 1",
                params![file_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }
    /// 0.9.4: whether the `TrashFile` operation of `file_id` is being sent now: too late to take it out of the queue.
    pub(crate) fn trash_is_being_sent(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_queue
                           WHERE file_id = ?1 AND kind = 'trash_file' AND claim_id IS NOT NULL)",
            params![file_id],
            |row| row.get(0),
        )
    }
    /// 0.9.3: whether a `TrashFile` operation for `file_id` is still to be sent: queued, backing off or waiting for a
    /// sign-in, and not out of attempts. Any other pause (the server refused it) does not end by itself.
    pub fn has_waiting_trash(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_queue
                           WHERE file_id = ?1 AND kind = 'trash_file' AND attempts < max_attempts
                             AND (paused_reason IS NULL OR paused_reason = 'auth'))",
            params![file_id],
            |row| row.get(0),
        )
    }
    /// 0.9.3: whether a sync-folder upload of `file_id` is still to be sent: its next one waits behind it. 0.9.4: also one
    /// that is paused, whatever for: it keeps its staged copy and its pause, and the newer bytes stay at the file's place
    /// and go up after it. Not one that is parked or out of tries: nothing sends that by itself.
    pub fn has_waiting_upload(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_queue
                           WHERE file_id = ?1 AND write_id IS NULL AND kind IN ('upload_version', 'upload_file')
                             AND (attempts < max_attempts OR paused_reason IS NOT NULL))",
            params![file_id],
            |row| row.get(0),
        )
    }
    /// One queued operation as it is now, or `None` once it is gone.
    pub fn get_operation(&self, op_id: &str) -> Result<Option<PendingOperation>> {
        if let Some(copy) = self.unfinished_copy_as_operation(op_id)? {
            return Ok(Some(copy));
        }
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            &format!("SELECT {PENDING_OPERATION_COLUMNS} FROM operation_queue WHERE op_id = ?1"),
            params![op_id],
            pending_operation_from_row,
        )
        .optional()
    }
    /// Every queued operation for `file_id`, in queue order, whatever its
    /// retry state. The landing reads a file's later ops inside its transaction.
    pub fn list_operations_for_file(&self, file_id: &str) -> Result<Vec<PendingOperation>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&format!(
            "SELECT {PENDING_OPERATION_COLUMNS} FROM operation_queue
             WHERE file_id = ?1
             {DUE_ORDER_SQL}"
        ))?;
        let rows = stmt.query_map(params![file_id], pending_operation_from_row)?;
        rows.collect()
    }
    /// The item of the waiting trash `op_id` goes to the Trash, so its renames and moves that wait for the item's key, which
    /// a trash does not need, have nothing left to do: they leave the queue, and the trash goes at the next step. Not
    /// while a new file is, or is to come, at a place they took the item from (`free`: nothing is there): that is a save
    /// whose steps go together. Nor while that place is not known by its path alone, or the item's own create waits.
    /// Returns how many.
    pub fn drop_renames_without_key(&self, op_id: &str, free: &dyn Fn(&str) -> bool) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let item: Option<String> = tx
            .query_row(
                "SELECT file_id FROM operation_queue
                 WHERE op_id = ?1 AND kind = 'trash_file' AND claim_id IS NULL AND paused_reason IS NULL
                   AND file_id IS NOT NULL",
                params![op_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(item) = item else {
            return Ok(0);
        };
        let waiting: Vec<(String, Option<String>)> = tx
            .prepare(&format!(
                "SELECT op_id, CASE WHEN json_type(metadata_json, '$.vacated_line') IS NULL
                                    THEN TRIM(json_extract(metadata_json, '$.vacated_path'), '/') END
                 FROM operation_queue
                 WHERE file_id = ?1 AND last_error = '{WAITS_FOR_ITEM_KEY}' AND {PENDING_LOCAL_RENAME_SQL}"
            ))?
            .query_map(params![item], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_>>()?;
        if waiting.is_empty() {
            return Ok(0);
        }
        const CREATES_FILE: &str = "kind IN ('upload_version', 'upload_file')
             AND CASE WHEN json_valid(metadata_json) THEN json_extract(metadata_json, '$.operation') END = 'create_file'";
        for (_, vacated) in &waiting {
            let taken: bool = match vacated.as_deref() {
                Some(vacated) if free(vacated) => tx.query_row(
                    &format!(
                        "SELECT EXISTS(SELECT 1 FROM operation_queue
                                        WHERE (file_id = ?1 AND (kind = 'create_folder' OR ({CREATES_FILE})))
                                           OR ({CREATES_FILE} AND TRIM(target_path, '/') = ?2 COLLATE NOCASE))"
                    ),
                    params![item, vacated],
                    |row| row.get(0),
                )?,
                _ => true,
            };
            if taken {
                return Ok(0);
            }
        }
        for (rename, _) in &waiting {
            tx.execute("DELETE FROM operation_queue WHERE op_id = ?1", params![rename])?;
        }
        tx.commit()?;
        Ok(waiting.len())
    }
    /// S3: re-read the op, enforce the file's content order, and claim it, in one
    /// transaction. Replaces `get_operation` + the earlier-upload check the runner
    /// made in two separate calls. A Finder write also waits while its base is
    /// pending or its predecessor is queued, and parks when that predecessor parked
    /// or no op carries it any more (S5).
    pub fn claim_operation(&self, op_id: &str, now: i64) -> Result<ClaimOutcome> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Gone, or no longer due: a pass lists its ops once, and a landing earlier in the same
        // pass can park a later op of the file (a successor it could not re-key, §8.6 rule 3).
        // Nothing retries a parked op. An op whose parent folder's create has not landed is not
        // due either (D7): no claim, and its attempts and retry time stay as they are.
        let Some(op) = tx
            .query_row(
                &format!(
                    "SELECT {PENDING_OPERATION_COLUMNS} FROM operation_queue
                     WHERE op_id = ?1 AND attempts < max_attempts AND paused_reason IS NULL
                     {DUE_PARENT_GATE_SQL}"
                ),
                params![op_id],
                pending_operation_from_row,
            )
            .optional()?
        else {
            return Ok(ClaimOutcome::Gone);
        };
        // A Mac: an item put back from the Trash is changed in the account only once it is restored there.
        if cfg!(target_os = "macos") && super::put_back::waits_for_a_restore_conn(&tx, &op)? {
            return Ok(ClaimOutcome::Wait);
        }
        // A Mac: a new file there was no room for, in the Trash now, is only here. It is sent when it is put back, and
        // goes when the Trash is emptied.
        if cfg!(target_os = "macos") && super::trash_fold::is_refused_new_file_in_trash_conn(&tx, op_id)? {
            return Ok(ClaimOutcome::Wait);
        }
        if is_content_kind(&op.kind) {
            // Uploads of one file wait for its earlier uploads that can still run. A
            // restore waits only for Finder writes (an upload with a write id), and only
            // Finder writes wait for a restore: the watcher's and Windows' uploads carry
            // no write id and keep the upload-only order. The order is
            // `EARLIER_IN_QUEUE_SQL`.
            let earlier: bool = tx.query_row(
                &format!(
                    "SELECT EXISTS(
                        SELECT 1 FROM operation_queue AS this
                        JOIN operation_queue AS earlier
                          ON earlier.file_id = this.file_id AND earlier.op_id != this.op_id
                        WHERE this.op_id = ?1
                          AND earlier.kind IN ('upload_version', 'upload_file', 'restore_version')
                          AND earlier.attempts < earlier.max_attempts
                          AND ({EARLIER_IN_QUEUE_SQL})
                          AND (this.kind != 'restore_version' OR earlier.write_id IS NOT NULL)
                          AND (earlier.kind != 'restore_version' OR this.write_id IS NOT NULL))"
                ),
                params![op_id],
                |row| row.get(0),
            )?;
            if earlier
                || (op.kind == OperationKind::UploadVersion && save_move_waits_conn(&tx, op_id)?)
                || super::local_moves::change_being_sent_conn(&tx, op_id)?
            {
                return Ok(ClaimOutcome::Wait);
            }
        }
        // Not on a Mac, as [`DUE_PARENT_GATE_SQL`]: a move into a new folder that is not made yet was never sent, and must
        // not hold back a later move out of it, or the delete.
        if cfg!(not(target_os = "macos")) {
            match op.kind {
                OperationKind::MoveFile if super::new_in_share::moves_into_a_new_folder_end_conn(&tx, &op)? => {
                    tx.commit()?;
                    return Ok(ClaimOutcome::Wait);
                }
                // Written with the claim only: until then the delete can still be taken back.
                OperationKind::TrashFile => {
                    super::new_in_share::moves_into_a_new_folder_end_conn(&tx, &op)?;
                }
                _ => {}
            }
        }
        // Task 2204 S0 (review-155 R1, P2): a Windows rename waits for the file's earlier
        // sync-folder uploads that can still run, so their queue-time name lands first and the
        // rename lands last; a trash of the file waits for its earlier Windows rename the same way.
        // It waits for an earlier rename or move of the item too (0.9.4: and, not on a Mac, for the create of a folder):
        // one that failed and is tried again must not put its older name over the newest.
        // A File Provider's save (it has a write id) is waited for as well: a file moved in Finder while it uploads
        // reaches its new folder last.
        // Nor (0.9.4) does a trash wait for a rename that itself waits behind an edit the account cannot take now: the
        // delete may be what makes room. Nor does the rename or move itself wait behind an edit like that.
        // On a Mac a new file moved out of a folder that went to the Trash before it was sent: its first upload stopped with
        // that folder, and goes to the new one instead.
        let create_stopped: bool = cfg!(target_os = "macos")
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM operation_queue
                    WHERE file_id = ?1 AND kind IN ('upload_version', 'upload_file')
                      AND attempts >= max_attempts AND last_error = ?2
                      AND CASE WHEN json_valid(metadata_json)
                          THEN json_extract(metadata_json, '$.operation') END = 'create_file')",
                params![op.file_id, STOPPED_PARENT_TRASHED],
                |row| row.get(0),
            )?;
        let ahead = if matches!(op.kind, OperationKind::RenameFile | OperationKind::MoveFile) {
            match past_refused_save_conn(&tx, &op, create_stopped)? {
                PastSave::Waits => false,
                PastSave::GoesAhead => true,
                PastSave::Changed => {
                    tx.commit()?;
                    return Ok(ClaimOutcome::Wait);
                }
            }
        } else {
            false
        };
        if matches!(
            op.kind,
            OperationKind::RenameFile | OperationKind::MoveFile | OperationKind::TrashFile
        ) {
            // [`EARLIER_IN_QUEUE_SQL`] of the refused upload and the rename behind it.
            let refused_before_it = EARLIER_IN_QUEUE_SQL.replace("earlier.", "refused.").replace("this.", "earlier.");
            let earlier: bool = tx.query_row(
                &format!(
                    "SELECT EXISTS(
                        SELECT 1 FROM operation_queue AS this
                        JOIN operation_queue AS earlier
                          ON earlier.file_id = this.file_id AND earlier.op_id != this.op_id
                        WHERE this.op_id = ?1
                          AND this.write_id IS NULL
                          AND earlier.attempts < earlier.max_attempts
                          AND ({EARLIER_IN_QUEUE_SQL})
                          AND ((this.kind IN ('rename_file', 'move_file')
                                AND CASE WHEN json_valid(this.metadata_json)
                                    THEN json_extract(this.metadata_json, '$.local_rename') END = 1
                                AND ((earlier.paused_reason IS NULL
                                      AND ((earlier.kind IN ('upload_version', 'upload_file')
                                            AND NOT (?3 AND earlier.origin != 'backup'))
                                           OR (?2 AND earlier.kind = 'create_folder')))
                                     OR (earlier.kind IN ('rename_file', 'move_file')
                                         AND (earlier.paused_reason IS NULL OR earlier.paused_reason = 'auth'))))
                            OR (this.kind = 'trash_file' AND earlier.paused_reason IS NULL
                                AND earlier.kind IN ('rename_file', 'move_file')
                                AND CASE WHEN json_valid(earlier.metadata_json)
                                    THEN json_extract(earlier.metadata_json, '$.local_rename') END = 1
                                AND (earlier.claim_id IS NOT NULL OR NOT EXISTS (
                                    SELECT 1 FROM operation_queue AS refused
                                    WHERE refused.file_id = this.file_id
                                      AND refused.kind IN ('upload_version', 'upload_file')
                                      AND refused.{WAITS_FOR_THE_ACCOUNT_SQL} AND refused.claim_id IS NULL
                                      AND ({refused_before_it}))))))"
                ),
                params![op_id, cfg!(not(target_os = "macos")), ahead],
                |row| row.get(0),
            )?;
            if earlier || super::trash_fold::trash_waits_for_its_create_conn(&tx, &op)? {
                // 0.9.4: also when it waits for a rename: that one waits for the same create.
                if let Some(released) = super::trash_fold::drop_never_sent_conn(&tx, &op)? {
                    tx.commit()?;
                    return Ok(ClaimOutcome::Dropped(released));
                }
                // An attempt that was cut off left its claim, and the file's saves wait for a claimed change.
                tx.execute(
                    "UPDATE operation_queue SET claim_id = NULL, claimed_at = NULL
                      WHERE op_id = ?1 AND claim_id IS NOT NULL AND kind IN ('rename_file', 'move_file')",
                    params![op_id],
                )?;
                tx.commit()?;
                return Ok(ClaimOutcome::Wait);
            }
        }
        // 0.9.4: a restore waits for the delete it takes back, which was being sent as the item was put back.
        if op.kind == OperationKind::RestoreFile {
            let waits: bool = tx.query_row(
                &format!(
                    "SELECT EXISTS(
                        SELECT 1 FROM operation_queue AS this
                        JOIN operation_queue AS earlier
                          ON earlier.file_id = this.file_id AND earlier.op_id != this.op_id
                        WHERE this.op_id = ?1 AND earlier.kind = 'trash_file'
                          AND earlier.attempts < earlier.max_attempts
                          AND (earlier.paused_reason IS NULL OR earlier.paused_reason = 'auth')
                          AND ({EARLIER_IN_QUEUE_SQL}))"
                ),
                params![op_id],
                |row| row.get(0),
            )?;
            if waits {
                return Ok(ClaimOutcome::Wait);
            }
        }
        // Audit M5: only a folder has something moved out of it. Read in the transaction that claims, so no send lane
        // passes a move that is queued or being sent.
        if op.kind == OperationKind::TrashFile {
            let before: Vec<(String, bool)> = tx
                .prepare_cached(&moves_before_trash_sql())?
                .query_map(params![op_id], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<_>>()?;
            let (mut waits, mut changed) = (false, false);
            for (move_out, stopped) in &before {
                match unblock_move_out_conn(&tx, move_out, *stopped, now)? {
                    MoveOut::Waits => waits = true,
                    MoveOut::Changed => changed = true,
                    MoveOut::Nothing => {}
                }
            }
            if changed {
                tx.commit()?;
                return Ok(ClaimOutcome::Wait);
            }
            if waits {
                return Ok(ClaimOutcome::Wait);
            }
        }
        // Steps 3 and 4, with the hand-over (spec §8.4): a parked predecessor this spec
        // minted hands its role to this op, in this transaction. The loop runs again on
        // what the op inherited: a pending base, or the predecessor's own predecessor.
        // §8.6 rules 4 and 6: an op whose completion is recorded waits for no base and no
        // predecessor, and never parks: its attempt repeats the landing.
        let completed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM upload_resume WHERE op_id = ?1 AND completed_version IS NOT NULL)",
            params![op_id],
            |row| row.get(0),
        )?;
        let mut op = op;
        // LD-0113: a backup op is never a Finder write, so it never waits on, parks for or takes over a predecessor;
        // the hand-over below (which releases the predecessor's payload for unlinking) never runs for it.
        let origin: OpOrigin = tx.query_row(
            "SELECT origin FROM operation_queue WHERE op_id = ?1",
            params![op_id],
            |row| row.get::<_, String>(0).map(|value| OpOrigin::from_db(&value)),
        )?;
        let mut write = match origin {
            OpOrigin::Backup => None,
            OpOrigin::Sync => finder_write_conn(&tx, op_id)?,
        };
        let mut took_over: Option<TookOver> = None;
        while let Some(current) = write.clone().filter(|_| !completed) {
            if current.base_pending > 0 {
                return finish_wait(tx, took_over); // step 3, not an attempt
            }
            let Some(predecessor) = current.after_write_id.clone() else {
                break;
            };
            match predecessor_conn(&tx, &predecessor)? {
                // S5: only a bug can orphan a successor; it shows as a parked file.
                None => return park_in_claim(tx, &op, ParkReason::PredecessorLost, took_over, now),
                // Step 4: the predecessor is queued and has not parked.
                Some(pred) if pred.attempts < pred.max_attempts => return finish_wait(tx, took_over),
                // m-2: an earlier build's bytes may not be contained in this save's (§3).
                Some(pred) if pred.origin != Some(WriteOrigin::Minted) => {
                    return park_in_claim(tx, &op, ParkReason::PredecessorParked, took_over, now);
                }
                // A recorded completion never parks (§8.6 rule 6): wait for its landing.
                Some(pred) if pred.completed => return finish_wait(tx, took_over),
                Some(pred) => {
                    hand_over_conn(&tx, op_id, &current.write_id, &op, &pred)?;
                    // One per claim: a parked W only names a predecessor that had parked
                    // unminted, or gone, at W's own claim, so none is left to take over.
                    debug_assert!(took_over.is_none(), "a second hand-over in one claim");
                    took_over = Some(TookOver {
                        parked_op_id: pred.op_id.clone(),
                        released_payload: pred.payload_path.clone(),
                    });
                    op = tx.query_row(
                        &format!("SELECT {PENDING_OPERATION_COLUMNS} FROM operation_queue WHERE op_id = ?1"),
                        params![op_id],
                        pending_operation_from_row,
                    )?;
                    // W parked because its base cannot be known. This op now
                    // carries that base, so it parks the same way here, and no request goes
                    // out with it. Keyed on W's recorded reason, never on an inherited 0.
                    if pred.park_reason.as_deref() == Some(ParkReason::BaseUnknown.as_str()) {
                        return park_in_claim(tx, &op, ParkReason::BaseUnknown, took_over, now);
                    }
                    write = finder_write_conn(&tx, op_id)?;
                }
            }
        }
        let claim_id = uuid::Uuid::new_v4().simple().to_string();
        tx.execute(
            "UPDATE operation_queue SET claim_id = ?2, claimed_at = ?3 WHERE op_id = ?1",
            params![op_id, ClaimId::new(&claim_id).as_str(), now],
        )?;
        tx.commit()?;
        Ok(ClaimOutcome::Claimed(Box::new(ClaimedOp {
            op,
            origin,
            claim_id,
            write,
            took_over,
        })))
    }
    /// A failed attempt of a claimed op: its retry schedule, and the claim ends.
    /// `false`: the op moved since the claim and nothing was written (S2).
    /// A Finder upload whose last attempt this was has parked by the queue's own rule
    /// (`attempts < max_attempts` is "not parked"): its row is settled as after every park
    /// (spec §9.1–§9.2), in this transaction.
    pub fn record_attempt_claimed(
        &self,
        op_id: &str,
        claim_id: &str,
        attempts: i64,
        next_retry_at: i64,
        last_error: Option<&str>,
    ) -> Result<bool> {
        let claim = ClaimId::parse(claim_id).map_err(StateDbError::into_sql)?;
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let trouble_before = trouble_before_conn(&tx, op_id)?;
        let n = tx.execute(
            "UPDATE operation_queue
             SET attempts = ?3, next_retry_at = ?4, last_error = ?5, last_error_class = NULL,
                 paused_reason = NULL, updated_at = ?4, claim_id = NULL, claimed_at = NULL
             WHERE op_id = ?1 AND claim_id = ?2",
            params![op_id, claim.as_str(), attempts, next_retry_at, last_error],
        )?;
        if n == 1 {
            // Write-keyed: an upload without a write id keeps its own rollback.
            let given_up: Option<Option<String>> = tx
                .query_row(
                    "SELECT file_id FROM operation_queue
                     WHERE op_id = ?1 AND write_id IS NOT NULL AND kind IN ('upload_version', 'upload_file')
                       AND attempts >= max_attempts",
                    params![op_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(Some(file_id)) = given_up {
                settle_status_after_park_conn(&tx, &file_id)?;
            }
            record_changed_trouble_conn(&tx, trouble_before)?;
        }
        tx.commit()?;
        Ok(n == 1)
    }
    /// A claimed op paused (auth, quota, permission, locked), and the claim ends.
    /// `false`: the op moved since the claim and nothing was written (S2).
    pub fn record_pause_claimed(
        &self,
        op_id: &str,
        claim_id: &str,
        reason: OperationPauseReason,
        last_error: Option<&str>,
        now: i64,
    ) -> Result<bool> {
        let claim = ClaimId::parse(claim_id).map_err(StateDbError::into_sql)?;
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let trouble_before = trouble_before_conn(&tx, op_id)?;
        let n = tx.execute(
            "UPDATE operation_queue
             SET paused_reason = ?3, last_error_class = ?3, last_error = ?4, updated_at = ?5,
                 claim_id = NULL, claimed_at = NULL
             WHERE op_id = ?1 AND claim_id = ?2",
            params![
                op_id,
                claim.as_str(),
                reason.as_str(),
                last_error.map(redact_diagnostic_error),
                now
            ],
        )?;
        if n == 1 {
            record_changed_trouble_conn(&tx, trouble_before)?;
        }
        tx.commit()?;
        Ok(n == 1)
    }
    /// Park with the bytes kept: attempts used up, so nothing retries it (spec §8.4).
    /// `false`: nothing was written, because the op moved since the claim (S2) or its
    /// completion is recorded (§8.6 rule 6: the runner retries such an op instead).
    pub fn park_claimed(&self, op_id: &str, claim_id: &str, reason: ParkReason, now: i64) -> Result<bool> {
        let claim = ClaimId::parse(claim_id).map_err(StateDbError::into_sql)?;
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let file_id: Option<String> = tx
            .query_row(
                "SELECT file_id FROM operation_queue WHERE op_id = ?1",
                params![op_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let n = tx.execute(
            "UPDATE operation_queue
             SET attempts = max_attempts, last_error = ?3, last_error_class = ?3, updated_at = ?4,
                 claim_id = NULL, claimed_at = NULL
             WHERE op_id = ?1 AND claim_id = ?2
               AND NOT EXISTS (SELECT 1 FROM upload_resume WHERE op_id = ?1 AND completed_version IS NOT NULL)",
            params![op_id, claim.as_str(), reason.as_str(), now],
        )?;
        if n == 1
            && let Some(file_id) = file_id.as_deref()
        {
            settle_status_after_park_conn(&tx, file_id)?;
        }
        tx.commit()?;
        Ok(n == 1)
    }
    /// S4: the resume row is written only while the claimed op exists, with its
    /// payload journalled in the same transaction. `false`: the op moved since the
    /// claim and nothing was written.
    pub fn put_upload_resume_claimed(&self, resume: &UploadResume, claim_id: &str) -> Result<bool> {
        let claim = ClaimId::parse(claim_id).map_err(StateDbError::into_sql)?;
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "INSERT INTO upload_resume (
                op_id, payload_path, payload_size, payload_mtime_ns, upload_session_id,
                server_file_id, object_version_id, chunk_size_bytes, chunk_count,
                acked_chunks, metadata_applied, is_create, self_minted, direct, updated_at
             )
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, strftime('%s','now')
             WHERE EXISTS (SELECT 1 FROM operation_queue WHERE op_id = ?1 AND claim_id = ?15)
             ON CONFLICT(op_id) DO UPDATE SET
                payload_path = excluded.payload_path,
                payload_size = excluded.payload_size,
                payload_mtime_ns = excluded.payload_mtime_ns,
                upload_session_id = excluded.upload_session_id,
                server_file_id = excluded.server_file_id,
                object_version_id = excluded.object_version_id,
                chunk_size_bytes = excluded.chunk_size_bytes,
                chunk_count = excluded.chunk_count,
                acked_chunks = excluded.acked_chunks,
                metadata_applied = excluded.metadata_applied,
                is_create = excluded.is_create,
                self_minted = excluded.self_minted,
                direct = excluded.direct,
                completion_name_encrypted = NULL,
                updated_at = excluded.updated_at",
            params![
                resume.op_id,
                resume.payload_path,
                resume.payload_size,
                resume.payload_mtime_ns,
                resume.upload_session_id,
                resume.server_file_id,
                resume.object_version_id,
                resume.chunk_size_bytes,
                resume.chunk_count,
                resume.acked_chunks,
                resume.metadata_applied,
                resume.is_create,
                resume.self_minted,
                resume.direct,
                claim.as_str(),
            ],
        )?;
        if n == 1 {
            tx.execute(
                "INSERT INTO staged_payloads(path, source_path, completed) VALUES (?1, NULL, 0)
                 ON CONFLICT(path) DO NOTHING",
                params![resume.payload_path],
            )?;
        }
        tx.commit()?;
        Ok(n == 1)
    }
    /// The op's removal after it succeeded, with its resume row; a released payload is
    /// marked in the journal in the same transaction, and unlinked by the caller only
    /// after this commits (S6). `false`: the op moved since the claim and nothing was
    /// written.
    pub fn finish_claimed(&self, op_id: &str, claim_id: &str, release_payload: Option<&str>) -> Result<bool> {
        let claim = ClaimId::parse(claim_id).map_err(StateDbError::into_sql)?;
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let sent = sent_change_conn(&tx, op_id)?;
        let n = tx.execute(
            "DELETE FROM operation_queue WHERE op_id = ?1 AND claim_id = ?2",
            params![op_id, claim.as_str()],
        )?;
        if n == 1 {
            if let Some(sent) = &sent {
                saves_follow_conn(&tx, sent)?;
            }
            tx.execute("DELETE FROM upload_resume WHERE op_id = ?1", params![op_id])?;
            if let Some(path) = release_payload {
                tx.execute(
                    "INSERT INTO staged_payloads(path, completed) VALUES (?1, 1)
                     ON CONFLICT(path) DO UPDATE SET completed = 1",
                    params![path],
                )?;
            }
        }
        tx.commit()?;
        Ok(n == 1)
    }
    /// §7.1–§7.2: the server id a provisional id became, while no live row has it.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub fn resolve_alias(&self, id: &str) -> Result<Option<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "SELECT server_id FROM id_aliases
             WHERE provisional_id = ?1 AND NOT EXISTS (SELECT 1 FROM files WHERE file_id = ?1)",
        )?
        .query_row(params![id], |row| row.get(0))
        .optional()
    }
    /// §7.1: drop the aliases older than `max_age_secs`. Returns how many went.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub fn sweep_aliases(&self, now: i64, max_age_secs: i64) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "DELETE FROM id_aliases WHERE created_at < ?1",
            params![now - max_age_secs],
        )
    }
    /// §7.4 and S1.8: the held write's staged copy, when that write is still queued, and
    /// whether that write has parked (attempts used up). One read: the held write and its op
    /// are looked up together.
    ///
    /// W286: `(op_id, write_id, payload_path, parked, sealed)` — the op's id, its write id, and whether the staged
    /// copy is a sealed Office save (opened in memory on its way to the place, never written sealed).
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub fn queue_fetch_source(&self, file_id: &str) -> Result<Option<FetchSource>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let found = conn
            .query_row(
                "SELECT q.op_id, q.write_id, q.payload_path, q.attempts >= q.max_attempts, q.metadata_json FROM files f
                 JOIN operation_queue q ON q.write_id = f.held_write_id
                 WHERE f.file_id = ?1 AND q.payload_path IS NOT NULL",
                params![file_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, bool>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                },
            )
            .optional()?;
        Ok(found.map(|(op_id, write_id, path, parked, metadata)| {
            let sealed = metadata
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                .is_some_and(|metadata| crate::engine_bridge::is_sealed_office(&metadata));
            (op_id, write_id, path, parked, sealed)
        }))
    }
    /// The save of `file_id` that is staged on this computer and waiting for its upload, as an open of the file
    /// reads it (`app::viewer_api`): the held write's op while that op is queued, with the staged copy it carries.
    /// One read: the held write and its op are looked up together, with the version the row holds. `None`: the
    /// file holds no write, its write is no longer queued, or its op carries no staged copy.
    ///
    /// `base` is the op's own base: the version it will be sent over. It is the version the save was made from until
    /// the save it follows lands, and then the version that save became (the landing re-keys its successors), so it
    /// is the version the row holds for as long as nothing else moved it.
    pub fn staged_save_source(&self, file_id: &str) -> Result<Option<StagedSaveSource>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT q.op_id, f.held_write_id, f.held_base, q.payload_path, q.attempts >= q.max_attempts,
                    q.created_at, q.metadata_json, f.current_version, COALESCE(q.base_version, 0)
             FROM files f JOIN operation_queue q ON q.write_id = f.held_write_id
             WHERE f.file_id = ?1 AND q.payload_path IS NOT NULL",
            params![file_id],
            |row| {
                Ok(StagedSaveSource {
                    op_id: row.get(0)?,
                    write_id: row.get(1)?,
                    // The two are written together with the write id (`set_held_write_conn`); a missing base is
                    // never a base.
                    token_base: row.get::<_, Option<i64>>(2)?.unwrap_or(-1),
                    base: row.get(8)?,
                    payload_path: row.get(3)?,
                    parked: row.get(4)?,
                    queued_at: row.get(5)?,
                    metadata: row
                        .get::<_, Option<String>>(6)?
                        .and_then(|raw| serde_json::from_str(&raw).ok()),
                    current_version: row.get(7)?,
                })
            },
        )
        .optional()
    }
    /// Unguarded; the runner removes an op with [`Self::finish_claimed`] (spec §8.7
    /// S2). Kept for tests that set up queue states.
    #[cfg(any(test, feature = "test-support"))]
    pub fn remove_operation(&self, op_id: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute("DELETE FROM operation_queue WHERE op_id = ?1", params![op_id])?;
        conn.execute("DELETE FROM upload_resume WHERE op_id = ?1", params![op_id])?;
        Ok(())
    }
    /// Persist (insert or replace) the resumable upload session for `op_id`.
    pub fn put_upload_resume(&self, resume: &UploadResume) -> Result<()> {
        self.track_staged_payload(&resume.payload_path, None, false)?;
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO upload_resume (
                op_id, payload_path, payload_size, payload_mtime_ns, upload_session_id,
                server_file_id, object_version_id, chunk_size_bytes, chunk_count,
                acked_chunks, metadata_applied, is_create, self_minted, direct, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, strftime('%s','now'))
             ON CONFLICT(op_id) DO UPDATE SET
                payload_path = excluded.payload_path,
                payload_size = excluded.payload_size,
                payload_mtime_ns = excluded.payload_mtime_ns,
                upload_session_id = excluded.upload_session_id,
                server_file_id = excluded.server_file_id,
                object_version_id = excluded.object_version_id,
                chunk_size_bytes = excluded.chunk_size_bytes,
                chunk_count = excluded.chunk_count,
                acked_chunks = excluded.acked_chunks,
                metadata_applied = excluded.metadata_applied,
                is_create = excluded.is_create,
                self_minted = excluded.self_minted,
                direct = excluded.direct,
                completion_name_encrypted = NULL,
                updated_at = excluded.updated_at",
            params![
                resume.op_id,
                resume.payload_path,
                resume.payload_size,
                resume.payload_mtime_ns,
                resume.upload_session_id,
                resume.server_file_id,
                resume.object_version_id,
                resume.chunk_size_bytes,
                resume.chunk_count,
                resume.acked_chunks,
                resume.metadata_applied,
                resume.is_create,
                resume.self_minted,
                resume.direct,
            ],
        )?;
        Ok(())
    }
    pub fn get_upload_resume(&self, op_id: &str) -> Result<Option<UploadResume>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT op_id, payload_path, payload_size, payload_mtime_ns, upload_session_id,
                    server_file_id, object_version_id, chunk_size_bytes, chunk_count,
                    acked_chunks, metadata_applied, is_create, self_minted, completed_version,
                    completed_object_version_id, completed_mime_type, direct
             FROM upload_resume WHERE op_id = ?1",
            params![op_id],
            |row| {
                Ok(UploadResume {
                    op_id: row.get(0)?,
                    payload_path: row.get(1)?,
                    payload_size: row.get(2)?,
                    payload_mtime_ns: row.get(3)?,
                    upload_session_id: row.get(4)?,
                    server_file_id: row.get(5)?,
                    object_version_id: row.get(6)?,
                    chunk_size_bytes: row.get(7)?,
                    chunk_count: row.get(8)?,
                    acked_chunks: row.get(9)?,
                    metadata_applied: row.get(10)?,
                    is_create: row.get(11)?,
                    self_minted: row.get(12)?,
                    completed_version: row.get(13)?,
                    completed_object_version_id: row.get(14)?,
                    completed_mime_type: row.get(15)?,
                    direct: row.get(16)?,
                })
            },
        )
        .optional()
    }
    /// Advance the acknowledged-chunk watermark. Monotonic: a late write can
    /// never move it backwards.
    pub fn set_upload_resume_acked(&self, op_id: &str, acked_chunks: i64) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE upload_resume
             SET acked_chunks = MAX(acked_chunks, ?2), updated_at = strftime('%s','now')
             WHERE op_id = ?1",
            params![op_id, acked_chunks],
        )?;
        Ok(())
    }
    /// The server has the move this upload carries. The save says so itself too (`moved_to`): its session goes at every
    /// restart, and the server still has the file in the new folder.
    pub fn set_upload_resume_metadata_applied(&self, op_id: &str) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE upload_resume SET metadata_applied = 1, updated_at = strftime('%s','now') WHERE op_id = ?1",
            params![op_id],
        )?;
        tx.execute(
            &format!(
                "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.moved_to', NULLIF(parent_id, ''))
                  WHERE op_id = ?1 AND {}",
                super::local_moves::CARRIES_MOVE_SQL
            ),
            params![op_id],
        )?;
        tx.commit()
    }
    /// The sealed name `complete` publishes for this session's upload (chunk format v2: it carries the version
    /// commitment). Stored before the first chunk is sent, so a session with a chunk on the server and no name
    /// here was opened by a build that wrote v1.
    pub fn set_upload_completion_name(&self, op_id: &str, name_encrypted: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE upload_resume SET completion_name_encrypted = ?2, updated_at = strftime('%s','now') WHERE op_id = ?1",
            params![op_id, name_encrypted],
        )?;
        Ok(())
    }
    pub fn upload_completion_name(&self, op_id: &str) -> Result<Option<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn
            .query_row(
                "SELECT completion_name_encrypted FROM upload_resume WHERE op_id = ?1",
                params![op_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }
    /// The highest version counter this device wrote or authenticated for `file_id` (chunk format v2).
    pub fn highest_file_version(&self, file_id: &str) -> Result<Option<u64>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let highest: Option<i64> = conn
            .query_row(
                "SELECT highest FROM file_version_counters WHERE file_id = ?1",
                params![file_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(highest.and_then(|value| u64::try_from(value).ok()))
    }
    /// Remember `counter` for `file_id`, and with `published_name` the sealed name this device published
    /// under it (the server holds it as the file's name). Monotonic: a lower counter never replaces a
    /// higher one, and its name never replaces the higher one's.
    pub fn observe_file_version(&self, file_id: &str, counter: u64, published_name: Option<&str>) -> Result<()> {
        // Core caps a counter at 2^53 - 1, so it always fits an INTEGER.
        let counter = i64::try_from(counter).unwrap_or(i64::MAX);
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO file_version_counters (file_id, highest, published_name) VALUES (?1, ?2, ?3)
             ON CONFLICT(file_id) DO UPDATE SET
                published_name = CASE
                    WHEN excluded.highest > highest THEN excluded.published_name
                    WHEN excluded.highest = highest AND excluded.published_name IS NOT NULL THEN excluded.published_name
                    ELSE published_name
                END,
                highest = MAX(highest, excluded.highest)",
            params![file_id, counter, published_name],
        )?;
        Ok(())
    }
    /// The sealed name this device last published for `file_id` (under its highest counter), if any.
    pub fn published_name(&self, file_id: &str) -> Result<Option<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn
            .query_row(
                "SELECT published_name FROM file_version_counters WHERE file_id = ?1",
                params![file_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }
    pub fn clear_upload_resume(&self, op_id: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute("DELETE FROM upload_resume WHERE op_id = ?1", params![op_id])?;
        Ok(())
    }
}
