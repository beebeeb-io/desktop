//! The three answers of the OS a sync start needs (contract
//! `docs/superpowers/specs/2026-11-12-native-sync-start-and-sign-out.md`, §4.2): whose sync folder a folder is,
//! "register this folder" (Windows Cloud Files; nothing to do on another OS), and whether another live process
//! holds this app's engine lock.
//!
//! `Engine::start_sync` asks the OS ([`OsSyncRoots`]). A test asks a port of its own through
//! `Engine::start_sync_with` (test builds only), so each answer can be made on any OS.
//!
//! Must not: read a registration from anywhere but `sync_root_owner` (the one reader), or register a folder another
//! way than `windows_cf::register_sync_root` (which asks `sync_root_owner` first).

use std::path::Path;

use crate::identity::EngineIdentity;
use crate::state_db::StateDb;
use crate::sync_root_owner::Registration;

pub trait SyncRootPort: Send + Sync {
    /// What the OS says about `folder`'s sync-root registration now.
    fn registration(&self, folder: &Path) -> Registration;
    /// Register `folder` as this app's sync root. `Err`: refused, with the OS's code when it gave one.
    fn register(&self, folder: &Path) -> Result<(), Option<i32>>;
    /// Whether the engine lock in `state_dir` is held by a live process (the read half of `LockFile::acquire`).
    fn engine_lock_held(&self, state_dir: &Path) -> bool;
    /// Remove the previous account's synced items from `folder`, the items `db` lists, for an account switch.
    /// Only an item known to be synced and unchanged goes, checked per item at the moment it is deleted. `unasked` are
    /// the paths the engine asked [`may_hold_bytes`](Self::may_hold_bytes) about and was told nothing is there: an
    /// item of any kind found at one of them was made since, is no one's to delete, and refuses the whole removal
    /// before anything is deleted (so does any other item the database has no row for).
    /// `Err`: nothing may be assumed removed beyond what the OS did; the switch then goes no further. An OS with no
    /// way to do it safely refuses.
    fn remove_synced_items(&self, _db: &StateDb, _folder: &Path, _unasked: &[String]) -> Result<(), String> {
        Err("this OS cannot remove another account's synced items".to_string())
    }
    /// Whether the synced items are in storage of the system's own, not in `folder` (macOS: a File Provider domain).
    /// Then nothing of a person's is in `folder`, and [`remove_synced_items`](Self::remove_synced_items) takes the whole
    /// place out of the system, which itself keeps every file in it that was never handed over.
    fn items_are_in_system_storage(&self) -> bool {
        false
    }
    /// Whether the item at `path` (as the database writes it, under `folder`) may hold bytes on this PC. Asked for a
    /// file of unknown content before an account switch: one that may is never deleted unasked (sign-out's D11 rule).
    /// `false` only when the OS proves there are none: no item is there. An OS that cannot tell says `true`.
    fn may_hold_bytes(&self, _folder: &Path, _path: &str) -> bool {
        true
    }
    /// dc-RC-b: whether the file at `path` (under `folder`, `/` between names) is one a person left that
    /// [`remove_synced_items`](Self::remove_synced_items) never deletes: an ordinary file, or a synced file whose
    /// bytes changed since. Asked only after the removal refused, so the person can be offered to keep such files
    /// aside. An OS that cannot tell says `false`: nothing is offered and nothing is moved.
    fn left_by_a_person(&self, _folder: &Path, _path: &str) -> bool {
        false
    }
    /// S14: whether the item at `path` is an ordinary file or folder, no placeholder and no link: one the scan would
    /// send to the account as new. An OS whose sync folder is not scanned says `false`: nothing is asked.
    fn made_here(&self, _path: &Path) -> bool {
        false
    }
}

/// The OS's answers, for the identity the handle was opened with.
pub struct OsSyncRoots {
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    identity: &'static EngineIdentity,
}

impl OsSyncRoots {
    pub fn new(identity: &'static EngineIdentity) -> Self {
        OsSyncRoots { identity }
    }
}

impl SyncRootPort for OsSyncRoots {
    fn registration(&self, folder: &Path) -> Registration {
        crate::sync_root_owner::registered(folder)
    }

