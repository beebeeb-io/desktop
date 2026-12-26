//! The items whose key still has to be stored for the members of a shared folder (`owner_keys/publish.rs`), and the
//! ones the person answered "Not now" to: `sync_state` rows per (shared folder, item), ids only, never a key. The value
//! of a note is how the item came and when it was noted: `c:` made on this device, `m:` moved in on this device, `o:`
//! was there already (in the folder when it was compared, or added by another device).
//!
//! A sign-out and an account switch keep them, as they keep the custody ids: without them a later invitation would hand
//! out what was answered "Not now". Another account is never asked about them, since the folders are not its own.

use super::*;

const OWED: &str = "shared_key_owed:";
/// The byte after `:`: the end of the range of keys that begin with [`OWED`].
const OWED_END: &str = "shared_key_owed;";
/// One row per item the person answered "Not now" to (or left out): the folder's question does not name it again.
const NOT_NOW: &str = "shared_key_not_now:";
/// The end of the range of keys that begin with [`NOT_NOW`].
const NOT_NOW_END: &str = "shared_key_not_now;";
/// The notes as `LIKE` patterns: kept with the share rows (`share_marks::keep_share_trust_rows_sql`).
pub(super) const SHARE_KEY_NOTES: [&str; 2] = ["shared_key_owed:%", "shared_key_not_now:%"];
/// At most this many items of one shared folder are read or added at once.
const MOST_AT_ONCE: i64 = 100_000;

/// One item whose key a shared folder is still owed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedShareKey {
    pub item: String,
    /// Made on this device, so its key is the one of its id also before the server's list named it here.
    pub made_here: bool,
    /// It was in the folder already, or came from another device: `noted_at` is not when it came.
    pub found: bool,
    /// When it was noted, in seconds: for what this device added, when it came into the folder. `None`: noted by a
    /// version that did not write it down.
    pub noted_at: Option<i64>,
    /// The person answered "Not now" to it, or left it out.
    pub not_now: bool,
}

