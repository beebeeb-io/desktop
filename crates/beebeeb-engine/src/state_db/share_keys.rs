//! The items whose key still has to be stored for the members of a shared folder (`owner_keys/publish.rs`): one
//! `sync_state` row per (shared folder, item), ids only, never a key. A sign-out and an account switch clear them with
//! the other account rows of that table.

use super::*;

const OWED: &str = "shared_key_owed:";
/// The byte after `:`: the end of the range of keys that begin with [`OWED`].
const OWED_END: &str = "shared_key_owed;";
/// At most this many items of one shared folder are read or added at once.
const MOST_AT_ONCE: i64 = 100_000;

/// One item whose key a shared folder is still owed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedShareKey {
    pub item: String,
    /// Made on this device, so its key is the one of its id also before the server's list named it here.
    pub made_here: bool,
    /// When it was first tried without an answer, in seconds.
    pub first_try: Option<i64>,
}

fn owed_key(root: &str, item: &str) -> String {
    format!("{OWED}{root}:{item}")
}

impl StateDb {
    /// The members of `root` are owed the key of `item`. One that is owed already stays as it is. Nothing is written when
    /// the account changed since `revision` ([`StateDb::account_revision`]).
    pub fn owe_share_key(&self, root: &str, item: &str, made_here: bool, revision: u64) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        if self.1.load(std::sync::atomic::Ordering::Acquire) != revision {
            return Err(rusqlite::Error::InvalidQuery);
        }
        conn.prepare_cached("INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO NOTHING")?
            .execute(params![owed_key(root, item), if made_here { "c:" } else { "m:" }])?;
        Ok(())
    }

    /// The same for all that is in `folder` now, at any depth, by the index of the parents.
    pub fn owe_share_keys_in(&self, root: &str, folder: &str, revision: u64) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        if self.1.load(std::sync::atomic::Ordering::Acquire) != revision {
            return Err(rusqlite::Error::InvalidQuery);
        }
        conn.execute(
            "WITH RECURSIVE sub(file_id) AS (
                 SELECT file_id FROM files WHERE parent_id = ?2
                 UNION
                 SELECT f.file_id FROM sub CROSS JOIN files f ON f.parent_id = sub.file_id
             )
             INSERT INTO sync_state (key, value)
             SELECT ?1 || file_id, 'm:' FROM sub WHERE length(file_id) = 36 LIMIT ?3
             ON CONFLICT(key) DO NOTHING",
            params![owed_key(root, ""), folder, MOST_AT_ONCE],
        )
    }

    /// The shared folders that are owed a key: one step in the index of the keys per folder.
    pub fn roots_owed_share_keys(&self) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt =
            conn.prepare_cached("SELECT key FROM sync_state WHERE key >= ?1 AND key < ?2 ORDER BY key LIMIT 1")?;
        let mut roots = Vec::new();
        let mut from = OWED.to_string();
        while let Some(key) = stmt
            .query_row(params![from, OWED_END], |row| row.get::<_, String>(0))
            .optional()?
        {
            let Some((root, _)) = key[OWED.len()..].split_once(':') else {
                break;
            };
            from = format!("{OWED}{root};");
            roots.push(root.to_string());
        }
        Ok(roots)
    }

    /// The items `root` is owed the key of, without those that still have a change in the queue: the server does not have
    /// them yet, or not at this place.
    pub fn owed_share_keys(&self, root: &str) -> Result<Vec<OwedShareKey>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let from = owed_key(root, "");
        let to = format!("{OWED}{root};");
        conn.prepare_cached(
            "SELECT substr(s.key, ?4), s.value FROM sync_state s
              WHERE s.key >= ?1 AND s.key < ?2
                AND NOT EXISTS (SELECT 1 FROM operation_queue o WHERE o.file_id = substr(s.key, ?4))
              ORDER BY s.key LIMIT ?3",
        )?
        .query_map(params![from, to, MOST_AT_ONCE, from.len() as i64 + 1], |row| {
            let value: String = row.get(1)?;
            let (how, first_try) = value.split_once(':').unwrap_or(("m", ""));
            Ok(OwedShareKey {
                item: row.get(0)?,
                made_here: how == "c",
                first_try: first_try.parse().ok(),
            })
        })?
        .collect()
    }

    /// These are stored, or never will be.
    pub fn forget_owed_share_keys<'a>(&self, root: &str, items: impl IntoIterator<Item = &'a str>) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached("DELETE FROM sync_state WHERE key = ?1")?;
            for item in items {
                stmt.execute([owed_key(root, item)])?;
            }
        }
        tx.commit()
    }

    /// Nothing is owed to `root` any more.
    pub fn forget_all_owed_share_keys(&self, root: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "DELETE FROM sync_state WHERE key >= ?1 AND key < ?2",
            params![owed_key(root, ""), format!("{OWED}{root};")],
        )?;
        Ok(())
    }

    /// These were tried at `now` and wait on: the first try is written down once.
    pub fn note_owed_share_keys_tried<'a>(
        &self,
        root: &str,
        items: impl IntoIterator<Item = &'a str>,
        now: i64,
    ) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;
        {
            let mut stmt =
                tx.prepare_cached("UPDATE sync_state SET value = value || ?2 WHERE key = ?1 AND value IN ('c:', 'm:')")?;
            for item in items {
                stmt.execute(params![owed_key(root, item), now.to_string()])?;
            }
        }
        tx.commit()
    }

    /// Whether `file_id` has a change in the queue, by the queue's index of the files.
    pub fn has_queued_change(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM operation_queue WHERE file_id = ?1)")?
            .query_row([file_id], |row| row.get(0))
    }
}
