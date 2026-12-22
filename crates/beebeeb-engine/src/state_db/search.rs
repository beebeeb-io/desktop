//! The search index's own tables (drive-mac-093-10): the names the index matches live here and are read by query, never
//! held in memory.
//!
//! - `search_names`: one row per file the search offers, made from its name by `desktop_search` (the name as core
//!   normalizes it, its tokens and lower-case form when they cannot be read off that, the buckets it has items in). It
//!   is what `files.path` already says, as protected as that: the row goes in the transaction that deletes the file's
//!   row, and the whole table with the account's data (`ACCOUNT_TABLES`).
//! - `search_dirty`: the ids whose `files` row changed since the index last read it, written by triggers, in order (a
//!   number is never given twice, so two refreshes at once drop no change unread). An
//!   empty id asks for a walk over every row (the Backups root changed, so what is hidden may have).
//! - `search_buckets`: what each bucket holds, as one number (`desktop_search::digest`). A change of a name in a bucket
//!   deletes the bucket's row in the same transaction, so a row that is there is true. Row -1 is the format the names
//!   were made with; it is written when every row was read once.
//!
//! Owns: the tables, their triggers and reads. Must not: decide what is offered, how a name is normalized or what
//! matches (`desktop_search`), or log a name or an id.

use rusqlite::TransactionBehavior;
use rusqlite::types::ValueRef;

use super::*;

/// The row of `search_buckets` that holds the format.
const FORMAT_ROW: i64 = -1;

/// Whether the key record in `column` is blocked. A record that is no JSON is not (and never fails the write that
/// fires a trigger).
fn blocked_sql(column: &str) -> String {
    format!(
        "(CASE WHEN json_valid({column}) THEN json_extract({column}, '$.blocked_fingerprint') IS NOT NULL ELSE 0 END)"
    )
}

/// Create the tables and triggers (`IF NOT EXISTS`, so a re-open is a no-op). A database from before them has no
/// format row, so its first refresh reads every file once.
pub(super) fn create_tables(conn: &Connection) -> Result<()> {
    // What goes with a name: the numbers of the buckets it had items in.
    let forget_old = "DELETE FROM search_buckets
             WHERE ((SELECT buckets FROM search_names WHERE file_id = OLD.file_id) >> bucket) & 1;
             DELETE FROM search_names WHERE file_id = OLD.file_id;";
    let (old, new) = (blocked_sql("OLD.record"), blocked_sql("NEW.record"));
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS search_names (
             file_id TEXT PRIMARY KEY,
             normalized TEXT NOT NULL,
             tokens TEXT,
             lower TEXT,
             buckets INTEGER NOT NULL,
             shared INTEGER NOT NULL
         ) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS search_dirty (seq INTEGER PRIMARY KEY AUTOINCREMENT, file_id TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS search_buckets (bucket INTEGER PRIMARY KEY, digest BLOB NOT NULL);
         CREATE TRIGGER IF NOT EXISTS files_search_after_insert AFTER INSERT ON files
         BEGIN
             INSERT INTO search_dirty (file_id) VALUES (NEW.file_id);
         END;
         CREATE TRIGGER IF NOT EXISTS files_search_after_update AFTER UPDATE OF path, item_kind, namespace ON files
         WHEN NEW.path IS NOT OLD.path OR NEW.item_kind IS NOT OLD.item_kind OR NEW.namespace IS NOT OLD.namespace
         BEGIN
             INSERT INTO search_dirty (file_id) VALUES (NEW.file_id);
         END;
         CREATE TRIGGER IF NOT EXISTS files_search_after_rekey AFTER UPDATE OF file_id ON files
         WHEN NEW.file_id IS NOT OLD.file_id
         BEGIN
             {forget_old}
             INSERT INTO search_dirty (file_id) VALUES (NEW.file_id);
         END;
         CREATE TRIGGER IF NOT EXISTS files_search_after_delete AFTER DELETE ON files
         WHEN EXISTS (SELECT 1 FROM search_names WHERE file_id = OLD.file_id)
         BEGIN
             {forget_old}
             INSERT INTO search_dirty (file_id) VALUES (OLD.file_id);
         END;
         CREATE TRIGGER IF NOT EXISTS files_search_root_insert AFTER INSERT ON files
         WHEN NEW.system_role IS NOT NULL
         BEGIN
             INSERT INTO search_dirty (file_id) VALUES ('');
         END;
         CREATE TRIGGER IF NOT EXISTS files_search_root_update AFTER UPDATE OF system_role, path ON files
         WHEN NEW.system_role IS NOT OLD.system_role OR (NEW.system_role IS NOT NULL AND NEW.path IS NOT OLD.path)
         BEGIN
             INSERT INTO search_dirty (file_id) VALUES ('');
         END;
         CREATE TRIGGER IF NOT EXISTS files_search_root_delete AFTER DELETE ON files
         WHEN OLD.system_role IS NOT NULL
         BEGIN
             INSERT INTO search_dirty (file_id) VALUES ('');
         END;
         CREATE TRIGGER IF NOT EXISTS owned_key_records_search_insert AFTER INSERT ON owned_key_records
         WHEN {new}
         BEGIN
             INSERT INTO search_dirty (file_id) VALUES (NEW.file_id);
         END;
         CREATE TRIGGER IF NOT EXISTS owned_key_records_search_update AFTER UPDATE OF record ON owned_key_records
         WHEN {new} IS NOT {old}
         BEGIN
             INSERT INTO search_dirty (file_id) VALUES (NEW.file_id);
         END;
         CREATE TRIGGER IF NOT EXISTS owned_key_records_search_delete AFTER DELETE ON owned_key_records
         WHEN {old}
         BEGIN
             INSERT INTO search_dirty (file_id) VALUES (OLD.file_id);
         END;"
    ))
}

