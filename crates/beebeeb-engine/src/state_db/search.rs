//! The search index's own tables (drive-mac-093-10): the names the index matches live here and are read by query, never
//! held in memory.
//!
//! - `search_names`: one row per file the search offers, made from its name by `desktop_search` (the name as core
//!   normalizes it, its tokens and the name itself when they cannot be read off that, the buckets it has items in). It
//!   is what `files.path` already says, as protected as that: the row goes in the transaction that deletes the file's
//!   row, and the whole table with the account's data (`ACCOUNT_TABLES`). What the push sends is read here alone.
//! - `search_dirty`: the ids whose `files` row changed since the index last read it, written by triggers, in order (a
//!   number is never given twice, so two refreshes at once drop no change unread). An
//!   empty id asks for a walk over every row (the Backups root changed, so what is hidden may have).
//! - `search_buckets`: what each bucket holds, as one number (`desktop_search::digest`). A refresh takes the old name out
//!   of the numbers and puts the new one in, in the transaction that writes the name; a name that goes with its file takes
//!   the bucket's row along (a trigger can make no number). So a row that is there is true, and a missing one is made
//!   again by the read that fills the bucket. While that runs, the row holds a mark of [`MARK_BYTES`] and is no number.
//!   Row -1 is the format the names were made with; it is written when every row was read once. Row -2 is how many names
//!   there are.
//! - `search_hidden`: the ids left out because their key record is blocked. A record can go without a word (a sign-out
//!   empties them all at once, in 0.9.3 too): the refresh then finds the id here and reads its row again.
//!
//! Owns: the tables, their triggers and reads. Must not: decide what is offered, how a name is normalized or what
//! matches (`desktop_search`), or log a name or an id.

use rusqlite::TransactionBehavior;
use rusqlite::types::ValueRef;

use super::*;

/// The row of `search_buckets` that holds the format.
const FORMAT_ROW: i64 = -1;

/// The row of `search_buckets` that holds how many names there are.
const COUNT_ROW: i64 = -2;

/// A bucket is a bit of `search_names.buckets`.
const MOST_BUCKETS: usize = 64;

/// How long a number is, and the mark that stands in its place while it is made.
const NUMBER_BYTES: usize = 16;
const MARK_BYTES: usize = 17;

/// Whether the key record in `column` is blocked. A record that is no JSON is not (and never fails the write that
/// fires a trigger). Also the condition of `idx_owned_keys_blocked`, word for word in every query that is to use it.
fn blocked_sql(column: &str) -> String {
    format!(
        "(CASE WHEN json_valid({column}) THEN json_extract({column}, '$.blocked_fingerprint') IS NOT NULL ELSE 0 END)"
    )
}

/// Create the tables and triggers (`IF NOT EXISTS`, so a re-open is a no-op). A database from before them has no
/// format row, so its first refresh reads every file once.
pub(super) fn create_tables(conn: &Connection) -> Result<()> {
    drop_the_first_form(conn)?;
    // What goes with a name: the numbers of the buckets it had items in, and one of the count.
    let forget_old = format!(
        "UPDATE search_buckets SET digest = digest - 1
             WHERE bucket = {COUNT_ROW} AND EXISTS (SELECT 1 FROM search_names WHERE file_id = OLD.file_id);
             DELETE FROM search_buckets
             WHERE ((SELECT buckets FROM search_names WHERE file_id = OLD.file_id) >> bucket) & 1 AND bucket >= 0;
             DELETE FROM search_names WHERE file_id = OLD.file_id;"
    );
    let (old, new, record) = (
        blocked_sql("OLD.record"),
        blocked_sql("NEW.record"),
        blocked_sql("record"),
    );
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS search_names (
             file_id TEXT PRIMARY KEY,
             normalized TEXT NOT NULL,
             tokens TEXT,
             name TEXT,
             buckets INTEGER NOT NULL,
             shared INTEGER NOT NULL
         ) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS search_dirty (seq INTEGER PRIMARY KEY AUTOINCREMENT, file_id TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS search_buckets (bucket INTEGER PRIMARY KEY, digest BLOB NOT NULL);
         CREATE TABLE IF NOT EXISTS search_hidden (file_id TEXT PRIMARY KEY) WITHOUT ROWID;
         -- The blocked key records, normally none: asked for in every push and for every row a refresh reads.
         CREATE INDEX IF NOT EXISTS idx_owned_keys_blocked ON owned_key_records(file_id) WHERE {record};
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
         END;"
    ))
}

