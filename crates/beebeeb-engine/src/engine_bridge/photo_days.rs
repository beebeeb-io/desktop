//! The day each photo was taken, for rows that were here before `files.photo_taken_at` was: read from the
//! encrypted record of the file that this computer already holds (`owned_key_records`), a lot at every tick. No list is asked for.
//!
//! Which row gets a day, and from what, is as for a listed row (`process_metadata_row`). A row whose record is not here
//! or does not open keeps the server's date; its day comes with the next list or change that names the file.

use super::*;

/// How many rows of `files` one tick looks at.
const PHOTO_DAYS_PER_TICK: usize = 5_000;

impl EngineBridge {
    /// Fill in the days of the next lot of rows. `true` once, when the last row was looked at; `false` while rows are
    /// left and when there is nothing to fill in. Blocking: the runner calls it off the async workers.
    pub fn fill_photo_days(&self) -> Result<bool, EngineError> {
        self.fill_photo_days_of(PHOTO_DAYS_PER_TICK)
    }

    fn fill_photo_days_of(&self, lot: usize) -> Result<bool, EngineError> {
        let db = self.db();
        let Some(after) = db.photo_days_after()? else {
            return Ok(false);
        };
        let rows = db.rows_for_photo_days(after, lot)?;
        // Every record is read and opened before the first write: a write batch holds the one connection.
        let mut days = Vec::new();
        for (_, id, path, wanted) in &rows {
            if !wanted || !crate::drive_v2::model::is_photo_or_video(path.rsplit('/').next().unwrap_or(path)) {
                continue;
            }
            let record = match db.get_owned_key_record(id) {
                Ok(Some(record)) if record.blocked_fingerprint.is_none() => record,
                // None, a blocked one, or one that cannot be read: the row keeps the server's date.
                Ok(_) | Err(rusqlite::Error::FromSqlConversionFailure(..)) => continue,
                Err(error) => return Err(error.into()),
            };
            if let Some(Some(day)) = day_in_record(self, id, &record.name_encrypted) {
                days.push((id, day));
            }
        }
        if !days.is_empty() {
            let mut batch = db.write_batch(crate::state_db::PULL_BATCH_ROWS)?;
            for (id, day) in days {
                // A list or a change may have brought the day since the lot was read: that one is newer.
                if db.photo_taken_at(id)?.is_none() {
                    db.set_photo_taken_at(id, Some(day))?;
                }
                batch.row_done(|_| {})?;
            }
            batch.finish()?;
        }
        // After the batch: when it stops in between, the same lot is looked at again and nothing is written twice.
        let next = rows.last().map(|(rowid, ..)| *rowid).filter(|_| rows.len() >= lot);
        db.set_photo_days_after(next)?;
        Ok(next.is_none())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owner_keys::OwnedKeyRecord;

    const KEY: [u8; 32] = [37u8; 32];
    /// 2015-06-15 09:34:56 UTC.
    const DAY: i64 = 1_434_360_896;

    fn id(n: u8) -> String {
        format!("0e000000-0000-4000-8000-0000000000{n:02x}")
    }

    fn bridge_in(dir: &Path) -> (Arc<StateDb>, EngineBridge) {
        let db = Arc::new(StateDb::open(dir.join("state.db")).unwrap());
        let api = Arc::new(ApiClient::new("http://127.0.0.1:9".into(), "token".into(), KEY));
        let bridge = EngineBridge::new(&crate::identity::TEST, db.clone(), api);
        (db, bridge)
    }

    fn file(db: &StateDb, n: u8, name: &str) {
        db.upsert_file(&FileEntry {
            file_id: id(n),
            path: format!("Camera/{name}"),
            status: FileStatus::CloudOnly,
            size_bytes: 1,
            modified_at: 100,
            content_hash: None,
            remote_updated_at: 100,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
    }

    /// The record of file `n` with a day in it, sealed under the key of `master`.
    fn record(master: [u8; 32], n: u8, name: &str) -> OwnedKeyRecord {
        let sealed = crate::content_record::ContentRecord {
            taken_ms: Some(DAY * 1_000),
            ..crate::content_record::ContentRecord::UNRECORDED
        }
        .seal_name(&file_key_for(&master, &id(n)), name, Some("image/jpeg"))
        .unwrap();
        OwnedKeyRecord {
            file_id: id(n),
            name_encrypted: sealed,
            ..OwnedKeyRecord::default()
        }
    }

    fn start(db: &StateDb) {
        db.test_execute("INSERT INTO sync_state (key, value) VALUES ('photo_days_after', '0')")
            .unwrap();
    }

    #[test]
    fn a_row_without_a_record_that_opens_keeps_none_and_the_rest_get_their_day() {
        let dir = tempfile::tempdir().unwrap();
        let (db, bridge) = bridge_in(dir.path());
        for (n, name) in [(1, "a.jpg"), (2, "b.jpg"), (3, "c.jpg"), (4, "d.jpg"), (5, "e.txt"), (6, "f.jpg")] {
            file(&db, n, name);
        }
        // 1 has no record, the one of 2 is another account's, the one of 3 is blocked, 5 is no photo.
        db.put_owned_key_record(&record([38u8; 32], 2, "b.jpg")).unwrap();
        db.put_owned_key_record(&OwnedKeyRecord {
            blocked_fingerprint: Some("blocked".into()),
            ..record(KEY, 3, "c.jpg")
        })
        .unwrap();
        for (n, name) in [(4, "d.jpg"), (5, "e.txt"), (6, "f.jpg")] {
            db.put_owned_key_record(&record(KEY, n, name)).unwrap();
        }
        // A day that is known already stays.
        db.set_photo_taken_at(&id(6), Some(7)).unwrap();
        start(&db);
        assert!(bridge.fill_photo_days().unwrap());
        let days: Vec<_> = (1..=6).map(|n| db.photo_taken_at(&id(n)).unwrap()).collect();
        assert_eq!(days, [None, None, None, Some(DAY), None, Some(7)]);
    }

    #[test]
    fn the_lots_follow_each_other_and_the_mark_goes_after_the_last_one() {
        let dir = tempfile::tempdir().unwrap();
        let (db, bridge) = bridge_in(dir.path());
        for (n, name) in [(1, "a.jpg"), (2, "b.jpg"), (3, "c.jpg")] {
            file(&db, n, name);
            db.put_owned_key_record(&record(KEY, n, name)).unwrap();
        }
        assert!(!bridge.fill_photo_days().unwrap(), "without the mark nothing is looked at");
        assert_eq!(db.photo_taken_at(&id(1)).unwrap(), None);
        start(&db);
        assert!(!bridge.fill_photo_days_of(2).unwrap());
        assert!(db.photo_days_after().unwrap().is_some_and(|after| after > 0));
        assert_eq!(db.photo_taken_at(&id(2)).unwrap(), Some(DAY));
        assert_eq!(db.photo_taken_at(&id(3)).unwrap(), None);
        assert!(bridge.fill_photo_days_of(2).unwrap());
        assert_eq!(db.photo_taken_at(&id(3)).unwrap(), Some(DAY));
        assert_eq!(db.photo_days_after().unwrap(), None);
        assert!(!bridge.fill_photo_days_of(2).unwrap(), "the end is told once");
    }
}
