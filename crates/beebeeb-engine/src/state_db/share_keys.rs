//! The items whose key still has to be stored for the members of a shared folder (`owner_keys/publish.rs`), and the
//! ones the person answered "Not now" to: `sync_state` rows per (shared folder, item), ids only, never a key. A
//! sign-out and an account switch clear them with the other rows of that table.

use super::*;

const OWED: &str = "shared_key_owed:";
/// The byte after `:`: the end of the range of keys that begin with [`OWED`].
const OWED_END: &str = "shared_key_owed;";
/// One row per item the person answered "Not now" to (or left out): the folder's question does not name it again.
const NOT_NOW: &str = "shared_key_not_now:";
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

fn not_now_key(root: &str, item: &str) -> String {
    format!("{NOT_NOW}{root}:{item}")
}

fn not_now_prefix(root: &str) -> String {
    format!("{NOT_NOW}{root}:")
}

impl StateDb {
    /// The members of `root` are owed the key of `item`. One that is owed already stays as it is. A "Not now" answer on
    /// `item` is forgotten, since it is in this folder again and has to be asked about. Nothing is written when the
    /// account changed since `revision` ([`StateDb::account_revision`]).
    pub fn owe_share_key(&self, root: &str, item: &str, made_here: bool, revision: u64) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        if self.1.load(std::sync::atomic::Ordering::Acquire) != revision {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let tx = conn.transaction()?;
        tx.prepare_cached("DELETE FROM sync_state WHERE key = ?1")?
            .execute([not_now_key(root, item)])?;
        tx.prepare_cached("INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO NOTHING")?
            .execute(params![owed_key(root, item), if made_here { "c:" } else { "m:" }])?;
        tx.commit()
    }

