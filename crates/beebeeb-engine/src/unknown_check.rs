//! Task 2191 S1: the guard for files of unknown content, synced before task 1640 (spec
//! `docs/superpowers/specs/2026-10-25-2191-windows-unknown-baseline-design.md`, D2, D9, D11,
//! D12). Nothing here makes a network call: the guard's functions take the state database, the
//! sync root and the platform's view of a path, never an API client.
//!
//! - At every engine start, every guarded file whose placeholder holds bytes and reads in sync
//!   is marked NOT in sync, so neither the engine, Explorer's "Free up space" nor Storage Sense
//!   can free it ([`guard_rows`]). Since desktop 0.8.15 this pass runs beside the engine, and the
//!   engine's own freeing work waits for it ([`StartupGuard`]).
//! - Every tick, the marks still to be made are retried: a mark that failed, a row that joined
//!   the guarded set during the session, and placeholders left at another path that may hold
//!   unknown bytes ([`retry_marks`]).
//! - At sign-out, unknown bytes are copied out of the sync folder or deleted, as the person
//!   chose (`windows_cf::signout`), never deleted unasked.
//!
//! The decisions are pure and cross-platform so the macOS suite reaches them; the Windows
//! adapters live in `windows_cf`.

use crate::engine_bridge::{ByPlace, EntryFound, entry_found, item_by_place, item_id_of};
use crate::state_db::{FileStatus, GuardedRow, StateDb};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// At most this many pending marks are retried per tick, oldest first, so a large batch of rows
/// joining the guarded set (a first snapshot) never stalls one tick.
pub const MARK_RETRIES_PER_TICK: usize = 2000;

/// R3: at most this many recorded orphans are verified per tick (about 2.4 ms each on a sync root), so
/// the first tick of a folder with tens of thousands of untracked placeholders is never held for a minute.
pub const ORPHAN_VERIFIES_PER_TICK: usize = 200;

/// Desktop 0.8.15: the start-up guard reports its progress (an info line, counts only) every
/// this many rows, and records the empty placeholders it found in one transaction per this many.
pub const GUARD_PROGRESS_EVERY: usize = 2000;

/// Desktop 0.8.15: the start-up guard's progress, as the UI reads it (`startup_guard` on the
/// `engine-status` event and on `sync_status`). Counts only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct StartupGuardProgress {
    /// A pass is walking the files of unknown content now.
    pub running: bool,
    /// Rows walked so far.
    pub done: u64,
    /// Rows to walk (the guarded set when the pass started).
    pub total: u64,
}

#[derive(Debug, Default)]
struct StartupGuardInner {
    generation: u64,
    /// A pass is owed for the current engine and has not walked every row yet.
    pending: bool,
    progress: StartupGuardProgress,
}

/// Desktop 0.8.15 (the guard no longer blocks the engine): the start-up pass of spec D9 runs
/// beside the engine instead of before it. Uploads, downloads, deletes and renames start at
/// once; the tick's own freeing work (the in-sync stamp pass, the kept-originals retry, cache
/// eviction) waits until this pass has walked every row, as spec U4 orders it.
///
/// One per process ([`STARTUP_GUARD`]). Each engine start [`begin`](Self::begin)s a pass and gets
/// its generation; a pass of an earlier engine that is still stopping can no longer finish or
/// move the current one.
#[derive(Debug, Default)]
pub struct StartupGuard {
    inner: Mutex<StartupGuardInner>,
}

impl StartupGuard {
    pub const fn new() -> Self {
        Self {
            inner: Mutex::new(StartupGuardInner {
                generation: 0,
                pending: false,
                progress: StartupGuardProgress {
                    running: false,
                    done: 0,
                    total: 0,
                },
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StartupGuardInner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// An engine start owes a pass: from now until it [`finish`](Self::finish)es, freeing work
    /// waits. Returns the pass's generation.
    pub fn begin(&self) -> u64 {
        let mut inner = self.lock();
        inner.generation += 1;
        inner.pending = true;
        inner.progress = StartupGuardProgress {
            running: true,
            done: 0,
            total: 0,
        };
        inner.generation
    }

    /// The pass of `generation` has `total` rows to walk.
    pub fn set_total(&self, generation: u64, total: u64) {
        let mut inner = self.lock();
        if inner.generation == generation {
            inner.progress.total = total;
        }
    }

    /// The pass of `generation` has walked `done` rows.
    pub fn advance(&self, generation: u64, done: u64) {
        let mut inner = self.lock();
        if inner.generation == generation {
            inner.progress.done = done;
        }
    }

    /// The pass of `generation` walked every row: freeing work may run.
    pub fn finish(&self, generation: u64) {
        let mut inner = self.lock();
        if inner.generation == generation {
            inner.pending = false;
            inner.progress.running = false;
        }
    }

    /// The pass of `generation` stopped before the end (the engine is stopping, the database
    /// could not be read, a panic): it no longer runs, and freeing work keeps waiting until the
    /// next engine start's pass finishes. The safe direction.
    pub fn abandon(&self, generation: u64) {
        let mut inner = self.lock();
        if inner.generation == generation {
            inner.progress.running = false;
        }
    }

    /// No start-up pass is owed: the tick's freeing work may run.
    pub fn allows_freeing(&self) -> bool {
        !self.lock().pending
    }

    pub fn progress(&self) -> StartupGuardProgress {
        self.lock().progress
    }

    /// A pass is walking the rows now (the tick's retry of pending marks leaves them to it).
    pub fn is_running(&self) -> bool {
        self.lock().progress.running
    }
}

/// Desktop 0.8.15: the file name of a process image path (`CF_PROCESS_INFO.ImagePath`), at most
/// 64 characters: which program asked for a file's bytes, for the log, never where it lives.
pub fn requester_image_name(image_path: &[u16]) -> String {
    let separator = |c: &u16| *c == u16::from(b'\\') || *c == u16::from(b'/');
    let start = image_path.iter().rposition(separator).map_or(0, |at| at + 1);
    String::from_utf16_lossy(&image_path[start..])
        .chars()
        .take(64)
        .collect()
}

/// The process's start-up guard state (Windows begins a pass at every engine start; elsewhere no
/// pass is ever owed, so freeing work is never held).
pub static STARTUP_GUARD: StartupGuard = StartupGuard::new();

/// Whether the guard's progress line is due after `done` of `total` rows.
pub fn guard_progress_due(done: usize, total: usize) -> bool {
    done > 0 && (done.is_multiple_of(GUARD_PROGRESS_EVERY) || done == total)
}

/// How much of a file's bytes are on this PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnDisk {
    Nothing,
    Partly,
    Wholly,
}

/// What the platform says about a path. Read without fetching anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformView {
    /// Nothing at the path.
    Missing,
    /// Something is there, but it could not be read.
    Unreadable,
    /// An ordinary file, not a placeholder.
    PlainFile,
    /// A Cloud Files placeholder: how much is on disk, whether it reads in sync (whatever its
    /// modified size, review-114 F-P1-2), and the file id its identity names.
    Placeholder {
        on_disk: OnDisk,
        in_sync: bool,
        identity: Option<String>,
    },
}

/// Task 2283: what the entry at a path is, by its placeholder's identity (Windows:
/// `windows_cf::placeholders::entry_identity`; elsewhere every entry reads as not a placeholder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryIdentity {
    /// Nothing there, or an ordinary file or folder (not a placeholder).
    NotPlaceholder,
    /// A placeholder whose identity names this file id.
    Names(String),
    /// A placeholder whose identity names no id (minted before identities were set).
    Nameless,
    /// Something is there, but it could not be read.
    Unreadable,
}

/// What the entry at `path` is. Only Windows has placeholders here; elsewhere every entry reads as an ordinary one.
pub fn entry_identity_at(path: &std::path::Path) -> EntryIdentity {
    #[cfg(test)]
    if let Some(identity) = identity_for_tests::of(path) {
        return identity;
    }
    #[cfg(target_os = "windows")]
    {
        crate::windows_cf::placeholders::entry_identity(path)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
        EntryIdentity::NotPlaceholder
    }
}

/// The identities a test gives to entries that are not placeholders. Per thread: a test's own calls read them.
#[cfg(test)]
pub(crate) mod identity_for_tests {
    use super::EntryIdentity;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    thread_local! {
        static GIVEN: RefCell<HashMap<PathBuf, EntryIdentity>> = RefCell::new(HashMap::new());
        static ORDINARY: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    }

