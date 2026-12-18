//! win-34: a test run's sync-root registrations end with the test.
//!
//! In a test build (the engine's own tests, or a crate that depends on it with `test-support`, such as the
//! drive-rune tests) every registration this process makes is written down here: the Win32 one by path, the
//! Explorer one by its Id. A temp folder that is gone means its test is over, so its registrations are removed:
//! when the next registration is made, and by a once-a-second sweep. Never from a thread's end: on Windows a
//! thread-local destructor runs under the loader lock, where the sweep's COM calls or a helper thread deadlock.
//! Without this the SyncRootManager key of every test root stays behind (263 on the build VM, 2026-12-18).
//!
//! Each process also writes its entries to `beebeeb-sync-root-ledger-<pid>.tsv` next to the test binary, so a
//! process that ends before its next sweep (a panic, the last test) leaves a record: the next test process
//! removes the entries of every such file whose folder is gone, by the recorded Id and path only.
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

fn lock() -> std::sync::MutexGuard<'static, Vec<Entry>> {
    LEDGER.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

const FILE_PREFIX: &str = "beebeeb-sync-root-ledger-";

fn ledger_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

fn own_file() -> Option<PathBuf> {
    Some(ledger_dir()?.join(format!("{FILE_PREFIX}{}.tsv", std::process::id())))
}

/// `win32 \t shell id \t path`, one line per entry.
fn render(entries: &[Entry]) -> String {
    entries
        .iter()
        .map(|e| {
            format!(
                "{}\t{}\t{}\n",
                u8::from(e.win32),
                e.shell_id.as_deref().unwrap_or(""),
                e.path.display()
            )
        })
        .collect()
}

fn parse(text: &str) -> Vec<Entry> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let win32 = parts.next()? == "1";
            let shell = parts.next()?;
            let path = parts.next()?;
            Some(Entry {
                path: PathBuf::from(path),
                win32,
                shell_id: (!shell.is_empty()).then(|| shell.to_owned()),
                identity: None,
            })
        })
        .collect()
}

fn persist(entries: &[Entry]) {
    if let Some(file) = own_file() {
        if entries.is_empty() {
            let _ = std::fs::remove_file(&file);
        } else {
            let _ = std::fs::write(&file, render(entries));
        }
    }
}

/// Once per process: remove what earlier test processes left (their folder is gone), by their record only.
fn recover() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let (Some(dir), Some(own)) = (ledger_dir(), own_file()) else {
            return;
        };
        let Ok(read) = std::fs::read_dir(&dir) else {
            return;
        };
        for file in read.flatten().map(|e| e.path()) {
            let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if file == own || !name.starts_with(FILE_PREFIX) || !name.ends_with(".tsv") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            let (gone, kept): (Vec<Entry>, Vec<Entry>) = parse(&text).into_iter().partition(|e| !e.path.exists());
            for entry in &gone {
                teardown(entry);
            }
            if kept.is_empty() {
                let _ = std::fs::remove_file(&file);
            } else if !gone.is_empty() {
                let _ = std::fs::write(&file, render(&kept));
            }
        }
    });
}

fn arm() {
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
    recover();
    sweep();
    let mut ledger = lock();
    entry_for(&mut ledger, path).win32 = true;
    persist(&ledger);
    drop(ledger);
    arm();
}

/// This process made the Explorer registration `id` of `path`.
pub(super) fn note_shell(path: &Path, id: &str) {
    recover();
    sweep();
    let mut ledger = lock();
    entry_for(&mut ledger, path).shell_id = Some(id.to_owned());
    persist(&ledger);
    drop(ledger);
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

/// Remove every written-down registration whose folder no longer exists. Returns how many entries it removed.
pub(crate) fn sweep() -> usize {
    let gone: Vec<Entry> = {
        let mut ledger = lock();
        let (gone, kept): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut *ledger)
            .into_iter()
            .partition(|entry| !entry.path.exists());
        *ledger = kept;
        if !gone.is_empty() {
            persist(&ledger);
        }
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