/// The tables as a test build of 0.9.4 made them first, known by the column `lower`: they go with every trigger that
/// writes them, and the first refresh reads every file again. Nothing a person made is in them.
fn drop_the_first_form(conn: &Connection) -> Result<()> {
    if !has_column(conn, "search_names", "lower")? {
        return Ok(());
    }
    let triggers: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' AND instr(sql, 'search_dirty') > 0")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_>>()?;
    for trigger in triggers {
        conn.execute_batch(&format!("DROP TRIGGER \"{trigger}\";"))?;
    }
    conn.execute_batch("DROP TABLE search_names; DELETE FROM search_dirty; DELETE FROM search_buckets;")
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
    /// The name; `None` when core makes the same of `normalized`, and that is the name in lower case.
    pub name: Option<String>,
    /// Bit `b` is set when the file has an item in bucket `b`.
    pub buckets: u64,
    pub shared_with_me: bool,
}

/// A row of `search_names` while a scan stands on it: borrowed from SQLite, nothing is copied.
pub(crate) struct SearchRow<'a> {
    pub file_id: &'a str,
    pub normalized: &'a str,
    pub tokens: Option<&'a str>,
    pub name: Option<&'a str>,
    pub buckets: u64,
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
    /// As many as were asked for: there may be more.
    pub full: bool,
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
        String::from("SELECT file_id, normalized, tokens, name, shared, buckets FROM search_names WHERE file_id > ?1");
    let mut values: Vec<rusqlite::types::Value> = vec![wanted.after.to_string().into()];
    if let Some((needle, last)) = wanted.starts {
        // A name that starts with what may be white space can be the whole query without starting with it, and one that
        // is the whole query is better than the last whatever it sorts as: '!' to '~' are the characters that settle it.
        // A name that is stored whole sorts by its own lower case, which SQLite does not make.
        sql.push_str(
            " AND (normalized < '!' OR normalized >= char(127) OR (instr(normalized, ?2) = 1
               AND (name IS NOT NULL OR normalized <= ?3 OR substr(normalized, ?4, 1) NOT BETWEEN '!' AND '~')))",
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

