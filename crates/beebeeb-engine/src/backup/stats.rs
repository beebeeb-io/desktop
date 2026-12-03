//! LD-130: what the last completed scan of each backup folder found, for the Backups card: files, bytes and the
//! folders skipped by rule ("12,400 files · 3.1 GB · skips 41 build folders"). In memory, per category key: set
//! when a pass's pre-scan completes, read by the Backups overview; before the first pass after a start there is none.

use std::collections::BTreeMap;
use std::sync::Mutex;

use super::skips::SourceScan;

/// A folder's counts from its last completed scan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderScan {
    pub files: u64,
    pub bytes: u64,
    /// Folders left out by 127's rules (build output, caches, VCS internals).
    pub skipped_folders: u64,
}

impl From<&SourceScan> for FolderScan {
    fn from(scan: &SourceScan) -> Self {
        Self {
            files: scan.files,
            bytes: scan.bytes,
            skipped_folders: scan.skips.len() as u64,
        }
    }
}

static SCANS: Mutex<BTreeMap<String, FolderScan>> = Mutex::new(BTreeMap::new());

/// Keep `scan` as the last completed scan of the category `key`.
pub fn record(key: &str, scan: FolderScan) {
    if let Ok(mut all) = SCANS.lock() {
        all.insert(key.to_string(), scan);
    }
}

/// The last completed scan of the category `key`, if one finished since the app started.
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
            },
        );
        record(
            "custom:stats-test",
            FolderScan {
                files: 4,
                bytes: 10,
                skipped_folders: 2,
            },
        );
        assert_eq!(last_scan("custom:stats-test").map(|s| s.files), Some(4));
    }
}
