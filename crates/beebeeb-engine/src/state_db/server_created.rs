//! fa2-photos: the server's `created_at` of a row, kept in `files.server_created_at` (Unix seconds).
//!
//! It is the one date of a photo that no later server operation touches. The iOS backup sends the asset's creation
//! date as `created_at` when it uploads a photo, so for a backed-up photo it is when the photo was taken; for a file
//! uploaded with none it is when the server made the row. A thumbnail put, a rename, a move or a new preview change
//! `updated_at` or nothing at all, never this. Only lists and snapshots carry it (an op names no creation time), so a
//! row an op made has none until the next list; Photos then falls back to the row's own time.
//!
//! Photos reads it with the rows it already scans ([`StateDb::file_overview_rows_dated`]): a stored column, no file is
//! opened and nothing is decrypted to date a photo.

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

    /// [`StateDb::file_overview_rows`] with each row's `server_created_at`, from the same read. A handle that read the
    /// database before a writer added the column (an older database opened for reading first) gives every row none:
    /// the library is dated by the modified time until the column is there.
    pub fn file_overview_rows_dated(&self) -> Result<Vec<(FileEntry, bool, Option<i64>)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        // SQLite may only notice the missing column when the statement runs (a handle whose schema is older than the
        // file's re-prepares it then), so the whole read is the attempt, not the prepare alone.
        let dated = || -> Result<Vec<(FileEntry, bool, Option<i64>)>> {
            let mut stmt = conn.prepare(&format!(
                "SELECT {FILE_OVERVIEW_COLUMNS}, server_created_at FROM files ORDER BY path ASC"
            ))?;
            let rows = stmt.query_map([], |row| {
                let (entry, pinned) = file_overview_row(row)?;
                Ok((entry, pinned, row.get::<_, Option<i64>>(11)?))
            })?;
            rows.collect()
        };
        match dated() {
            Err(rusqlite::Error::SqliteFailure(_, Some(message))) if message.contains("no such column") => {
                let mut stmt = conn.prepare(&format!("SELECT {FILE_OVERVIEW_COLUMNS} FROM files ORDER BY path ASC"))?;
                let rows = stmt.query_map([], file_overview_row)?;
                rows.map(|row| row.map(|(entry, pinned)| (entry, pinned, None)))
                    .collect()
            }
            other => other,
        }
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

    #[test]
    fn an_older_database_gets_the_column_and_one_fresh_list_is_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        {
            let db = StateDb::open(&path).unwrap();
            db.upsert_file(&row("a", "Camera/a.jpg", 100)).unwrap();
        }
        // The database as it was before this change: no such column.
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute("ALTER TABLE files DROP COLUMN server_created_at", [])
                .unwrap();
        }
        let db = StateDb::open(&path).unwrap();
        assert!(
            db.peek_resnapshot_request().unwrap().is_some(),
            "a database with rows and no creation times asks for one fresh list"
        );
        assert_eq!(db.server_created_at("a").unwrap(), None);
        // A brand-new database has no rows to fill: it asks for nothing.
        let fresh = StateDb::open(dir.path().join("fresh.db")).unwrap();
        assert!(fresh.peek_resnapshot_request().unwrap().is_none());
    }
}
