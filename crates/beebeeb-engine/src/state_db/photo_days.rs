//! How far the days of the photos are filled in from what this computer has, for a database that got
//! `files.photo_taken_at` when it already held rows and the server's dates ([`super::server_created`]).
//!
//! `sync_state` holds the last rowid that was looked at under [`PHOTO_DAYS_AFTER_KEY`]. The schema step writes it once,
//! `EngineBridge::fill_photo_days` moves it on a lot at a time, and it goes after the last row. It belongs to the
//! account: a sign-out removes it with the rest of `sync_state`.

use super::*;

/// `sync_state`: the rowid of `files` up to which the days were looked for. Absent: nothing is left to do.
pub(super) const PHOTO_DAYS_AFTER_KEY: &str = "photo_days_after";

/// [`StateDb::rows_for_photo_days`].
pub(super) const PHOTO_DAYS_LOT_SQL: &str =
    "SELECT rowid, file_id, path, item_kind <> 'folder' AND status <> 'trashing' AND photo_taken_at IS NULL
     FROM files WHERE rowid > ?1 ORDER BY rowid LIMIT ?2";

impl StateDb {
    /// The rowid after which the days are still to be filled in. `None`: there is nothing to fill in.
    pub fn photo_days_after(&self) -> Result<Option<i64>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        Self::sync_state_i64(&conn, PHOTO_DAYS_AFTER_KEY)
    }

    /// Move the mark on to `after`; `None` removes it. A mark that is not there (a sign-out removed it while a lot was
    /// read) is not made again.
    pub fn set_photo_days_after(&self, after: Option<i64>) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        match after {
            Some(after) => conn.execute(
                "UPDATE sync_state SET value = ?2 WHERE key = ?1",
                params![PHOTO_DAYS_AFTER_KEY, after.to_string()],
            )?,
            None => conn.execute("DELETE FROM sync_state WHERE key = ?1", params![PHOTO_DAYS_AFTER_KEY])?,
        };
        Ok(())
    }

    /// The next `limit` rows after `after`, by rowid: rowid, id, path, and whether the row can get a day (a file, not
    /// on its way to the Trash, without one). The others are in it too, so that the last rowid says how far the lot went.
    pub fn rows_for_photo_days(&self, after: i64, limit: usize) -> Result<Vec<(i64, String, String, bool)>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut rows = conn.prepare_cached(PHOTO_DAYS_LOT_SQL)?;
        rows.query_map(params![after, i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect()
    }
}
