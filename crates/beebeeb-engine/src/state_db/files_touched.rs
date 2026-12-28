//! The rows of `files` written since the placeholder passes last looked, by whichever connection: one line per row that
//! came or that has another value in one of the columns below. A pass that knows them looks at those rows and not at all
//! of them. When there are too many, no more lines are written and the reader says so: then everything is looked at.

use super::*;

/// From this many numbers between the first and the last line on, no line is written.
pub const TOUCHED_CAP: i64 = 2_000;

/// How far apart the first and the last line are: the triggers write below [`TOUCHED_CAP`] only, and the reader knows by
/// the same words whether lines can be missing.
const SPAN_SQL: &str = "COALESCE((SELECT MAX(n) FROM files_touched) - (SELECT MIN(n) FROM files_touched), 0)";

/// [`StateDb::files_touched`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Touched {
    /// The last line that was read; what is written from now on has a higher number.
    pub upto: i64,
    /// Each row once.
    pub ids: Vec<String>,
}

/// The table and its triggers. A number never comes back, also not after the table was emptied.
pub(super) fn create_table(conn: &Connection) -> Result<()> {
    const NOTE: &str = "INSERT INTO files_touched (file_id) VALUES (NEW.file_id);";
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS files_touched (n INTEGER PRIMARY KEY AUTOINCREMENT, file_id TEXT NOT NULL);
         CREATE TRIGGER IF NOT EXISTS files_touched_insert AFTER INSERT ON files
             WHEN {SPAN_SQL} < {TOUCHED_CAP}
             BEGIN {NOTE} END;
         CREATE TRIGGER IF NOT EXISTS files_touched_update
             AFTER UPDATE OF path, parent_id, status, size_bytes, item_kind, pin_state, inherited_pin_state,
                 current_object_version_id
             ON files
             WHEN (NEW.path IS NOT OLD.path OR NEW.parent_id IS NOT OLD.parent_id OR NEW.status IS NOT OLD.status
                 OR NEW.size_bytes IS NOT OLD.size_bytes OR NEW.item_kind IS NOT OLD.item_kind
                 OR NEW.pin_state IS NOT OLD.pin_state OR NEW.inherited_pin_state IS NOT OLD.inherited_pin_state
                 OR NEW.current_object_version_id IS NOT OLD.current_object_version_id)
                 AND {SPAN_SQL} < {TOUCHED_CAP}
             BEGIN {NOTE} END;"
    ))
}

/// [`StateDb::files_touched`]: whether no line can be missing, and the number of the last one.
pub(super) fn touched_span_sql() -> String {
    format!("SELECT {SPAN_SQL} < {TOUCHED_CAP}, COALESCE((SELECT MAX(n) FROM files_touched), 0)")
}

/// The rows of the lines up to a number.
pub(super) const TOUCHED_IDS_SQL: &str = "SELECT DISTINCT file_id FROM files_touched WHERE n <= ?1";

/// [`StateDb::overview_rows_of`], for one lot of `count` ids.
pub(super) fn overview_rows_of_sql(count: usize) -> String {
    let marks = vec!["?"; count].join(",");
    format!("SELECT {FILE_OVERVIEW_COLUMNS} FROM files WHERE file_id IN ({marks})")
}

/// [`StateDb::overview_rows_in`].
pub(super) fn overview_rows_in_sql() -> String {
    format!("SELECT {FILE_OVERVIEW_COLUMNS} FROM files WHERE parent_id IS ?1 AND status != 'trashing'")
}

impl StateDb {
    /// The rows written since the lines were last forgotten. `None`: lines can be missing (there were too many, or this
    /// database has no such table): look at everything.
    pub fn files_touched(&self) -> Result<Option<Touched>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let read = conn
            .prepare_cached(&touched_span_sql())
            .and_then(|mut lines| lines.query_row([], |row| Ok((row.get::<_, bool>(0)?, row.get::<_, i64>(1)?))));
        let (complete, upto) = match read {
            // One opened for reading only, that no version with the table has opened yet.
            Err(_) if !conn.table_exists(None, "files_touched")? => return Ok(None),
            read => read?,
        };
        if !complete {
            return Ok(None);
        }
        let ids = conn
            .prepare_cached(TOUCHED_IDS_SQL)?
            .query_map(params![upto], |row| row.get(0))?
            .collect::<Result<_>>()?;
        Ok(Some(Touched { upto, ids }))
    }

    /// The number of the last line, 0 for none. Read it before the rows: one written after that keeps its line.
    pub fn files_touched_upto(&self) -> Result<i64> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row("SELECT COALESCE(MAX(n), 0) FROM files_touched", [], |row| row.get(0))
    }

    /// Forgets the lines up to `upto`, for a pass that reads every row after this. Writes nothing when there is none.
    pub fn forget_touched(&self, upto: i64) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        forget_conn(&conn, upto)
    }

    /// [`Self::forget_touched`] for a pass that looked at the rows of the lines only. `false`: there were too many lines
    /// meanwhile, and nothing is forgotten: with room again the reader could not know that some are missing.
    pub fn forget_touched_with_room(&self, upto: i64) -> Result<bool> {
        if upto <= 0 {
            return Ok(true);
        }
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let room = tx.query_row(&format!("SELECT {SPAN_SQL} < {TOUCHED_CAP}"), [], |row| row.get(0))?;
        if room {
            forget_conn(&tx, upto)?;
        }
        tx.commit()?;
        Ok(room)
    }

    /// The rows of `ids` as [`Self::file_overview_rows`] gives them; one that is gone is absent.
    pub fn overview_rows_of(&self, ids: &[String]) -> Result<Vec<(FileEntry, bool)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut found = Vec::with_capacity(ids.len());
        for lot in ids.chunks(500) {
            let mut rows = conn.prepare(&overview_rows_of_sql(lot.len()))?;
            for row in rows.query_map(rusqlite::params_from_iter(lot), file_overview_row)? {
                found.push(row?);
            }
        }
        Ok(found)
    }

    /// The rows directly in `folder` (`None`: at the top), without those on their way to the Trash.
    pub fn overview_rows_in(&self, folder: Option<&str>) -> Result<Vec<(FileEntry, bool)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut rows = conn.prepare_cached(&overview_rows_in_sql())?;
        rows.query_map(params![folder], file_overview_row)?.collect()
    }
}