    /// What is in `folder` is ordinary files and folders, as elsewhere. Windows does not say so of a folder that is no sync
    /// folder: there the identity of an entry reads as unreadable, and the app leaves the entry alone.
    pub(crate) fn ordinary_in(folder: &Path) {
        ORDINARY.with(|folders| folders.borrow_mut().push(folder.to_path_buf()));
    }

    pub(crate) fn names(path: &Path, file_id: &str) {
        GIVEN.with(|g| g.borrow_mut().insert(path.to_path_buf(), EntryIdentity::Names(file_id.into())));
    }

    /// What is at `path` is an ordinary entry from now on.
    pub(crate) fn ordinary(path: &Path) -> PathBuf {
        GIVEN.with(|g| g.borrow_mut().insert(path.to_path_buf(), EntryIdentity::NotPlaceholder));
        path.to_path_buf()
    }

    pub(crate) fn unreadable(path: &Path) {
        GIVEN.with(|g| g.borrow_mut().insert(path.to_path_buf(), EntryIdentity::Unreadable));
    }

    /// Only while something is there: a removed entry has no identity.
    pub(super) fn of(path: &Path) -> Option<EntryIdentity> {
        let ordinary = || ORDINARY.with(|folders| folders.borrow().iter().any(|folder| path.starts_with(folder)));
        let given = GIVEN
            .with(|g| g.borrow().get(path).cloned())
            .or_else(|| ordinary().then_some(EntryIdentity::NotPlaceholder))?;
        std::fs::symlink_metadata(path).is_ok().then_some(given)
    }
}

/// Task 2283: whether an entry is a row's own, by its placeholder's identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ownership {
    /// The row's own entry (or an entry that carries no identity to say otherwise).
    Own,
    /// Another file's entry: never removed, copied or marked on this row's behalf.
    Other,
    /// It could not be read: nothing is done now, the caller may retry.
    Unknown,
}

/// Task 2283: whether `identity` names `file_id`: its own id, or a provisional id this file's server id replaced
/// (`id_aliases`, or an upload that landed and is not on the entry yet). `rel_path` is the entry's place on disk. A
/// placeholder that names no id is the row's only while no other live row has `rel_path`: two
/// server items at one path are one entry, and nothing on it says whose it is. An ordinary file carries no identity;
/// the row's content rules decide for it.
pub fn ownership(db: &StateDb, identity: &EntryIdentity, file_id: &str, rel_path: &str) -> Ownership {
    match identity {
        EntryIdentity::NotPlaceholder => Ownership::Own,
        EntryIdentity::Unreadable => Ownership::Unknown,
        EntryIdentity::Names(id) if id == file_id => Ownership::Own,
        EntryIdentity::Names(id) => match item_id_of(db, id) {
            Ok(named) if named == file_id => Ownership::Own,
            Ok(_) => Ownership::Other,
            Err(_) => Ownership::Unknown,
        },
        EntryIdentity::Nameless => match db.file_rows_at_disk(rel_path) {
            Ok(rows) => {
                if rows
                    .iter()
                    .any(|row| row.file_id != file_id && row.status != FileStatus::Trashing)
                {
                    Ownership::Other
                } else {
                    Ownership::Own
                }
            }
            Err(_) => Ownership::Unknown,
        },
    }
}

/// Task 2284 A1.1: a metadata error means "missing" only when the path is not there; any other
/// error (a denied folder, a held handle) is something that is there but could not be read.
pub fn view_of_metadata_error(error: &std::io::Error) -> PlatformView {
    if error.kind() == std::io::ErrorKind::NotFound {
        PlatformView::Missing
    } else {
        PlatformView::Unreadable
    }
}

/// What the guard does for one guarded row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuardDecision {
    /// Mark the placeholder NOT in sync: it holds bytes and reads in sync (spec D2, rows 3 and 5).
    pub mark_not_in_sync: bool,
    /// Record that it holds nothing (`fetched_min_version` 0), conditional on still `-1`: an
    /// empty placeholder of a `local` or `cloud_only` row (spec row 1).
    pub mark_empty: bool,
}

/// Spec section 5, rows 1-5, 19, 22 and 23. The guard never frees anything (D5 withdrawn).
pub fn decide_guard(view: &PlatformView, fetched_min_version: i64, in_population: bool) -> GuardDecision {
    match view {
        PlatformView::Placeholder { on_disk, in_sync, .. } => GuardDecision {
            mark_not_in_sync: *on_disk != OnDisk::Nothing && *in_sync,
            mark_empty: *on_disk == OnDisk::Nothing && fetched_min_version == -1 && in_population,
        },
        PlatformView::Missing | PlatformView::Unreadable | PlatformView::PlainFile => GuardDecision {
            mark_not_in_sync: false,
            mark_empty: false,
        },
    }
}

/// What a guard pass did, as counts (logged; never a path or a name).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GuardSummary {
    pub marked: usize,
    pub emptied: usize,
    pub mark_failed: usize,
    /// Rows looked at (all of them unless the pass was stopped).
    pub walked: usize,
    /// The pass was told to stop before the last row (the engine is stopping).
    pub stopped: bool,
}

/// Desktop 0.8.15: how a guard pass is steered from outside. `stop` is asked before each row (the
/// engine stopping: a lock or a sign-out must not wait for the pass, which holds the callback
/// bridge). `progress` is told how many rows were walked after each one.
/// `rebuilt`: a rebuilt `state.db` still owes its check of the files on disk (`local_state::RebuiltCheck`).
pub struct GuardControl<'a> {
    pub stop: &'a dyn Fn() -> bool,
    pub progress: &'a mut dyn FnMut(usize),
    pub rebuilt: bool,
}

fn in_population(row: &GuardedRow) -> bool {
    matches!(row.status, FileStatus::Local | FileStatus::CloudOnly)
}

/// Guard `rows` (guarded rows): mark each one's placeholder not in sync when it holds bytes and
/// reads in sync, and record an empty one as empty. A mark that fails is left pending for the
/// tick's retry ([`retry_marks`]); one that is made, or not needed, clears it.
///
/// Desktop 0.8.15: `control.stop` is asked before each row and `control.progress` told after it.
/// A row's pending flag is written only when it changes: a row that needs nothing and was not
/// pending when the pass began gets no write (0.8.14 wrote every one of 37,169 rows), and a flag
/// the database's triggers set while the pass ran (the row changed under it) is left for the
/// tick's retry, never cleared unseen. Empty placeholders are recorded every
/// [`GUARD_PROGRESS_EVERY`] rows and when the pass ends or stops.
pub fn guard_rows(
    db: &StateDb,
    sync_root: &Path,
    rows: &[GuardedRow],
    view: &dyn Fn(&Path) -> PlatformView,
    mark: &mut dyn FnMut(&Path) -> anyhow::Result<()>,
    control: &mut GuardControl<'_>,
) -> anyhow::Result<GuardSummary> {
    let was_pending = db.mark_pending_ids()?;
    let clear = |file_id: &str| -> anyhow::Result<()> {
        if was_pending.contains(file_id) {
            db.set_mark_pending(file_id, false)?;
        }
        Ok(())
    };
    let mut summary = GuardSummary::default();
    let mut empty = Vec::new();
    let mut left_alone: Vec<String> = Vec::new();
    for row in rows {
        if (control.stop)() {
            summary.stopped = true;
            break;
        }
        guard_row(
            db,
            sync_root,
            row,
            view,
            mark,
            &clear,
            control.rebuilt,
            &mut summary,
            &mut empty,
            &mut left_alone,
        )?;
        summary.walked += 1;
        (control.progress)(summary.walked);
        if empty.len() >= GUARD_PROGRESS_EVERY {
            summary.emptied += db.mark_no_fetched_content_many(&empty)?;
            empty.clear();
        }
    }
    summary.emptied += db.mark_no_fetched_content_many(&empty)?;
    // One line per pass, not one per row (a start used to log 165 identical warnings).
    if !left_alone.is_empty() {
        tracing::info!(
            count = left_alone.len(),
            "guard: placeholders at these rows' paths are other files'; left alone"
        );
        tracing::debug!(first_ids = ?&left_alone[..left_alone.len().min(3)], "guard: first rows whose placeholder is another file's");
    }
    Ok(summary)
}

