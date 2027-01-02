//! Folder custody, owned keys and the shared-index dirty flags (split out of `state_db.rs`).

use super::*;

/// The records with a wrap that was not posted yet: the condition of `idx_owned_keys_pending_wrap`, word for word in
/// every query that is to use it. `json_valid` first: `json_extract` fails on a damaged record, and an index that fails
/// to build would keep state.db from opening.
pub(super) const PENDING_WRAP_SQL: &str =
    "CASE WHEN json_valid(record) THEN json_extract(record, '$.pending_owner_wrap') END IS NOT NULL";
/// The shared folder a record belongs to; `idx_owned_keys_root` holds it, of the records that have one.
pub(super) const RECORD_ROOT_SQL: &str =
    "CASE WHEN json_valid(record) THEN json_extract(record, '$.shared_root_id') END";

impl StateDb {
    /// One bounded maintenance pass per 30 seconds; account purge clears this clock.
    pub fn claim_owned_key_maintenance(&self, now: i64) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn.execute("INSERT INTO sync_state (key,value) VALUES ('owned_key_retry_after',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value WHERE CAST(sync_state.value AS INTEGER)<=?2", params![now.saturating_add(30).to_string(),now])? > 0)
    }
    /// L7d: device-wide, durable format knowledge; contains no key material.
    /// Nothing the server says and no sign-out path removes an entry (see
    /// `purge_all_local_state`, `clear_account_data` and `finish_windows_signout`).
    pub fn has_seen_folder_custody(&self, folder_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Self::has_seen_folder_custody_conn(&conn, folder_id)
    }
    /// L7d: the set stores canonical lowercase hyphenated UUIDs only. A write
    /// with any other form is refused, so an id shape the server reports can
    /// never create a second entry for a folder this device has seen.
    fn custody_seen_key(folder_id: &str) -> Result<String> {
        match uuid::Uuid::parse_str(folder_id) {
            Ok(canonical) if canonical.hyphenated().to_string() == folder_id => {
                Ok(format!("shared_folder_custody_seen:{folder_id}"))
            }
            _ => Err(rusqlite::Error::InvalidParameterName(folder_id.to_string())),
        }
    }
    /// The same key for a read, canonicalized: a folder id reported in another
    /// UUID form (upper case, no hyphens, braced) maps to the entry its
    /// canonical form stored, so a server cannot shrink the set by re-spelling
    /// an id. An id that is not a UUID cannot be in the set (a real folder id
    /// always is), so it reads as never seen rather than failing every read.
    fn custody_lookup_key(folder_id: &str) -> Option<String> {
        uuid::Uuid::parse_str(folder_id)
            .ok()
            .map(|canonical| format!("shared_folder_custody_seen:{}", canonical.hyphenated()))
    }
    fn has_seen_folder_custody_conn(conn: &Connection, folder_id: &str) -> Result<bool> {
        let Some(key) = Self::custody_lookup_key(folder_id) else {
            return Ok(false);
        };
        Ok(conn
            .query_row("SELECT 1 FROM sync_state WHERE key=?1", [key], |_| Ok(()))
            .optional()?
            .is_some())
    }
    /// Serialize legacy key opening with custody observation. An old inventory
    /// cannot authorize a read after another request durably remembers custody.
    /// The synchronous callback only opens a key in core; it must not use the DB.
    pub fn read_without_folder_custody<T>(&self, folder_id: &str, read: impl FnOnce() -> T) -> Result<Option<T>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        if Self::has_seen_folder_custody_conn(&conn, folder_id)? {
            return Ok(None);
        }
        Ok(Some(read()))
    }
    pub fn remember_folder_custody_at_revision(&self, folder_id: &str, revision: u64) -> Result<()> {
        let key = Self::custody_seen_key(folder_id)?;
        let conn = self.0.lock().expect("state_db mutex poisoned");
        if self.1.load(std::sync::atomic::Ordering::Acquire) != revision {
            return Err(rusqlite::Error::InvalidQuery);
        }
        conn.execute(
            "INSERT INTO sync_state (key,value) VALUES (?1,'1') ON CONFLICT(key) DO NOTHING",
            [key],
        )?;
        Ok(())
    }
    /// L7d: every folder this device has seen with custody (canonical ids), for core's
    /// `CustodyMemory` (B05c folder share flows). Contains no key material.
    pub fn custody_seen_ids(&self) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare("SELECT key FROM sync_state WHERE key LIKE 'shared_folder_custody_seen:%'")?;
        let keys = stmt.query_map([], |r| r.get::<_, String>(0))?;
        keys.map(|k| k.map(|k| k.trim_start_matches("shared_folder_custody_seen:").to_owned()))
            .collect()
    }
    /// L7d: remember `folder_id` under the handle's current account revision (a share flow asks
    /// for it before it sends a request that uses the folder's custody key).
    pub fn remember_folder_custody(&self, folder_id: &str) -> Result<()> {
        self.remember_folder_custody_at_revision(folder_id, self.account_revision())
    }
    pub fn mark_shared_index_dirty(&self, folder_id: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute("INSERT INTO sync_state (key,value) VALUES (?1,'1') ON CONFLICT(key) DO UPDATE SET value=CAST(CAST(value AS INTEGER)+1 AS TEXT)", [format!("shared_folder_index_dirty:{folder_id}")])?;
        Ok(())
    }
    /// The shared roots that `file_id` and everything under it belong to, read from the contract rows.
    /// A trash, delete or move changes what each of those roots' index must list.
    pub fn shared_roots_in_subtree(&self, file_id: &str) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        // Most accounts have no such row, and `idx_files_shared_root` says so at once.
        let any: bool = conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM files WHERE shared_root_id >= '')")?
            .query_row([], |row| row.get(0))?;
        if !any {
            return Ok(Vec::new());
        }
        // CROSS JOIN keeps the order as written: per item its children (`idx_files_parent_id`), never all rows.
        conn.prepare_cached(
            "WITH RECURSIVE sub(file_id) AS (
                 SELECT ?1
                 UNION
                 SELECT f.file_id FROM sub CROSS JOIN files f ON f.parent_id = sub.file_id
             )
             SELECT DISTINCT f.shared_root_id FROM sub CROSS JOIN files f ON f.file_id = sub.file_id
              WHERE f.shared_root_id IS NOT NULL ORDER BY f.shared_root_id",
        )?
        .query_map([file_id], |row| row.get(0))?
        .collect()
    }
    /// The shared root of one row alone (a move's new parent), not its subtree.
    pub fn shared_roots_in_subtree_root_only(&self, file_id: &str) -> Result<Vec<String>> {
        Ok(self.get_file_contract_state(file_id)?.and_then(|c| c.shared_root_id).into_iter().collect())
    }
    /// The items of somebody else that this account may not delete: what was shared itself (a folder, or a single file),
    /// and all that is shared to be looked at only. `true`: shared itself. Reads the shared rows alone
    /// (`idx_files_shared_root`).
    pub fn not_ours_to_trash(&self) -> Result<std::collections::HashMap<String, bool>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "SELECT file_id, shared_root_id = file_id FROM files
              WHERE shared_root_id >= '' AND namespace = 'shared_with_me'
                AND (shared_root_id = file_id OR permission_bits & ?1 = 0)",
        )?
        .query_map([PERMISSION_WRITE], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
    }
    pub fn dirty_shared_index_roots(&self) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt =
            conn.prepare("SELECT substr(key,27) FROM sync_state WHERE key LIKE 'shared_folder_index_dirty:%'")?;
        stmt.query_map([], |r| r.get(0))?.collect()
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn clear_shared_index_dirty(&self, folder_id: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "DELETE FROM sync_state WHERE key=?1",
            [format!("shared_folder_index_dirty:{folder_id}")],
        )?;
        Ok(())
    }
    pub fn shared_index_dirty_revision(&self, id: &str) -> Result<Option<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT value FROM sync_state WHERE key=?1",
            [format!("shared_folder_index_dirty:{id}")],
            |r| r.get(0),
        )
        .optional()
    }
    pub fn clear_shared_index_dirty_at_revision(&self, id: &str, revision: Option<&str>) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "DELETE FROM sync_state WHERE key=?1 AND value=?2",
            params![format!("shared_folder_index_dirty:{id}"), revision],
        )?;
        Ok(())
    }
    /// Task 2279 item 1: index work that cannot run before the root has
    /// custody. It is kept durably instead of being cleared, but is not part of
    /// the dirty set, so maintenance does not retry it every 30 seconds.
    pub fn defer_shared_index_until_custody(&self, folder_id: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO sync_state (key,value) VALUES (?1,'1') ON CONFLICT(key) DO NOTHING",
            [format!("shared_folder_index_deferred:{folder_id}")],
        )?;
        Ok(())
    }
    /// Whether index work of `folder_id` waits for its custody ([`Self::defer_shared_index_until_custody`]).
    pub fn shared_index_deferred(&self, folder_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn
            .query_row(
                "SELECT 1 FROM sync_state WHERE key=?1",
                [format!("shared_folder_index_deferred:{folder_id}")],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }
    /// Whether this handle refuses every write (`query_only`): the read handle a thumbnail read goes through.
    pub fn is_query_only(&self) -> bool {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.pragma_query_value(None, "query_only", |row| row.get::<_, i64>(0))
            .map(|v| v != 0)
            .unwrap_or(false)
    }
    /// Custody became available for the root: revive the deferred repair by
    /// marking the index dirty again. Returns whether work was waiting.
    pub fn revive_deferred_shared_index(&self, folder_id: &str) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        // Both statements in one transaction: a failure or crash between the delete and the dirty marker must not
        // consume the deferral, or nobody would ever schedule the repair again.
        let tx = conn.transaction()?;
        let removed = tx.execute(
            "DELETE FROM sync_state WHERE key=?1",
            [format!("shared_folder_index_deferred:{folder_id}")],
        )?;
        if removed > 0 {
            tx.execute(
                "INSERT INTO sync_state (key,value) VALUES (?1,'1') ON CONFLICT(key) DO UPDATE SET value=CAST(CAST(value AS INTEGER)+1 AS TEXT)",
                [format!("shared_folder_index_dirty:{folder_id}")],
            )?;
        }
        tx.commit()?;
        Ok(removed > 0)
    }
    /// A repair that got its custody key runs to completion, so the provisional
    /// deferral it wrote must go. Unlike `revive_deferred_shared_index`, this
    /// does not mark the index dirty: the repair itself just ran.
    pub fn cancel_shared_index_deferral(&self, folder_id: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "DELETE FROM sync_state WHERE key=?1",
            [format!("shared_folder_index_deferred:{folder_id}")],
        )?;
        Ok(())
    }
    /// Whether a wrap waits to be posted and is not blocked: asked every tick, so of the index alone. A damaged record is
    /// not one of them. It does not end the tick (reading them all did, on every tick, so nothing synced any more), and
    /// it is not hidden: it still fails where that record is read ([`Self::get_owned_key_record`]).
    pub fn has_pending_owner_wrap(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM owned_key_records WHERE {PENDING_WRAP_SQL}
                  AND CASE WHEN json_valid(record) THEN json_extract(record, '$.blocked_fingerprint') END IS NULL)"
            ),
            [],
            |row| row.get(0),
        )
    }
    /// The records with a wrap that was not posted yet, the blocked ones too.
    pub fn list_pending_owner_wraps(&self) -> Result<Vec<crate::owner_keys::OwnedKeyRecord>> {
        self.owned_key_records_where(PENDING_WRAP_SQL, [])
    }
    pub fn list_owned_key_records(&self) -> Result<Vec<crate::owner_keys::OwnedKeyRecord>> {
        self.owned_key_records_where("1", [])
    }
    /// The records of the shared folder `root` alone, by index: one folder's work never reads the records of the whole
    /// account.
    pub fn owned_key_records_of_root(&self, root: &str) -> Result<Vec<crate::owner_keys::OwnedKeyRecord>> {
        self.owned_key_records_where(&format!("{RECORD_ROOT_SQL} = ?1"), params![root])
    }
    /// The shared folders any record belongs to, of that index alone.
    pub fn roots_of_owned_key_records(&self) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT DISTINCT {RECORD_ROOT_SQL} FROM owned_key_records WHERE {RECORD_ROOT_SQL} IS NOT NULL"
        ))?;
        let roots = stmt.query_map([], |row| row.get(0))?;
        roots.collect()
    }
    fn owned_key_records_where(
        &self,
        condition: &str,
        of: impl rusqlite::Params,
    ) -> Result<Vec<crate::owner_keys::OwnedKeyRecord>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&format!("SELECT record FROM owned_key_records WHERE {condition}"))?;
        let records = stmt
            .query_map(of, |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>>>()?;
        records
            .into_iter()
            .map(|s| {
                serde_json::from_str(&s)
                    .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))
            })
            .collect()
    }
    /// Generation of this account-bound DB handle. The runner also stops its
    /// old bridge before reset, so old requests cannot join a fresh engine.
    pub fn account_revision(&self) -> u64 {
        let _conn = self.0.lock().expect("state_db mutex poisoned");
        self.1.load(std::sync::atomic::Ordering::Acquire)
    }
    pub fn get_owned_key_record(&self, id: &str) -> Result<Option<crate::owner_keys::OwnedKeyRecord>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let record: Option<String> = conn
            .prepare_cached("SELECT record FROM owned_key_records WHERE file_id = ?1")?
            .query_row([id], |r| r.get(0))
            .optional()?;
        record
            .map(|s| {
                serde_json::from_str(&s)
                    .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))
            })
            .transpose()
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn put_owned_key_record(&self, row: &crate::owner_keys::OwnedKeyRecord) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Self::put_owned_key_record_conn(&conn, row)
    }
    pub fn put_owned_key_record_at_revision(
        &self,
        row: &crate::owner_keys::OwnedKeyRecord,
        revision: u64,
    ) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        if self.1.load(std::sync::atomic::Ordering::Acquire) != revision {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Self::put_owned_key_record_conn(&conn, row)
    }
    fn put_owned_key_record_conn(conn: &Connection, row: &crate::owner_keys::OwnedKeyRecord) -> Result<()> {
        let record = serde_json::to_string(row).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        conn.execute("INSERT INTO owned_key_records (file_id, record) VALUES (?1, ?2) ON CONFLICT(file_id) DO UPDATE SET record = excluded.record", params![row.file_id, record])?;
        Ok(())
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn delete_owned_key_record(&self, id: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute("DELETE FROM owned_key_records WHERE file_id = ?1", [id])?;
        Ok(())
    }
    /// Task 2445: whether any owned_key_records are blocked or any files have
    /// empty paths (the symptom the null-envelope bug left). Used to decide
    /// whether a re-snapshot is needed. A damaged record is not one of them and does not end the tick
    /// (as [`Self::has_pending_owner_wrap`]).
    pub fn has_blocked_or_nameless_rows(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let has: bool = conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM owned_key_records
                WHERE CASE WHEN json_valid(record) THEN json_extract(record, '$.blocked_fingerprint') END IS NOT NULL
            ) OR EXISTS(
                SELECT 1 FROM files WHERE path = '' AND status != 'trashing'
            )",
            [],
            |r| r.get(0),
        )?;
        Ok(has)
    }
    /// Task 2445: whether the envelope-heal migration has run.
    pub fn envelope_heal_done(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn
            .query_row("SELECT 1 FROM sync_state WHERE key = 'envelope_heal_2445'", [], |_| {
                Ok(())
            })
            .optional()?
            .is_some())
    }
    /// Task 2445: mark the envelope-heal migration as done; the mark of its last try goes.
    pub fn mark_envelope_heal_done(&self) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES ('envelope_heal_2445', '1') ON CONFLICT(key) DO NOTHING",
            [],
        )?;
        conn.execute(
            "DELETE FROM sync_state
              WHERE key IN ('name_heal_2446_retry', 'envelope_heal_2445_asks', 'envelope_heal_2445_next_at')",
            [],
        )?;
        Ok(())
    }
    /// Task 2446: the last try of the name repair that did not succeed, `None` when none was made. A value this build
    /// cannot read counts as none.
    pub fn name_heal_retry(&self) -> Result<Option<NameHealRetry>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Self::name_heal_retry_conn(&conn)
    }
    fn name_heal_retry_conn(conn: &Connection) -> Result<Option<NameHealRetry>> {
        let stored: Option<String> = conn
            .query_row(
                "SELECT value FROM sync_state WHERE key = 'name_heal_2446_retry'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(retry) = stored.as_deref().and_then(NameHealRetry::parse) {
            return Ok(Some(retry));
        }
        // 0.9.3 kept the same two under keys of its own.
        let asks = Self::sync_state_i64(conn, "envelope_heal_2445_asks")?.unwrap_or(0);
        let next_at = Self::sync_state_i64(conn, "envelope_heal_2445_next_at")?.unwrap_or(0);
        Ok((asks > 0).then(|| NameHealRetry {
            failures: u32::try_from(asks).unwrap_or(u32::MAX),
            next_at,
        }))
    }
    /// Task 2446: a snapshot of the name repair begins at `now`. Counted, with the time the next one may be asked for,
    /// in the state database, so a restart keeps the wait. [`Self::mark_envelope_heal_done`] clears it.
    pub fn note_name_heal_begun(&self, now: i64) -> Result<NameHealRetry> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let failures = Self::name_heal_retry_conn(&conn)?
            .map_or(0, |retry| retry.failures)
            .saturating_add(1);
        let retry = NameHealRetry {
            failures,
            next_at: now.saturating_add(NameHealRetry::delay_secs(failures)),
        };
        Self::set_name_heal_retry_conn(&conn, retry)?;
        Ok(retry)
    }
    /// The pass `begun` never left this PC: its count and its wait are taken back. The mark stays, as an earlier pass
    /// may have lifted the blocks already.
    pub fn name_heal_was_offline(&self, begun: NameHealRetry) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let failures = begun.failures.saturating_sub(1);
        Self::set_name_heal_retry_conn(&conn, NameHealRetry { failures, next_at: 0 })
    }
    fn set_name_heal_retry_conn(conn: &Connection, retry: NameHealRetry) -> Result<()> {
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES ('name_heal_2446_retry', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![format!("{}:{}", retry.failures, retry.next_at)],
        )?;
        Ok(())
    }
}

