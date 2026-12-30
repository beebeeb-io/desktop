//! Drive-complete win-04: two records an in-app save needs, each written where the fact becomes true.
//!
//! - **`landed_writes`: what each write became.** The file's held columns name ONE write (the newest), so the
//!   landing of an earlier save of the same file had nowhere to say which version it became, and the viewer took
//!   that version for another device's. The landing transaction writes one row per write-keyed landing here.
//! - **`place_writes`: the save whose bytes the copy in the sync folder holds.** On Windows the engine is the
//!   provider of that copy: right after a save is accepted it empties the placeholder, gives it the save's size and
//!   time and records the save here (`windows_cf::own_save`). While the row stands a fetch of the file is served from
//!   the save's staged copy on this PC, and the agreed-content rule reads those bytes as "queued", never as a change.
//!   The landing of that write removes the row and records the bytes as the agreed content of the version it
//!   became; a write that left the queue without landing leaves a row no op carries, which the next tick puts back
//!   ([`StateDb::list_dead_place_writes`]).
//! - **`own_placements`: a copy the engine placed itself and has not read back.** Written with the `place_writes`
//!   row, under the handle that emptied the placeholder: the save's hash, and the size and write time the engine
//!   left on the placeholder. While the file still has that size and write time nobody else has written to it, so
//!   bytes at the place that are not that save's are the engine's own failed placement: never a change to send
//!   (`engine_bridge::sync_folder_content`), and emptied by the poison step (`windows_cf::own_save::verify`). The
//!   row outlives the landing: it goes when the place was read back whole, when someone else wrote to the file, or
//!   with the file. (The data loss of 2026-12-17: the landing took a place nobody had read back for the save's
//!   bytes, and the watcher then sent its broken bytes as the person's edit.)
//!
//! Nothing here is secret: ids, a content hash, a path inside the app's own staging folder, sizes and times.

use super::*;

/// How long a landing's record is kept: far longer than any viewer window waits for its save.
/// W286: 90 days, so a save a person comes back to a month later still finds what it became.
const LANDED_WRITES_KEPT_SECS: i64 = 90 * 24 * 3600;

/// The save whose bytes the place of `file_id` holds (or is fetched from): see the module doc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceWrite {
    pub file_id: String,
    pub write_id: String,
    /// SHA-256 (hex) of the save's bytes.
    pub hash: String,
    /// The save's staged copy: plain bytes in the app's staging folder, the queued upload's own payload.
    pub payload_path: String,
    pub size_bytes: i64,
    /// Unix seconds: the time the placeholder was given.
    pub modified_at: i64,
}

/// A copy in the sync folder that the engine placed itself and has not read back: see the module doc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnPlacement {
    pub file_id: String,
    /// SHA-256 (hex) of the save the place was given.
    pub hash: String,
    /// The write time the engine left on the placeholder, in 100 ns ticks since 1970, and its size: the file's
    /// content key (`windows_cf::poison::content_key`) for as long as nobody else writes to it.
    pub write_ticks: i64,
    pub size_bytes: i64,
}

/// What [`StateDb::record_place_write`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceRecorded {
    /// The save is on its way: its bytes are the place's from now on.
    Bound,
    /// The save had already landed: the emptied place is a copy of the version it became (cloud-only; the next
    /// open fetches it).
    Landed,
}

/// A place whose recorded save is no longer queued and did not land (refused as stale and settled, cancelled),
/// with the row's current size and time: what the place goes back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeadPlaceWrite {
    pub write: PlaceWrite,
    pub path: String,
    pub current_size_bytes: i64,
    pub current_modified_at: i64,
    /// Kept on this PC: fetched again after its place went back.
    pub pinned: bool,
}