/// What the index reads of a `files` row. No `Debug`: it holds a decrypted path.
pub(crate) struct SearchSource {
    pub file_id: String,
    pub path: String,
    pub is_folder: bool,
    pub shared_with_me: bool,
    pub blocked: bool,
}

/// A row of `search_names` to write. No `Debug`: it holds a decrypted name.
#[derive(PartialEq, Eq)]
pub(crate) struct SearchName {
    pub normalized: String,
    /// `\n` before, between and after the tokens; `None` when they are `normalized` split at its separators.
    pub tokens: Option<String>,
    /// The name in lower case; `None` when that is `normalized`.
    pub lower: Option<String>,
    /// Bit `b` is set when the file has an item in bucket `b`.
    pub buckets: u64,
    pub shared_with_me: bool,
}

/// A row of `search_names` while a scan stands on it: borrowed from SQLite, nothing is copied.
pub(crate) struct SearchRow<'a> {
    pub file_id: &'a str,
    pub normalized: &'a str,
    pub tokens: Option<&'a str>,
    pub lower: Option<&'a str>,
    pub shared_with_me: bool,
}

/// The live paths, for a scan that needs one of a file it stands on.
pub(crate) struct SearchPaths<'c>(&'c Connection);

impl SearchPaths<'_> {
    pub fn path(&self, file_id: &str) -> Result<Option<String>> {
        self.0
            .prepare_cached("SELECT path FROM files WHERE file_id = ?1")?
            .query_row(params![file_id], |row| row.get(0))
            .optional()
    }
}

/// The changes waiting for the index, oldest first.
pub(crate) struct SearchChanges {
    pub ids: Vec<String>,
    /// The last of them, for [`StateDb::update_search_names`].
    pub last: i64,
    /// One of them asks for a walk over every row.
    pub every_row: bool,
}

/// Which rows a page of a refresh reads.
pub(crate) enum SearchPage<'a> {
    /// These ids, then the changes up to `last` are done.
    Changed { ids: &'a [String], last: i64 },
    /// At most `limit` rows of `files` after the id `after`, in id order: `search_names` is laid out in that order, so
    /// a walk that fills it writes its pages one after another.
    Walk { after: &'a str, limit: usize },
}

/// The rows a quick search still has to look at. SQLite leaves out what cannot be an answer: handing a row over costs
/// several times what reading it does. What is left may hold rows that are none; every answer is among them.
pub(crate) struct SearchWanted<'a> {
    /// Rows after this id.
    pub after: &'a str,
    /// Every answer has one of these in its normalized name or at the start of a token. None: any row may be one.
    pub words: &'a [&'a str],
    /// There are answers enough whose name starts with the first; only one that does too, and is not after the second
    /// in lower case, can still be better.
    pub starts: Option<(&'a str, &'a str)>,
}

/// More words than this are not looked for in SQL (an expression has a greatest depth).
const MOST_WORDS: usize = 8;

