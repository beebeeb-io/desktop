//! Win-27: the rows the one-time zero-tail repair looks at, whether it is owed, and the row of a copy it emptied
//! (`windows_cf::repair_zero_tail`). And what came here last before a start, for `windows_cf::after_a_stop`.

use super::*;

/// The `sync_state` key that records the repair done for this database.
const ZERO_TAIL_REPAIR_DONE_KEY: &str = "zero_tail_repair_done";
/// The `sync_state` key of the newest file `windows_cf::after_a_stop` has looked at (seconds).
const CAME_LAST_LOOKED_AT_KEY: &str = "came_last_looked_at";

/// A downloaded file the repair looks at: its row is `local` with agreed content, and its size is not a multiple of
/// 4096 (only a partial last page can hold a zero tail).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZeroTailCandidate {
    pub file_id: String,
    pub path: String,
    pub size_bytes: i64,
    pub local_hash: String,
}

/// An upload of the sync folder that waits, with its staged copy and the hash that copy was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedLast {
    pub file_id: String,
    pub path: String,
    pub payload_path: String,
    pub hash: String,
}

/// The files whose bytes came here last, and when the newest of them did (seconds; 0: there is none).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CameLast {
    pub files: Vec<ZeroTailCandidate>,
    pub newest: i64,
}

/// A file whose own upload landed while a program had it open, so it could not be marked in sync then: the version the
/// account has, the size and modified time the file had when it was staged (the file system's own steps), and when it
/// was sent (seconds).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentWhileOpen {
    pub file_id: String,
    pub version: i64,
    pub size_bytes: i64,
    pub modified_ticks: i64,
    pub sent_at: i64,
}

