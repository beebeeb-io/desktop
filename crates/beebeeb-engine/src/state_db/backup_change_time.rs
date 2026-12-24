//! M12: what a backup record holds beside size and modified time, so a change that keeps both is noticed: the file's
//! change time (NTFS `ChangeTime`) and the SHA-256 of the bytes this device sent, two columns of `backup_records`.
//! Both are `NULL` on a record written before them, rebuilt from the server, or written off Windows.
//!
//! Owns: the two columns' reads and writes outside an upload's completion. Must not: decide what changed
//! (`backup::change_check`) or log a key.

use super::*;

/// The `modified_ms` of a record whose file was found changed although its size and modified time are the recorded
/// ones. No real file has it, so core's plan reads the file as changed (never as moved: a move is a file with the same
/// bytes) and its upload is neither "already backed up" nor "unchanged"; the upload's own completion writes the real
/// modified time back. Kept in the record, so a restart or a dropped upload plans the file again.
pub const BACKUP_FOUND_CHANGED_MS: i64 = i64::MIN;

/// What an upload saw of its source: the change time read before the first byte, the digest of the bytes it sent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackupContentSeen {
    pub change_time: Option<i64>,
    pub digest: Option<[u8; 32]>,
}

/// One record as the check compares it with the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupChangeRow {
    pub key: String,
    pub size: u64,
    pub modified_ms: i64,
    pub remote_id: String,
    pub change_time: Option<i64>,
    pub digest: Option<Vec<u8>>,
    /// Deleted from the backup elsewhere: it stays deleted until the file changes here.
    pub removed_elsewhere: bool,
}

/// What the check found out about one record's file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupChangeNote {
    /// The recorded bytes, at this change time.
    Same(i64),
    /// Other bytes: the next pass uploads it.
    Changed,
}

/// Add the columns (nullable, so SQLite writes no row, however many there are; a re-open is a no-op).
pub(super) fn add_columns(conn: &Connection) -> Result<()> {
    ensure_column(conn, "backup_records", "change_time", "INTEGER")?;
    ensure_column(conn, "backup_records", "content_digest", "BLOB")?;
    Ok(())
}

impl StateDb {
    /// Up to `limit` of `owner`'s records of `category` after the key `after`, in key order (the primary key's), so a
    /// folder's records come together. A record already found changed is left out.
    pub fn backup_change_rows(
        &self,
        owner: &str,
        category: &str,
        after: &str,
        limit: usize,
    ) -> Result<Vec<BackupChangeRow>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(
            "SELECT key, size, modified_ms, remote_id, change_time, content_digest, state FROM backup_records
             WHERE account_owner = ?1 AND category = ?2 AND key > ?3 AND modified_ms != ?4 ORDER BY key LIMIT ?5",
        )?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = stmt.query_map(params![owner, category, after, BACKUP_FOUND_CHANGED_MS, limit], |row| {
            Ok(BackupChangeRow {
                key: row.get(0)?,
                size: u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
                modified_ms: row.get(2)?,
                remote_id: row.get(3)?,
                change_time: row.get(4)?,
                digest: row.get(5)?,
                removed_elsewhere: row.get::<_, String>(6)? == "removed_elsewhere",
            })
        })?;
        rows.collect()
    }

    /// Write `notes` in one transaction, each only while its record is still the one the check read (an upload that
    /// completed meanwhile wrote newer facts). How many were written.
    pub fn note_backup_changes(
        &self,
        owner: &str,
        category: &str,
        notes: &[(BackupChangeRow, BackupChangeNote)],
    ) -> Result<usize> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut written = 0;
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE backup_records SET change_time = ?1, modified_ms = ?2
                 WHERE account_owner = ?3 AND category = ?4 AND key = ?5 AND remote_id = ?6 AND size = ?7
                   AND modified_ms = ?8 AND change_time IS ?9",
            )?;
            for (row, note) in notes {
                let (change_time, modified_ms) = match note {
                    BackupChangeNote::Same(change_time) => (Some(*change_time), row.modified_ms),
                    BackupChangeNote::Changed => (row.change_time, BACKUP_FOUND_CHANGED_MS),
                };
                written += stmt.execute(params![
                    change_time,
                    modified_ms,
                    owner,
                    category,
                    row.key,
                    row.remote_id,
                    i64::try_from(row.size).unwrap_or(i64::MAX),
                    row.modified_ms,
                    row.change_time,
                ])?;
            }
        }
        tx.commit()?;
        Ok(written)
    }
}