    #[cfg(target_os = "windows")]
    fn register(&self, folder: &Path) -> Result<(), Option<i32>> {
        crate::windows_cf::register_sync_root(self.identity, folder).map_err(|error| hresult_of(&error))
    }

    /// No other OS has a sync-root registration to make.
    #[cfg(not(target_os = "windows"))]
    fn register(&self, _folder: &Path) -> Result<(), Option<i32>> {
        Ok(())
    }

    fn engine_lock_held(&self, state_dir: &Path) -> bool {
        crate::lockfile::held_by_a_live_process(state_dir)
    }

    /// Windows' purge in its `UnknownFiles::Refuse` mode: it deletes only items proven clean while it holds each one
    /// (an exclusive handle binds the identity and in-sync check to the deletion), and refuses, deleting nothing, at
    /// any other item: an ordinary file, a placeholder with changes, a file at a path of `unasked` or of a file of
    /// unknown content (made after the engine's check), or one in a folder no row names. The engine asks for the
    /// removal only when the database holds no unsent work (`work_waiting_for_a_person`) and every file of unknown
    /// content was answered `false` by `may_hold_bytes`.
    #[cfg(target_os = "windows")]
    fn remove_synced_items(&self, db: &StateDb, folder: &Path, unasked: &[String]) -> Result<(), String> {
        crate::windows_cf::signout::purge(
            self.identity,
            db,
            Some(folder),
            &crate::windows_cf::signout::UnknownFiles::refuse_at(unasked.iter().map(String::as_str)),
        )
        .map(|_| ())
        .map_err(|_| "the purge refused".to_string())
    }
    #[cfg(target_os = "macos")]
    fn items_are_in_system_storage(&self) -> bool {
        true
    }
    /// The Finder location of the previous account goes, whole; macOS keeps what was never handed over in a folder of
    /// its own. `Ok` also when there was none.
    #[cfg(target_os = "macos")]
    fn remove_synced_items(&self, _db: &StateDb, _folder: &Path, _unasked: &[String]) -> Result<(), String> {
        crate::file_provider_port::remove_location().map_err(|_| "the Finder location stays".to_string())
    }
    /// No item at the path: no bytes. A placeholder with no byte on disk (never fetched into) holds none either (w29:
    /// proven through a handle that fetches nothing). Any other item (an ordinary file, a placeholder with anything
    /// on disk, a folder, something that cannot be read) may hold some.
    #[cfg(target_os = "windows")]
    fn may_hold_bytes(&self, folder: &Path, path: &str) -> bool {
        let at = folder.join(path.trim_start_matches('/').replace('/', "\\"));
        match std::fs::symlink_metadata(&at) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            _ => !crate::windows_cf::signout::placeholder_holds_nothing(&at),
        }
    }
    /// A file that is no cloud placeholder, or a placeholder Windows no longer has in sync that holds bytes here.
    /// Read with attribute access only (nothing is fetched). A placeholder in sync, or one holding nothing, is the
    /// purge's to judge; a folder, a link or nothing there is no file.
    #[cfg(target_os = "windows")]
    fn left_by_a_person(&self, folder: &Path, path: &str) -> bool {
        let at = folder.join(path.trim_start_matches('/').replace('/', "\\"));
        match std::fs::symlink_metadata(&at) {
            Ok(item) if item.is_file() => {
                crate::windows_cf::placeholders::placeholder_in_sync(&at) != Some(true)
                    && !crate::windows_cf::signout::placeholder_holds_nothing(&at)
            }
            _ => false,
        }
    }
    /// Read with attribute access only (nothing is fetched). An item that cannot be read counts as made here.
    #[cfg(target_os = "windows")]
    fn made_here(&self, path: &Path) -> bool {
        match std::fs::symlink_metadata(path) {
            Ok(item) if item.is_file() || item.is_dir() => {
                !crate::windows_cf::placeholders::is_cloud_placeholder(path)
                    && crate::windows_cf::placeholders::placeholder_in_sync(path).is_none()
            }
            _ => false,
        }
    }
}