fn each_row(mut rows: rusqlite::Rows<'_>, mut each: impl FnMut(&SearchRow<'_>) -> Result<bool>) -> Result<()> {
    let optional = |value: ValueRef<'_>| matches!(value, ValueRef::Null);
    while let Some(row) = rows.next()? {
        let (tokens, name) = (row.get_ref(2)?, row.get_ref(3)?);
        if !each(&SearchRow {
            file_id: row.get_ref(0)?.as_str()?,
            normalized: row.get_ref(1)?.as_str()?,
            tokens: if optional(tokens) { None } else { Some(tokens.as_str()?) },
            name: if optional(name) { None } else { Some(name.as_str()?) },
            shared_with_me: row.get_ref(4)?.as_i64()? != 0,
            buckets: row.get_ref(5)?.as_i64()? as u64,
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

    /// WRITES: every row of `files` was read with `format`. The names are counted once here, and kept count of after.
    pub(crate) fn put_search_format(&self, format: &[u8]) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR REPLACE INTO search_buckets (bucket, digest) SELECT ?1, COUNT(*) FROM search_names",
            params![COUNT_ROW],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO search_buckets (bucket, digest) VALUES (?1, ?2)",
            params![FORMAT_ROW, format],
        )?;
        tx.commit()
    }

    /// WRITES: no bucket's number is known, and the names are of no format. Without a name every number is that of an
    /// empty bucket, and the walk that follows keeps them true.
    pub(crate) fn forget_search_buckets(&self) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM search_buckets", [])?;
        let any: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM search_names)", [], |row| row.get(0))?;
        if !any {
            let mut put = tx.prepare("INSERT INTO search_buckets (bucket, digest) VALUES (?1, zeroblob(?2))")?;
            for bucket in 0..MOST_BUCKETS {
                put.execute(params![bucket as i64, NUMBER_BYTES as i64])?;
            }
        }
        tx.commit()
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
            full: false,
        };
        let mut read = 0;
        while let Some(row) = rows.next()? {
            read += 1;
            changes.last = row.get(0)?;
            let id: String = row.get(1)?;
            if id.is_empty() {
                changes.every_row = true;
            } else {
                changes.ids.push(id);
            }
        }
        changes.full = read == limit;
        changes.ids.sort_unstable();
        changes.ids.dedup();
        Ok(changes)
    }

    /// How many of `ids` are files whose name the index does not have and would take: no folder, none left out for a
    /// blocked key record, and `offered` says yes to its path.
    pub(crate) fn count_new_search_names(&self, ids: &[String], offered: impl Fn(&str) -> bool) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(
            "SELECT path FROM files f WHERE file_id = ?1 AND item_kind <> ?2
             AND NOT EXISTS (SELECT 1 FROM search_names WHERE file_id = f.file_id)
             AND NOT EXISTS (SELECT 1 FROM search_hidden WHERE file_id = f.file_id)",
        )?;
        let mut new = 0;
        for id in ids {
            let path: Option<String> = stmt
                .query_row(params![id, ItemKind::Folder.as_str()], |row| row.get(0))
                .optional()?;
            new += usize::from(path.is_some_and(|path| offered(&path)));
        }
        Ok(new)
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

    /// WRITES: one walk over every row is asked for in place of the changes that wait, so their list does not grow while
    /// nothing can be read. A change that comes in after this adds itself again.
    pub(crate) fn ask_for_every_search_row(&self) -> Result<()> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let waiting: i64 = tx.query_row("SELECT COUNT(*) FROM (SELECT 1 FROM search_dirty LIMIT 2)", [], |row| {
            row.get(0)
        })?;
        if waiting < 2 {
            return Ok(());
        }
        tx.execute("DELETE FROM search_dirty", [])?;
        tx.execute("INSERT INTO search_dirty (file_id) VALUES ('')", [])?;
        tx.commit()
    }

    /// WRITES when there are any: the files left out for a blocked key record that is blocked no more, or gone, are read
    /// again.
    pub(crate) fn note_shown_search_names(&self) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let shown = format!(
            "FROM search_hidden h WHERE NOT EXISTS (
                 SELECT 1 FROM owned_key_records INDEXED BY idx_owned_keys_blocked
                 WHERE file_id = h.file_id AND {})",
            blocked_sql("record")
        );
        let any: bool = conn
            .prepare_cached(&format!("SELECT EXISTS(SELECT 1 {shown})"))?
            .query_row([], |row| row.get(0))?;
        if any {
            conn.execute(
                &format!("INSERT INTO search_dirty (file_id) SELECT h.file_id {shown}"),
                [],
            )?;
        }
        Ok(())
    }

    /// WRITES: `page`'s rows of `search_names` are what `make` says of their `files` rows now, in one transaction, and so
    /// are the numbers of the buckets that are known: `toggle` puts the items a name has in the buckets of its mask in
    /// the numbers, or takes them out again.
    /// Answers how many names were added, renamed or removed, and for a walk the id to go on from (`None`: it is over).
    pub(crate) fn update_search_names(
        &self,
        page: SearchPage<'_>,
        make: impl Fn(&SearchSource) -> Option<SearchName>,
        toggle: impl Fn(&str, &SearchName, u64, &mut [u128]),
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
                    blocked: row.get(4)?,
                };
                let stored = match row.get::<_, Option<String>>(5)? {
                    None => None,
                    Some(normalized) => Some(SearchName {
                        normalized,
                        tokens: row.get(6)?,
                        name: row.get(7)?,
                        buckets: row.get::<_, i64>(8)? as u64,
                        shared_with_me: row.get(9)?,
                    }),
                };
                Ok((source, stored))
            };
            // The index of the blocked records answers alone: no record is read.
            let select = format!(
                "SELECT f.file_id, f.path, f.item_kind, f.namespace,
                        EXISTS (SELECT 1 FROM owned_key_records k INDEXED BY idx_owned_keys_blocked
                                WHERE k.file_id = f.file_id AND {}),
                        s.normalized, s.tokens, s.name, s.buckets, s.shared
                 FROM files f
                 LEFT JOIN search_names s ON s.file_id = f.file_id",
                blocked_sql("k.record")
            );
            let mut show = tx.prepare_cached("DELETE FROM search_hidden WHERE file_id = ?1")?;
            let mut hide = tx.prepare_cached("INSERT OR IGNORE INTO search_hidden (file_id) VALUES (?1)")?;
            let any_hidden: bool = tx
                .prepare_cached("SELECT EXISTS(SELECT 1 FROM search_hidden)")?
                .query_row([], |row| row.get(0))?;
            // Read before anything is written: a scan never stands on a table its own page changes.
            let mut rows = Vec::new();
            match &page {
                SearchPage::Changed { ids, .. } => {
                    let mut stmt = tx.prepare_cached(&format!("{select} WHERE f.file_id = ?1"))?;
                    for id in *ids {
                        match stmt.query_row(params![id], read).optional()? {
                            Some(row) => rows.push(row),
                            // Its row is gone, and its name went with it.
                            None => {
                                changed += 1;
                                if any_hidden {
                                    show.execute(params![id])?;
                                }
                            }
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
                "INSERT OR REPLACE INTO search_names (file_id, normalized, tokens, name, buckets, shared)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut remove = tx.prepare_cached("DELETE FROM search_names WHERE file_id = ?1")?;
            let mut numbers = PageNumbers::default();
            let mut more = 0i64;
            for (source, stored) in rows {
                if source.blocked {
                    hide.execute(params![source.file_id])?;
                } else if any_hidden {
                    show.execute(params![source.file_id])?;
                }
                let wanted = make(&source);
                if wanted == stored {
                    continue;
                }
                let same_name = matches!((&wanted, &stored), (Some(a), Some(b))
                    if a.normalized == b.normalized && a.tokens == b.tokens && a.name == b.name);
                if !same_name {
                    changed += 1;
                    more += i64::from(wanted.is_some()) - i64::from(stored.is_some());
                    for name in [&stored, &wanted].into_iter().flatten() {
                        let known = numbers.touch(&tx, name.buckets)?;
                        if known != 0 {
                            toggle(&source.file_id, name, known, &mut numbers.now);
                        }
                    }
                }
                match wanted {
                    Some(name) => put.execute(params![
                        source.file_id,
                        name.normalized,
                        name.tokens,
                        name.name,
                        name.buckets as i64,
                        name.shared_with_me
                    ])?,
                    None => remove.execute(params![source.file_id])?,
                };
            }
            numbers.write(&tx)?;
            if more != 0 {
                tx.execute(
                    "UPDATE search_buckets SET digest = digest + ?1 WHERE bucket = ?2",
                    params![more, COUNT_ROW],
                )?;
            }
            if let SearchPage::Changed { last, .. } = page {
                tx.execute("DELETE FROM search_dirty WHERE seq <= ?1", params![last])?;
            }
        }
        tx.commit()?;
        Ok((changed, next))
    }

    /// The rows of `search_names` a quick search still has to look at, in id order, until `each` answers `false`. `each`
    /// runs with the connection taken: it must not call this `StateDb`; the live paths are its second argument.
    pub(crate) fn find_search_names(
        &self,
        wanted: &SearchWanted<'_>,
        mut each: impl FnMut(&SearchRow<'_>, &SearchPaths<'_>) -> Result<bool>,
    ) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let paths = SearchPaths(&conn);
        find_conn(&conn, wanted, |row| each(row, &paths))
    }

    /// The rows of `search_names` after the id `after` with an item in one of `buckets`, in id order, until `each` answers
    /// `false` (it runs as in [`find_search_names`](Self::find_search_names)), and what `search_buckets` held for each of
    /// those buckets at the same moment. The last answer is whether the rows are over.
    pub(crate) fn scan_search_names(
        &self,
        after: &str,
        buckets: u64,
        mut each: impl FnMut(&SearchRow<'_>) -> Result<bool>,
    ) -> Result<(Vec<Option<Vec<u8>>>, bool)> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;
        let held = held_buckets(&tx, buckets)?;
        let mut over = true;
        {
            let mut stmt = tx.prepare_cached(
                "SELECT file_id, normalized, tokens, name, shared, buckets FROM search_names
                 WHERE file_id > ?1 AND (buckets & ?2) != 0 ORDER BY file_id",
            )?;
            // The mask is an `i64` of the same bits.
            each_row(stmt.query(params![after, buckets as i64])?, |row| {
                over = each(row)?;
                Ok(over)
            })?;
        }
        tx.commit()?;
        Ok((held, over))
    }

    /// The name of a file as the index has it: `name`, or `normalized` when core makes the same of that.
    pub(crate) fn search_name(&self, file_id: &str) -> Result<Option<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached("SELECT coalesce(name, normalized) FROM search_names WHERE file_id = ?1")?
            .query_row(params![file_id], |row| row.get(0))
            .optional()
    }

    /// How many names there are: kept count of once the index is whole.
    pub(crate) fn search_name_count(&self) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let kept: Option<i64> = conn
            .prepare_cached("SELECT digest FROM search_buckets WHERE bucket = ?1")?
            .query_row(params![COUNT_ROW], |row| row.get(0))
            .optional()?;
        let rows = match kept {
            Some(rows) => rows,
            None => conn.query_row("SELECT COUNT(*) FROM search_names", [], |row| row.get(0))?,
        };
        Ok(usize::try_from(rows).unwrap_or(0))
    }

    /// The number of each bucket `0..count`; `None` where a name left since it was made.
    pub(crate) fn search_bucket_numbers(&self, count: u32) -> Result<Vec<Option<u128>>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut held = held_buckets(&conn, !0)?;
        held.truncate(count as usize);
        Ok(held.iter().map(|value| number_of(value.as_deref())).collect())
    }

    /// WRITES: every one of `buckets` without a number gets one mark, the answer. As long as it stands, no name of the
    /// bucket changed.
    pub(crate) fn mark_search_buckets(&self, buckets: u64) -> Result<Vec<u8>> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mark: Vec<u8> = tx.query_row("SELECT randomblob(?1)", params![MARK_BYTES as i64], |row| row.get(0))?;
        {
            let mut put = tx.prepare_cached(
                "INSERT INTO search_buckets (bucket, digest) VALUES (?1, ?2)
                 ON CONFLICT(bucket) DO UPDATE SET digest = excluded.digest WHERE length(digest) != ?3",
            )?;
            for bucket in bits(buckets) {
                put.execute(params![bucket, mark, NUMBER_BYTES as i64])?;
            }
        }
        tx.commit()?;
        Ok(mark)
    }

    /// WRITES: the number of each bucket in `made` where `mark` still stands. Answers those buckets, as bits.
    pub(crate) fn put_search_bucket_numbers(&self, mark: &[u8], made: &[(u32, u128)]) -> Result<u64> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut stood = 0;
        for (bucket, number) in made {
            let put = tx
                .prepare_cached("UPDATE search_buckets SET digest = ?1 WHERE bucket = ?2 AND digest = ?3")?
                .execute(params![number.to_le_bytes(), bucket, mark])?;
            if put == 1 {
                stood |= 1 << bucket;
            }
        }
        tx.commit()?;
        Ok(stood)
    }

    /// Whether any key record is blocked (the listing is partial). Reads no record.
    pub(crate) fn has_blocked_key_record(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM owned_key_records INDEXED BY idx_owned_keys_blocked WHERE {})",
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

