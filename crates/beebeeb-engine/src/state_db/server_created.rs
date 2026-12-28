//! fa2-photos: the server's `created_at` of a row, kept in `files.server_created_at` (Unix seconds).
//!
//! It is when the server made the row, or the date the uploading device gave for it. A thumbnail put, a rename, a move
//! or a new preview change `updated_at` or nothing at all, never this. Lists and snapshots carry it, and of the
//! operations only `file_dates`; a row another op made has none until the next list.
//!
//! Beside it stands `files.photo_taken_at` (Unix seconds, negative before 1970): the day a photo was taken, read from
//! the encrypted record of the file when its row comes in. Photos dates a photo by that day, then by the server's
//! `created_at`, then by the row's own time. It reads them with the rows it already scans
//! ([`StateDb::file_overview_rows_dated`]): stored columns, nothing is opened to show the page.

use super::*;

impl StateDb {
    /// Store the server's `created_at` of `file_id`. A row that does not exist changes nothing; a value that is
    /// already stored writes nothing (a snapshot of 300,000 rows repeats it for every row).
    pub fn set_server_created_at(&self, file_id: &str, at: i64) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "UPDATE files SET server_created_at = ?2 WHERE file_id = ?1 AND server_created_at IS NOT ?2",
        )?
        .execute(params![file_id, at])?;
        Ok(())
    }

    /// What the server last said of `file_id`'s `created_at`. `None`: not known, or no such row.
    pub fn server_created_at(&self, file_id: &str) -> Result<Option<i64>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let at: Option<Option<i64>> = conn
            .query_row(
                "SELECT server_created_at FROM files WHERE file_id = ?1",
                params![file_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(at.flatten())
    }

    /// Store the day the photo `file_id` was taken, in Unix seconds, as its encrypted record says. `None` (a record
    /// without a day) leaves the day that is stored: an app that does not write the day renamed the photo, and the day
    /// still holds. A row that does not exist changes nothing; a value that is already stored writes nothing.
    pub fn set_photo_taken_at(&self, file_id: &str, at: Option<i64>) -> Result<()> {
        let Some(at) = at else {
            return Ok(());
        };
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "UPDATE files SET photo_taken_at = ?2 WHERE file_id = ?1 AND photo_taken_at IS NOT ?2",
        )?
        .execute(params![file_id, at])?;
        Ok(())
    }

    /// The day `file_id`'s encrypted record says the photo was taken. `None`: not known, or no such row.
    pub fn photo_taken_at(&self, file_id: &str) -> Result<Option<i64>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let at: Option<Option<i64>> = conn
            .query_row(
                "SELECT photo_taken_at FROM files WHERE file_id = ?1",
                params![file_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(at.flatten())
    }

    /// [`StateDb::file_overview_rows`] with the date each row is shown by in Photos, from the same read: its
    /// `photo_taken_at`, else its `server_created_at`. A handle that read the database before a writer added a column
    /// (an older database opened for reading first) reads on without it: by `server_created_at` alone, and without
    /// that one too every row has none and the library is dated by the modified time until the column is there.
    pub fn file_overview_rows_dated(&self) -> Result<Vec<(FileEntry, bool, Option<i64>)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        // SQLite may only notice the missing column when the statement runs (a handle whose schema is older than the
        // file's re-prepares it then), so the whole read is the attempt, not the prepare alone.
        let dated = |date: &str| -> Result<Vec<(FileEntry, bool, Option<i64>)>> {
            let mut stmt = conn.prepare(&format!(
                "SELECT {FILE_OVERVIEW_COLUMNS}, {date} FROM files ORDER BY path ASC"
            ))?;
            let rows = stmt.query_map([], |row| {
                let (entry, pinned) = file_overview_row(row)?;
                Ok((entry, pinned, row.get::<_, Option<i64>>(11)?))
            })?;
            rows.collect()
        };
        // 0 is no date for any reader (`photo_date`): it may not hide the server's date.
        for date in [
            "COALESCE(NULLIF(photo_taken_at, 0), server_created_at)",
            "server_created_at",
        ] {
            match dated(date) {
                Err(error) if is_no_such_column(&error) => {}
                other => return other,
            }
        }
        let mut stmt = conn.prepare(&format!("SELECT {FILE_OVERVIEW_COLUMNS} FROM files ORDER BY path ASC"))?;
        let rows = stmt.query_map([], file_overview_row)?;
        rows.map(|row| row.map(|(entry, pinned)| (entry, pinned, None)))
            .collect()
    }

    /// Every row with its effective pinned flag, in no order, each handed to `take` as it is read and not kept: for a
    /// sum over the whole table. `take` runs while this handle is held, so it must not ask this database anything. On
    /// an error `take` may have had a part of the rows: what it made of them is no answer.
    pub fn each_overview_row(&self, take: &mut dyn FnMut(FileEntry, bool)) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&format!("SELECT {FILE_OVERVIEW_COLUMNS} FROM files"))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let (entry, pinned) = file_overview_row(row)?;
            take(entry, pinned);
        }
        Ok(())
    }
}

