//! dc-136b: a row whose newest server name could not be decrypted (an old client, a wrong key, a damaged blob).
//! The row keeps its last good path, so the file on disk keeps its name; this mark is the honest state the
//! window shows ("name could not be read") until a later listing carries a name that decrypts.
//!
//! dc-136c: a mark is not final. When the keys this PC holds change (the vault is unlocked, the account's key is
//! rotated, the key of an accepted share or an owner record arrives), [`StateDb::retry_unreadable_names`] asks for
//! the server's list again; the sync applies every marked row from that list, whatever its times say, and a name
//! that now opens replaces the kept one and clears the mark.

use super::*;

impl StateDb {
    /// Mark or clear `file_id`'s unreadable name. Returns whether the stored mark changed (an unknown id, or a
    /// mark that already says so, changes nothing).
    pub fn set_name_unreadable(&self, file_id: &str, unreadable: bool) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn
            .prepare_cached(
                "UPDATE files SET name_unreadable = ?2 WHERE file_id = ?1 AND COALESCE(name_unreadable, 0) IS NOT ?2",
            )?
            .execute(params![file_id, i64::from(unreadable)])?
            > 0)
    }

    /// Mark every file of the shared folder `root_id`: its keys do not open here, so nothing in it can be fetched. Each
    /// refresh of the share after they open again decides per file. Reads that share's rows (`idx_files_shared_root`).
    pub(crate) fn mark_share_unreadable(&self, root_id: &str) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "UPDATE files SET name_unreadable = 1 WHERE shared_root_id = ?1 AND namespace = 'shared_with_me'
                AND item_kind = 'file' AND COALESCE(name_unreadable, 0) = 0",
        )?
        .execute(params![root_id])
    }

    /// Whether `file_id`'s newest server name could not be read. `false` for an unknown id.
    pub fn name_unreadable(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let flag: Option<Option<i64>> = conn
            .prepare_cached("SELECT name_unreadable FROM files WHERE file_id = ?1")?
            .query_row(params![file_id], |r| r.get(0))
            .optional()?;
        Ok(flag.flatten().is_some_and(|flag| flag != 0))
    }

    /// Whether the version Beebeeb holds of `file_id` cannot be opened with the keys here: its name could not be read,
    /// or its key record is blocked (an item of a share is read with the share's key, never with a record). The bytes
    /// on this PC then stay.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(crate) fn served_version_unreadable(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM files WHERE file_id = ?1 AND COALESCE(name_unreadable, 0) <> 0)
                 OR EXISTS(SELECT 1 FROM owned_key_records WHERE file_id = ?1
                    AND NOT EXISTS(SELECT 1 FROM files WHERE file_id = ?1 AND namespace = 'shared_with_me')
                    AND CASE WHEN json_valid(record) THEN json_extract(record, '$.blocked_fingerprint') END IS NOT NULL)",
        )?
        .query_row(params![file_id], |r| r.get(0))
    }

    /// The ids of the rows with the mark, in one read (a folder's listing asks once, not once per row).
    pub fn unreadable_name_ids(&self) -> Result<std::collections::HashSet<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached("SELECT file_id FROM files WHERE COALESCE(name_unreadable, 0) <> 0")?;
        stmt.query_map([], |r| r.get::<_, String>(0))?.collect()
    }

    /// How many rows carry the mark, without the ones shared with this account: the server's list, which is asked for
    /// again because of them, does not name those. Each refresh of the shares reads them again.
    pub fn unreadable_name_count(&self) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Self::unreadable_name_count_conn(&conn)
    }

    fn unreadable_name_count_conn(conn: &Connection) -> Result<usize> {
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM files WHERE COALESCE(name_unreadable, 0) <> 0 AND namespace <> 'shared_with_me'",
            [],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// dc-136c: the keys this PC holds changed, so every name that could not be read is tried again: when at least
    /// one row is marked, the server's list is asked for again (the count and the request in one lock). Returns
    /// how many rows wait for it; with none, nothing is asked. The marks stay until a name really opens, so a
    /// call that changes nothing costs one list and is no loop: only a key change calls this.
    #[track_caller]
    pub fn retry_unreadable_names(&self) -> Result<usize> {
        self.retry_unreadable_names_inner(None)
    }

    /// mac-250: [`Self::retry_unreadable_names`] for the unlock at every launch. The list is asked for again only
    /// when the key is not the one the marks were last tried under (`key_tag`, see [`unlock_key_tag`]): a name no
    /// key opens stays marked for good, and asking after every launch made a whole-tree re-snapshot per launch.
    #[track_caller]
    pub fn retry_unreadable_names_for_key(&self, key_tag: &str) -> Result<usize> {
        self.retry_unreadable_names_inner(Some(key_tag))
    }

    #[track_caller]
    fn retry_unreadable_names_inner(&self, key_tag: Option<&str>) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let marked = Self::unreadable_name_count_conn(&conn)?;
        if marked > 0 {
            if let Some(tag) = key_tag {
                let tried: Option<String> = conn
                    .query_row(
                        "SELECT value FROM sync_state WHERE key = ?1",
                        params![Self::UNREADABLE_TRIED_KEY],
                        |r| r.get(0),
                    )
                    .optional()?;
                if tried.as_deref() == Some(tag) {
                    tracing::info!(
                        marked,
                        "unreadable names: same key as the last try; no new list is asked for"
                    );
                    return Ok(marked);
                }
                conn.execute(
                    "INSERT INTO sync_state (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![Self::UNREADABLE_TRIED_KEY, tag],
                )?;
            }
            Self::request_resnapshot_conn(&conn)?;
        }
        Ok(marked)
    }
}

/// mac-250: a short tag of the vault key (a domain-separated SHA-256, 8 bytes in hex), so the state db can tell
/// "the key changed" from "the same key again" without holding the key.
pub fn unlock_key_tag(master_key: &[u8; 32]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"beebeeb/unreadable-names-tried/v1");
    h.update(master_key);
    h.finalize()[..8].iter().map(|b| format!("{b:02x}")).collect()
}