/// The rows `wanted` leaves, in id order, until `each` answers `false`.
fn find_conn(
    conn: &Connection,
    wanted: &SearchWanted<'_>,
    mut each: impl FnMut(&SearchRow<'_>) -> Result<bool>,
) -> Result<()> {
    let mut sql =
        String::from("SELECT file_id, normalized, tokens, lower, shared FROM search_names WHERE file_id > ?1");
    let mut values: Vec<rusqlite::types::Value> = vec![wanted.after.to_string().into()];
    if let Some((needle, last)) = wanted.starts {
        // A name that starts with what may be white space can be the whole query without starting with it, and one that
        // is the whole query is better than the last whatever it sorts as: '!' to '~' are the characters that settle it.
        sql.push_str(
            " AND (normalized < '!' OR normalized >= char(127) OR (instr(normalized, ?2) = 1
               AND (coalesce(lower, normalized) <= ?3 OR substr(normalized, ?4, 1) NOT BETWEEN '!' AND '~')))",
        );
        values.extend([
            needle.to_string().into(),
            last.to_string().into(),
            (needle.chars().count() as i64 + 1).into(),
        ]);
    } else if (1..=MOST_WORDS).contains(&wanted.words.len()) {
        let mut any = Vec::new();
        for word in wanted.words {
            any.push(format!(
                "instr(normalized, ?{}) OR instr(tokens, ?{})",
                values.len() + 1,
                values.len() + 2
            ));
            values.extend([word.to_string().into(), format!("\n{word}").into()]);
        }
        sql.push_str(&format!(" AND ({})", any.join(" OR ")));
    }
    sql.push_str(" ORDER BY file_id");
    let mut stmt = conn.prepare_cached(&sql)?;
    each_row(stmt.query(rusqlite::params_from_iter(values))?, |row| each(row))
}

/// Every row with an item in one of `buckets`, in id order.
fn scan_conn(conn: &Connection, buckets: u64, mut each: impl FnMut(&SearchRow<'_>) -> Result<()>) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "SELECT file_id, normalized, tokens, lower, shared FROM search_names WHERE (buckets & ?1) != 0",
    )?;
    // The mask is an `i64` of the same bits.
    each_row(stmt.query(params![buckets as i64])?, |row| each(row).map(|()| true))
}

fn each_row(mut rows: rusqlite::Rows<'_>, mut each: impl FnMut(&SearchRow<'_>) -> Result<bool>) -> Result<()> {
    let optional = |value: ValueRef<'_>| matches!(value, ValueRef::Null);
    while let Some(row) = rows.next()? {
        let (tokens, lower) = (row.get_ref(2)?, row.get_ref(3)?);
        if !each(&SearchRow {
            file_id: row.get_ref(0)?.as_str()?,
            normalized: row.get_ref(1)?.as_str()?,
            tokens: if optional(tokens) { None } else { Some(tokens.as_str()?) },
            lower: if optional(lower) { None } else { Some(lower.as_str()?) },
            shared_with_me: row.get_ref(4)?.as_i64()? != 0,
        })? {
            break;
        }
    }
    Ok(())
}

impl StateDb {
    /// Which database this connection is of: its file.
    pub(crate) fn database_file(&self) -> String {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.path().unwrap_or_default().to_string()
    }

    /// Between two pages of a refresh: a thread that waits for the connection (a File Provider request) takes it before
    /// the refresh does again.
    pub(crate) fn let_waiting_readers_in(&self) {
        self.0.let_one_in();
    }

