//! `suppression` items split out of `watcher.rs`.

use super::*;

// ── Engine-delete suppression set (task 0806) ──────────────────────────────────
//
// The REMOTE→local deletion reconcile (`engine_bridge` → `windows_cf::delete_placeholder`)
// removes an on-disk CF placeholder when a file/folder was trashed/deleted on
// another client. Removing that placeholder fires `NOTIFY_DELETE_COMPLETION`,
// which lands here as `NotifyEvent::Delete` → `handle_delete` → a redundant server
// `TrashFile` op. That would be wrong (the server ALREADY trashed it) and is a
// feedback loop.
//
// The PRIMARY guard is ordering: the engine removes the DB ROW *before* the
// placeholder, so `handle_delete`'s `get_file_by_path` returns `Ok(None)` and
// queues nothing. This set is the DETERMINISTIC second guard for the window where
// the row may not be observable yet (and to drop the event before `handle_delete`
// runs at all): the engine registers each path it is about to delete via
// [`suppress_engine_delete`], and the debounce loop consults [`take_engine_delete_suppressed`]
// on every `Delete` event — a hit means "engine-originated, do not propagate".
//
// Mirrors the `windows_cf::NOTIFY_TX` static: an `extern "system"` callback / a deep engine
// call site can't thread a handle, so a process-global is the simplest hop. The
// set is small (only paths mid-delete) and self-draining (entries are consumed on
// the matching Delete event, or swept by [`prune_stale_engine_suppressions`]).
pub(super) static ENGINE_DELETE_SUPPRESS: OnceLock<Mutex<HashMap<PathBuf, Instant>>> = OnceLock::new();

pub(super) fn engine_delete_suppress() -> &'static Mutex<HashMap<PathBuf, Instant>> {
    ENGINE_DELETE_SUPPRESS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// How the set compares paths. On a volume that compares names without case (Windows, macOS) the engine removes
/// the entry by the pruned row's spelling (`report.pdf`) while the delete notice names the entry as spelled on disk
/// (`Report.pdf`, the other case twin's row). The two are one entry, so they are one key: a miss would reach
/// `handle_delete`, find the OTHER row at the notice's path and queue a server trash of an item nobody deleted.
pub(super) fn key(path: &Path) -> PathBuf {
    use crate::drive_v2::case_place::CaseRule;
    match CaseRule::host() {
        CaseRule::Insensitive => PathBuf::from(path.to_string_lossy().to_lowercase()),
        CaseRule::Sensitive => path.to_path_buf(),
    }
}

/// Register `path` as an ENGINE-ORIGINATED delete so the watcher drops the
/// `NOTIFY_DELETE_COMPLETION` it will fire instead of queuing a redundant server
/// trash. Call this IMMEDIATELY BEFORE `windows_cf::delete_placeholder` on the
/// remote-deletion reconcile path (task 0806). Idempotent; refreshes the timer.
pub fn suppress_engine_delete(path: &Path) {
    if let Ok(mut set) = engine_delete_suppress().lock() {
        set.insert(key(path), Instant::now());
    }
    note_delete_told(path);
}

/// If `path` was registered by [`suppress_engine_delete`], CONSUME the entry and
/// return `true` (the delete is engine-originated → the watcher must NOT queue a
/// server trash). Returns `false` for a genuine user delete. Consuming on read
/// keeps the set self-draining so a later user delete of the same path is honoured.
pub(super) fn take_engine_delete_suppressed(path: &Path) -> bool {
    match engine_delete_suppress().lock() {
        Ok(mut set) => set.remove(&key(path)).is_some(),
        Err(_) => false,
    }
}

/// Task 1640 (review-151d P3-1): the engine's own remove registered for `path` did not happen (it
/// failed): drop its registration, so a later delete by the person is honoured. It stays told ([`note_delete_told`]):
/// only the event of a delete there counts for a while, not the journal's word alone.
pub fn cancel_engine_delete_suppression(path: &Path) {
    let _ = take_engine_delete_suppressed(path);
}

/// Drop suppression entries older than this. A registered engine delete whose
/// NOTIFY never arrives (revert/remove failed, or the OS coalesced the event)
/// must not linger and swallow a genuine LATER user delete of the same path.
pub(super) const ENGINE_SUPPRESS_TTL: Duration = Duration::from_secs(30);

/// Evict suppression entries older than [`ENGINE_SUPPRESS_TTL`]. Called from the
/// debounce loop's periodic tick so the set can never grow unbounded or shadow a
/// real user delete indefinitely.
pub(super) fn prune_stale_engine_suppressions() {
    if let Ok(mut set) = engine_delete_suppress().lock() {
        let now = Instant::now();
        set.retain(|_, registered| now.duration_since(*registered) < ENGINE_SUPPRESS_TTL);
    }
    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(told) = told.as_mut().filter(|told| told.swept.elapsed() >= Duration::from_secs(60)) {
        told.at.retain(|_, at| at.elapsed() < TOLD_FOR);
        told.swept = Instant::now();
    }
}

// ── 0.9.5: the deletes that were told already ──────────────────────────────────
//
// The change journal names every delete, and the scan handles the ones whose event never came (`scan::handle_deleted`).
// So each event that takes an entry away from a path is noted here, also one that is dropped as the engine's own, and so
// is each remove by the engine: its event can still be on its way. Nothing uses a note up; it ends by its time.

/// How long a delete stays told. Longer than one the journal named may wait for the scan (`change_feed::TOO_LATE`).
pub(super) const TOLD_FOR: Duration = Duration::from_secs(10 * 60);
/// Above this many, every delete counts as told for [`TOLD_FOR`]: then the scan sends none.
const MAX_TOLD: usize = 100_000;

struct Told {
    at: HashMap<PathBuf, Instant>,
    /// When there were too many to keep.
    all: Option<Instant>,
    swept: Instant,
}

impl Told {
    fn knows(&self, key: &Path) -> bool {
        [self.all.as_ref(), self.at.get(key)].into_iter().flatten().any(|at| at.elapsed() < TOLD_FOR)
    }

    fn note(&mut self, key: PathBuf) {
        if self.at.len() >= MAX_TOLD {
            self.at.clear();
            self.all = Some(Instant::now());
        }
        self.at.insert(key, Instant::now());
    }
}

static TOLD: Mutex<Option<Told>> = Mutex::new(None);

fn with_told<T>(ask: impl FnOnce(&mut Told) -> T) -> T {
    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    ask(told.get_or_insert_with(|| Told {
        at: HashMap::new(),
        all: None,
        swept: Instant::now(),
    }))
}

/// An event says that the entry at `path` went, or the engine is about to remove it.
pub(super) fn note_delete_told(path: &Path) {
    let key = key(path);
    with_told(|told| told.note(key));
}

/// Whether a delete at `path` was told a moment ago ([`note_delete_told`]).
pub(super) fn delete_was_told(path: &Path) -> bool {
    let key = key(path);
    with_told(|told| told.knows(&key))
}

/// `true` when no delete at `path` was told a moment ago: it is now, and the caller handles it.
pub(super) fn claim_delete(path: &Path) -> bool {
    let key = key(path);
    with_told(|told| {
        let first = !told.knows(&key);
        if first {
            told.note(key);
        }
        first
    })
}

/// Held while a delete is handled: its event can come while the scan handles it. The second one then finds the item in
/// the Trash, and queues nothing.
pub(super) fn one_delete_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static HANDLED: Mutex<()> = Mutex::new(());
    HANDLED.lock().unwrap_or_else(|e| e.into_inner())
}