impl StateDb {
    /// Every row the repair looks at (see [`ZeroTailCandidate`]), in path order.
    pub fn zero_tail_candidates(&self) -> Result<Vec<ZeroTailCandidate>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT file_id, path, size_bytes, local_hash FROM files
             WHERE status = 'local' AND item_kind = 'file' AND local_hash IS NOT NULL
               AND size_bytes > 0 AND size_bytes % 4096 != 0
             ORDER BY path",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(ZeroTailCandidate {
                file_id: row.get(0)?,
                path: row.get(1)?,
                size_bytes: row.get(2)?,
                local_hash: row.get(3)?,
            })
        })?;
        rows.collect()
    }

    /// Whether the repair still has to run for this database (no pass has finished with nothing left for later).
    pub fn zero_tail_repair_owed(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let done: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_state WHERE key = ?1)",
            params![ZERO_TAIL_REPAIR_DONE_KEY],
            |row| row.get(0),
        )?;
        Ok(!done)
    }

    /// Record the repair done: no later start runs it again.
    pub fn set_zero_tail_repair_done(&self) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, '1') ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![ZERO_TAIL_REPAIR_DONE_KEY],
        )?;
        Ok(())
    }

    /// The repair emptied `file_id`'s copy: nothing of it is on disk, so the row is online only, counts no bytes, and
    /// its record of what was fetched goes (the next fetch names one version). Only while the row is still `local`
    /// and no fetch was recorded since `seq_before`; returns whether it was written.
    pub fn record_zero_tail_emptied(&self, file_id: &str, seq_before: i64) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let changed = conn.execute(
            "UPDATE files SET status = 'cloud_only', cache_path = NULL, cache_bytes = 0,
                 local_hash = NULL, fetched_min_version = 0, fetched_hash = NULL
             WHERE file_id = ?1 AND content_seq = ?2 AND status = 'local' AND item_kind = 'file'",
            params![file_id, seq_before],
        )? == 1;
        if changed {
            record_file_change_conn(&conn, file_id, FpChangeKind::Modified, None)?;
        }
        Ok(changed)
    }

    /// The uploads of the sync folder queued in the last `seconds` before the newest one, and every landed create whose
    /// file is not stamped yet (it keeps its copy until then), each with its staged copy and that copy's hash. A save
    /// made in the app carries a write id and is not in it: its place is the engine's own (`place_writes`).
    pub fn staged_last(&self, seconds: i64) -> Result<Vec<StagedLast>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT q.file_id, f.path, q.payload_path, s.sha256
               FROM operation_queue q JOIN files f ON f.file_id = q.file_id
                    JOIN staged_payloads s ON s.path = q.payload_path
              WHERE q.kind IN ('upload_version', 'upload_file') AND q.write_id IS NULL AND s.sha256 IS NOT NULL
                AND q.created_at >= (SELECT MAX(created_at) FROM operation_queue
                                      WHERE kind IN ('upload_version', 'upload_file') AND write_id IS NULL
                                        AND payload_path IS NOT NULL) - ?1
             UNION
             SELECT u.server_file_id, f.path, u.payload_path, s.sha256
               FROM upload_finalizations u JOIN files f ON f.file_id = u.server_file_id
                    JOIN staged_payloads s ON s.path = u.payload_path
              WHERE u.stamped = 0 AND s.sha256 IS NOT NULL
             ORDER BY 2, 3",
        )?;
        let rows = stmt.query_map(params![seconds], |row| {
            Ok(StagedLast {
                file_id: row.get(0)?,
                path: row.get(1)?,
                payload_path: row.get(2)?,
                hash: row.get(3)?,
            })
        })?;
        rows.collect()
    }

    /// The downloaded files whose bytes came here in the last `seconds` before the newest one: `last_opened_at` is
    /// written when a fetch ended whole, `last_sync_at` when an upload landed. Without those older than what
    /// [`Self::set_came_last_looked_at`] noted. One read of the rows: at an engine start only, never on a clock.
    pub fn came_here_last(&self, seconds: i64) -> Result<CameLast> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let looked_at = conn
            .query_row(
                "SELECT value FROM sync_state WHERE key = ?1",
                params![CAME_LAST_LOOKED_AT_KEY],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(0);
        let mut stmt = conn.prepare(
            "WITH came AS (
                 SELECT file_id, path, size_bytes, local_hash, MAX(last_opened_at, last_sync_at) AS came_at FROM files
                  WHERE status = 'local' AND item_kind = 'file' AND local_hash IS NOT NULL AND size_bytes > 0
             ), newest AS (SELECT MAX(came_at) AS came_at FROM came)
             SELECT came.file_id, came.path, came.size_bytes, came.local_hash, newest.came_at FROM came, newest
              WHERE came.came_at >= newest.came_at - ?1 AND came.came_at >= ?2
              ORDER BY came.path",
        )?;
        let mut came = CameLast::default();
        let mut rows = stmt.query(params![seconds, looked_at])?;
        while let Some(row) = rows.next()? {
            came.newest = row.get(4)?;
            came.files.push(ZeroTailCandidate {
                file_id: row.get(0)?,
                path: row.get(1)?,
                size_bytes: row.get(2)?,
                local_hash: row.get(3)?,
            });
        }
        Ok(came)
    }

    /// Every file that came here up to `newest` was looked at: a later start leaves the older ones out.
    pub fn set_came_last_looked_at(&self, newest: i64) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![CAME_LAST_LOOKED_AT_KEY, newest.to_string()],
        )?;
        Ok(())
    }

    /// One line for `file_id` in `sent_while_open` (a newer send of the same file replaces it): the version the account
    /// has, the size and modified time the file had when it was staged, and when it was sent. The same send told again
    /// writes nothing.
    pub fn record_sent_while_open(&self, line: &SentWhileOpen) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO sent_while_open (file_id, version, size_bytes, modified_ticks, sent_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(file_id) DO UPDATE SET
                 version = excluded.version,
                 size_bytes = excluded.size_bytes,
                 modified_ticks = excluded.modified_ticks,
                 sent_at = excluded.sent_at
             WHERE sent_while_open.version != excluded.version
                OR sent_while_open.size_bytes != excluded.size_bytes
                OR sent_while_open.modified_ticks != excluded.modified_ticks",
            params![
                line.file_id.as_str(),
                line.version,
                line.size_bytes,
                line.modified_ticks,
                line.sent_at
            ],
        )?;
        Ok(())
    }

    /// The line for `file_id` goes (the file was marked in sync, a newer save took its place, or it was looked at).
    /// `true` when there was a line.
    pub fn forget_sent_while_open(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn.execute(
            "DELETE FROM sent_while_open WHERE file_id = ?1",
            params![file_id],
        )? == 1)
    }

    /// The lines sent before `cutoff` (seconds) go: at a start after a stop, lines older than a day. How many went.
    pub fn forget_sent_while_open_before(&self, cutoff: i64) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "DELETE FROM sent_while_open WHERE sent_at < ?1",
            params![cutoff],
        )
    }

    /// The line for `file_id` in `sent_while_open`; `None` without one. One row, by its key.
    pub fn sent_while_open_of(&self, file_id: &str) -> Result<Option<SentWhileOpen>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT file_id, version, size_bytes, modified_ticks, sent_at FROM sent_while_open WHERE file_id = ?1",
            params![file_id],
            |row| {
                Ok(SentWhileOpen {
                    file_id: row.get(0)?,
                    version: row.get(1)?,
                    size_bytes: row.get(2)?,
                    modified_ticks: row.get(3)?,
                    sent_at: row.get(4)?,
                })
            },
        )
        .optional()
    }

    /// Every line of `sent_while_open`, in file id order.
    pub fn sent_while_open(&self) -> Result<Vec<SentWhileOpen>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT file_id, version, size_bytes, modified_ticks, sent_at FROM sent_while_open ORDER BY file_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(SentWhileOpen {
                file_id: row.get(0)?,
                version: row.get(1)?,
                size_bytes: row.get(2)?,
                modified_ticks: row.get(3)?,
                sent_at: row.get(4)?,
            })
        })?;
        rows.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(db: &StateDb, id: &str, size: i64, status: FileStatus, hash: Option<&str>) {
        db.upsert_file(&FileEntry {
            file_id: id.into(),
            path: format!("{id}.bin"),
            status,
            size_bytes: size,
            modified_at: 0,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
        let mut contract = db.get_file_contract_state(id).unwrap().unwrap();
        contract.local_hash = hash.map(str::to_string);
        contract.cache_path = Some(String::new());
        contract.cache_bytes = size;
        db.set_file_contract_state(&contract).unwrap();
    }

    #[test]
    fn win27_the_candidates_are_local_agreed_files_with_a_partial_last_page() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        file(&db, "partial", 5000, FileStatus::Local, Some("h1"));
        file(&db, "aligned", 8192, FileStatus::Local, Some("h2"));
        file(&db, "unknown", 5000, FileStatus::Local, None);
        file(&db, "online", 5000, FileStatus::CloudOnly, Some("h3"));
        file(&db, "uploading", 5000, FileStatus::Uploading, Some("h4"));
        file(&db, "empty", 0, FileStatus::Local, Some("h5"));
        let ids: Vec<String> = db
            .zero_tail_candidates()
            .unwrap()
            .into_iter()
            .map(|c| c.file_id)
            .collect();
        assert_eq!(ids, vec!["partial".to_string()]);
    }

    #[test]
    fn win27_the_repair_is_owed_until_recorded_done() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        assert!(db.zero_tail_repair_owed().unwrap());
        db.set_zero_tail_repair_done().unwrap();
        assert!(!db.zero_tail_repair_owed().unwrap());
        drop(db);
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        assert!(!db.zero_tail_repair_owed().unwrap(), "it stays done across starts");
    }

    #[test]
    fn win27_an_emptied_copy_is_online_only_unless_its_row_moved() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        file(&db, "a", 5000, FileStatus::Local, Some("h"));
        file(&db, "b", 5000, FileStatus::Local, Some("h"));
        let seq = |id: &str| db.content_seq(id).unwrap().unwrap();
        let (seq_a, seq_b) = (seq("a"), seq("b"));
        db.mark_content_unknown("b").unwrap();
        assert!(db.record_zero_tail_emptied("a", seq_a).unwrap());
        assert!(
            !db.record_zero_tail_emptied("b", seq_b).unwrap(),
            "a fetch recorded since: left alone"
        );
        let a = db.get_file_contract_state("a").unwrap().unwrap();
        assert_eq!(db.get_file("a").unwrap().unwrap().status, FileStatus::CloudOnly);
        assert_eq!((a.local_hash, a.cache_bytes, a.cache_path), (None, 0, None));
        assert_eq!(db.get_file("b").unwrap().unwrap().status, FileStatus::Local);
    }

    #[test]
    fn the_files_that_came_last_are_those_of_the_last_two_minutes() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        let landed_at = |id: &str, at: i64| {
            let mut contract = db.get_file_contract_state(id).unwrap().unwrap();
            contract.last_sync_at = at;
            contract.current_version += 1;
            db.set_file_contract_state(&contract).unwrap();
        };
        for id in ["fetched_a", "fetched_b", "landed", "older", "online"] {
            file(&db, id, 8192, FileStatus::Local, Some("h"));
            landed_at(id, 0);
        }
        db.mark_cached("fetched_a", "", 8192, 1100).unwrap();
        db.mark_cached("fetched_b", "", 8192, 1000).unwrap();
        landed_at("landed", 1090);
        db.mark_cached("older", "", 8192, 900).unwrap();
        db.mark_cached("online", "", 8192, 1100).unwrap();
        db.0.lock()
            .unwrap()
            .execute("UPDATE files SET status = 'cloud_only' WHERE file_id = 'online'", [])
            .unwrap();
        let ids = |came: &CameLast| came.files.iter().map(|f| f.file_id.clone()).collect::<Vec<_>>();

        let came = db.came_here_last(120).unwrap();
        assert_eq!(ids(&came), ["fetched_a", "fetched_b", "landed"]);
        assert_eq!(came.newest, 1100);

        db.set_came_last_looked_at(1100).unwrap();
        let came = db.came_here_last(120).unwrap();
        assert_eq!(ids(&came), ["fetched_a"]);
        assert_eq!(came.newest, 1100);
    }

    #[test]
    fn the_last_uploads_come_with_their_copy_and_its_hash() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        // Every file `x` has a staged copy `copy-x`, with the hash `hash-x` unless it is `unhashed`.
        for id in ["first", "second", "in_app", "unhashed", "older", "landed", "stamped"] {
            file(&db, id, 5000, FileStatus::Local, None);
            let copy = format!("copy-{id}");
            db.track_staged_payload(&copy, None, false).unwrap();
            if id != "unhashed" {
                db.set_staged_payload_hash(&copy, &format!("hash-{id}")).unwrap();
            }
        }
        {
            let conn = db.0.lock().unwrap();
            for (id, write_id, at) in [
                ("first", None, 1000),
                ("second", None, 1100),
                ("in_app", Some("w1"), 1300),
                ("unhashed", None, 1100),
                ("older", None, 800),
            ] {
                conn.execute(
                    "INSERT INTO operation_queue (op_id, kind, file_id, payload_path, write_id, created_at, updated_at)
                     VALUES ('op-' || ?1, 'upload_version', ?1, 'copy-' || ?1, ?2, ?3, ?3)",
                    params![id, write_id, at],
                )
                .unwrap();
            }
            for (id, stamped) in [("landed", 0), ("stamped", 1)] {
                conn.execute(
                    "INSERT INTO upload_finalizations (op_id, local_file_id, server_file_id, target_path, payload_path, stamped)
                     VALUES ('op-' || ?1, 'local-' || ?1, ?1, ?1 || '.bin', 'copy-' || ?1, ?2)",
                    params![id, stamped],
                )
                .unwrap();
            }
        }
        let expected = |id: &str| StagedLast {
            file_id: id.into(),
            path: format!("{id}.bin"),
            payload_path: format!("copy-{id}"),
            hash: format!("hash-{id}"),
        };
        assert_eq!(
            db.staged_last(120).unwrap(),
            [expected("first"), expected("landed"), expected("second")]
        );
    }

    #[test]
    fn a_line_of_a_file_sent_while_open_stays_until_forgotten_or_a_day_old() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        let line = |file_id: &str, version: i64, sent_at: i64| SentWhileOpen {
            file_id: file_id.into(),
            version,
            size_bytes: 5000,
            modified_ticks: 1_700_000_000_000_000_000,
            sent_at,
        };
        db.record_sent_while_open(&line("a", 1, 1000)).unwrap();
        db.record_sent_while_open(&line("b", 1, 100)).unwrap();
        assert_eq!(
            db.sent_while_open().unwrap(),
            [line("a", 1, 1000), line("b", 1, 100)]
        );
        // A newer send of the same file replaces its line.
        db.record_sent_while_open(&line("a", 2, 1100)).unwrap();
        let lines = db.sent_while_open().unwrap();
        assert_eq!(lines.len(), 2);
        let a = lines.iter().find(|l| l.file_id == "a").unwrap();
        assert_eq!((a.version, a.sent_at), (2, 1100));
        // The same send again is the same line.
        db.record_sent_while_open(&line("a", 2, 1200)).unwrap();
        assert!(db.sent_while_open().unwrap().contains(&line("a", 2, 1100)));
        // One file's line alone, by its id.
        assert_eq!(db.sent_while_open_of("a").unwrap(), Some(line("a", 2, 1100)));
        assert_eq!(db.sent_while_open_of("nobody").unwrap(), None);
        // The line goes when the file is marked in sync, a newer save takes its place, or it is looked at.
        assert!(db.forget_sent_while_open("a").unwrap());
        assert!(!db.forget_sent_while_open("a").unwrap());
        assert_eq!(db.sent_while_open().unwrap(), [line("b", 1, 100)]);
        // Lines older than a day go at the start; a line at the boundary stays.
        db.record_sent_while_open(&line("boundary", 1, 86_400)).unwrap();
        assert_eq!(db.forget_sent_while_open_before(86_400).unwrap(), 1);
        assert_eq!(db.sent_while_open().unwrap(), [line("boundary", 1, 86_400)]);
        assert!(db.forget_sent_while_open("boundary").unwrap());
        assert!(db.sent_while_open().unwrap().is_empty());
    }
}