    /// The same for all that is in `folder` now, at any depth, by the index of the parents. Their "Not now" answers go
    /// with them.
    pub fn owe_share_keys_in(&self, root: &str, folder: &str, revision: u64) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        if self.1.load(std::sync::atomic::Ordering::Acquire) != revision {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let tx = conn.transaction()?;
        tx.prepare_cached(
            "WITH RECURSIVE sub(file_id) AS (
                 SELECT file_id FROM files WHERE parent_id = ?2
                 UNION
                 SELECT f.file_id FROM sub CROSS JOIN files f ON f.parent_id = sub.file_id
             )
             DELETE FROM sync_state WHERE key IN (SELECT ?1 || file_id FROM sub)",
        )?
        .execute(params![not_now_prefix(root), folder])?;
        let count = {
            let mut insert = tx.prepare_cached(
                "WITH RECURSIVE sub(file_id) AS (
                     SELECT file_id FROM files WHERE parent_id = ?4
                     UNION
                     SELECT f.file_id FROM sub CROSS JOIN files f ON f.parent_id = sub.file_id
                 )
                 INSERT INTO sync_state (key, value)
                 SELECT ?3 || file_id, 'm:' FROM sub WHERE length(file_id) = 36 LIMIT ?5
                 ON CONFLICT(key) DO NOTHING",
            )?;
            insert.execute(params![
                not_now_prefix(root),
                folder,
                owed_key(root, ""),
                folder,
                MOST_AT_ONCE
            ])?
        };
        tx.commit()?;
        Ok(count)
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
        let index = from.len() as i64 + 1;
        conn.prepare_cached(
            "SELECT substr(s.key, ?4), s.value FROM sync_state s
              WHERE s.key >= ?1 AND s.key < ?2
                AND NOT EXISTS (SELECT 1 FROM operation_queue o WHERE o.file_id = substr(s.key, ?4))
              ORDER BY s.key LIMIT ?3",
        )?
        .query_map(params![from, to, MOST_AT_ONCE, index], |row| {
            let value: String = row.get(1)?;
            let (how, first_try) = value.split_once(':').unwrap_or(("m", ""));
            Ok(OwedShareKey {
                item: row.get(0)?,
                made_here: how == "c",
                first_try: first_try.parse().ok(),
            })
        })?
        .collect::<Result<Vec<_>>>()
    }

    /// The ids of every item `root` is owed the key of, whether it is answered "Not now" (or left out) or still in the
    /// queue: what a later invitation or new link must leave out of `folder_keys`.
    pub fn owed_share_key_ids(&self, root: &str) -> Result<HashSet<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let from = owed_key(root, "");
        let to = format!("{OWED}{root};");
        let index = from.len() as i64 + 1;
        conn.prepare_cached(
            "SELECT substr(s.key, ?4) FROM sync_state s
              WHERE s.key >= ?1 AND s.key < ?2
              ORDER BY s.key LIMIT ?3",
        )?
        .query_map(params![from, to, MOST_AT_ONCE, index], |row| row.get(0))?
        .collect::<Result<HashSet<_>>>()
    }

    /// Every item `root` is owed the key of, those in the queue included, that the person has not answered "Not now"
    /// to: what the window lists. An item that is in the queue is listed, with why it cannot be shared yet.
    pub fn owed_share_keys_to_ask(&self, root: &str) -> Result<Vec<OwedShareKey>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let from = owed_key(root, "");
        let to = format!("{OWED}{root};");
        let index = from.len() as i64 + 1;
        conn.prepare_cached(
            "SELECT substr(s.key, ?2), s.value FROM sync_state s
              WHERE s.key >= ?1 AND s.key < ?3
                AND NOT EXISTS (SELECT 1 FROM sync_state n WHERE n.key = ?5 || substr(s.key, ?2))
              ORDER BY s.key LIMIT ?4",
        )?
        .query_map(
            params![from, index, to, MOST_AT_ONCE, not_now_prefix(root)],
            |row| {
                let value: String = row.get(1)?;
                let (how, first_try) = value.split_once(':').unwrap_or(("m", ""));
                Ok(OwedShareKey {
                    item: row.get(0)?,
                    made_here: how == "c",
                    first_try: first_try.parse().ok(),
                })
            },
        )?
        .collect::<Result<Vec<_>>>()
    }

    /// The person answered "Not now" to these items (or left them out): they are not asked about again.
    pub fn waive_owed_share_keys<'a>(
        &self,
        root: &str,
        items: impl IntoIterator<Item = &'a str>,
        now: i64,
    ) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;
        let mut count = 0;
        {
            let mut stmt =
                tx.prepare_cached("INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO NOTHING")?;
            let value = now.to_string();
            for item in items {
                count += stmt.execute(params![not_now_key(root, item), value])?;
            }
        }
        tx.commit()?;
        Ok(count)
    }

    /// The person answered "Not now" to `root`'s question: every item it would ask about now is not asked about again;
    /// items added later still are.
    pub fn waive_all_owed_share_keys(&self, root: &str, now: i64) -> Result<usize> {
        let items: Vec<String> = self
            .owed_share_keys_to_ask(root)?
            .into_iter()
            .map(|owed| owed.item)
            .collect();
        self.waive_owed_share_keys(root, items.iter().map(String::as_str), now)
    }

    /// These are stored, or never will be; their "Not now" answer goes with them.
    pub fn forget_owed_share_keys<'a>(&self, root: &str, items: impl IntoIterator<Item = &'a str>) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached("DELETE FROM sync_state WHERE key = ?1")?;
            for item in items {
                stmt.execute([owed_key(root, item)])?;
                stmt.execute([not_now_key(root, item)])?;
            }
        }
        tx.commit()
    }

    /// Nothing is owed to `root` any more.
    pub fn forget_all_owed_share_keys(&self, root: &str) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "DELETE FROM sync_state WHERE (key >= ?1 AND key < ?2) OR (key >= ?3 AND key < ?4)",
            params![
                owed_key(root, ""),
                format!("{OWED}{root};"),
                not_now_key(root, ""),
                format!("{NOT_NOW}{root};")
            ],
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