pub(super) fn create_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS landed_writes (
             write_id TEXT PRIMARY KEY,
             file_id TEXT NOT NULL,
             version INTEGER NOT NULL,
             landed_at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_landed_writes_landed_at ON landed_writes(landed_at);
         CREATE TABLE IF NOT EXISTS place_writes (
             file_id TEXT PRIMARY KEY,
             write_id TEXT NOT NULL,
             hash TEXT NOT NULL,
             payload_path TEXT NOT NULL,
             size_bytes INTEGER NOT NULL,
             modified_at INTEGER NOT NULL
         );
         CREATE TRIGGER IF NOT EXISTS files_place_write_follows_delete
         AFTER DELETE ON files
         BEGIN
             DELETE FROM place_writes WHERE file_id = OLD.file_id;
         END;
         CREATE TABLE IF NOT EXISTS own_placements (
             file_id TEXT PRIMARY KEY,
             hash TEXT NOT NULL,
             write_ticks INTEGER NOT NULL,
             size_bytes INTEGER NOT NULL
         );
         CREATE TRIGGER IF NOT EXISTS files_own_placement_follows_delete
         AFTER DELETE ON files
         BEGIN
             DELETE FROM own_placements WHERE file_id = OLD.file_id;
         END;",
    )
}

/// The landing's part, inside its transaction: `write_id` became `version` of `file_id`; and whether the place
/// holds that write's bytes (its record, removed here). `provisional` is the id the op was queued under when the
/// landing swapped it for `file_id`.
pub(super) fn land_write_conn(
    conn: &Connection,
    write_id: &str,
    provisional: &str,
    file_id: &str,
    version: i64,
    now: i64,
) -> Result<Option<PlaceWrite>> {
    conn.execute(
        "INSERT INTO landed_writes (write_id, file_id, version, landed_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(write_id) DO UPDATE SET file_id = excluded.file_id, version = excluded.version,
                                             landed_at = excluded.landed_at",
        params![write_id, file_id, version, now],
    )?;
    conn.execute(
        "DELETE FROM landed_writes WHERE landed_at < ?1",
        params![now - LANDED_WRITES_KEPT_SECS],
    )?;
    let bound = place_write_conn(conn, provisional)?.or(place_write_conn(conn, file_id)?);
    // Another save's record (a later save of the file took the place) stays: it is that save's landing's.
    let Some(bound) = bound.filter(|bound| bound.write_id == write_id) else {
        return Ok(None);
    };
    conn.execute(
        "DELETE FROM place_writes WHERE file_id IN (?1, ?2) AND write_id = ?3",
        params![provisional, file_id, write_id],
    )?;
    Ok(Some(bound))
}

/// A landing swapped `provisional` for `server`: a later save's record follows the file.
pub(super) fn move_place_write_conn(conn: &Connection, provisional: &str, server: &str) -> Result<()> {
    conn.execute(
        "UPDATE OR REPLACE place_writes SET file_id = ?2 WHERE file_id = ?1",
        params![provisional, server],
    )?;
    conn.execute(
        "UPDATE OR REPLACE own_placements SET file_id = ?2 WHERE file_id = ?1",
        params![provisional, server],
    )?;
    Ok(())
}

fn place_write_conn(conn: &Connection, file_id: &str) -> Result<Option<PlaceWrite>> {
    conn.query_row(
        "SELECT file_id, write_id, hash, payload_path, size_bytes, modified_at FROM place_writes WHERE file_id = ?1",
        params![file_id],
        place_write_from_row,
    )
    .optional()
}

fn own_placement_from_row(row: &rusqlite::Row<'_>) -> Result<OwnPlacement> {
    Ok(OwnPlacement {
        file_id: row.get(0)?,
        hash: row.get(1)?,
        write_ticks: row.get(2)?,
        size_bytes: row.get(3)?,
    })
}

fn place_write_from_row(row: &rusqlite::Row<'_>) -> Result<PlaceWrite> {
    Ok(PlaceWrite {
        file_id: row.get(0)?,
        write_id: row.get(1)?,
        hash: row.get(2)?,
        payload_path: row.get(3)?,
        size_bytes: row.get(4)?,
        modified_at: row.get(5)?,
    })
}