/// Task 2446: the wait between two snapshots of the name repair that did not succeed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NameHealRetry {
    /// How many in a row began and did not succeed.
    pub failures: u32,
    /// The second from which the next one may be asked for.
    pub next_at: i64,
}

impl NameHealRetry {
    const FIRST_DELAY_SECS: i64 = 60;
    const MAX_DELAY_SECS: i64 = 60 * 60;

    /// One minute after the first, twice as long after each further one, at most an hour.
    fn delay_secs(failures: u32) -> i64 {
        let doublings = failures.saturating_sub(1).min(16);
        (Self::FIRST_DELAY_SECS << doublings).min(Self::MAX_DELAY_SECS)
    }

    /// Whether the next one may be asked for at `now`. A mark further ahead than the longest wait was written by a
    /// clock that has since been set back: it is not believed.
    pub fn is_due(&self, now: i64) -> bool {
        now >= self.next_at || self.next_at > now.saturating_add(Self::MAX_DELAY_SECS)
    }

    fn parse(stored: &str) -> Option<Self> {
        // 0.8.25 wrote a third field (rows left) after these two.
        let mut fields = stored.split(':');
        Some(Self {
            failures: fields.next()?.parse().ok()?,
            next_at: fields.next()?.parse().ok()?,
        })
    }
}