/// One row of [`guard_rows`].
#[allow(clippy::too_many_arguments)]
fn guard_row(
    db: &StateDb,
    sync_root: &Path,
    row: &GuardedRow,
    view: &dyn Fn(&Path) -> PlatformView,
    mark: &mut dyn FnMut(&Path) -> anyhow::Result<()>,
    clear: &dyn Fn(&str) -> anyhow::Result<()>,
    rebuilt: bool,
    summary: &mut GuardSummary,
    empty: &mut Vec<String>,
    left_alone: &mut Vec<String>,
) -> anyhow::Result<()> {
    // Where the entry is on disk; a name Windows refuses can be the row's while the entry still has its old one. `None`
    // also for a name Windows allows no file with: nothing is there to mark.
    let rel = db.disk_path_of(&row.file_id, &row.path)?;
    let Some(path) = crate::engine_bridge::EngineBridge::placeholder_path_under(sync_root, &rel) else {
        return clear(&row.file_id);
    };
    let seen = view(&path);
    // Review-157 F1 (spec row 22): a file that can't be read now (held by another app) may
    // hold bytes that read in sync; its mark stays pending and is retried every tick.
    if seen == PlatformView::Unreadable {
        db.set_mark_pending(&row.file_id, true)?;
        summary.mark_failed += 1;
        return Ok(());
    }
    // Task 2283: a placeholder whose identity names another file is that file's (two server items at one path, or a
    // local rename the row has not followed yet): nothing is marked or recorded for this row on it.
    if let PlatformView::Placeholder {
        identity: Some(identity),
        ..
    } = &seen
    {
        let named = EntryIdentity::Names(identity.clone());
        match ownership(db, &named, &row.file_id, &rel) {
            Ownership::Own => {}
            Ownership::Other => {
                left_alone.push(row.file_id.clone());
                return clear(&row.file_id);
            }
            Ownership::Unknown => {
                db.set_mark_pending(&row.file_id, true)?;
                summary.mark_failed += 1;
                return Ok(());
            }
        }
    }
    let decision = decide_guard(&seen, row.fetched_min_version, in_population(row));
    if decision.mark_empty {
        empty.push(row.file_id.clone());
    }
    let partly = matches!(
        seen,
        PlatformView::Placeholder {
            on_disk: OnDisk::Partly,
            ..
        }
    );
    if decision.mark_not_in_sync && partly {
        // A version id is recorded only for a placeholder that was empty then: a fetch of this app put the bytes there,
        // and the next open goes on with them or has them emptied. Marked, it would open only once the mark is found to be
        // the engine's own (`fill_guard::marked_by_the_engine`).
        if db.minted_version(&row.file_id)?.is_some() {
            return clear(&row.file_id);
        }
        // After a rebuild no row says which version a cut-off download was of: emptied, and fetched at the next open.
        if rebuilt {
            db.mark_ranges_stale(&row.file_id)?;
            return clear(&row.file_id);
        }
    }
    if decision.mark_not_in_sync {
        if let Err(e) = mark(&path) {
            tracing::warn!(file_id = %row.file_id, error = %e, "guard: could not mark a file of unknown content not in sync; retried every tick");
            db.set_mark_pending(&row.file_id, true)?;
            summary.mark_failed += 1;
            return Ok(());
        }
        summary.marked += 1;
    }
    clear(&row.file_id)
}

/// Every tick (spec D2, D9): the marks still to be made. The guarded rows whose mark failed or
/// that joined the guarded set during the session ([`MARK_RETRIES_PER_TICK`] at most), then the
/// recorded orphans still to verify ([`verify_orphan`]). Returns how many marks were made.
pub fn retry_marks(
    db: &StateDb,
    sync_root: &Path,
    view: &dyn Fn(&Path) -> PlatformView,
    mark: &mut dyn FnMut(&Path) -> anyhow::Result<()>,
    stop: &dyn Fn() -> bool,
    rebuilt: bool,
) -> anyhow::Result<usize> {
    let rows = db.list_mark_pending(MARK_RETRIES_PER_TICK)?;
    let mut control = GuardControl {
        stop,
        progress: &mut |_| {},
        rebuilt,
    };
    let summary = guard_rows(db, sync_root, &rows, view, mark, &mut control)?;
    let mut marked = summary.marked;
    if summary.stopped {
        return Ok(marked);
    }
    for path in db.list_pending_unknown_orphans(ORPHAN_VERIFIES_PER_TICK)? {
        if stop() {
            break;
        }
        if verify_orphan(db, sync_root, &path, view, mark)? {
            marked += 1;
        }
    }
    Ok(marked)
}

/// Both stored shapes of a relative path are the same place.
fn same_place(a: &str, b: &str) -> bool {
    a.trim_start_matches('/') == b.trim_start_matches('/')
}

/// Spec D12 (review-114 F-P1-7, R2-P2-2): the placeholder at `rel_path` is an orphan when it
/// holds bytes and its identity names a file of unknown content that lives at another path, or
/// a file with no row at all. A row of ANOTHER file at `rel_path` does not matter: the identity
/// decides. An orphan that reads in sync is marked not in sync and kept on record for the check
/// (S3); anything else is forgotten. `Ok(true)`: a mark was made.
///
/// 0.9.4 (R6): the entry of a live item at another place than its row's gets its line here (`entry_found`), so the mover
/// brings it home; what is not certain now is looked at again. The rule above still decides whether its bytes need the
/// mark and the record.
pub fn verify_orphan(
    db: &StateDb,
    sync_root: &Path,
    rel_path: &str,
    view: &dyn Fn(&Path) -> PlatformView,
    mark: &mut dyn FnMut(&Path) -> anyhow::Result<()>,
) -> anyhow::Result<bool> {
    let Some(path) = crate::engine_bridge::EngineBridge::placeholder_path_under(sync_root, rel_path) else {
        db.forget_unknown_orphan(rel_path)?;
        return Ok(false);
    };
    let (on_disk, in_sync, identity) = match view(&path) {
        PlatformView::Placeholder {
            on_disk,
            in_sync,
            identity: Some(identity),
        } => (on_disk, in_sync, identity),
        // Review-157 F1: unreadable now (held by another app): kept, and read again next tick.
        PlatformView::Unreadable => return Ok(false),
        _ => {
            db.forget_unknown_orphan(rel_path)?;
            return Ok(false);
        }
    };
    // An id nothing knows, at the place of a live file: that file's own entry, never an orphan.
    let by_place = match crate::engine_bridge::place_decides(db, sync_root, rel_path)? {
        true => item_by_place(db, &identity, rel_path)?,
        false => ByPlace::No,
    };
    match by_place {
        ByPlace::No => {}
        ByPlace::Later => return Ok(false),
        ByPlace::Item(_) => {
            db.forget_unknown_orphan(rel_path)?;
            return Ok(false);
        }
    }
    let identity = item_id_of(db, &identity)?;
    match entry_found(db, sync_root, &path, &EntryIdentity::Names(identity.clone()))? {
        EntryFound::Later => return Ok(false),
        // The item's own entry, only not where its row is yet: a download that was cut off, as in [`guard_row`]. Marked, it
        // would never open again.
        EntryFound::InPlace(_) | EntryFound::Followed(_) | EntryFound::RenamedHere(_)
            if on_disk == OnDisk::Partly && db.minted_version(&identity)?.is_some() =>
        {
            db.forget_unknown_orphan(rel_path)?;
            return Ok(false);
        }
        _ => {}
    }
    let owner = db.get_file(&identity)?;
    // Review-157 F7: bytes at another path than the owner's are the owner's state's business only
    // when the owner has agreed content; a row merely marked empty (its new placeholder) says
    // nothing about what the old place still holds.
    let orphan = on_disk != OnDisk::Nothing
        && match owner {
            None => true,
            Some(owner) => !db.has_agreed_content(&identity)? && !same_place(&owner.path, rel_path),
        };
    if !orphan {
        db.forget_unknown_orphan(rel_path)?;
        return Ok(false);
    }
    if in_sync {
        if let Err(e) = mark(&path) {
            tracing::warn!(file_id = %identity, error = %e, "guard: could not mark a placeholder left at another path not in sync; retried every tick");
            db.put_unknown_orphan(rel_path, &identity, true)?;
            return Ok(false);
        }
        db.put_unknown_orphan(rel_path, &identity, false)?;
        return Ok(true);
    }
    db.put_unknown_orphan(rel_path, &identity, false)?;
    Ok(false)
}