/// A row of (item, value, answered "Not now") as an [`OwedShareKey`].
fn owed_of(row: &rusqlite::Row<'_>) -> Result<OwedShareKey> {
    let value: String = row.get(1)?;
    let (how, noted_at) = value.split_once(':').unwrap_or(("m", ""));
    Ok(OwedShareKey {
        item: row.get(0)?,
        made_here: how == "c",
        found: how == "o",
        noted_at: noted_at.parse().ok(),
        not_now: row.get(2)?,
    })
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

/// A landing swapped `provisional` for `server`: what the members of a shared folder are owed of the item, and a "Not
/// now" to it, follow. The item was made on this device, so its key is the one of its new id.
pub(super) fn move_share_key_notes_conn(conn: &Connection, provisional: &str, server: &str) -> Result<()> {
    conn.prepare_cached(
        "UPDATE OR REPLACE sync_state
            SET key = substr(key, 1, length(key) - length(?1)) || ?2, value = 'c:' || substr(value, 3)
          WHERE key >= ?3 AND key < ?4 AND substr(key, -length(?1) - 1) = ':' || ?1",
    )?
    .execute(params![provisional, server, OWED, OWED_END])?;
    conn.prepare_cached(
        "UPDATE OR REPLACE sync_state SET key = substr(key, 1, length(key) - length(?1)) || ?2
          WHERE key >= ?3 AND key < ?4 AND substr(key, -length(?1) - 1) = ':' || ?1",
    )?
    .execute(params![provisional, server, NOT_NOW, NOT_NOW_END])?;
    Ok(())
}

impl StateDb {
    /// The members of `root` are owed the key of `item`, noted now. One that is owed already keeps its first time. A
    /// "Not now" answer on `item` is forgotten and its time is now again, since it is in this folder again and has to be
    /// asked about. A note that it was there already becomes the one of this change. Nothing is written when the account
    /// changed since `revision` ([`StateDb::account_revision`]).
    pub fn owe_share_key(&self, root: &str, item: &str, made_here: bool, revision: u64) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        if self.1.load(std::sync::atomic::Ordering::Acquire) != revision {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let tx = conn.transaction()?;
        let answered = tx
            .prepare_cached("DELETE FROM sync_state WHERE key = ?1")?
            .execute([not_now_key(root, item)])?
            > 0;
        let now = chrono::Utc::now().timestamp();
        tx.prepare_cached(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2 || ?3)
             ON CONFLICT(key) DO UPDATE
              SET value = CASE WHEN substr(sync_state.value, 1, 2) = 'o:' THEN excluded.value
                               ELSE substr(sync_state.value, 1, 2) || ?3 END
              WHERE ?4 OR substr(sync_state.value, 1, 2) = 'o:'",
        )?
        .execute(params![owed_key(root, item), if made_here { "c:" } else { "m:" }, now, answered])?;
        tx.commit()
    }

    /// Notes `items` as owed to the members of `root` and there already, in one transaction: the folder does not hold
    /// their keys, seen when it was compared or when a later invitation or link left them out. One that is noted already
    /// stays as it is, its answer too.
    pub fn owe_left_out_share_keys<'a>(
        &self,
        root: &str,
        items: impl IntoIterator<Item = &'a str>,
        revision: u64,
    ) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        if self.1.load(std::sync::atomic::Ordering::Acquire) != revision {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let tx = conn.transaction()?;
        {
            let mut stmt =
                tx.prepare_cached("INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO NOTHING")?;
            let value = format!("o:{}", chrono::Utc::now().timestamp());
            for item in items {
                stmt.execute(params![owed_key(root, item), value])?;
            }
        }
        tx.commit()
    }

    /// [`StateDb::owe_share_key`] for all that is in `folder` now, at any depth, by the index of the parents. Their "Not
    /// now" answers go with them.
    pub fn owe_share_keys_in(&self, root: &str, folder: &str, revision: u64) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        if self.1.load(std::sync::atomic::Ordering::Acquire) != revision {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let tx = conn.transaction()?;
        let count = tx
            .prepare_cached(
                "WITH RECURSIVE sub(file_id) AS (
                     SELECT file_id FROM files WHERE parent_id = ?1
                     UNION
                     SELECT f.file_id FROM sub CROSS JOIN files f ON f.parent_id = sub.file_id
                 )
                 INSERT INTO sync_state (key, value)
                 SELECT ?2 || file_id, 'm:' || ?3 FROM sub WHERE length(file_id) = 36 LIMIT ?4
                 ON CONFLICT(key) DO UPDATE
                  SET value = CASE WHEN substr(sync_state.value, 1, 2) = 'o:' THEN excluded.value
                                   ELSE substr(sync_state.value, 1, 2) || ?3 END
                  WHERE substr(sync_state.value, 1, 2) = 'o:'
                     OR EXISTS (SELECT 1 FROM sync_state n WHERE n.key = ?5 || substr(excluded.key, ?6))",
            )?
            .execute(params![
                folder,
                owed_key(root, ""),
                chrono::Utc::now().timestamp(),
                MOST_AT_ONCE,
                not_now_prefix(root),
                owed_key(root, "").len() as i64 + 1
            ])?;
        tx.prepare_cached(
            "WITH RECURSIVE sub(file_id) AS (
                 SELECT file_id FROM files WHERE parent_id = ?1
                 UNION
                 SELECT f.file_id FROM sub CROSS JOIN files f ON f.parent_id = sub.file_id
             )
             DELETE FROM sync_state WHERE key IN (SELECT ?2 || file_id FROM sub)",
        )?
        .execute(params![folder, not_now_prefix(root)])?;
        tx.commit()?;
        Ok(count)
    }

    /// The account's own items in `root`, at any depth, last changed on the server before `before` (seconds) and without a
    /// change in the queue.
    pub fn own_items_in(&self, root: &str, before: i64) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "WITH RECURSIVE sub(file_id) AS (
                 SELECT file_id FROM files WHERE parent_id = ?1
                 UNION
                 SELECT f.file_id FROM sub CROSS JOIN files f ON f.parent_id = sub.file_id
             )
             SELECT f.file_id FROM sub CROSS JOIN files f ON f.file_id = sub.file_id
              WHERE f.namespace <> 'shared_with_me' AND f.status NOT IN ('trashing', 'uploading')
                AND f.remote_updated_at > 0 AND f.remote_updated_at < ?2 AND length(f.file_id) = 36
                AND NOT EXISTS (SELECT 1 FROM operation_queue o WHERE o.file_id = f.file_id)
              LIMIT ?3",
        )?
        .query_map(params![root, before, MOST_AT_ONCE], |row| row.get(0))?
        .collect::<Result<Vec<_>>>()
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
            "SELECT substr(s.key, ?4), s.value, EXISTS(SELECT 1 FROM sync_state n WHERE n.key = ?5 || substr(s.key, ?4))
               FROM sync_state s
              WHERE s.key >= ?1 AND s.key < ?2
                AND NOT EXISTS (SELECT 1 FROM operation_queue o WHERE o.file_id = substr(s.key, ?4))
              ORDER BY s.key LIMIT ?3",
        )?
        .query_map(params![from, to, MOST_AT_ONCE, index, not_now_prefix(root)], owed_of)?
        .collect::<Result<Vec<_>>>()
    }

    /// The ids of every item `root` is owed the key of, whether it is answered "Not now" (or left out) or still in the
    /// queue: what a later invitation or new link must leave out of `folder_keys`. All of them, without a limit.
    pub fn owed_share_key_ids(&self, root: &str) -> Result<HashSet<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let from = owed_key(root, "");
        let to = format!("{OWED}{root};");
        let index = from.len() as i64 + 1;
        conn.prepare_cached("SELECT substr(s.key, ?3) FROM sync_state s WHERE s.key >= ?1 AND s.key < ?2")?
            .query_map(params![from, to, index], |row| row.get(0))?
            .collect::<Result<HashSet<_>>>()
    }

    /// Every item `root` is owed the key of, those in the queue and those answered "Not now" included
    /// ([`OwedShareKey::not_now`]): what the question and the window People list.
    pub fn owed_share_keys_to_ask(&self, root: &str) -> Result<Vec<OwedShareKey>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let from = owed_key(root, "");
        let to = format!("{OWED}{root};");
        let index = from.len() as i64 + 1;
        conn.prepare_cached(
            "SELECT substr(s.key, ?2), s.value,
                    EXISTS(SELECT 1 FROM sync_state n WHERE n.key = ?5 || substr(s.key, ?2))
               FROM sync_state s
              WHERE s.key >= ?1 AND s.key < ?3
              ORDER BY s.key LIMIT ?4",
        )?
        .query_map(params![from, index, to, MOST_AT_ONCE, not_now_prefix(root)], owed_of)?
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

    /// Whether `file_id` has a change in the queue, by the queue's index of the files.
    pub fn has_queued_change(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM operation_queue WHERE file_id = ?1)")?
            .query_row([file_id], |row| row.get(0))
    }
}