/// The Windows code (`HRESULT`) behind `error`, when Windows gave one.
#[cfg(target_os = "windows")]
pub(crate) fn hresult_of(error: &anyhow::Error) -> Option<i32> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<windows::core::Error>())
        .map(|windows| windows.code().0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The read half answers as `LockFile::acquire` would decide: no lock, a lock naming this process (acquire
    /// reclaims it) or a dead process is free; another live process's lock, JSON that does not parse (not on Windows), or a
    /// lock that cannot be read, is held.
    #[test]
    fn the_lock_is_held_exactly_when_acquire_would_refuse() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join(crate::state_paths::LOCK_FILENAME);
        let os = OsSyncRoots::new(&crate::identity::TEST);
        assert!(!os.engine_lock_held(dir.path()), "no lock");
        let held_by = |pid: u32| {
            let now = chrono::Utc::now().to_rfc3339();
            format!(r#"{{"pid":{pid},"agent":"desktop","hostname":"pc","started_at":"{now}"}}"#)
        };
        std::fs::write(&lock, held_by(std::process::id())).unwrap();
        assert!(
            !os.engine_lock_held(dir.path()),
            "this process's own lock is reclaimed by acquire"
        );
        #[cfg(unix)]
        {
            // Another live process: this test's parent.
            std::fs::write(&lock, held_by(std::os::unix::process::parent_id())).unwrap();
            assert!(os.engine_lock_held(dir.path()), "another live process holds it");
        }
        // A dead process's lock is free (acquire would overwrite it). PID 4_000_000_000 is above Linux's
        // default `pid_max` (4_194_304) and Windows' ceiling, so it is not alive on any test machine.
        std::fs::write(&lock, held_by(4_000_000_000)).unwrap();
        assert!(
            !os.engine_lock_held(dir.path()),
            "a dead process's lock is free (acquire would overwrite it)"
        );
        std::fs::write(&lock, "not json").unwrap();
        // Windows asks which programs run instead (`lockfile::damaged_lock_is_held`).
        #[cfg(not(windows))]
        assert!(
            os.engine_lock_held(dir.path()),
            "a corrupt lock is refused by acquire (it cannot tell who holds it)"
        );
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
        assert!(
            os.engine_lock_held(dir.path()),
            "a lock that cannot be read refuses, as acquire does"
        );
    }

    /// A port that was not taught the question never lets a file of unknown content go: it says "may hold bytes".
    #[test]
    fn a_port_that_cannot_tell_says_the_item_may_hold_bytes() {
        struct Untaught;
        impl SyncRootPort for Untaught {
            fn registration(&self, _folder: &Path) -> Registration {
                Registration::Nobody
            }
            fn register(&self, _folder: &Path) -> Result<(), Option<i32>> {
                Ok(())
            }
            fn engine_lock_held(&self, _state_dir: &Path) -> bool {
                false
            }
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(Untaught.may_hold_bytes(dir.path(), "nothing here.docx"));
    }

    /// Windows: no item at the path holds no bytes (also under a folder that is not there: the VM proof's case, a
    /// document made in the app); an ordinary file, even an empty one, and a folder may.
    #[cfg(target_os = "windows")]
    #[test]
    fn windows_says_no_bytes_only_where_no_item_is() {
        let dir = tempfile::tempdir().unwrap();
        let os = OsSyncRoots::new(&crate::identity::TEST);
        assert!(!os.may_hold_bytes(dir.path(), "Budget.docx"), "no item");
        assert!(
            !os.may_hold_bytes(dir.path(), "/Plans/Budget.docx"),
            "no folder, no item"
        );
        std::fs::write(dir.path().join("Budget.docx"), b"typed, not sent").unwrap();
        assert!(os.may_hold_bytes(dir.path(), "Budget.docx"), "an ordinary file");
        assert!(
            os.may_hold_bytes(dir.path(), "/Budget.docx"),
            "the same, as the database writes it"
        );
        std::fs::write(dir.path().join("Empty.docx"), b"").unwrap();
        assert!(
            os.may_hold_bytes(dir.path(), "Empty.docx"),
            "an ordinary file is never proven empty of work"
        );
        std::fs::create_dir(dir.path().join("Plans")).unwrap();
        assert!(
            os.may_hold_bytes(dir.path(), "Plans"),
            "a folder where the file should be"
        );
    }
}
