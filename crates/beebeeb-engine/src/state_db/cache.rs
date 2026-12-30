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

/// A row of `files` as the settlement reads it.
#[derive(Clone)]
struct PinRow {
    file_id: String,
    parent_id: Option<String>,
    pin: String,
    inherited: String,
    top_level: bool,
}

/// What is below `?1`, settled in one statement over `parent_id` (`idx_files_parent_id`): a row without a mark of its
/// own follows the row above it, and a row with a mark of its own keeps it and what is below it follows that mark.
/// Only the rows whose inherited mark is not what it should be are returned, shallowest first, at most [`SETTLE_PART`].
pub(super) fn settle_below_sql() -> String {
    format!(
        "WITH RECURSIVE below(file_id, pinned, depth, seen) AS (
             SELECT f.file_id,
                    CASE WHEN f.pin_state = 'pinned'
                              OR (f.pin_state = 'inherit' AND f.inherited_pin_state = 'pinned') THEN 1 ELSE 0 END,
                    0,
                    ',' || f.file_id || ','
               FROM files f
              WHERE f.file_id = ?1
             UNION ALL
             SELECT c.file_id,
                    CASE c.pin_state WHEN 'pinned' THEN 1 WHEN 'unpinned' THEN 0 ELSE below.pinned END,
                    below.depth + 1,
                    below.seen || c.file_id || ','
               FROM below
               JOIN files c ON c.parent_id = below.file_id
              WHERE instr(below.seen, ',' || c.file_id || ',') = 0
         )
         SELECT b.file_id,
                CASE b.pinned WHEN 1 THEN 'pinned' ELSE 'unpinned' END
           FROM below b
           JOIN files f ON f.file_id = b.file_id
          WHERE b.depth > 0
            AND f.pin_state = 'inherit'
            AND f.inherited_pin_state != CASE b.pinned WHEN 1 THEN 'pinned' ELSE 'unpinned' END
          ORDER BY b.depth, b.file_id
          LIMIT {SETTLE_PART}"
    )
}

/// The children of these folders, with their parent, own pin and inherited mark (`idx_files_parent_id`).
pub(super) fn settle_children_sql(count: usize) -> String {
    let marks = vec!["?"; count].join(",");
    format!(
        "SELECT c.file_id, c.parent_id, c.pin_state, c.inherited_pin_state FROM files c
          WHERE c.parent_id IN ({marks})"
    )
}

/// Sets the inherited mark of these rows to `state`, where the row follows its folder.
pub(super) fn settle_set_sql(state: &str, count: usize) -> String {
    let marks = vec!["?"; count].join(",");
    format!(
        "UPDATE files SET inherited_pin_state = '{state}' WHERE file_id IN ({marks}) AND pin_state = 'inherit'"
    )
}

/// The rows below a switched folder by path prefix whose inherited mark or time is not the switched state yet, at most
/// [`SETTLE_PART`], in path order: a folder comes before its contents.
pub(super) fn settle_path_ids_sql(own_only: bool) -> String {
    let own = if own_only { " AND namespace != 'shared_with_me'" } else { "" };
    format!(
        "SELECT file_id FROM files
          WHERE path >= ?1 AND path < ?2 AND file_id != ?3{own}
            AND (inherited_pin_state != ?4 OR last_sync_at IS NOT ?5)
          ORDER BY path
          LIMIT {SETTLE_PART}"
    )
}

/// Sets the inherited mark and time of these rows after a switched folder.
pub(super) fn settle_path_set_sql(count: usize) -> String {
    let marks = vec!["?"; count].join(",");
    format!("UPDATE files SET inherited_pin_state = ?, last_sync_at = ? WHERE file_id IN ({marks})")
}

/// What was taken out of a keep below a switched folder on a Mac, by path prefix, at most [`SETTLE_PART`].
pub(super) fn settle_clear_ids_sql(own_only: bool) -> String {
    let own = if own_only { " AND namespace != 'shared_with_me'" } else { "" };
    format!(
        "SELECT file_id FROM files
          WHERE path >= ?1 AND path < ?2 AND file_id != ?3{own} AND pin_state = 'unpinned'
          ORDER BY path
          LIMIT {SETTLE_PART}"
    )
}