impl StateDb {
    /// The version the write `write_id` became, once its upload landed (the landing's own record of it).
    pub fn landed_write_version(&self, write_id: &str) -> Result<Option<i64>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT version FROM landed_writes WHERE write_id = ?1",
            params![write_id],
            |row| row.get(0),
        )
        .optional()
    }

    /// The save whose bytes the place of `file_id` holds, if one is recorded.
    pub fn place_write(&self, file_id: &str) -> Result<Option<PlaceWrite>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        place_write_conn(&conn, file_id)
    }

    /// The place of `write.file_id` was emptied and carries `write`'s size and time (the caller holds it
    /// exclusively): one transaction says what that means. The save is still queued, or left the queue without
    /// landing (its row is then put back by the next tick): its bytes are the place's. It landed meanwhile: the
    /// place is an empty copy of the version it became, as the stale-copy pass leaves one.
    ///
    /// `placed` is the content key the caller read through that handle, `(write time in ticks, size)`: with the
    /// save's record goes the record of the engine's own placement ([`OwnPlacement`]), in the same transaction, so
    /// no save is ever served into a place without it.
    pub fn record_place_write(&self, write: &PlaceWrite, placed: (i64, i64)) -> Result<PlaceRecorded> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // The place holds nothing now: an earlier placement's record has nothing left to describe.
        tx.execute("DELETE FROM own_placements WHERE file_id = ?1", params![write.file_id])?;
        let landed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM landed_writes WHERE write_id = ?1)",
            params![write.write_id],
            |row| row.get(0),
        )?;
        if landed {
            tx.execute(
                "UPDATE files SET status = 'cloud_only', cache_path = NULL, cache_bytes = 0,
                     minted_object_version_id = CASE WHEN size_bytes = ?2 THEN current_object_version_id ELSE NULL END,
                     minted_format = NULL, minted_version_id = NULL
                 WHERE file_id = ?1 AND status = 'local'",
                params![write.file_id, write.size_bytes],
            )?;
            tx.commit()?;
            return Ok(PlaceRecorded::Landed);
        }
        tx.execute(
            "INSERT INTO place_writes (file_id, write_id, hash, payload_path, size_bytes, modified_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(file_id) DO UPDATE SET write_id = excluded.write_id, hash = excluded.hash,
                 payload_path = excluded.payload_path, size_bytes = excluded.size_bytes,
                 modified_at = excluded.modified_at",
            params![
                write.file_id,
                write.write_id,
                write.hash,
                write.payload_path,
                write.size_bytes,
                write.modified_at
            ],
        )?;
        tx.execute(
            "INSERT INTO own_placements (file_id, hash, write_ticks, size_bytes) VALUES (?1, ?2, ?3, ?4)",
            params![write.file_id, write.hash, placed.0, placed.1],
        )?;
        tx.commit()?;
        Ok(PlaceRecorded::Bound)
    }

    /// W286: a fetch of `write.file_id` wrote `write`'s plain bytes to the place from the queued upload's staged
    /// copy (Finder hydrate on macOS): the place's bytes are that save's now. One `place_writes` record, replaced by
    /// a later save's as the table does (the landing of the write it names takes it); no `own_placements` record —
    /// the engine did not place a placeholder. `false` (no record): that save already landed, so the place is a copy
    /// of the version it became. The row then says so as the landing would have, while that version is the file's
    /// current one and nothing else is queued for it.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub fn record_place_write_fetched(&self, write: &PlaceWrite) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let landed: Option<(String, i64)> = tx
            .query_row(
                "SELECT file_id, version FROM landed_writes WHERE write_id = ?1",
                params![write.write_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((file_id, version)) = landed {
            tx.execute(
                "UPDATE files SET local_base_version = ?2, local_hash = ?3, fetched_min_version = 0, fetched_hash = NULL
                 WHERE file_id = ?1 AND status = 'local' AND current_version = ?2 AND local_base_version < ?2
                   AND NOT EXISTS (SELECT 1 FROM operation_queue q WHERE q.file_id = files.file_id)",
                params![file_id, version, write.hash],
            )?;
            tx.commit()?;
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO place_writes (file_id, write_id, hash, payload_path, size_bytes, modified_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(file_id) DO UPDATE SET write_id = excluded.write_id, hash = excluded.hash,
                 payload_path = excluded.payload_path, size_bytes = excluded.size_bytes,
                 modified_at = excluded.modified_at",
            params![
                write.file_id,
                write.write_id,
                write.hash,
                write.payload_path,
                write.size_bytes,
                write.modified_at
            ],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// The engine's own placement at the place of `file_id` that nothing has read back yet, if one is recorded.
    pub fn own_placement(&self, file_id: &str) -> Result<Option<OwnPlacement>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT file_id, hash, write_ticks, size_bytes FROM own_placements WHERE file_id = ?1",
            params![file_id],
            own_placement_from_row,
        )
        .optional()
    }

    /// Every recorded placement with its row's path, oldest first: what the tick reads back.
    pub fn list_own_placements(&self) -> Result<Vec<(OwnPlacement, String)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT o.file_id, o.hash, o.write_ticks, o.size_bytes, f.path
             FROM own_placements o JOIN files f ON f.file_id = o.file_id ORDER BY o.rowid",
        )?;
        let rows = stmt.query_map([], |row| Ok((own_placement_from_row(row)?, row.get(4)?)))?;
        rows.collect()
    }

    /// The record of the placement of `hash` at `file_id` goes (a later save's stays). `true`: it was there.
    pub fn forget_own_placement(&self, file_id: &str, hash: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn.execute(
            "DELETE FROM own_placements WHERE file_id = ?1 AND hash = ?2",
            params![file_id, hash],
        )? == 1)
    }

    /// The record of `write_id` for `file_id` goes (another save's stays). `true`: it was there.
    pub fn forget_place_write(&self, file_id: &str, write_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Ok(conn.execute(
            "DELETE FROM place_writes WHERE file_id = ?1 AND write_id = ?2",
            params![file_id, write_id],
        )? == 1)
    }

    /// The place of `dead.write` holds nothing and carries `size_bytes` (the row's size when it was read): its record
    /// goes, the row reads cloud-only and the placeholder's version is the row's current one while the row still has
    /// that size (as at a mint: its first fetch serves that version whole), in one transaction, only while the record
    /// is still that write's. `false`: another save took the place meanwhile; nothing was written.
    pub fn record_place_write_reverted(&self, dead: &PlaceWrite, size_bytes: i64) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let removed = tx.execute(
            "DELETE FROM place_writes WHERE file_id = ?1 AND write_id = ?2",
            params![dead.file_id, dead.write_id],
        )?;
        if removed != 1 {
            return Ok(false);
        }
        // The place holds nothing and is the row's version again: what it is fetched next is the server's.
        tx.execute("DELETE FROM own_placements WHERE file_id = ?1", params![dead.file_id])?;
        tx.execute(
            "UPDATE files SET
                 minted_object_version_id = CASE WHEN size_bytes = ?2 THEN current_object_version_id ELSE NULL END,
                 minted_format = NULL, minted_version_id = NULL
             WHERE file_id = ?1",
            params![dead.file_id, size_bytes],
        )?;
        tx.execute(
            "UPDATE files SET status = 'cloud_only', cache_path = NULL, cache_bytes = 0
             WHERE file_id = ?1 AND status = 'local'",
            params![dead.file_id],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// The records of saves no queued upload carries any more, where the system keeps the place itself (a Mac): it
    /// fetches the file anew by its version, so nothing is put back at the place and only the record goes. The number
    /// that went. An empty table is only read: this is asked on every tick.
    pub fn forget_dead_fetch_records(&self) -> Result<usize> {
        const DEAD: &str = "NOT EXISTS (SELECT 1 FROM operation_queue q WHERE q.write_id = place_writes.write_id)";
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let any: bool = conn.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM place_writes WHERE {DEAD})"),
            [],
            |row| row.get(0),
        )?;
        if !any {
            return Ok(0);
        }
        conn.execute(&format!("DELETE FROM place_writes WHERE {DEAD}"), [])
    }

    /// The recorded saves no queued upload carries any more: each place goes back to the server's version. A save
    /// that landed never shows here (its landing removed the record in its own transaction). Not while anything is
    /// queued for the file (a later save's size and time are on the row until it lands) or an edit of it is held: the
    /// row's size and time are the current version's only once those are gone, as the stale-copy rule reads them.
    pub fn list_dead_place_writes(&self) -> Result<Vec<DeadPlaceWrite>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT p.file_id, p.write_id, p.hash, p.payload_path, p.size_bytes, p.modified_at,
                    f.path, f.size_bytes, f.modified_at,
                    (f.pin_state = 'pinned' OR (f.pin_state = 'inherit' AND f.inherited_pin_state = 'pinned'))
             FROM place_writes p JOIN files f ON f.file_id = p.file_id
             WHERE NOT EXISTS (SELECT 1 FROM operation_queue q WHERE q.file_id = p.file_id)
               AND NOT EXISTS (SELECT 1 FROM operation_queue q WHERE q.write_id = p.write_id)
               AND NOT EXISTS (SELECT 1 FROM held_edits h WHERE h.file_id = p.file_id)
             ORDER BY p.rowid",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(DeadPlaceWrite {
                write: place_write_from_row(row)?,
                path: row.get(6)?,
                current_size_bytes: row.get(7)?,
                current_modified_at: row.get(8)?,
                pinned: row.get(9)?,
            })
        })?;
        rows.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> (tempfile::TempDir, StateDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        db.test_execute(
            "INSERT INTO files (file_id, path, status, item_kind, size_bytes, modified_at, current_version,
                                local_base_version, local_hash, fetched_min_version)
             VALUES ('f', 'a.docx', 'local', 'file', 10, 1700000000, 3, 3, 'agreed', 0)",
        )
        .unwrap();
        (dir, db)
    }

    fn write(id: &str) -> PlaceWrite {
        PlaceWrite {
            file_id: "f".into(),
            write_id: id.into(),
            hash: format!("hash-{id}"),
            payload_path: format!("staged-{id}"),
            size_bytes: 12,
            modified_at: 1_700_000_100,
        }
    }

    /// A record whose save is queued is alive; once no op carries the write it is dead, and only then.
    #[test]
    fn a_record_is_dead_only_when_no_queued_upload_carries_its_write() {
        let (_dir, db) = db();
        db.test_execute(
            "INSERT INTO operation_queue (op_id, kind, file_id, write_id) VALUES ('op', 'upload_version', 'f', 'w1')",
        )
        .unwrap();
        assert_eq!(
            db.record_place_write(&write("w1"), (7, 12)).unwrap(),
            PlaceRecorded::Bound
        );
        assert_eq!(db.place_write("f").unwrap(), Some(write("w1")));
        assert!(db.list_dead_place_writes().unwrap().is_empty());
        db.test_execute("DELETE FROM operation_queue WHERE op_id = 'op'")
            .unwrap();
        let dead = db.list_dead_place_writes().unwrap();
        assert_eq!(dead.len(), 1);
        assert_eq!((dead[0].write.clone(), dead[0].current_size_bytes), (write("w1"), 10));
        // A later save took the place: the earlier write's revert writes nothing.
        assert_eq!(
            db.record_place_write(&write("w2"), (8, 12)).unwrap(),
            PlaceRecorded::Bound
        );
        assert!(!db.record_place_write_reverted(&write("w1"), 10).unwrap());
        assert_eq!(
            db.own_placement("f").unwrap().map(|own| own.hash),
            Some("hash-w2".to_string())
        );
        assert!(db.record_place_write_reverted(&write("w2"), 10).unwrap());
        assert_eq!(db.place_write("f").unwrap(), None);
        // The place went back to the row's version: nothing of the engine's own is left to read back.
        assert_eq!(db.own_placement("f").unwrap(), None);
        assert_eq!(db.get_file("f").unwrap().unwrap().status, FileStatus::CloudOnly);
    }

    /// A save that landed before its place was recorded leaves no record: the emptied place is a cloud-only copy.
    #[test]
    fn a_save_that_already_landed_binds_nothing() {
        let (_dir, db) = db();
        db.test_execute("INSERT INTO landed_writes (write_id, file_id, version, landed_at) VALUES ('w1', 'f', 4, 1)")
            .unwrap();
        assert_eq!(
            db.record_place_write(&write("w1"), (7, 12)).unwrap(),
            PlaceRecorded::Landed
        );
        assert_eq!(db.place_write("f").unwrap(), None);
        assert_eq!(db.own_placement("f").unwrap(), None);
        assert_eq!(db.landed_write_version("w1").unwrap(), Some(4));
        assert_eq!(db.landed_write_version("other").unwrap(), None);
    }

    /// The record of the engine's own placement is written with the save's, outlives the save's landing (nothing
    /// has read the place back yet), is replaced by the next save's, and goes only for the save it names, or with
    /// the file.
    #[test]
    fn the_record_of_an_own_placement_outlives_the_landing_and_goes_with_its_save_or_its_file() {
        let (_dir, db) = db();
        assert_eq!(
            db.record_place_write(&write("w1"), (17_000, 12)).unwrap(),
            PlaceRecorded::Bound
        );
        let own = OwnPlacement {
            file_id: "f".into(),
            hash: "hash-w1".into(),
            write_ticks: 17_000,
            size_bytes: 12,
        };
        assert_eq!(db.own_placement("f").unwrap(), Some(own.clone()));
        assert_eq!(
            db.list_own_placements().unwrap(),
            vec![(own.clone(), "a.docx".to_string())]
        );
        // The landing takes the save's record; the placement's stays until the place is read back.
        {
            let conn = db.0.lock().unwrap();
            assert_eq!(land_write_conn(&conn, "w1", "f", "f", 4, 1).unwrap(), Some(write("w1")));
        }
        assert_eq!(db.place_write("f").unwrap(), None);
        assert_eq!(db.own_placement("f").unwrap(), Some(own));
        // A read-back of an earlier save's placement never removes a later save's record.
        assert_eq!(
            db.record_place_write(&write("w2"), (18_000, 12)).unwrap(),
            PlaceRecorded::Bound
        );
        assert!(!db.forget_own_placement("f", "hash-w1").unwrap());
        assert_eq!(db.own_placement("f").unwrap().map(|own| own.write_ticks), Some(18_000));
        // A landing that swaps the file's id takes the record along.
        {
            let conn = db.0.lock().unwrap();
            move_place_write_conn(&conn, "f", "server-id").unwrap();
        }
        assert_eq!(db.own_placement("f").unwrap(), None);
        assert!(db.forget_own_placement("server-id", "hash-w2").unwrap());
        // With the file: its row's delete takes the record.
        assert_eq!(
            db.record_place_write(&write("w3"), (19_000, 12)).unwrap(),
            PlaceRecorded::Bound
        );
        db.test_execute("DELETE FROM files WHERE file_id = 'f'").unwrap();
        assert_eq!(db.own_placement("f").unwrap(), None);
    }

    /// W286: a landing's record is kept 90 days: a save of 30 days ago is still known, one older than 90 days is
    /// pruned by the next landing.
    #[test]
    fn a_landing_of_30_days_ago_is_still_known_and_one_older_than_90_days_is_pruned() {
        let (_dir, db) = db();
        let now = 200 * 24 * 3600;
        let day = 24 * 3600;
        {
            let conn = db.0.lock().unwrap();
            land_write_conn(&conn, "old", "f", "f", 2, now - 30 * day).unwrap();
            land_write_conn(&conn, "ancient", "f", "f", 3, now - 91 * day).unwrap();
        }
        assert_eq!(db.landed_write_version("old").unwrap(), Some(2), "30 days ago is still known");
        assert_eq!(db.landed_write_version("ancient").unwrap(), Some(3));
        {
            let conn = db.0.lock().unwrap();
            land_write_conn(&conn, "fresh", "f", "f", 4, now).unwrap();
        }
        assert_eq!(db.landed_write_version("old").unwrap(), Some(2), "30 days ago is still known");
        assert_eq!(db.landed_write_version("ancient").unwrap(), None, "older than 90 days is pruned");
        assert_eq!(db.landed_write_version("fresh").unwrap(), Some(4));
    }

    /// W286: a fetch's record names the copy at the place for the landing, without a placement record, is replaced by
    /// a later save's record, and binds nothing once its save landed.
    #[test]
    fn a_fetch_record_binds_the_place_and_a_later_save_replaces_it() {
        let (_dir, db) = db();
        assert!(db.record_place_write_fetched(&write("w1")).unwrap());
        assert_eq!(db.place_write("f").unwrap(), Some(write("w1")));
        assert_eq!(db.own_placement("f").unwrap(), None, "the engine placed no placeholder");
        assert!(db.record_place_write_fetched(&write("w2")).unwrap());
        assert_eq!(db.place_write("f").unwrap(), Some(write("w2")));
        {
            let conn = db.0.lock().unwrap();
            assert_eq!(land_write_conn(&conn, "w1", "f", "f", 4, 1).unwrap(), None, "another save's record stays");
            assert_eq!(land_write_conn(&conn, "w2", "f", "f", 5, 1).unwrap(), Some(write("w2")));
        }
        assert_eq!(db.place_write("f").unwrap(), None);
        assert!(!db.record_place_write_fetched(&write("w2")).unwrap(), "already landed: no record put back");
        assert_eq!(db.place_write("f").unwrap(), None);
    }

    /// A fetch that ends after its save landed says so on the row: the place holds the version that save became. A
    /// newer version leaves the row behind.
    #[test]
    fn a_fetch_that_ends_after_the_landing_makes_the_row_that_version() {
        let (_dir, db) = db();
        let agreed = |db: &StateDb| {
            let contract = db.get_file_contract_state("f").unwrap().unwrap();
            (contract.local_base_version, contract.local_hash)
        };
        db.test_execute("INSERT INTO landed_writes (write_id, file_id, version, landed_at) VALUES ('w1', 'f', 4, 1)")
            .unwrap();
        db.test_execute("UPDATE files SET current_version = 5 WHERE file_id = 'f'")
            .unwrap();
        assert!(!db.record_place_write_fetched(&write("w1")).unwrap());
        assert_eq!(agreed(&db), (3, Some("agreed".to_string())));
        db.test_execute("UPDATE files SET current_version = 4 WHERE file_id = 'f'")
            .unwrap();
        assert!(!db.record_place_write_fetched(&write("w1")).unwrap());
        assert_eq!(agreed(&db), (4, Some("hash-w1".to_string())));
        assert_eq!(db.place_write("f").unwrap(), None);
    }

    /// The record of a fetched save goes once its write left the queue, and stays while it is queued.
    #[test]
    fn a_fetch_record_goes_when_its_write_left_the_queue() {
        let (_dir, db) = db();
        db.test_execute(
            "INSERT INTO operation_queue (op_id, kind, file_id, write_id) VALUES ('op', 'upload_version', 'f', 'w1')",
        )
        .unwrap();
        assert!(db.record_place_write_fetched(&write("w1")).unwrap());
        assert_eq!(db.forget_dead_fetch_records().unwrap(), 0);
        assert_eq!(db.place_write("f").unwrap(), Some(write("w1")));
        db.test_execute("DELETE FROM operation_queue WHERE op_id = 'op'")
            .unwrap();
        assert_eq!(db.forget_dead_fetch_records().unwrap(), 1);
        assert_eq!(db.place_write("f").unwrap(), None);
    }
}
