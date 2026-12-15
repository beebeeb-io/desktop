//! LD-133: the last completed scan of each backup folder on disk (`backup_scan_stats`), so the Backups card shows
//! its numbers (files, bytes, folders skipped by rule, when it was scanned) at once after a restart, before the first
//! pass. One row per account and backup (category); emptied by sign-out as account data.
//!
//! Owns: the table. Must not: decide what a scan is (`backup::stats`, `backup::skips`).

use super::*;

/// Create the table (`CREATE TABLE IF NOT EXISTS`, so a re-open is a no-op).
pub(super) fn create_table(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS backup_scan_stats (
             account_owner TEXT NOT NULL,
             category TEXT NOT NULL,
             files INTEGER NOT NULL,
             bytes INTEGER NOT NULL,
             skipped_folders INTEGER NOT NULL,
             scanned_at_ms INTEGER NOT NULL,
             PRIMARY KEY (account_owner, category)
         );",
    )
}

/// One backup's stored scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackupScanRow {
    pub files: u64,
    pub bytes: u64,
    pub skipped_folders: u64,
    /// This device's clock, Unix milliseconds.
    pub scanned_at_ms: i64,
}

impl StateDb {
    /// Keep `scan` as `category`'s last completed scan (nothing when no owner is recorded).
    pub fn put_backup_scan(&self, category: &str, scan: &BackupScanRow) -> Result<()> {
        let Some(owner) = self.backup_owner_key()? else {
            return Ok(());
        };
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO backup_scan_stats (account_owner, category, files, bytes, skipped_folders, scanned_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(account_owner, category) DO UPDATE SET files = excluded.files, bytes = excluded.bytes,
                 skipped_folders = excluded.skipped_folders, scanned_at_ms = excluded.scanned_at_ms",
            params![
                owner,
                category,
                i64::try_from(scan.files).unwrap_or(i64::MAX),
                i64::try_from(scan.bytes).unwrap_or(i64::MAX),
                i64::try_from(scan.skipped_folders).unwrap_or(i64::MAX),
                scan.scanned_at_ms
            ],
        )?;
        Ok(())
    }

    /// The current owner's stored scans, by category (empty when no owner is recorded).
    pub fn backup_scans(&self) -> Result<Vec<(String, BackupScanRow)>> {
        let Some(owner) = self.backup_owner_key()? else {
            return Ok(Vec::new());
        };
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT category, files, bytes, skipped_folders, scanned_at_ms FROM backup_scan_stats
             WHERE account_owner = ?1 ORDER BY category",
        )?;
        let rows = stmt.query_map(params![owner], |r| {
            let n = |i| r.get::<_, i64>(i).map(|v| u64::try_from(v).unwrap_or(0));
            Ok((
                r.get::<_, String>(0)?,
                BackupScanRow {
                    files: n(1)?,
                    bytes: n(2)?,
                    skipped_folders: n(3)?,
                    scanned_at_ms: r.get(4)?,
                },
            ))
        })?;
        rows.collect()
    }
}