/// Gives these rows their folder's mark again.
pub(super) fn settle_inherit_sql(count: usize) -> String {
    let marks = vec!["?"; count].join(",");
    format!("UPDATE files SET pin_state = 'inherit' WHERE file_id IN ({marks})")
}

/// The rows whose inherited mark is `pinned` and whose folder is not kept, or that stand at the top without a folder
/// of their own: they follow nothing any more. At most [`SETTLE_PART`], read through `idx_files_pinned_with_folder`.
pub(super) fn settle_unpin_sql() -> String {
    format!(
        "SELECT f.file_id FROM files f
          WHERE f.pin_state = 'inherit' AND f.inherited_pin_state = 'pinned'
            AND (EXISTS (SELECT 1 FROM files p WHERE p.file_id = f.parent_id AND NOT ({PINNED_SQL}))
                 OR (f.parent_id IS NULL AND (instr(trim(f.path, '/'), '/') = 0 OR f.shared_root_id = f.file_id)))
          LIMIT {SETTLE_PART}"
    )
}

/// The rows a folder was switched before a Mac's keep could be logged: kept, or said to be, and the log does not agree.
pub(super) fn settle_untold_sql() -> String {
    format!(
        "SELECT file_id FROM files
          WHERE ({PINNED_SQL} OR kept_told = 1) AND ({PINNED_SQL}) IS NOT COALESCE(kept_told, 0)
          ORDER BY file_id"
    )
}

/// The rows a folder keeps on: their own pin, from `idx_files_pinned`.
pub(super) const PINNED_ROWS_SQL: &str = "SELECT file_id FROM files WHERE pin_state = 'pinned'";

/// The rows written since the settlement last ran (numbers `?1` to `?2` of `files_touched`) with their parent, own pin,
/// inherited mark and whether they stand at the top without a folder of their own.
pub(super) const SETTLE_TOUCHED_ROWS_SQL: &str =
    "SELECT DISTINCT f.file_id, f.parent_id, f.pin_state, f.inherited_pin_state,
            (instr(trim(f.path, '/'), '/') = 0 OR f.shared_root_id = f.file_id)
       FROM files_touched t JOIN files f ON f.file_id = t.file_id
      WHERE t.n > ?1 AND t.n <= ?2";

/// One row of `files` by id, as the settlement reads it.
pub(super) const PIN_ROW_SQL: &str = "SELECT file_id, parent_id, pin_state, inherited_pin_state,
       (instr(trim(path, '/'), '/') = 0 OR shared_root_id = file_id)
  FROM files WHERE file_id = ?1";

/// The rows written (numbers above `?1` and up to `?2`) by the triggers of `files_touched`: how many, the lowest number
/// and the highest.
pub(super) const TOUCHED_COUNT_SQL: &str =
    "SELECT COUNT(*), COALESCE(MIN(n), 0), COALESCE(MAX(n), 0) FROM files_touched WHERE n > ?1 AND n <= ?2";

/// The highest number `files_touched` ever handed out.
pub(super) const TOUCHED_SEQ_SQL: &str =
    "SELECT COALESCE(MAX(seq), 0) FROM sqlite_sequence WHERE name = 'files_touched'";

/// The highest number of a line `files_touched` holds now.
pub(super) const TOUCHED_MAX_SQL: &str = "SELECT COALESCE(MAX(n), 0) FROM files_touched";

/// Where the last settlement of this database and account stopped (a `files_touched` number), once per engine run.
static SETTLE_MARKS: std::sync::Mutex<Vec<(String, u64, i64)>> = std::sync::Mutex::new(Vec::new());

fn database_path(conn: &Connection) -> String {
    conn.query_row("SELECT file FROM pragma_database_list WHERE name = 'main'", [], |row| {
        row.get::<_, String>(0)
    })
    .unwrap_or_default()
}

