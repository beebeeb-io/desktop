//! One number that moves with every change of `files` that the heartbeat's sums or the sidebar's figures come from,
//! whichever connection makes it: a row that comes or goes, or one of the columns below with another value. A row that
//! is written again as it was does not move it, nor does a write to another table. So whoever remembers the number they
//! read at knows without reading a row whether there is anything new.

use super::*;

/// The table, its triggers and its first number. The number starts anywhere, so another database file at the same
/// place never has one that was seen before.
pub(super) fn create_table(conn: &Connection) -> Result<()> {
    const MOVE: &str = "INSERT INTO files_mark (one, n) VALUES (1, abs(random() % 1000000007))
                 ON CONFLICT (one) DO UPDATE SET n = n + 1;";
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS files_mark (one INTEGER PRIMARY KEY CHECK (one = 1), n INTEGER NOT NULL);
         CREATE TRIGGER IF NOT EXISTS files_mark_insert AFTER INSERT ON files
             BEGIN {MOVE} END;
         CREATE TRIGGER IF NOT EXISTS files_mark_delete AFTER DELETE ON files
             BEGIN {MOVE} END;
         CREATE TRIGGER IF NOT EXISTS files_mark_update
             AFTER UPDATE OF path, status, size_bytes, item_kind, remote_updated_at, pin_state, inherited_pin_state
             ON files
             WHEN NEW.path IS NOT OLD.path OR NEW.status IS NOT OLD.status OR NEW.size_bytes IS NOT OLD.size_bytes
                 OR NEW.item_kind IS NOT OLD.item_kind OR NEW.remote_updated_at IS NOT OLD.remote_updated_at
                 OR NEW.pin_state IS NOT OLD.pin_state OR NEW.inherited_pin_state IS NOT OLD.inherited_pin_state
             BEGIN {MOVE} END;
         INSERT OR IGNORE INTO files_mark (one, n) VALUES (1, abs(random() % 1000000007));"
    ))
}

/// The number, for [`read_conn`].
pub(super) const FILES_MARK_SQL: &str = "SELECT n FROM files_mark WHERE one = 1";

/// `None`: no number (a database without the table, or one just emptied): the caller reads.
pub(super) fn read_conn(conn: &Connection) -> Result<Option<i64>> {
    let mark = conn
        .prepare_cached(FILES_MARK_SQL)
        .and_then(|mut mark| mark.query_row([], |row| row.get(0)).optional());
    match mark {
        // One opened for reading only, that no version with the table has opened yet.
        Err(_) if !conn.table_exists(None, "files_mark")? => Ok(None),
        mark => mark,
    }
}

impl StateDb {
    /// The number of [`read_conn`]. Read it before the rows it is remembered for: a change in between is then read
    /// once more, and never missed.
    pub fn files_mark(&self) -> Result<Option<i64>> {
        read_conn(&self.0.lock().expect("state_db mutex poisoned"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EACH_COLUMN: [&str; 7] = [
        "path = 'b.txt'",
        "status = 'local'",
        "size_bytes = 11",
        "item_kind = 'a newer kind'",
        "remote_updated_at = 2",
        "pin_state = 'pinned'",
        "inherited_pin_state = 'pinned'",
    ];

    fn one_file() -> (tempfile::TempDir, StateDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        db.test_execute(
            "INSERT INTO files (file_id, path, status, size_bytes, remote_updated_at)
             VALUES ('f', 'a.txt', 'cloud_only', 10, 1)",
        )
        .unwrap();
        (dir, db)
    }

    /// Every write through `write` in turn: the changes move the number, the same values again do not.
    fn moves_with_changes_only(db: &StateDb, write: &dyn Fn(&str)) {
        let mark = || db.files_mark().unwrap().expect("a number");
        for set in EACH_COLUMN {
            let before = mark();
            write(&format!("UPDATE files SET {set} WHERE file_id = 'f'"));
            let changed = mark();
            assert_ne!(changed, before, "{set}");
            write(&format!("UPDATE files SET {set} WHERE file_id = 'f'"));
            assert_eq!(mark(), changed, "{set}, again");
        }
        let before = mark();
        write("UPDATE files SET last_opened_at = last_opened_at + 1 WHERE file_id = 'f'");
        write("INSERT INTO sync_state (key, value) VALUES ('files_mark_test', '1')");
        assert_eq!(mark(), before, "another column, another table");
        write("INSERT INTO files (file_id, path) VALUES ('g', 'g.txt')");
        let inserted = mark();
        assert_ne!(inserted, before, "an insert");
        write("DELETE FROM files WHERE file_id = 'g'");
        assert_ne!(mark(), inserted, "a delete");
    }

    #[test]
    fn the_mark_moves_with_a_change_of_this_connection_and_stays_without_one() {
        let (_dir, db) = one_file();
        moves_with_changes_only(&db, &|sql| {
            db.test_execute(sql).unwrap();
        });
    }

    #[test]
    fn the_mark_moves_with_a_change_of_another_connection() {
        let (dir, db) = one_file();
        let other = Connection::open(dir.path().join("state.db")).unwrap();
        moves_with_changes_only(&db, &|sql| {
            other.execute(sql, []).unwrap();
        });
    }

    #[test]
    fn without_a_row_or_a_table_there_is_no_mark_until_a_change() {
        let (_dir, db) = one_file();
        db.test_execute("DELETE FROM files_mark").unwrap();
        assert_eq!(db.files_mark().unwrap(), None);
        db.test_execute("UPDATE files SET size_bytes = 12").unwrap();
        assert!(db.files_mark().unwrap().is_some());

        assert_eq!(read_conn(&Connection::open_in_memory().unwrap()).unwrap(), None);
    }
}