/// Spec D11: the folder unknown bytes are copied to at sign-out, beside the sync folder
/// (`stamp` is the local date and time, `YYYY-MM-DD HHMM`). A sync folder at a drive root has
/// no "beside": the person's home folder is used, never a place inside the sync folder.
pub fn kept_files_dir(sync_root: &Path, stamp: &str, home: Option<&Path>) -> Option<PathBuf> {
    let name = format!("Beebeeb kept files {stamp}");
    match sync_root.parent() {
        Some(parent) => Some(parent.join(name)),
        None => home
            .filter(|home| !home.starts_with(sync_root))
            .map(|home| home.join(name)),
    }
}

/// What the database says is at a path at sign-out (self-review: never trusted without the
/// placeholder's identity).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpectedAt {
    /// The path of this file of unknown content.
    Guarded(String),
    /// A place recorded as possibly holding another file's unknown bytes, not verified yet.
    OrphanCandidate,
}

/// Spec D11: the bytes at `rel_path` are kept (or deleted, as asked) as unknown at sign-out only
/// when the platform agrees with the database: at a guarded file's path, a plain file or a
/// placeholder of that same file; at an orphan candidate, a placeholder whose identity names a
/// file living elsewhere without agreed content ([`verify_orphan`]'s rule), or no file at all.
/// `owner_of_identity` is that file's (path, has agreed content). Anything else is signed out by
/// the ordinary rules, which refuse unsent changes.
pub fn unknown_at_signout(
    expected: &ExpectedAt,
    rel_path: &str,
    is_placeholder: bool,
    identity: Option<&str>,
    owner_of_identity: Option<(&str, bool)>,
) -> bool {
    match expected {
        ExpectedAt::Guarded(file_id) => !is_placeholder || identity == Some(file_id.as_str()),
        ExpectedAt::OrphanCandidate => {
            is_placeholder
                && identity.is_some()
                && match owner_of_identity {
                    None => true,
                    Some((path, agreed)) => !agreed && !same_place(path, rel_path),
                }
        }
    }
}

/// Spec D11: copy `source` (of `size` bytes) to `dest`, wholly or only the `ranges` that are on
/// this PC (a partly downloaded placeholder: the rest is left as holes, and the name gets
/// " (partial)"). Returns the copy's hash ([`hash_source`]'s definition) and where it went.
pub fn copy_out(
    source: &mut std::fs::File,
    size: u64,
    ranges: Option<&[(u64, u64)]>,
    dest: &Path,
) -> std::io::Result<(String, PathBuf)> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek, SeekFrom, Write};
    let dest = match ranges {
        Some(_) => partial_name(dest),
        None => dest.to_path_buf(),
    };
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut out = std::fs::OpenOptions::new().write(true).create_new(true).open(&dest)?;
    let mut hasher = Sha256::new();
    let whole = [(0, size)];
    let spans: &[(u64, u64)] = ranges.unwrap_or(&whole);
    let mut buffer = vec![0u8; 64 * 1024];
    for &(offset, length) in spans {
        source.seek(SeekFrom::Start(offset))?;
        out.seek(SeekFrom::Start(offset))?;
        let mut left = length;
        while left > 0 {
            let want = buffer.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            let read = source.read(&mut buffer[..want])?;
            if read == 0 {
                break;
            }
            out.write_all(&buffer[..read])?;
            hasher.update(&buffer[..read]);
            left -= read as u64;
        }
    }
    out.set_len(size)?;
    out.sync_all()?;
    Ok((format!("{:x}", hasher.finalize()), dest))
}

