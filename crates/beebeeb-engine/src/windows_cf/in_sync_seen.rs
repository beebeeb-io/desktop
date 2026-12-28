//! What the stamp pass (`super::stamp_local_files_in_sync`) knows of the files it found or marked in sync: how each one
//! looked then ([`FileLook`]), by file id. A file that still looks the same is skipped; one that left the candidates, or
//! left its place and came back, is looked at again. Nothing is written down: a restart looks at every file once.

#![cfg(target_os = "windows")]

use super::placeholders;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::SystemTime;

/// A file as the pass saw it. Windows clears the in-sync state of a file that is renamed or moved and leaves its size and
/// modification time as they were: its place, its change time and its file index tell that one apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FileLook {
    place: PathBuf,
    len: u64,
    modified: SystemTime,
    changed: SystemTime,
    index: u64,
}

impl FileLook {
    /// The file at `place` now, through one open for its attributes only: this runs for each downloaded file on each tick,
    /// and fetches nothing. `None`: it is not there, or cannot be read.
    pub(super) fn of(place: &Path) -> Option<Self> {
        let file = placeholders::open_for_state(place).ok()?;
        let meta = file.metadata().ok()?;
        let stamp = placeholders::change_stamp_of(&file).ok()?;
        Some(Self {
            place: place.to_path_buf(),
            len: meta.len(),
            modified: meta.modified().ok()?,
            changed: stamp.change_time,
            index: stamp.file_index,
        })
    }
}

/// The files found or marked in sync, by file id, as they looked then.
#[derive(Default)]
pub(super) struct InSyncSeen(HashMap<String, FileLook>);

impl InSyncSeen {
    /// Whether the file was found in sync and looked like this.
    pub(super) fn has(&self, file_id: &str, look: &FileLook) -> bool {
        self.0.get(file_id) == Some(look)
    }

    pub(super) fn note(&mut self, file_id: &str, look: FileLook) {
        self.0.insert(file_id.to_string(), look);
    }

    /// Forget every file that is no candidate now. `candidates` come sorted by file id (`list_stamp_candidates`); would they
    /// not be, a file is only looked at once more.
    pub(super) fn keep_only(&mut self, candidates: &[(String, String)]) {
        self.0
            .retain(|file_id, _| candidates.binary_search_by(|(id, _)| id.as_str().cmp(file_id.as_str())).is_ok());
    }
}

/// The one memo of this run. Never held while a file is opened or hashed.
pub(super) fn seen() -> MutexGuard<'static, InSyncSeen> {
    static SEEN: OnceLock<Mutex<InSyncSeen>> = OnceLock::new();
    SEEN.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a_file(dir: &Path, name: &str) -> PathBuf {
        let place = dir.join(name);
        std::fs::write(&place, b"the same bytes").unwrap();
        place
    }

    #[test]
    fn a_file_that_is_no_candidate_is_forgotten() {
        let temp = tempfile::tempdir().unwrap();
        let look = FileLook::of(&a_file(temp.path(), "a.txt")).unwrap();
        let mut seen = InSyncSeen::default();
        for id in ["a", "b", "c"] {
            seen.note(id, look.clone());
        }
        let candidates = ["a", "c", "d"].map(|id| (id.to_string(), "a.txt".to_string()));
        seen.keep_only(&candidates);
        assert!(seen.has("a", &look) && seen.has("c", &look), "a candidate is kept");
        assert!(!seen.has("b", &look), "no candidate any more: forgotten");
        assert!(!seen.has("d", &look), "a new candidate was not seen yet");
    }

    #[test]
    fn a_file_that_left_and_came_back_looks_different() {
        let temp = tempfile::tempdir().unwrap();
        let away = temp.path().join("away.txt");
        let place = a_file(temp.path(), "a.txt");
        let before = FileLook::of(&place).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::rename(&place, &away).unwrap();
        assert_eq!(FileLook::of(&place), None, "nothing is there");
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::rename(&away, &place).unwrap();
        let after = FileLook::of(&place).unwrap();
        assert_eq!(
            (&after.place, after.len, after.modified),
            (&before.place, before.len, before.modified)
        );
        assert_ne!(after, before, "its change time says that it was away");
    }

    #[test]
    fn an_untouched_file_looks_the_same() {
        let temp = tempfile::tempdir().unwrap();
        let place = a_file(temp.path(), "a.txt");
        let before = FileLook::of(&place).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(FileLook::of(&place), Some(before));
    }
}
