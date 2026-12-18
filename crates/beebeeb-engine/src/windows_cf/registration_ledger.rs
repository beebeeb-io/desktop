//! win-34: a test run's sync-root registrations end with the test.
//!
//! In a test build (the engine's own tests, or a crate that depends on it with `test-support`, such as the
//! drive-rune tests) every registration this process makes is written down here: the Win32 one by path, the
//! Explorer one by its Id. A temp folder that is gone means its test is over, so its registrations are removed:
//! when the next registration is made, when a thread that registered ends, and by a once-a-second sweep. Without
//! this the SyncRootManager key of every test root stays behind (263 of them on the build VM, 2026-12-18).
//!
//! Only what THIS process registered is ever removed, by its own Id and path: a registration that was already
//! there (the lane app's, a real install's) is never written down, so it is never touched.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use crate::identity::EngineIdentity;

struct Entry {
    path: PathBuf,
    /// The Win32 registration was made by this process.
    win32: bool,
    /// The Explorer registration's Id, when this process made it.
    shell_id: Option<String>,
    /// The identity that registered the Explorer root, when it was the app's (its status and thumbnail
    /// handlers are removed with it).
    identity: Option<&'static EngineIdentity>,
}

static LEDGER: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static WATCHER: std::sync::Once = std::sync::Once::new();

thread_local! {
    static THREAD_END: ThreadEnd = const { ThreadEnd };
}

/// Dropped when a thread that registered ends (a test's thread: its temp folder is already gone by then).
struct ThreadEnd;
impl Drop for ThreadEnd {
    fn drop(&mut self) {
        sweep_on_helper_thread();
    }
}

fn lock() -> std::sync::MutexGuard<'static, Vec<Entry>> {
    LEDGER.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn arm() {
    THREAD_END.with(|_| {});
    WATCHER.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("sync-root-ledger".into())
            .spawn(|| loop {
                std::thread::sleep(Duration::from_secs(1));
                sweep();
            });
    });
}

fn entry_for<'a>(ledger: &'a mut Vec<Entry>, path: &Path) -> &'a mut Entry {
    if let Some(index) = ledger.iter().position(|entry| entry.path == path) {
        return &mut ledger[index];
    }
    ledger.push(Entry {
        path: path.to_path_buf(),
        win32: false,
        shell_id: None,
        identity: None,
    });
    ledger.last_mut().unwrap()
}

/// This process made the Win32 registration of `path`.
pub(super) fn note_win32(path: &Path) {
    sweep();
    entry_for(&mut lock(), path).win32 = true;
    arm();
}

/// This process made the Explorer registration `id` of `path`.
pub(super) fn note_shell(path: &Path, id: &str) {
    sweep();
    entry_for(&mut lock(), path).shell_id = Some(id.to_owned());
    arm();
}

/// The app's identity made the Explorer registration of `path` (after [`note_shell`]).
pub(super) fn note_identity(path: &Path, identity: &'static EngineIdentity) {
    if let Some(entry) = lock()
        .iter_mut()
        .find(|entry| entry.path == path && entry.shell_id.is_some())
    {
        entry.identity = Some(identity);
    }
}

/// Was `path` registered with Cloud Files before this process touched it? Then it is not ours to remove.
pub(super) fn already_registered(path: &Path) -> bool {
    super::registered_provider_name(path).is_ok()
}

fn sweep_on_helper_thread() {
    // COM and WinRT are not safe to enter from a thread-local destructor: do it on a fresh thread.
    if let Ok(handle) = std::thread::Builder::new()
        .name("sync-root-ledger-sweep".into())
        .spawn(sweep)
    {
        let _ = handle.join();
    }
}

/// Remove every written-down registration whose folder no longer exists. Returns how many entries it removed.
pub(crate) fn sweep() -> usize {
    let gone: Vec<Entry> = {
        let mut ledger = lock();
        let (gone, kept): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut *ledger)
            .into_iter()
            .partition(|entry| !entry.path.exists());
        *ledger = kept;
        gone
    };
    let count = gone.len();
    for entry in gone {
        teardown(&entry);
    }
    count
}

fn teardown(entry: &Entry) {
    if entry.win32 {
        // The folder is gone, so this usually has nothing to do; it is the same call a sign-out makes.
        let _ = super::unregister_any_sync_root(&entry.path);
    }
    if let Some(id) = &entry.shell_id {
        if let Some(identity) = entry.identity {
            super::status_ui::unregister_status_ui_source(identity, id);
            super::thumbnail_provider::unregister_thumbnail_provider(identity, id);
        }
        let _ = windows::Storage::Provider::StorageProviderSyncRootManager::Unregister(&windows::core::HSTRING::from(
            id.as_str(),
        ));
        let _ = super::remove_owned_shell_key(id);
    }
}