/// The hash [`copy_out`] returns, read again from `source` over the same `ranges` (the whole
/// file when `None`), so sign-out deletes the original only if it still holds what was copied.
/// For a partly downloaded file only the ranges on this PC are read, so nothing is fetched.
pub fn hash_source(source: &mut std::fs::File, size: u64, ranges: Option<&[(u64, u64)]>) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek, SeekFrom};
    let mut hasher = Sha256::new();
    let whole = [(0, size)];
    let spans: &[(u64, u64)] = ranges.unwrap_or(&whole);
    let mut buffer = vec![0u8; 64 * 1024];
    for &(offset, length) in spans {
        source.seek(SeekFrom::Start(offset))?;
        let mut left = length;
        while left > 0 {
            let want = buffer.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            let read = source.read(&mut buffer[..want])?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            left -= read as u64;
        }
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Where [`copy_out`] writes a copy of `dest` (a partial copy gets " (partial)" in its name).
pub fn copy_dest(dest: &Path, partial: bool) -> PathBuf {
    if partial {
        partial_name(dest)
    } else {
        dest.to_path_buf()
    }
}

/// `a/b.docx` -> `a/b (partial).docx`.
fn partial_name(dest: &Path) -> PathBuf {
    let stem = dest.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let name = match dest.extension().and_then(|s| s.to_str()) {
        Some(ext) => format!("{stem} (partial).{ext}"),
        None => format!("{stem} (partial)"),
    };
    dest.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_db::{FileEntry, ItemKind};
    use std::collections::HashSet;

    /// The runner module's production text, from the facade and every file the split moved its
    /// code into, so a source pin scans all of it.
    fn runner_production() -> String {
        [
            include_str!("runner.rs"),
            include_str!("runner/lifecycle.rs"),
            include_str!("runner/telemetry.rs"),
            include_str!("runner/tick_loop.rs"),
            include_str!("runner/working_set_signal.rs"),
        ]
        .iter()
        .map(|text| {
            text.replace("\r\n", "\n")
                .split("\nmod tests {")
                .next()
                .unwrap()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
    }

    /// The guard's pass with nobody stopping it and no progress wanted (the 2191 tests' shape).
    fn guard(
        db: &StateDb,
        root: &Path,
        rows: &[GuardedRow],
        view: &dyn Fn(&Path) -> PlatformView,
        mark: &mut dyn FnMut(&Path) -> anyhow::Result<()>,
    ) -> anyhow::Result<GuardSummary> {
        guard_rows(
            db,
            root,
            rows,
            view,
            mark,
            &mut GuardControl {
                stop: &|| false,
                progress: &mut |_| {},
                rebuilt: false,
            },
        )
    }

    fn retry(
        db: &StateDb,
        root: &Path,
        view: &dyn Fn(&Path) -> PlatformView,
        mark: &mut dyn FnMut(&Path) -> anyhow::Result<()>,
    ) -> anyhow::Result<usize> {
        retry_marks(db, root, view, mark, &|| false, false)
    }

    fn placeholder(on_disk: OnDisk, in_sync: bool) -> PlatformView {
        PlatformView::Placeholder {
            on_disk,
            in_sync,
            identity: None,
        }
    }

    #[test]
    fn task_2191_the_guard_decides_from_the_platform_view() {
        use OnDisk::*;
        let cases: [(PlatformView, i64, bool, bool, bool); 12] = [
            // (view, fetched_min_version, in population) -> (mark not in sync, mark empty)
            (placeholder(Nothing, true), -1, true, false, true),
            (placeholder(Nothing, true), -2, true, false, false),
            (placeholder(Nothing, true), -1, false, false, false),
            (placeholder(Partly, true), -1, true, true, false),
            (placeholder(Partly, true), -2, true, true, false),
            (placeholder(Partly, false), -1, true, false, false),
            (placeholder(Wholly, true), -1, true, true, false),
            (placeholder(Wholly, false), -1, true, false, false),
            (placeholder(Wholly, true), -1, false, true, false),
            (PlatformView::Missing, -1, true, false, false),
            (PlatformView::Unreadable, -1, true, false, false),
            (PlatformView::PlainFile, -1, true, false, false),
        ];
        for (view, fmv, population, mark, empty) in cases {
            assert_eq!(
                decide_guard(&view, fmv, population),
                GuardDecision {
                    mark_not_in_sync: mark,
                    mark_empty: empty
                },
                "{view:?} fmv {fmv} population {population}"
            );
        }
    }

    fn db_with(rows: &[(&str, &str, FileStatus)]) -> (tempfile::TempDir, StateDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        for (id, path, status) in rows {
            db.upsert_file(&FileEntry {
                file_id: (*id).into(),
                path: (*path).into(),
                status: status.clone(),
                size_bytes: 1,
                modified_at: 0,
                content_hash: None,
                remote_updated_at: 0,
                parent_id: None,
                item_kind: ItemKind::File,
            })
            .unwrap();
        }
        (dir, db)
    }

    /// Task 2283: two server rows at one path; the guarded one (`b`, unknown content) is guarded while the
    /// placeholder there is `a`'s. Nothing is marked on `a`'s file, nor `b` recorded as empty from it. The same
    /// path holding `b`'s own placeholder is marked.
    #[test]
    fn task_2283_the_guard_never_marks_another_file_s_placeholder_at_the_row_s_path() {
        let (dir, db) = db_with(&[
            ("a", "same.txt", FileStatus::Local),
            ("b", "same.txt", FileStatus::Local),
        ]);
        db.record_local_baseline("a", 1, "hash").unwrap();
        let root = dir.path().join("root");
        let rows: Vec<GuardedRow> = db
            .list_guarded()
            .unwrap()
            .into_iter()
            .filter(|r| r.file_id == "b")
            .collect();
        assert_eq!(rows.len(), 1, "b is guarded");
        for on_disk in [OnDisk::Wholly, OnDisk::Nothing] {
            let view = |_: &Path| PlatformView::Placeholder {
                on_disk,
                in_sync: true,
                identity: Some("a".into()),
            };
            let mut marks = 0;
            let summary = guard(&db, &root, &rows, &view, &mut |_: &Path| {
                marks += 1;
                Ok(())
            })
            .unwrap();
            assert_eq!((marks, summary.marked, summary.emptied), (0, 0, 0), "{on_disk:?}");
        }
        let own = |_: &Path| PlatformView::Placeholder {
            on_disk: OnDisk::Wholly,
            in_sync: true,
            identity: Some("b".into()),
        };
        let mut marks = 0;
        guard(&db, &root, &rows, &own, &mut |_: &Path| {
            marks += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(marks, 1, "b's own placeholder is marked");
    }

    /// A start with many rows whose path holds another file's placeholder logs one info line with the count, the
    /// first three ids at debug, and no warning per row.
    #[test]
    fn re3_d_other_files_placeholders_log_one_line_with_the_count() {
        #[derive(Clone)]
        struct Capture(std::sync::Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Capture {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let ids = ["b", "c", "d", "e", "f"];
        let mut specs = vec![("a", "same.txt", FileStatus::Local)];
        specs.extend(ids.iter().map(|id| (*id, "same.txt", FileStatus::Local)));
        let (dir, db) = db_with(&specs);
        db.record_local_baseline("a", 1, "hash").unwrap();
        let root = dir.path().join("root");
        let rows: Vec<GuardedRow> = db
            .list_guarded()
            .unwrap()
            .into_iter()
            .filter(|r| ids.contains(&r.file_id.as_str()))
            .collect();
        assert_eq!(rows.len(), 5);
        let buffer: std::sync::Arc<Mutex<Vec<u8>>> = Default::default();
        let writer = Capture(buffer.clone());
        // A second live dispatcher keeps callsite interest uncached across test threads.
        let _second = tracing::Dispatch::new(tracing_subscriber::registry());
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .finish();
        let guard_default = tracing::subscriber::set_default(subscriber);
        let view = |_: &Path| PlatformView::Placeholder {
            on_disk: OnDisk::Wholly,
            in_sync: true,
            identity: Some("a".into()),
        };
        guard(&db, &root, &rows, &view, &mut |_: &Path| Ok(())).unwrap();
        drop(guard_default);
        let text = String::from_utf8_lossy(&buffer.lock().unwrap()).into_owned();
        assert!(!text.contains("WARN"), "no warning per row: {text}");
        let infos: Vec<&str> = text.lines().filter(|l| l.contains(" INFO ")).collect();
        assert_eq!(infos.len(), 1, "one info line: {text}");
        assert!(infos[0].contains("count=5"), "{}", infos[0]);
        let debugs: Vec<&str> = text.lines().filter(|l| l.contains(" DEBUG ")).collect();
        assert_eq!(debugs.len(), 1, "{text}");
        assert_eq!(debugs[0].matches("\"").count(), 6, "three ids: {}", debugs[0]);
    }

    #[test]
    fn task_2191_conflict_and_error_rows_are_marked_and_a_failed_mark_is_retried_on_the_next_tick() {
        let (dir, db) = db_with(&[
            ("c", "c.txt", FileStatus::Conflict),
            ("e", "e.txt", FileStatus::Error),
            ("l", "l.txt", FileStatus::Local),
        ]);
        let root = dir.path().join("root");
        let view = |_: &Path| placeholder(OnDisk::Wholly, true);
        let mut calls = Vec::new();
        let mut fail_l = true;
        let rows = db.list_guarded().unwrap();
        assert_eq!(rows.len(), 3, "every status is guarded");
        let summary = guard(&db, &root, &rows, &view, &mut |path: &Path| {
            calls.push(path.file_name().unwrap().to_string_lossy().into_owned());
            if fail_l && path.ends_with("l.txt") {
                fail_l = false;
                anyhow::bail!("in use")
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(
            summary,
            GuardSummary {
                marked: 2,
                emptied: 0,
                mark_failed: 1,
                walked: 3,
                stopped: false
            }
        );
        // The next tick retries only the failed one.
        let mut retried = Vec::new();
        let marked = retry(&db, &root, &view, &mut |path: &Path| {
            retried.push(path.file_name().unwrap().to_string_lossy().into_owned());
            Ok(())
        })
        .unwrap();
        assert_eq!((marked, retried), (1, vec!["l.txt".to_string()]));
        let again = retry(&db, &root, &view, &mut |_: &Path| -> anyhow::Result<()> {
            panic!("nothing is pending")
        })
        .unwrap();
        assert_eq!(again, 0);
    }

    #[test]
    fn task_2191_a_row_that_joins_the_guarded_set_mid_session_is_marked_at_the_next_tick() {
        let (dir, db) = db_with(&[]);
        let root = dir.path().join("root");
        // A pull inserts a cloud_only row whose 0.8.12 placeholder already holds an edit.
        db.upsert_file(&FileEntry {
            file_id: "late".into(),
            path: "late.txt".into(),
            status: FileStatus::CloudOnly,
            size_bytes: 1,
            modified_at: 0,
            content_hash: None,
            remote_updated_at: 0,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
        // ...and one inserted as a conflict (any status is guarded, self-review).
        db.upsert_file(&FileEntry {
            file_id: "late-conflict".into(),
            path: "late (conflict).txt".into(),
            status: FileStatus::Conflict,
            size_bytes: 1,
            modified_at: 0,
            content_hash: None,
            remote_updated_at: 0,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
        let mut marks = 0;
        let marked = retry(
            &db,
            &root,
            &|_: &Path| placeholder(OnDisk::Wholly, true),
            &mut |_: &Path| {
                marks += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            (marked, marks),
            (2, 2),
            "marked at the first tick, not at the next start"
        );
    }

    #[test]
    fn task_2191_an_orphan_is_found_by_its_identity_even_under_another_file_s_row() {
        // `u` (unknown content) was renamed on the web to `u2.txt`; its old placeholder at
        // `u.txt` holds its bytes. A known file `k` was then moved to `u.txt`: its row sits there.
        let (dir, db) = db_with(&[
            ("u", "u2.txt", FileStatus::CloudOnly),
            ("k", "u.txt", FileStatus::Local),
        ]);
        db.record_local_baseline("k", 1, "hash").unwrap();
        let root = dir.path().join("root");
        db.set_mark_pending("u", false).unwrap(); // its own place is marked already
        db.put_unknown_orphan("u.txt", "k", true).unwrap();
        let view = |_: &Path| PlatformView::Placeholder {
            on_disk: OnDisk::Wholly,
            in_sync: true,
            identity: Some("u".into()),
        };
        let mut marks = 0;
        retry(&db, &root, &view, &mut |_: &Path| {
            marks += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(marks, 1, "marked not in sync");
        assert_eq!(
            db.list_unknown_orphans().unwrap(),
            vec![("u.txt".into(), "u".into(), false)],
            "kept on record, named by its identity"
        );
        // A placeholder whose identity is the file at that path is no orphan.
        db.put_unknown_orphan("u2.txt", "u", true).unwrap();
        retry(
            &db,
            &root,
            &|_: &Path| PlatformView::Placeholder {
                on_disk: OnDisk::Wholly,
                in_sync: true,
                identity: Some("u".into()),
            },
            &mut |_: &Path| Ok(()),
        )
        .unwrap();
        assert!(
            db.list_unknown_orphans()
                .unwrap()
                .iter()
                .all(|(path, _, _)| path != "u2.txt"),
            "forgotten"
        );
    }

    /// Review-157 F1 (spec row 22): a file held by another app can't be read now; its mark stays
    /// pending and is tried again at the next tick, and an unreadable orphan stays on record.
    #[test]
    fn task_2191_an_unreadable_file_keeps_its_mark_pending() {
        let (dir, db) = db_with(&[("u", "u.pst", FileStatus::Local)]);
        let root = dir.path().join("root");
        let rows = db.list_guarded().unwrap();
        let summary = guard(
            &db,
            &root,
            &rows,
            &|_: &Path| PlatformView::Unreadable,
            &mut |_: &Path| -> anyhow::Result<()> { panic!("no mark") },
        )
        .unwrap();
        assert_eq!(summary.mark_failed, 1);
        let mut marks = 0;
        retry(
            &db,
            &root,
            &|_: &Path| placeholder(OnDisk::Wholly, true),
            &mut |_: &Path| {
                marks += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(marks, 1, "readable again: marked at the next tick");
        db.put_unknown_orphan("old.pst", "u", true).unwrap();
        retry(&db, &root, &|_: &Path| PlatformView::Unreadable, &mut |_: &Path| Ok(())).unwrap();
        assert_eq!(
            db.list_unknown_orphans().unwrap(),
            vec![("old.pst".into(), "u".into(), true)],
            "kept for the next tick"
        );
    }

    /// Review-157 F7: a renamed file's new placeholder marked its row empty (fetched 0, no agreed
    /// content); the old place, still holding the edit, stays an orphan.
    #[test]
    fn task_2191_an_orphan_stays_when_its_owner_was_only_marked_empty() {
        let (dir, db) = db_with(&[("u", "new.docx", FileStatus::CloudOnly)]);
        assert!(db.mark_no_fetched_content("u").unwrap(), "precondition: marked empty");
        let root = dir.path().join("root");
        db.set_mark_pending("u", false).unwrap();
        db.put_unknown_orphan("old.docx", "u", true).unwrap();
        let view = |_: &Path| PlatformView::Placeholder {
            on_disk: OnDisk::Wholly,
            in_sync: true,
            identity: Some("u".into()),
        };
        let mut marks = 0;
        retry(&db, &root, &view, &mut |_: &Path| {
            marks += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(marks, 1, "marked not in sync");
        assert_eq!(
            db.list_unknown_orphans().unwrap(),
            vec![("old.docx".into(), "u".into(), false)]
        );
    }

    #[test]
    fn task_2191_an_orphan_of_a_known_file_or_holding_nothing_is_forgotten() {
        let (dir, db) = db_with(&[("k", "k2.txt", FileStatus::Local)]);
        db.record_local_baseline("k", 1, "hash").unwrap();
        let root = dir.path().join("root");
        db.put_unknown_orphan("k.txt", "k", true).unwrap();
        db.put_unknown_orphan("gone.txt", "x", true).unwrap();
        let view = |path: &Path| {
            if path.ends_with("gone.txt") {
                PlatformView::Placeholder {
                    on_disk: OnDisk::Nothing,
                    in_sync: true,
                    identity: Some("x".into()),
                }
            } else {
                PlatformView::Placeholder {
                    on_disk: OnDisk::Wholly,
                    in_sync: true,
                    identity: Some("k".into()),
                }
            }
        };
        let marked = retry(&db, &root, &view, &mut |_: &Path| -> anyhow::Result<()> {
            panic!("no mark")
        })
        .unwrap();
        assert_eq!(marked, 0);
        assert!(db.list_unknown_orphans().unwrap().is_empty());
    }

    /// D9 / U4, as desktop 0.8.15 revised them: the start-up pass is begun after seeding and
    /// before the tick loop; every tick retries the pending marks before the pause check, and the
    /// stamp pass comes after it (a source pin: the runner calls them on Windows only).
    #[test]
    fn task_2191_the_guard_runs_before_the_first_tick_and_every_tick_before_the_stamp() {
        let production = runner_production();
        let at = |needle: &str| production.find(needle).unwrap_or_else(|| panic!("{needle} not found"));
        let seed = at("crate::windows_cf::seed_placeholders(bridge.clone(), &sync_root);");
        let guard = at("spawn_startup_guard(sync_root.clone(), came_last);");
        let tick = at("let mut tick = tokio::time::interval(TICK_INTERVAL);");
        let after = |from: usize, needle: &str| {
            from + production[from..]
                .find(needle)
                .unwrap_or_else(|| panic!("{needle} not found"))
        };
        // D-P2-7 named the mode: the pause check reads `RunMode::of_flag` before its `is_paused` arm.
        const PAUSED: &str = "let mode = RunMode::of_flag(user_paused || hold.is_some());";
        let retry = after(tick, "retry_marks_step(&sync_root).await;");
        let paused = after(retry, PAUSED);
        let stamp = after(paused, "crate::windows_cf::stamp_local_files_in_sync(&stamp_root);");
        assert!(
            seed < guard && guard < tick,
            "the guard starts after seeding and before the tick loop"
        );
        assert!(
            !production[tick..retry].contains(PAUSED),
            "every tick, paused included: the pending marks come before the loop's pause check (review-157 F2)"
        );
        assert!(paused < stamp);
        assert_eq!(
            production.matches("retry_pending_marks(").count(),
            1,
            "one call site, in the step every tick reaches"
        );
        assert!(
            production.matches("retry_marks_step(&sync_root).await").count() >= 2,
            "the step runs on every tick: at its start, or after the pull while the first list is owed"
        );
    }

    /// Desktop 0.8.15 (deliverable 1): uploads must not wait for the guard. On a maintainer's PC the
    /// 0.8.14 pass ran 2 h 12 min, and nothing uploaded while it ran, because the runner awaited
    /// it before it spawned the upload watcher. Now the pass is spawned (off the async workers)
    /// and nothing between seeding and the tick loop is awaited.
    #[test]
    fn desktop_0815_uploads_start_without_waiting_for_the_guard() {
        let production = runner_production();
        let at = |needle: &str| production.find(needle).unwrap_or_else(|| panic!("{needle} not found"));
        let seed = at("crate::windows_cf::seed_placeholders(bridge.clone(), &sync_root);");
        let guard = at("spawn_startup_guard(sync_root.clone(), came_last);");
        let watcher = at("let _upload_watcher = crate::watcher::spawn(bridge.clone(), sync_root.clone());");
        let tick = at("let mut tick = tokio::time::interval(TICK_INTERVAL);");
        assert!(
            seed < guard && guard < watcher && watcher < tick,
            "seed, start the pass, watcher, ticks"
        );
        assert!(
            !production[seed..tick].contains(".await"),
            "nothing between seeding and the tick loop is awaited: the watcher and the first tick never wait for the pass"
        );
        let start = at("fn spawn_startup_guard(");
        let body = &production[start..start + production[start..].find("\n}\n").unwrap()];
        let within = |needle: &str| {
            body.find(needle)
                .unwrap_or_else(|| panic!("{needle} not in spawn_startup_guard"))
        };
        let begin = within("let generation = crate::unknown_check::STARTUP_GUARD.begin();");
        let task = within("tokio::spawn(async move {");
        let blocking = within("tokio::task::spawn_blocking(move ||");
        let pass = within("crate::windows_cf::guard_unknown_placeholders(&guard_root, generation)");
        let panicked = within("crate::unknown_check::STARTUP_GUARD.abandon(generation);");
        assert!(
            begin < task && task < blocking && blocking < pass && pass < panicked,
            "begun before the first tick, then walked in its own task off the async workers; a pass that panicked leaves freeing held"
        );
    }

    /// Desktop 0.8.15 (deliverable 1): the tick's own freeing work, the in-sync stamp pass and
    /// the kept-originals retry (and cache eviction, pinned in `engine_bridge`), waits until the
    /// start-up pass has walked every row (spec U4: the guard comes before the first stamp).
    #[test]
    fn desktop_0815_the_tick_stamps_nothing_until_the_start_up_pass_is_done() {
        use crate::source_pin::squeeze;
        let production = runner_production();
        let stamp = production
            .find("crate::windows_cf::stamp_local_files_in_sync(&stamp_root);")
            .unwrap();
        let kept = production
            .find("crate::windows_cf::retry_kept_originals(&stamp_root);")
            .unwrap();
        let block = production[..stamp]
            .rfind("let stamp_root = sync_root.clone();")
            .unwrap();
        let gate = production[..block].rfind("if ").unwrap();
        assert_eq!(
            squeeze(&production[gate..block]),
            squeeze("if crate::unknown_check::STARTUP_GUARD.allows_freeing() {"),
            "the stamp block opens under the gate"
        );
        assert!(
            stamp < kept && !production[stamp..kept].contains("})"),
            "the kept-originals retry sits in the same gated pass"
        );
        assert_eq!(production.matches("stamp_local_files_in_sync(").count(), 1);
        assert_eq!(production.matches("retry_kept_originals(").count(), 1);
    }

    /// Desktop 0.8.15 (deliverable 2): the UI reads the start-up guard's progress as
    /// `startup_guard` (`{running, done, total}`) on every engine status event. (The 0.8.x `sync_status` poll that
    /// also carried it, and `changes_on_hold`, went with the old shell; no native reader of the guard's progress
    /// exists yet.)
    #[test]
    fn desktop_0815_the_ui_reads_the_guard_s_progress() {
        let production = runner_production();
        let emit = &production[production.find("fn emit_payload(").unwrap()..];
        let emit = &emit[..emit.find("\n}\n").unwrap()];
        assert!(
            emit.contains("app.event(EngineEvent::Status(with_startup_guard(status)))"),
            "{emit}"
        );
        assert_eq!(
            production.matches("EngineEvent::Status(").count(),
            1,
            "every engine-status event goes through emit_payload"
        );
        // No engine began a pass in this process: the shape the UI reads, at rest.
        let value = serde_json::to_value(crate::runner::with_startup_guard(crate::engine_status::plain_status(
            "running", None, None,
        )))
        .unwrap();
        assert_eq!(
            value["startup_guard"],
            serde_json::json!({ "running": false, "done": 0, "total": 0 })
        );
        assert_eq!(value["state"], "running");
    }

    /// Desktop 0.8.15: freeing waits for the pass begun at the latest engine start; a pass of an
    /// earlier engine can neither open the gate nor move the progress, and a pass that stopped
    /// before the end keeps it shut.
    #[test]
    fn desktop_0815_freeing_waits_for_the_start_up_pass() {
        let guard = StartupGuard::new();
        assert!(
            guard.allows_freeing(),
            "no engine started a pass: nothing is held (macOS, Linux)"
        );
        assert_eq!(guard.progress(), StartupGuardProgress::default());
        let first = guard.begin();
        assert!(!guard.allows_freeing(), "held from the engine start");
        assert_eq!(
            guard.progress(),
            StartupGuardProgress {
                running: true,
                done: 0,
                total: 0
            }
        );
        guard.set_total(first, 3);
        guard.advance(first, 2);
        assert_eq!(
            guard.progress(),
            StartupGuardProgress {
                running: true,
                done: 2,
                total: 3
            }
        );
        let second = guard.begin();
        guard.advance(first, 3);
        guard.finish(first);
        assert!(
            !guard.allows_freeing(),
            "an earlier engine's pass does not open the gate"
        );
        assert_eq!(
            guard.progress(),
            StartupGuardProgress {
                running: true,
                done: 0,
                total: 0
            }
        );
        assert!(guard.is_running());
        guard.abandon(second);
        assert!(!guard.allows_freeing(), "a pass that stopped keeps freeing held");
        assert!(!guard.is_running());
        let third = guard.begin();
        guard.set_total(third, 1);
        guard.advance(third, 1);
        guard.finish(third);
        assert!(guard.allows_freeing());
        assert_eq!(
            guard.progress(),
            StartupGuardProgress {
                running: false,
                done: 1,
                total: 1
            }
        );
        assert!(guard_progress_due(GUARD_PROGRESS_EVERY, 37_169) && guard_progress_due(37_169, 37_169));
        assert!(!guard_progress_due(1, 37_169) && !guard_progress_due(0, 0));
    }

    fn empty_rows(n: usize) -> (tempfile::TempDir, StateDb) {
        let ids: Vec<(String, String)> = (0..n).map(|i| (format!("f{i}"), format!("f{i}.txt"))).collect();
        let rows: Vec<(&str, &str, FileStatus)> = ids
            .iter()
            .map(|(id, path)| (id.as_str(), path.as_str(), FileStatus::CloudOnly))
            .collect();
        db_with(&rows)
    }

    /// Desktop 0.8.15: a lock or a sign-out stops the pass between rows (it holds the callback
    /// bridge, whose drain waits 3 s), and what it found so far is kept.
    #[test]
    fn desktop_0815_the_guard_stops_between_rows_and_keeps_what_it_found() {
        let (dir, db) = empty_rows(3);
        let root = dir.path().join("root");
        let rows = db.list_guarded().unwrap();
        let walked = std::cell::Cell::new(0);
        let mut seen = Vec::new();
        let summary = guard_rows(
            &db,
            &root,
            &rows,
            &|_: &Path| placeholder(OnDisk::Nothing, true),
            &mut |_: &Path| -> anyhow::Result<()> { panic!("an empty placeholder is never marked") },
            &mut GuardControl {
                stop: &|| walked.get() >= 1,
                progress: &mut |done| {
                    walked.set(done);
                    seen.push(done);
                },
                rebuilt: false,
            },
        )
        .unwrap();
        assert_eq!(
            summary,
            GuardSummary {
                marked: 0,
                emptied: 1,
                mark_failed: 0,
                walked: 1,
                stopped: true
            }
        );
        assert_eq!(seen, vec![1]);
        assert_eq!(
            db.list_guarded().unwrap().len(),
            2,
            "the rows not walked stay guarded for the next start"
        );
    }

    /// Desktop 0.8.15: the UI's progress moves after every row.
    #[test]
    fn desktop_0815_the_guard_reports_progress_after_every_row() {
        let (dir, db) = empty_rows(3);
        let root = dir.path().join("root");
        let rows = db.list_guarded().unwrap();
        let mut seen = Vec::new();
        let summary = guard_rows(
            &db,
            &root,
            &rows,
            &|_: &Path| placeholder(OnDisk::Wholly, false),
            &mut |_: &Path| -> anyhow::Result<()> { panic!("not in sync already: no mark") },
            &mut GuardControl {
                stop: &|| false,
                progress: &mut |done| seen.push(done),
                rebuilt: false,
            },
        )
        .unwrap();
        assert_eq!(
            summary,
            GuardSummary {
                walked: 3,
                ..GuardSummary::default()
            }
        );
        assert_eq!(seen, vec![1, 2, 3]);
    }

    /// Desktop 0.8.15 (deliverable 2): a row that needs nothing gets no write. The pass writes a
    /// row's pending flag only when it was pending when the pass began, so a flag the database's
    /// triggers set while the pass ran (the row changed under it) is never cleared unseen.
    #[test]
    fn desktop_0815_the_guard_never_clears_a_flag_set_while_it_ran() {
        let (dir, db) = db_with(&[("a", "a.txt", FileStatus::Local), ("b", "b.txt", FileStatus::Local)]);
        // Both joined the guarded set on insert (the trigger flags them); `a` was marked since.
        db.set_mark_pending("a", false).unwrap();
        assert_eq!(
            db.mark_pending_ids().unwrap(),
            HashSet::from(["b".to_string()]),
            "precondition"
        );
        let root = dir.path().join("root");
        let rows = db.list_guarded().unwrap();
        let view = |path: &Path| {
            if path.ends_with("a.txt") {
                // The row changed while the pass looked at it: its trigger flagged it again.
                db.set_mark_pending("a", true).unwrap();
            }
            placeholder(OnDisk::Wholly, false)
        };
        guard(&db, &root, &rows, &view, &mut |_: &Path| -> anyhow::Result<()> {
            panic!("no mark")
        })
        .unwrap();
        let pending: Vec<String> = db
            .list_mark_pending(10)
            .unwrap()
            .into_iter()
            .map(|row| row.file_id)
            .collect();
        assert_eq!(
            pending,
            vec!["a".to_string()],
            "a's new flag stays for the tick; b's, seen and needing nothing, is cleared"
        );
    }

    /// Desktop 0.8.15 (deliverable 2): the requesting process of a Cloud Files fetch is logged by
    /// its image's file name, never its path.
    #[test]
    fn desktop_0815_a_requester_is_named_by_its_image_file_name_only() {
        let wide = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        assert_eq!(
            requester_image_name(&wide(
                r"C:\ProgramData\Microsoft\Windows Defender\Platform\4.18\MsMpEng.exe"
            )),
            "MsMpEng.exe"
        );
        assert_eq!(
            requester_image_name(&wide(r"\Device\HarddiskVolume3\Windows\explorer.exe")),
            "explorer.exe"
        );
        assert_eq!(
            requester_image_name(&wide("beebeeb-desktop.exe")),
            "beebeeb-desktop.exe"
        );
        assert_eq!(requester_image_name(&wide("")), "");
        assert_eq!(
            requester_image_name(&wide(&format!(r"C:\x\{}", "a".repeat(300))))
                .chars()
                .count(),
            64,
            "capped"
        );
    }

    /// Self-review: at a drive root the copies go to the home folder, never into the sync folder.
    #[test]
    fn task_2191_a_sync_folder_at_a_drive_root_keeps_copies_in_the_home_folder() {
        let root = Path::new("/");
        let home = Path::new("/Users/someone");
        assert_eq!(
            kept_files_dir(Path::new("/Beebeeb"), "s", Some(home)),
            Some(PathBuf::from("/Beebeeb kept files s"))
        );
        assert_eq!(
            kept_files_dir(root, "s", None),
            None,
            "no home: no place to keep, sign-out refuses Keep"
        );
        assert_eq!(
            kept_files_dir(root, "s", Some(home)),
            None,
            "a home inside the sync folder is no outside place"
        );
    }

    /// Self-review: sign-out trusts the database only when the placeholder's identity agrees.
    #[test]
    fn task_2191_sign_out_treats_bytes_as_unknown_only_when_the_identity_agrees() {
        let guarded = ExpectedAt::Guarded("u".into());
        assert!(
            unknown_at_signout(&guarded, "a.txt", false, None, None),
            "a plain file at a guarded path"
        );
        assert!(
            unknown_at_signout(&guarded, "a.txt", true, Some("u"), None),
            "its own placeholder"
        );
        assert!(
            !unknown_at_signout(&guarded, "a.txt", true, Some("k"), Some(("a.txt", true))),
            "another file's: ordinary rules"
        );
        let candidate = ExpectedAt::OrphanCandidate;
        assert!(
            unknown_at_signout(&candidate, "a.txt", true, Some("u"), Some(("b.txt", false))),
            "no agreed content, lives elsewhere"
        );
        assert!(
            unknown_at_signout(&candidate, "a.txt", true, Some("gone"), None),
            "no file at all"
        );
        assert!(
            !unknown_at_signout(&candidate, "a.txt", true, Some("k"), Some(("b.txt", true))),
            "a file with agreed content: ordinary rules"
        );
        assert!(
            !unknown_at_signout(&candidate, "a.txt", true, Some("u"), Some(("a.txt", false))),
            "its own place"
        );
        assert!(
            !unknown_at_signout(&candidate, "a.txt", false, None, None),
            "a plain file: ordinary rules"
        );
    }

    /// Task 2284 A1.1: a metadata error says "missing" only when it is NotFound.
    #[test]
    fn a_metadata_error_other_than_not_found_is_unreadable() {
        use std::io;
        assert_eq!(
            crate::unknown_check::view_of_metadata_error(&io::Error::from(io::ErrorKind::NotFound)),
            PlatformView::Missing
        );
        assert_eq!(
            crate::unknown_check::view_of_metadata_error(&io::Error::from(io::ErrorKind::PermissionDenied)),
            PlatformView::Unreadable
        );
        assert_eq!(
            crate::unknown_check::view_of_metadata_error(&io::Error::other("x")),
            PlatformView::Unreadable
        );
    }

    #[test]
    fn task_2191_sign_out_copies_whole_and_partial_files_and_rehashes_what_it_copied() {
        let dir = tempfile::tempdir().unwrap();
        let source_path = dir.path().join("a.docx");
        std::fs::write(&source_path, b"0123456789abcdef").unwrap();
        let mut source = std::fs::File::open(&source_path).unwrap();
        let kept = kept_files_dir(&dir.path().join("Beebeeb"), "2026-10-26 1200", None).unwrap();
        assert_eq!(kept, dir.path().join("Beebeeb kept files 2026-10-26 1200"));
        let (whole_hash, whole) = copy_out(&mut source, 16, None, &kept.join("docs/a.docx")).unwrap();
        assert_eq!(std::fs::read(&whole).unwrap(), b"0123456789abcdef");
        assert_eq!(hash_source(&mut source, 16, None).unwrap(), whole_hash);
        let ranges = [(0, 4), (10, 2)];
        let (partial_hash, partial) = copy_out(&mut source, 16, Some(&ranges), &kept.join("docs/b.docx")).unwrap();
        assert_eq!(partial, kept.join("docs/b (partial).docx"));
        assert_eq!(
            std::fs::read(&partial).unwrap(),
            b"0123\0\0\0\0\0\0ab\0\0\0\0",
            "holes where nothing was on this PC"
        );
        assert_eq!(hash_source(&mut source, 16, Some(&ranges)).unwrap(), partial_hash);
        std::fs::write(&source_path, b"0123456789XXcdef").unwrap();
        let mut changed = std::fs::File::open(&source_path).unwrap();
        assert_ne!(
            hash_source(&mut changed, 16, Some(&ranges)).unwrap(),
            partial_hash,
            "a change is seen"
        );
    }

    #[test]
    fn r3_a_tick_verifies_a_bounded_number_of_orphans() {
        let (dir, db) = db_with(&[]);
        let root = dir.path().join("root");
        for i in 0..23_000 {
            db.note_untracked_orphan(&format!("p{i}.txt")).unwrap();
        }
        let views = std::cell::Cell::new(0usize);
        let view = |_: &Path| {
            views.set(views.get() + 1);
            PlatformView::Missing
        };
        retry(&db, &root, &view, &mut |_: &Path| Ok(())).unwrap();
        assert!(views.get() <= ORPHAN_VERIFIES_PER_TICK, "view calls: {}", views.get());
        assert!(views.get() > 0);
    }

    #[test]
    fn r3_noting_an_untracked_placeholder_twice_keeps_a_verified_row_verified() {
        let (_dir, db) = db_with(&[]);
        db.note_untracked_orphan("a.txt").unwrap();
        db.note_untracked_orphan("a.txt").unwrap();
        assert_eq!(
            db.list_unknown_orphans().unwrap(),
            vec![("a.txt".into(), "".into(), true)]
        );
        db.put_unknown_orphan("a.txt", "id", false).unwrap(); // verified
        db.note_untracked_orphan("a.txt").unwrap();
        db.note_untracked_orphan("a.txt").unwrap();
        assert_eq!(
            db.list_unknown_orphans().unwrap(),
            vec![("a.txt".into(), "id".into(), false)]
        );
        assert!(db.list_pending_unknown_orphans(10).unwrap().is_empty());
    }
}