/// The buckets of `mask`, lowest first.
fn bits(mask: u64) -> impl Iterator<Item = i64> {
    (0..MOST_BUCKETS as i64).filter(move |bucket| mask >> bucket & 1 == 1)
}

/// What `search_buckets` holds for each of `buckets`, by bucket.
fn held_buckets(conn: &Connection, buckets: u64) -> Result<Vec<Option<Vec<u8>>>> {
    let mut held = vec![None; MOST_BUCKETS];
    let mut stmt = conn.prepare_cached("SELECT bucket, digest FROM search_buckets WHERE bucket BETWEEN 0 AND ?1")?;
    let mut rows = stmt.query(params![MOST_BUCKETS as i64 - 1])?;
    while let Some(row) = rows.next()? {
        let bucket: i64 = row.get(0)?;
        if buckets >> bucket & 1 == 1 {
            held[bucket as usize] = Some(row.get(1)?);
        }
    }
    Ok(held)
}

/// The number a value of `search_buckets` is; `None` for a mark.
pub(crate) fn number_of(value: Option<&[u8]>) -> Option<u128> {
    value?.try_into().ok().map(u128::from_le_bytes)
}

/// The numbers of the buckets a page of a refresh changes, read when its first name does.
#[derive(Default)]
struct PageNumbers {
    /// Bit `b`: the number of bucket `b` is known.
    known: u64,
    touched: u64,
    /// The numbers as the page leaves them.
    now: Vec<u128>,
}