fn forget_conn(conn: &Connection, upto: i64) -> Result<()> {
    let any: bool = conn
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM files_touched WHERE n <= ?1)")?
        .query_row(params![upto], |row| row.get(0))?;
    if any {
        conn.execute("DELETE FROM files_touched WHERE n <= ?1", params![upto])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EACH_COLUMN: [&str; 8] = [
        "path = 'b.txt'",
        "parent_id = 'folder'",
        "status = 'local'",
        "size_bytes = 11",
        "item_kind = 'a newer kind'",
        "pin_state = 'pinned'",
        "inherited_pin_state = 'pinned'",
        "current_object_version_id = 'v2'",
    ];

    fn one_file() -> (tempfile::TempDir, StateDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        db.test_execute("INSERT INTO files (file_id, path, status, size_bytes) VALUES ('f', 'a.txt', 'cloud_only', 10)")
            .unwrap();
        (dir, db)
    }

    fn touched(db: &StateDb) -> Vec<String> {
        db.files_touched().unwrap().expect("no line is missing").ids
    }

    /// Forgets every line, as a pass over everything does.
    fn forget_all(db: &StateDb) {
        db.forget_touched(db.files_touched_upto().unwrap()).unwrap();
        assert!(touched(db).is_empty());
    }

    #[test]
    fn a_changed_value_leaves_a_line_and_the_same_value_none() {
        let (dir, db) = one_file();
        let other = Connection::open(dir.path().join("state.db")).unwrap();
        assert_eq!(touched(&db), ["f"], "the insert");
        for set in EACH_COLUMN {
            forget_all(&db);
            // By another connection.
            other
                .execute(&format!("UPDATE files SET {set} WHERE file_id = 'f'"), [])
                .unwrap();
            assert_eq!(touched(&db), ["f"], "{set}");
            forget_all(&db);
            db.test_execute(&format!("UPDATE files SET {set} WHERE file_id = 'f'"))
                .unwrap();
            assert!(touched(&db).is_empty(), "{set}, again");
        }
        db.test_execute("UPDATE files SET last_opened_at = last_opened_at + 1")
            .unwrap();
        assert!(touched(&db).is_empty(), "another column");
    }

    #[test]
    fn a_number_never_comes_back() {
        let (_dir, db) = one_file();
        let first = db.files_touched().unwrap().unwrap().upto;
        forget_all(&db);
        assert_eq!(db.files_touched_upto().unwrap(), 0);
        db.test_execute("UPDATE files SET size_bytes = 12").unwrap();
        assert!(db.files_touched().unwrap().unwrap().upto > first);
        // What was read before is forgotten, a line written since stays.
        db.forget_touched(first).unwrap();
        assert_eq!(touched(&db), ["f"]);
    }

    #[test]
    fn too_many_lines_end_with_look_at_everything() {
        let (_dir, db) = one_file();
        forget_all(&db);
        db.test_execute(
            "WITH RECURSIVE i(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM i WHERE n < 3000)
             INSERT INTO files (file_id, path) SELECT 'id' || n, 'n' || n FROM i",
        )
        .unwrap();
        assert_eq!(db.files_touched().unwrap(), None);
        let upto = db.files_touched_upto().unwrap();
        assert!(!db.forget_touched_with_room(upto - 100).unwrap(), "lines are missing");
        assert_eq!(db.files_touched().unwrap(), None, "and that stays known");

        forget_all(&db);
        db.test_execute("UPDATE files SET size_bytes = 5 WHERE file_id = 'id2999'")
            .unwrap();
        assert_eq!(touched(&db), ["id2999"]);
        assert!(db.forget_touched_with_room(db.files_touched_upto().unwrap()).unwrap());
        assert!(touched(&db).is_empty());
    }

    #[test]
    fn rows_are_found_by_folder_and_by_id() {
        let (_dir, db) = one_file();
        db.test_execute(
            "INSERT INTO files (file_id, path, parent_id, status, pin_state) VALUES
                 ('in', 'd/in.txt', 'd', 'local', 'pinned'), ('out', 'd/out.txt', 'd', 'trashing', 'inherit')",
        )
        .unwrap();
        let ids = |rows: Vec<(FileEntry, bool)>| -> Vec<(String, bool)> {
            rows.into_iter().map(|(row, pinned)| (row.file_id, pinned)).collect()
        };
        assert_eq!(ids(db.overview_rows_in(None).unwrap()), [("f".to_string(), false)]);
        assert_eq!(ids(db.overview_rows_in(Some("d")).unwrap()), [("in".to_string(), true)]);
        let mut asked: Vec<String> = (0..700).map(|n| format!("none{n}")).collect();
        asked.push("out".into());
        assert_eq!(ids(db.overview_rows_of(&asked).unwrap()), [("out".to_string(), false)]);
    }
}