fn settle_cursor(path: &str, revision: u64) -> Option<i64> {
    let marks = SETTLE_MARKS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    marks
        .iter()
        .find(|(p, r, _)| p == path && *r == revision)
        .map(|(_, _, cursor)| *cursor)
}

fn remember_settle_cursor(path: &str, revision: u64, cursor: i64) {
    let mut marks = SETTLE_MARKS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    marks.retain(|(p, _, _)| p != path);
    marks.push((path.to_string(), revision, cursor));
    if marks.len() > 256 {
        let drop = marks.len() - 256;
        marks.drain(..drop);
    }
}

fn touched_seq(conn: &Connection) -> Result<Option<i64>> {
    if !conn.table_exists(None, "files_touched")? || !conn.table_exists(None, "sqlite_sequence")? {
        return Ok(None);
    }
    Ok(Some(conn.prepare_cached(TOUCHED_SEQ_SQL)?.query_row([], |row| row.get(0))?))
}

fn touched_mark(conn: &Connection) -> Result<i64> {
    if !conn.table_exists(None, "files_touched")? {
        return Ok(0);
    }
    conn.prepare_cached(TOUCHED_MAX_SQL)?.query_row([], |row| row.get(0))
}

/// Takes away the touched lines above `mark`: those of a part's own writes.
fn forget_touched_after(conn: &Connection, mark: i64) -> Result<()> {
    if conn.table_exists(None, "files_touched")? {
        conn.execute("DELETE FROM files_touched WHERE n > ?1", params![mark])?;
    }
    Ok(())
}

fn forget_touched_upto(conn: &Connection, upto: i64) -> Result<()> {
    if upto > 0 && conn.table_exists(None, "files_touched")? {
        conn.execute("DELETE FROM files_touched WHERE n <= ?1", params![upto])?;
    }
    Ok(())
}

fn pin_row_from(row: &rusqlite::Row<'_>) -> Result<PinRow> {
    Ok(PinRow {
        file_id: row.get(0)?,
        parent_id: row.get(1)?,
        pin: row.get(2)?,
        inherited: row.get(3)?,
        top_level: row.get(4)?,
    })
}

fn load_pin_row(conn: &Connection, id: &str) -> Result<Option<PinRow>> {
    conn.prepare_cached(PIN_ROW_SQL)?.query_row(params![id], pin_row_from).optional()
}

/// Runs an update naming these ids (`?` after the `head` values).
fn update_ids(conn: &Connection, sql: &str, head: &[rusqlite::types::Value], ids: &[String]) -> Result<()> {
    let values = head
        .iter()
        .cloned()
        .chain(ids.iter().map(|id| rusqlite::types::Value::Text(id.clone())));
    conn.prepare(sql)?.execute(rusqlite::params_from_iter(values))?;
    Ok(())
}

/// Sets the inherited mark of these rows to `state`, where the row follows its folder, in lots of [`SETTLE_IN`].
fn set_inherited(conn: &Connection, state: &str, ids: &[String]) -> Result<()> {
    for chunk in ids.chunks(SETTLE_IN) {
        let marks = vec!["?"; chunk.len()].join(",");
        let values: Vec<rusqlite::types::Value> =
            chunk.iter().map(|id| rusqlite::types::Value::Text(id.clone())).collect();
        conn.prepare(&format!(
            "UPDATE files SET inherited_pin_state = ?1 WHERE file_id IN ({marks}) AND pin_state = 'inherit'"
        ))?
        .execute(rusqlite::params_from_iter(
            std::iter::once(rusqlite::types::Value::Text(state.to_string())).chain(values),
        ))?;
    }
    Ok(())
}