impl PageNumbers {
    /// `buckets` change. Answers those whose number is known, for the caller to bring up to date.
    fn touch(&mut self, conn: &Connection, buckets: u64) -> Result<u64> {
        if self.now.is_empty() {
            self.now = vec![0; MOST_BUCKETS];
            for (bucket, value) in held_buckets(conn, !0)?.iter().enumerate() {
                if let Some(number) = number_of(value.as_deref()) {
                    self.known |= 1 << bucket;
                    self.now[bucket] = number;
                }
            }
        }
        self.touched |= buckets;
        Ok(self.known & buckets)
    }

    /// The known numbers are written, and a mark in a bucket that changed goes.
    fn write(&self, conn: &Connection) -> Result<()> {
        if self.touched == 0 {
            return Ok(());
        }
        let mut put = conn.prepare_cached("UPDATE search_buckets SET digest = ?1 WHERE bucket = ?2")?;
        for bucket in bits(self.touched & self.known) {
            put.execute(params![self.now[bucket as usize].to_le_bytes(), bucket])?;
        }
        let mut forget = conn.prepare_cached("DELETE FROM search_buckets WHERE bucket = ?1")?;
        for bucket in bits(self.touched & !self.known) {
            forget.execute(params![bucket])?;
        }
        Ok(())
    }
}