    /// The format every name was made with, once every row was read.
    pub(crate) fn search_format(&self) -> Result<Option<Vec<u8>>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached("SELECT digest FROM search_buckets WHERE bucket = ?1")?
            .query_row(params![FORMAT_ROW], |row| row.get(0))
            .optional()
    }

    /// WRITES: every row of `files` was read with `format`.
    pub(crate) fn put_search_format(&self, format: &[u8]) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT OR REPLACE INTO search_buckets (bucket, digest) VALUES (?1, ?2)",
            params![FORMAT_ROW, format],
        )?;
        Ok(())
    }

    /// WRITES: no bucket's number is known, and the names are of no format.
    pub(crate) fn forget_search_buckets(&self) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute("DELETE FROM search_buckets", [])?;
        Ok(())
    }

    /// The oldest `limit` changes the index has not read.
    pub(crate) fn search_changes(&self, limit: usize) -> Result<SearchChanges> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached("SELECT seq, file_id FROM search_dirty ORDER BY seq LIMIT ?1")?;
        let mut rows = stmt.query(params![limit as i64])?;
        let mut changes = SearchChanges {
            ids: Vec::new(),
            last: 0,
            every_row: false,
        };
        while let Some(row) = rows.next()? {
            changes.last = row.get(0)?;
            let id: String = row.get(1)?;
            if id.is_empty() {
                changes.every_row = true;
            } else {
                changes.ids.push(id);
            }
        }
        changes.ids.sort_unstable();
        changes.ids.dedup();
        Ok(changes)
    }

    /// The newest change there is: a walk that starts after this reads all of them.
    pub(crate) fn last_search_change(&self) -> Result<i64> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM search_dirty", [], |row| row.get(0))
    }

    /// WRITES: the changes up to `last` are done.
    pub(crate) fn search_changes_done(&self, last: i64) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute("DELETE FROM search_dirty WHERE seq <= ?1", params![last])?;
        Ok(())
    }

    /// WRITES: `page`'s rows of `search_names` are what `make` says of their `files` rows now, in one transaction.
    /// Answers how many names were added, renamed or removed, and for a walk the id to go on from (`None`: it is over).
    pub(crate) fn update_search_names(
        &self,
        page: SearchPage<'_>,
        make: impl Fn(&SearchSource) -> Option<SearchName>,
    ) -> Result<(usize, Option<String>)> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut changed = 0;
        let mut next = None;
        {
            let read = |row: &rusqlite::Row<'_>| -> Result<(SearchSource, Option<SearchName>)> {
                let source = SearchSource {
                    file_id: row.get(0)?,
                    path: row.get(1)?,
                    is_folder: ItemKind::from_str(row.get_ref(2)?.as_str()?) == ItemKind::Folder,
                    shared_with_me: Namespace::from_str(row.get_ref(3)?.as_str()?) == Namespace::SharedWithMe,
                    blocked: row.get::<_, Option<bool>>(4)?.unwrap_or(false),
                };
                let stored = match row.get::<_, Option<String>>(5)? {
                    None => None,
                    Some(normalized) => Some(SearchName {
                        normalized,
                        tokens: row.get(6)?,
                        lower: row.get(7)?,
                        buckets: row.get::<_, i64>(8)? as u64,
                        shared_with_me: row.get(9)?,
                    }),
                };
                Ok((source, stored))
            };
            let select = format!(
                "SELECT f.file_id, f.path, f.item_kind, f.namespace, {},
                        s.normalized, s.tokens, s.lower, s.buckets, s.shared
                 FROM files f
                 LEFT JOIN owned_key_records k ON k.file_id = f.file_id
                 LEFT JOIN search_names s ON s.file_id = f.file_id",
                blocked_sql("k.record")
            );
            // Read before anything is written: a scan never stands on a table its own page changes.
            let mut rows = Vec::new();
            match &page {
                SearchPage::Changed { ids, .. } => {
                    let mut stmt = tx.prepare_cached(&format!("{select} WHERE f.file_id = ?1"))?;
                    for id in *ids {
                        match stmt.query_row(params![id], read).optional()? {
                            Some(row) => rows.push(row),
                            // Its row is gone, and its name went with it.
                            None => changed += 1,
                        }
                    }
                }
                SearchPage::Walk { after, limit } => {
                    let mut stmt =
                        tx.prepare_cached(&format!("{select} WHERE f.file_id > ?1 ORDER BY f.file_id LIMIT ?2"))?;
                    for row in stmt.query_map(params![after, *limit as i64], read)? {
                        rows.push(row?);
                    }
                    if rows.len() == *limit {
                        next = rows.last().map(|(source, _)| source.file_id.clone());
                    }
                }
            }
            let mut put = tx.prepare_cached(
                "INSERT OR REPLACE INTO search_names (file_id, normalized, tokens, lower, buckets, shared)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut remove = tx.prepare_cached("DELETE FROM search_names WHERE file_id = ?1")?;
            let mut forget = tx.prepare_cached("DELETE FROM search_buckets WHERE (?1 >> bucket) & 1")?;
            for (source, stored) in rows {
                let wanted = make(&source);
                if wanted == stored {
                    continue;
                }
                let same_name = matches!((&wanted, &stored), (Some(a), Some(b))
                    if a.normalized == b.normalized && a.tokens == b.tokens && a.lower == b.lower);
                if !same_name {
                    changed += 1;
                    let buckets = |name: &Option<SearchName>| name.as_ref().map_or(0, |name| name.buckets);
                    forget.execute(params![(buckets(&wanted) | buckets(&stored)) as i64])?;
                }
                match wanted {
                    Some(name) => put.execute(params![
                        source.file_id,
                        name.normalized,
                        name.tokens,
                        name.lower,
                        name.buckets as i64,
                        name.shared_with_me
                    ])?,
                    None => remove.execute(params![source.file_id])?,
                };
            }
            if let SearchPage::Changed { last, .. } = page {
                tx.execute("DELETE FROM search_dirty WHERE seq <= ?1", params![last])?;
            }
        }
        tx.commit()?;
        Ok((changed, next))
    }

    /// The rows of `search_names` a quick search still has to look at, in id order, until `each` answers `false`. `each`
    /// runs as in [`scan_search_names`](Self::scan_search_names).
    pub(crate) fn find_search_names(
        &self,
        wanted: &SearchWanted<'_>,
        mut each: impl FnMut(&SearchRow<'_>, &SearchPaths<'_>) -> Result<bool>,
    ) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let paths = SearchPaths(&conn);
        find_conn(&conn, wanted, |row| each(row, &paths))
    }

    /// Every row of `search_names` with an item in one of `buckets`, in id order. `each` runs with
    /// the connection taken: it must not call this `StateDb`; the live paths are its second argument.
    pub(crate) fn scan_search_names(
        &self,
        buckets: u64,
        mut each: impl FnMut(&SearchRow<'_>, &SearchPaths<'_>) -> Result<()>,
    ) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let paths = SearchPaths(&conn);
        scan_conn(&conn, buckets, |row| each(row, &paths))
    }

    pub(crate) fn search_name_count(&self) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let rows: i64 = conn.query_row("SELECT COUNT(*) FROM search_names", [], |row| row.get(0))?;
        Ok(usize::try_from(rows).unwrap_or(0))
    }

    /// The number of `bucket`, unless a name in it changed since it was made.
    pub(crate) fn search_bucket(&self, bucket: u32) -> Result<Option<u128>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(stored_buckets(&conn, bucket + 1)?[bucket as usize])
    }

    /// WRITES: the number of every bucket (`0..count`, at most 64). The ones that are not known are made in one scan of
    /// their rows: `add` gets each row, the buckets asked for and the numbers so far.
    pub(crate) fn search_bucket_numbers(
        &self,
        count: u32,
        mut add: impl FnMut(&SearchRow<'_>, u64, &mut [u128]),
    ) -> Result<Vec<u128>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        if let Some(known) = stored_buckets(&conn, count)?.into_iter().collect() {
            return Ok(known);
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored = stored_buckets(&tx, count)?;
        let missing = (0..count)
            .filter(|bucket| stored[*bucket as usize].is_none())
            .fold(0u64, |mask, bucket| mask | (1 << bucket));
        let mut made = vec![0u128; count as usize];
        if missing != 0 {
            scan_conn(&tx, missing, |row| {
                add(row, missing, &mut made);
                Ok(())
            })?;
        }
        let mut numbers = Vec::with_capacity(count as usize);
        {
            let mut put =
                tx.prepare_cached("INSERT OR REPLACE INTO search_buckets (bucket, digest) VALUES (?1, ?2)")?;
            for (bucket, stored) in stored.into_iter().enumerate() {
                let number = stored.unwrap_or(made[bucket]);
                if stored.is_none() {
                    put.execute(params![bucket as i64, number.to_le_bytes()])?;
                }
                numbers.push(number);
            }
        }
        tx.commit()?;
        Ok(numbers)
    }

    /// Whether any key record is blocked (the listing is partial). Reads no record into memory.
    pub(crate) fn has_blocked_key_record(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM owned_key_records WHERE {})",
                blocked_sql("record")
            ),
            [],
            |row| row.get(0),
        )
    }

    /// The ids with a key record and no file row: items known to be gone.
    pub(crate) fn key_records_without_a_file(&self) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT file_id FROM owned_key_records k WHERE NOT EXISTS (SELECT 1 FROM files f WHERE f.file_id = k.file_id)",
        )?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.collect()
    }
}

/// The stored numbers of the buckets `0..count`. A value that is no number is not known.
fn stored_buckets(conn: &Connection, count: u32) -> Result<Vec<Option<u128>>> {
    let mut known = vec![None; count as usize];
    let mut stmt =
        conn.prepare_cached("SELECT bucket, digest FROM search_buckets WHERE bucket >= 0 AND bucket < ?1")?;
    let mut rows = stmt.query(params![count])?;
    while let Some(row) = rows.next()? {
        let bucket: i64 = row.get(0)?;
        let digest = row.get_ref(1)?.as_blob()?;
        known[bucket as usize] = digest.try_into().ok().map(u128::from_le_bytes);
    }
    Ok(known)
}
