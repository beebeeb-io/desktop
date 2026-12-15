//! LD-130: what the last completed scan of each backup folder found, for the Backups card: files, bytes and the
//! folders skipped by rule ("12,400 files · 3.1 GB · skips 41 build folders"). Per category key, in memory and
//! (LD-133) in the state db: set when a pass's pre-scan completes, loaded from the db when the overview is read, so a
//! restart shows the last numbers before the first pass.

use std::collections::BTreeMap;
use std::sync::Mutex;

use super::skips::SourceScan;
use crate::state_db::{BackupScanRow, StateDb};

/// A folder's counts from its last completed scan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderScan {
    pub files: u64,
    pub bytes: u64,
    /// Folders left out by 127's rules (build output, caches, VCS internals).
    pub skipped_folders: u64,
    /// When the scan finished (this device's clock, Unix milliseconds); 0 when not known.
    pub scanned_at_ms: i64,
}

impl From<&SourceScan> for FolderScan {
    fn from(scan: &SourceScan) -> Self {
        Self {
            files: scan.files,
            bytes: scan.bytes,
            skipped_folders: scan.skips.len() as u64,
            scanned_at_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0)),
        }
    }
}

static SCANS: Mutex<BTreeMap<String, FolderScan>> = Mutex::new(BTreeMap::new());

static SKIPPED: Mutex<BTreeMap<String, Vec<super::skips::SkippedFolder>>> = Mutex::new(BTreeMap::new());

/// The folders the last scan of `key` skipped, with their rules (Settings > Backups lists them). Held for this run.
pub fn record_skipped(key: &str, skipped: Vec<super::skips::SkippedFolder>) {
    if let Ok(mut all) = SKIPPED.lock() {
        all.insert(key.to_string(), skipped);
    }
}

pub fn skipped_list(key: &str) -> Vec<super::skips::SkippedFolder> {
    SKIPPED.lock().ok().and_then(|a| a.get(key).cloned()).unwrap_or_default()
}

/// Keep `scan` as the last completed scan of the category `key`.
pub fn record(key: &str, scan: FolderScan) {
    if let Ok(mut all) = SCANS.lock() {
        all.insert(key.to_string(), scan);
    }
}

/// [`record`], and keep it in `db` for the next start.
pub fn record_and_persist(db: &StateDb, key: &str, scan: FolderScan) {
    record(key, scan);
    let row = BackupScanRow {
        files: scan.files,
        bytes: scan.bytes,
        skipped_folders: scan.skipped_folders,
        scanned_at_ms: scan.scanned_at_ms,
    };
    if let Err(error) = db.put_backup_scan(key, &row) {
        tracing::warn!(%key, %error, "backup: scan stats not stored");
    }
}

/// Replace what is held with the current account's stored scans (an unreadable table leaves it as it is).
pub fn load(db: &StateDb) {
    let Ok(rows) = db.backup_scans() else { return };
    if let Ok(mut all) = SCANS.lock() {
        *all = rows
            .into_iter()
            .map(|(key, r)| {
                let scan = FolderScan {
                    files: r.files,
                    bytes: r.bytes,
                    skipped_folders: r.skipped_folders,
                    scanned_at_ms: r.scanned_at_ms,
                };
                (key, scan)
            })
            .collect();
    }
}

/// The last completed scan of the category `key`: one of this run, else the one stored by an earlier run.
pub fn last_scan(key: &str) -> Option<FolderScan> {
    SCANS.lock().ok().and_then(|all| all.get(key).copied())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_scan_replaces_the_one_before() {
        assert_eq!(last_scan("custom:stats-test"), None);
        record(
            "custom:stats-test",
            FolderScan {
                files: 3,
                bytes: 9,
                skipped_folders: 1,
                scanned_at_ms: 5,
            },
        );
        record(
            "custom:stats-test",
            FolderScan {
                files: 4,
                bytes: 10,
                skipped_folders: 2,
                scanned_at_ms: 6,
            },
        );
        assert_eq!(last_scan("custom:stats-test").map(|s| s.files), Some(4));
    }

    #[test]
    fn a_stored_scan_is_served_after_the_engine_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let scan = FolderScan {
            files: 12_400,
            bytes: 3_100_000_000,
            skipped_folders: 41,
            scanned_at_ms: 1_770_000_000_000,
        };
        {
            let db = StateDb::open(&path).unwrap();
            db.set_owner(&crate::account_binding::Identity::new(
                Some("u-a"),
                Some("a@beebeeb.io"),
            ))
            .unwrap();
            record_and_persist(&db, "custom:persist-test", scan);
        }
        // A new run: nothing in memory, a re-opened database.
        SCANS.lock().unwrap().clear();
        assert_eq!(last_scan("custom:persist-test"), None);
        let db = StateDb::open(&path).unwrap();
        load(&db);
        assert_eq!(last_scan("custom:persist-test"), Some(scan));
    }
}