/// The rows written since `cursor` with what the settlement needs of them. `None`: it cannot be known what was written
/// (the table is not there, too many lines, or lines are missing): settle every row.
fn touched_since(conn: &Connection, cursor: i64) -> Result<Option<(i64, Vec<PinRow>)>> {
    if !conn.table_exists(None, "files_touched")? {
        return Ok(None);
    }
    let (complete, upto): (bool, i64) = conn
        .prepare_cached(&files_touched::touched_span_sql())?
        .query_row([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    if !complete {
        return Ok(None);
    }
    let Some(seq) = touched_seq(conn)? else {
        return Ok(None);
    };
    if upto <= 0 {
        return Ok(Some((seq.max(cursor), Vec::new())));
    }
    let (count, low, high): (i64, i64, i64) = conn.prepare_cached(TOUCHED_COUNT_SQL)?.query_row(
        params![cursor, upto],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if count <= 0 || low != cursor + 1 || high != upto || count != high - low + 1 {
        return Ok(None);
    }
    let rows = conn
        .prepare_cached(SETTLE_TOUCHED_ROWS_SQL)?
        .query_map(params![cursor, upto], pin_row_from)?
        .collect::<Result<Vec<_>>>()?;
    Ok(Some((upto, rows)))
}

/// One change row for each row whose keep is not what the log last said of it (`files.kept_told`; NULL: nothing yet, as of
/// a row that is not kept); their ids. Whoever changed the keep: a version before 0.9.4 writes only the pins.
fn log_kept_changes_conn<C: std::ops::Deref<Target = Connection>>(tx: &C) -> Result<Vec<String>> {
    // Kept, or said to be: only such a row can differ, and both are read by index.
    let untold = format!("({PINNED_SQL} OR kept_told = 1) AND ({PINNED_SQL}) IS NOT COALESCE(kept_told, 0)");
    let changed: Vec<String> = tx
        .prepare_cached(&format!("SELECT file_id FROM files WHERE {untold} ORDER BY file_id"))?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_>>()?;
    if changed.is_empty() {
        return Ok(changed);
    }
    for id in &changed {
        record_file_change_conn(tx, id, FpChangeKind::Kept, None)?;
    }
    tx.execute(&format!("UPDATE files SET kept_told = ({PINNED_SQL}) WHERE {untold}"), [])?;
    Ok(changed)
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
        let is_pinned = pinned.as_bool();
        let state = if is_pinned { PinState::Pinned } else { PinState::Unpinned };
        let state_str = state.as_str();
        let on_a_mac = crate::file_provider_port::local_copies_are_finders();

        // The root is switched in one small transaction of its own; the rows of the subtree are settled below it in
        // parts of at most SETTLE_PART rows, each in a transaction of its own, a folder's level after its parent's.
        let ids: Vec<String>;
        let root_path: String;
        let own_only: bool;
        {
            let mut conn = self.0.lock().expect("state_db mutex poisoned");
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let root = tx
                .query_row(
                    "SELECT path, namespace = 'shared_with_me' FROM files WHERE file_id = ?1",
                    params![root_file_id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
                )
                .optional()?;
            let Some((path, of_a_share)) = root else {
                tx.commit()?;
                return Ok(Vec::new());
            };
            // An own folder called "Shared with me" has the paths of what others share under it.
            let own = if of_a_share { "" } else { " AND namespace != 'shared_with_me'" };
            ids = {
                let mut stmt = tx.prepare(&format!(
                    "SELECT file_id FROM files
                      WHERE path = ?1 OR (path >= ?1 || '/' AND path < ?1 || '0'{own})
                      ORDER BY file_id ASC"
                ))?;
                let rows = stmt.query_map(params![root_path], |row| row.get::<_, String>(0))?;
                rows.collect::<Result<Vec<_>>>()?
            };
            tx.execute(
                "UPDATE files
                 SET pin_state = ?2, inherited_pin_state = ?2, last_sync_at = ?3
                 WHERE file_id = ?1",
                params![root_file_id, state_str, now],
            )?;
            tx.commit()?;
            root_path = path;
            own_only = !of_a_share;
        }

        // What is below the folder by path, in parts of at most SETTLE_PART rows: the inherited mark and the time.
        let lower = format!("{root_path}/");
        let upper = format!("{root_path}0");
        let path_ids_sql = settle_path_ids_sql(own_only);
        loop {
            let mut conn = self.0.lock().expect("state_db mutex poisoned");
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mark = touched_mark(&tx)?;
            let rows: Vec<String> = tx
                .prepare_cached(&path_ids_sql)?
                .query_map(params![lower, upper, root_file_id, state_str, now], |row| row.get(0))?
                .collect::<Result<_>>()?;
            if rows.is_empty() {
                tx.commit()?;
                break;
            }
            for chunk in rows.chunks(SETTLE_IN) {
                update_ids(
                    &tx,
                    &settle_path_set_sql(chunk.len()),
                    &[
                        rusqlite::types::Value::Text(state_str.to_string()),
                        rusqlite::types::Value::Integer(now),
                    ],
                    chunk,
                )?;
            }
            forget_touched_after(&tx, mark)?;
            tx.commit()?;
            drop(conn);
            self.0.let_one_in();
        }

        // On a Mac Finder holds the copies: everything in a kept folder is kept, also what was taken out of an earlier
        // keep of it.
        if on_a_mac && is_pinned {
            let clear_ids_sql = settle_clear_ids_sql(own_only);
            loop {
                let mut conn = self.0.lock().expect("state_db mutex poisoned");
                let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let mark = touched_mark(&tx)?;
                let rows: Vec<String> = tx
                    .prepare_cached(&clear_ids_sql)?
                    .query_map(params![lower, upper, root_file_id], |row| row.get(0))?
                    .collect::<Result<_>>()?;
                if rows.is_empty() {
                    tx.commit()?;
                    break;
                }
                for chunk in rows.chunks(SETTLE_IN) {
                    update_ids(&tx, &settle_inherit_sql(chunk.len()), &[], chunk)?;
                }
                forget_touched_after(&tx, mark)?;
                tx.commit()?;
                drop(conn);
                self.0.let_one_in();
            }
        }

        // What is below the folder over `parent_id` (`idx_files_parent_id`), one recursive statement at a time, in
        // parts of at most SETTLE_PART rows: a row with a mark of its own keeps it and what is below follows that.
        // Nothing is made online only here; the status of no row is changed.
        let below_sql = settle_below_sql();
        loop {
            let mut conn = self.0.lock().expect("state_db mutex poisoned");
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mark = touched_mark(&tx)?;
            let rows: Vec<(String, String)> = tx
                .prepare_cached(&below_sql)?
                .query_map(params![root_file_id], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<_>>()?;
            if rows.is_empty() {
                tx.commit()?;
                break;
            }
            let mut pinned_ids = Vec::new();
            let mut unpinned_ids = Vec::new();
            for (id, state) in rows {
                if state == "pinned" {
                    pinned_ids.push(id);
                } else {
                    unpinned_ids.push(id);
                }
            }
            set_inherited(&tx, "pinned", &pinned_ids)?;
            set_inherited(&tx, "unpinned", &unpinned_ids)?;
            forget_touched_after(&tx, mark)?;
            tx.commit()?;
            drop(conn);
            self.0.let_one_in();
        }

        // On a Mac Finder hears of every item whose keep really changes, after the whole folder is settled.
        if on_a_mac {
            let mut conn = self.0.lock().expect("state_db mutex poisoned");
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mark = touched_mark(&tx)?;
            log_kept_changes_conn(&tx)?;
            forget_touched_after(&tx, mark)?;
            tx.commit()?;
        }
        Ok(ids)
    }

    /// A Mac's kept rows made whole: an item that came into a kept folder later (made here, moved in, or from another
    /// device) is kept with it, and one that left it is not. Each row whose keep is not what the log last said gets a
    /// change row in the same transaction, and their ids are the answer, for Finder to be told: also what an older version
    /// switched on or off while it ran. The marks an account switch saved for this account are set again first
    /// (`kept_marks`). The rows written since it last ran are settled against their folders, and what is below them;
    /// everything is settled once per run of the engine and when it cannot be known what was written. Parts of at most
    /// SETTLE_PART rows each, the log after the last part.
    pub(crate) fn settle_inherited_pins(&self) -> Result<Vec<String>> {
        let salt = self.1.load(std::sync::atomic::Ordering::Acquire);
        let key = {
            let conn = self.0.lock().expect("state_db mutex poisoned");
            (database_path(&conn), salt)
        };
        let cursor = settle_cursor(&key.0, key.1);

        // One small transaction: the marks saved by an account switch, and whether there is anything to settle at all.
        let (restored, work) = {
            let mut conn = self.0.lock().expect("state_db mutex poisoned");
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let restored = kept_marks::put_back_conn(&tx)?;
            let work: bool = tx
                .prepare_cached(&format!(
                    "SELECT EXISTS(SELECT 1 FROM files WHERE {PINNED_SQL} OR kept_told = 1)"
                ))?
                .query_row([], |row| row.get(0))?;
            tx.commit()?;
            (restored, work)
        };
        if restored {
            // Rows the marks touched are settled from scratch, whatever the lines say.
            remember_settle_cursor(&key.0, key.1, 0);
        }
        if !work {
            return Ok(Vec::new());
        }

        // Which rows: those written since it last ran, once the first settlement of this run is done; everything else
        // settles every row.
        let incremental = if restored || cursor.is_none() {
            None
        } else {
            let mut conn = self.0.lock().expect("state_db mutex poisoned");
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let found = touched_since(&tx, cursor.unwrap_or(0))?;
            tx.commit()?;
            found
        };

        let mut consumed: Option<i64> = None;
        match incremental {
            Some((upto, rows)) => {
                consumed = Some(upto);
                self.settle_touched_rows(rows, upto, &key)?;
            }
            None => {
                self.settle_every_row(&key)?;
            }
        }

        // The rows the log does not agree with, last, after every part is written: never half a folder told.
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mark = touched_mark(&tx)?;
        let changed = log_kept_changes_conn(&tx)?;
        forget_touched_after(&tx, mark)?;
        if let Some(upto) = consumed {
            forget_touched_upto(&tx, upto)?;
        } else {
            forget_touched_upto(&tx, touched_seq(&tx)?.unwrap_or(0))?;
        }
        let cursor_now = touched_seq(&tx)?.unwrap_or(0);
        tx.commit()?;
        drop(conn);
        let _ = self.0.let_one_in();
        remember_settle_cursor(&key.0, key.1, cursor_now);
        Ok(changed)
    }

    /// Writes these inherited marks in parts of at most [`SETTLE_PART`] rows, each in a transaction of its own.
    fn settle_write(&self, pinned: &mut Vec<String>, unpinned: &mut Vec<String>) -> Result<()> {
        while !pinned.is_empty() || !unpinned.is_empty() {
            let take_pinned = pinned.len().min(SETTLE_PART);
            let take_unpinned = unpinned.len().min(SETTLE_PART - take_pinned);
            let p: Vec<String> = pinned.drain(..take_pinned).collect();
            let u: Vec<String> = unpinned.drain(..take_unpinned).collect();
            let more = !pinned.is_empty() || !unpinned.is_empty();
            let mut conn = self.0.lock().expect("state_db mutex poisoned");
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mark = touched_mark(&tx)?;
            set_inherited(&tx, "pinned", &p)?;
            set_inherited(&tx, "unpinned", &u)?;
            forget_touched_after(&tx, mark)?;
            tx.commit()?;
            drop(conn);
            if more {
                self.0.let_one_in();
            }
        }
        Ok(())
    }

    /// Settles every row: what no longer follows a kept folder first, then what follows a kept one, level after level.
    fn settle_every_row(&self, key: &(String, u64)) -> Result<()> {
        // Rows whose inherited mark is `pinned` but whose folder is not kept any more.
        let unpin_sql = settle_unpin_sql();
        loop {
            let mut conn = self.0.lock().expect("state_db mutex poisoned");
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mark = touched_mark(&tx)?;
            let rows: Vec<String> = tx
                .prepare_cached(&unpin_sql)?
                .query_map([], |row| row.get(0))?
                .collect::<Result<_>>()?;
            if rows.is_empty() {
                tx.commit()?;
                break;
            }
            set_inherited(&tx, "unpinned", &rows)?;
            forget_touched_after(&tx, mark)?;
            tx.commit()?;
            drop(conn);
            self.0.let_one_in();
        }

        // Rows that follow a kept folder: from each kept row down, a folder's level after its parent's, in parts of at
        // most SETTLE_PART rows. A row with a mark of its own keeps it and what is below follows that mark.
        let mut level: Vec<String> = {
            let conn = self.0.lock().expect("state_db mutex poisoned");
            conn.prepare_cached(PINNED_ROWS_SQL)?
                .query_map([], |row| row.get(0))?
                .collect::<Result<_>>()?
        };
        let _ = key;
        while !level.is_empty() {
            let mut next: Vec<String> = Vec::new();
            let mut pinned: Vec<String> = Vec::new();
            let mut unpinned: Vec<String> = Vec::new();
            for chunk in level.chunks(SETTLE_IN) {
                let children: Vec<(String, String, String, String)> = {
                    let conn = self.0.lock().expect("state_db mutex poisoned");
                    let children_sql = settle_children_sql(chunk.len());
                    conn.prepare_cached(&children_sql)?
                        .query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                        })?
                        .collect::<Result<_>>()?
                };
                for (id, _parent, pin, inherited) in children {
                    match pin.as_str() {
                        "inherit" => {
                            if inherited != "pinned" {
                                pinned.push(id.clone());
                            }
                            next.push(id);
                        }
                        "pinned" => next.push(id),
                        _ => {}
                    }
                }
                if pinned.len() + unpinned.len() >= SETTLE_PART {
                    self.settle_write(&mut pinned, &mut unpinned)?;
                }
            }
            self.settle_write(&mut pinned, &mut unpinned)?;
            level = next;
        }
        Ok(())
    }

    /// Settles the rows written since the last run against their folders, then what is below them, a level after its
    /// parent's, in parts of at most SETTLE_PART rows.
    fn settle_touched_rows(&self, rows: Vec<PinRow>, upto: i64, key: &(String, u64)) -> Result<()> {
        let _ = (upto, key);
        let mut by_id: std::collections::HashMap<String, PinRow> =
            rows.into_iter().map(|row| (row.file_id.clone(), row)).collect();
        let touched_order: Vec<String> = {
            let mut ids: Vec<String> = by_id.keys().cloned().collect();
            ids.sort();
            ids
        };
        // The effective keep of a row, from its own pin and inherited mark; `None`: a pin the settlement does not know.
        let pin_of = |pin: &str, inherited: &str| -> Option<bool> {
            match pin {
                "pinned" => Some(true),
                "unpinned" => Some(false),
                "inherit" => Some(inherited == "pinned"),
                _ => None,
            }
        };
        let dirty: Vec<(String, String)> = {
            let conn = self.0.lock().expect("state_db mutex poisoned");
            let mut found: std::collections::HashMap<String, String> = std::collections::HashMap::new();
            let mut outside: std::collections::HashMap<String, Option<PinRow>> = std::collections::HashMap::new();
            // A touched row above another touched row is settled first: repeat until nothing changes.
            for _ in 0..=by_id.len() {
                let mut moved = false;
                for id in &touched_order {
                    let row = by_id.get(id).unwrap().clone();
                    let parent: Option<Option<PinRow>> = match &row.parent_id {
                        None => None,
                        Some(pid) => match by_id.get(pid) {
                            Some(parent) => Some(Some(parent.clone())),
                            None => {
                                if !outside.contains_key(pid) {
                                    outside.insert(pid.clone(), load_pin_row(&conn, pid)?);
                                }
                                Some(outside.get(pid).cloned().flatten())
                            }
                        },
                    };
                    let Some(parent) = parent else {
                        // At the top without a folder of its own follows nothing; a path-only row whose folder has no
                        // row stays as it is.
                        if row.pin == "inherit" && row.top_level && row.inherited != "unpinned" {
                            found.insert(row.file_id.clone(), "unpinned".to_string());
                            if let Some(entry) = by_id.get_mut(&row.file_id) {
                                entry.inherited = "unpinned".to_string();
                            }
                            moved = true;
                        }
                        continue;
                    };
                    let Some(parent) = parent else {
                        continue;
                    };
                    let Some(parent_kept) = pin_of(&parent.pin, &parent.inherited) else {
                        continue;
                    };
                    if row.pin == "inherit" {
                        let want = if parent_kept { "pinned" } else { "unpinned" };
                        if row.inherited != want {
                            found.insert(row.file_id.clone(), want.to_string());
                            if let Some(entry) = by_id.get_mut(&row.file_id) {
                                entry.inherited = want.to_string();
                            }
                            moved = true;
                        }
                    }
                }
                if !moved {
                    break;
                }
            }
            let mut dirty: Vec<(String, String)> = found.into_iter().collect();
            dirty.sort();
            dirty
        };
        if !dirty.is_empty() {
            let mut pinned: Vec<String> = Vec::new();
            let mut unpinned: Vec<String> = Vec::new();
            for (id, state) in dirty {
                if state == "pinned" {
                    pinned.push(id);
                } else {
                    unpinned.push(id);
                }
            }
            self.settle_write(&mut pinned, &mut unpinned)?;
        }

        // What is below the rows written: a folder's level after its parent's, in parts of at most SETTLE_PART rows.
        let mut level: Vec<(String, bool)> = Vec::new();
        for id in &touched_order {
            let row = by_id.get(id).unwrap();
            let Some(kept) = pin_of(&row.pin, &row.inherited) else {
                continue;
            };
            level.push((row.file_id.clone(), kept));
        }
        let mut seen: std::collections::HashSet<String> = level.iter().map(|(id, _)| id.clone()).collect();
        while !level.is_empty() {
            let mut next: Vec<(String, bool)> = Vec::new();
            let mut pinned: Vec<String> = Vec::new();
            let mut unpinned: Vec<String> = Vec::new();
            for chunk in level.chunks(SETTLE_IN) {
                let kept_by_parent: std::collections::HashMap<String, bool> =
                    chunk.iter().map(|(id, kept)| (id.clone(), *kept)).collect();
                let children: Vec<(String, String, String, String)> = {
                    let conn = self.0.lock().expect("state_db mutex poisoned");
                    let children_sql = settle_children_sql(chunk.len());
                    conn.prepare_cached(&children_sql)?
                        .query_map(
                            rusqlite::params_from_iter(chunk.iter().map(|(id, _)| id)),
                            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                        )?
                        .collect::<Result<_>>()?
                };
                for (id, parent_id, pin, inherited) in children {
                    if !seen.insert(id.clone()) {
                        continue;
                    }
                    let parent_kept = kept_by_parent.get(&parent_id).copied().unwrap_or(false);
                    match pin.as_str() {
                        "inherit" => {
                            let want = if parent_kept { "pinned" } else { "unpinned" };
                            if inherited != want {
                                if parent_kept {
                                    pinned.push(id.clone());
                                } else {
                                    unpinned.push(id.clone());
                                }
                            }
                            next.push((id, parent_kept));
                        }
                        "pinned" => next.push((id, true)),
                        "unpinned" => next.push((id, false)),
                        _ => {}
                    }
                }
                if pinned.len() + unpinned.len() >= SETTLE_PART {
                    self.settle_write(&mut pinned, &mut unpinned)?;
                }
            }
            self.settle_write(&mut pinned, &mut unpinned)?;
            level = next;
        }
        Ok(())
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