/// Whether a read failed because the database does not have the column yet. The message comes with the failure when the
/// statement runs, and with the text of the statement when it is prepared.
fn is_no_such_column(error: &rusqlite::Error) -> bool {
    match error {
        rusqlite::Error::SqliteFailure(_, Some(message)) => message.contains("no such column"),
        rusqlite::Error::SqlInputError { msg, .. } => msg.contains("no such column"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, path: &str, modified: i64) -> FileEntry {
        FileEntry {
            file_id: id.into(),
            path: path.into(),
            status: FileStatus::CloudOnly,
            size_bytes: 1,
            modified_at: modified,
            content_hash: None,
            remote_updated_at: modified,
            parent_id: None,
            item_kind: ItemKind::File,
        }
    }

    #[test]
    fn the_creation_time_is_stored_read_back_and_written_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        db.upsert_file(&row("a", "Camera/a.jpg", 100)).unwrap();
        assert_eq!(db.server_created_at("a").unwrap(), None, "no list carried it yet");
        db.set_server_created_at("a", 1_500_000_000).unwrap();
        assert_eq!(db.server_created_at("a").unwrap(), Some(1_500_000_000));
        // The same value again writes nothing; another value replaces it; an unknown row stays unknown.
        db.set_server_created_at("a", 1_500_000_000).unwrap();
        db.set_server_created_at("a", 1_600_000_000).unwrap();
        db.set_server_created_at("nobody", 5).unwrap();
        assert_eq!(db.server_created_at("a").unwrap(), Some(1_600_000_000));
        assert_eq!(db.server_created_at("nobody").unwrap(), None);
    }

    #[test]
    fn the_overview_scan_carries_it_beside_the_row() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        db.upsert_file(&row("a", "Camera/a.jpg", 100)).unwrap();
        db.upsert_file(&row("b", "Camera/b.jpg", 200)).unwrap();
        db.set_server_created_at("a", 42).unwrap();
        let rows = db.file_overview_rows_dated().unwrap();
        let dated: Vec<(&str, i64, Option<i64>)> = rows
            .iter()
            .map(|(entry, _, at)| (entry.file_id.as_str(), entry.modified_at, *at))
            .collect();
        assert_eq!(dated, [("a", 100, Some(42)), ("b", 200, None)]);
    }

    #[test]
    fn the_day_of_the_record_is_stored_and_a_record_without_one_leaves_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        db.upsert_file(&row("a", "Camera/a.jpg", 100)).unwrap();
        db.set_photo_taken_at("a", None).unwrap();
        assert_eq!(db.photo_taken_at("a").unwrap(), None);
        db.set_photo_taken_at("a", Some(1_500_000_000)).unwrap();
        db.set_photo_taken_at("a", None).unwrap();
        assert_eq!(db.photo_taken_at("a").unwrap(), Some(1_500_000_000));
        // Another day replaces it, also one before 1970; an unknown row stays unknown.
        db.set_photo_taken_at("a", Some(-86_400)).unwrap();
        db.set_photo_taken_at("nobody", Some(5)).unwrap();
        assert_eq!(db.photo_taken_at("a").unwrap(), Some(-86_400));
        assert_eq!(db.photo_taken_at("nobody").unwrap(), None);
        assert_eq!(db.server_created_at("a").unwrap(), None, "the server's date is its own column");
    }

    #[test]
    fn the_overview_scan_gives_the_day_of_the_record_before_the_servers_date() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        for id in ["a", "b", "c", "d"] {
            db.upsert_file(&row(id, &format!("Camera/{id}.jpg"), 100)).unwrap();
        }
        db.set_server_created_at("a", 42).unwrap();
        db.set_photo_taken_at("a", Some(-7)).unwrap();
        db.set_server_created_at("b", 43).unwrap();
        db.set_server_created_at("d", 44).unwrap();
        db.set_photo_taken_at("d", Some(0)).unwrap();
        let dates = |db: &StateDb| -> Vec<Option<i64>> {
            let rows = db.file_overview_rows_dated().unwrap();
            rows.into_iter().map(|(_, _, at)| at).collect()
        };
        assert_eq!(dates(&db), [Some(-7), Some(43), None, Some(44)]);
        // Under an open handle, the database as a build without the record's day left it: the server's date alone.
        rusqlite::Connection::open(dir.path().join("state.db"))
            .unwrap()
            .execute("ALTER TABLE files DROP COLUMN photo_taken_at", [])
            .unwrap();
        assert_eq!(dates(&db), [Some(42), Some(43), None, Some(44)]);
    }

    #[test]
    fn a_handle_that_read_before_the_column_was_added_dates_nothing_and_reads_on() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        db.upsert_file(&row("a", "Camera/a.jpg", 100)).unwrap();
        // Another connection takes the column away (the database as an older build left it) under the open handle.
        rusqlite::Connection::open(dir.path().join("state.db"))
            .unwrap()
            .execute("ALTER TABLE files DROP COLUMN server_created_at", [])
            .unwrap();
        let rows = db.file_overview_rows_dated().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].0.file_id.as_str(), rows[0].2), ("a", None));
    }

    /// The database at `path` as an older build left it, without `columns`.
    fn without(path: &std::path::Path, columns: &[&str]) {
        let conn = rusqlite::Connection::open(path).unwrap();
        for column in columns {
            conn.execute(&format!("ALTER TABLE files DROP COLUMN {column}"), [])
                .unwrap();
        }
    }

    #[test]
    fn an_older_database_without_the_servers_date_asks_for_one_fresh_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        {
            let db = StateDb::open(&path).unwrap();
            db.upsert_file(&row("a", "Camera/a.jpg", 100)).unwrap();
        }
        // Without the server's date, with and without the day of the record: each time one list is asked for.
        for columns in [&["server_created_at"][..], &["server_created_at", "photo_taken_at"][..]] {
            without(&path, columns);
            let db = StateDb::open(&path).unwrap();
            let asked = db.peek_resnapshot_request().unwrap();
            let asked = asked.unwrap_or_else(|| panic!("with rows and no {columns:?} one fresh list is asked for"));
            assert_eq!(db.server_created_at("a").unwrap(), None);
            assert_eq!(db.photo_taken_at("a").unwrap(), None);
            assert_eq!(db.photo_days_after().unwrap(), None, "the list brings the days too");
            // The list came; opened again with the column there, nothing more is asked.
            assert!(db.clear_resnapshot_request(asked).unwrap());
            drop(db);
            let again = StateDb::open(&path).unwrap();
            assert!(again.peek_resnapshot_request().unwrap().is_none());
        }
        // A brand-new database has no rows to fill: it asks for nothing.
        let fresh = StateDb::open(dir.path().join("fresh.db")).unwrap();
        assert!(fresh.peek_resnapshot_request().unwrap().is_none());
        assert_eq!(fresh.photo_days_after().unwrap(), None);
    }

    #[test]
    fn an_older_database_with_the_servers_date_fills_the_days_from_here() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        {
            let db = StateDb::open(&path).unwrap();
            db.upsert_file(&row("a", "Camera/a.jpg", 100)).unwrap();
            db.set_server_created_at("a", 42).unwrap();
        }
        without(&path, &["photo_taken_at"]);
        let db = StateDb::open(&path).unwrap();
        assert!(db.peek_resnapshot_request().unwrap().is_none(), "no list is asked for");
        assert_eq!(db.photo_days_after().unwrap(), Some(0));
        assert_eq!(db.server_created_at("a").unwrap(), Some(42));
        let rows = db.rows_for_photo_days(0, 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].1.as_str(), rows[0].3), ("a", true));
        // How far it is stays over the next opening; once removed it does not come back.
        db.set_photo_days_after(Some(rows[0].0)).unwrap();
        drop(db);
        let again = StateDb::open(&path).unwrap();
        assert_eq!(again.photo_days_after().unwrap(), Some(rows[0].0));
        again.set_photo_days_after(None).unwrap();
        again.set_photo_days_after(Some(1)).unwrap();
        assert_eq!(again.photo_days_after().unwrap(), None);
    }
}
