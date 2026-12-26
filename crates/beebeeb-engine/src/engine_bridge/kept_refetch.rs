//! S6: a file kept on this PC ("Always keep on this device") that this PC does not hold is fetched again.
//!
//! A kept file can be missing because its one fetch failed (offline, a quit, an ended session) or because the stale
//! pass emptied it for a newer version. "Kept" is exactly the database's rule (`StateDb::kept_files_to_fetch`: its own
//! pin, or one inherited from a folder pinned while the file was known). The step runs at a tick whose pull reached
//! the server, after the stale pass and before the queue step; none is started while sync is paused (the paused tick
//! returns first) or while a sign-out's send phase is armed. It never downloads itself; the fetch goes through the
//! download speed limit:
//! - **Windows:** ONE batch at a time, off the tick, ONE file at a time through `hydrate_placeholder` (its callback is
//!   the paced download), pause and stop read again before each file. A failure backs off: tried again at the next
//!   step run, then +2, +4, +8, … at most every 64 runs, in memory for this engine run.
//! - **Linux:** a `HydrateFile` op (reason [`KEPT_REASON`]) into an empty place; the queue runs it at the limit and
//!   retries it by its own rule.
//! - **macOS:** no fetch of the engine's own, and no `HydrateFile` op (dm-71, dm-72): a kept file's one copy is
//!   Finder's. The item's content policy keeps it there, and this step asks the system for the download of each kept
//!   file whose bytes are not here ([`EngineBridge::ask_finder_for_kept`]), ONE batch at a time off the tick, at a tick
//!   that reached the server and right after a press ([`kept_changed_by_a_press`]). A file asked for backs off as a
//!   failed one does until its bytes are here, so it is asked again after a lost connection and after a restart.

use super::*;
use std::sync::Mutex;
use std::sync::atomic::AtomicI64;

/// How many kept files one step starts beyond the stale pass's own; the rest wait for a later tick.
pub const KEPT_REFETCH_PER_TICK: usize = 8;

/// How many of the rule's rows one step reads: more than it acts on, so files that keep failing (backed off) never
/// hold back the files behind them.
pub const KEPT_REFETCH_READ_PER_TICK: usize = 256;

/// The op's reason, so a kept fetch that meets a change, or whose row moved, is dropped, never retried over it.
pub(super) const KEPT_REASON: &str = "kept_refetch";

/// A kept file to fetch and its place in the sync folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptPlace {
    pub file_id: String,
    pub place: PathBuf,
}

/// What one fetch of a kept file did.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-support")), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeptFetch {
    Done,
    Failed,
    /// Nothing at the place yet (a placeholder not minted): fetched at a later step, not counted as a failure.
    NotThere,
}

/// What one batch did.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-support")), allow(dead_code))]
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct KeptBatch {
    pub fetched: usize,
    pub failed: usize,
    pub not_there: usize,
    /// Pause or stop ended the batch before its last file.
    pub stopped: bool,
}

/// The step's memory for one engine run: whether a batch runs, how many step runs there were, and each failing
/// file's backoff (its failures, and the step run it may be tried again at). Nothing of it is stored.
#[derive(Debug, Default)]
pub struct KeptRefetch {
    running: AtomicBool,
    round: AtomicU64,
    backoff: Mutex<HashMap<String, (u32, u64)>>,
    /// macOS: how far the look at the copies the engine records has come (a row number; [`LOOKED_AT_ALL`]: done), and
    /// whether this look found one Finder does not hold, so it is made again.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-support")), allow(dead_code))]
    looked: AtomicI64,
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-support")), allow(dead_code))]
    missed: AtomicBool,
}

/// macOS: every recorded copy was looked at, and Finder held each.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-support")), allow(dead_code))]
const LOOKED_AT_ALL: i64 = i64::MAX;

/// macOS: how many files one step asks the system for, and how many recorded copies it looks at.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-support")), allow(dead_code))]
const FINDER_ASKS_PER_STEP: usize = 64;

/// macOS: the system refusing this many in a row (Beebeeb is not in Finder, the extension is off) ends the step.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-support")), allow(dead_code))]
const FINDER_REFUSALS: usize = 8;

/// macOS: what asking the system for the folders above a file came to ([`EngineBridge::list_the_way_to`]).
#[cfg(any(target_os = "macos", test, feature = "test-support"))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Default)]
struct WayInFinder {
    /// How many folders hold the file.
    depth: usize,
    /// The system took the request for a folder it was not asked for before in this step.
    listed: bool,
    /// It took every one.
    whole: bool,
    /// A folder it refused was named to it.
    named: bool,
}

/// macOS: a press changed what is kept and the step has not taken it up yet.
static PRESSED: AtomicBool = AtomicBool::new(false);

/// macOS: a press changed what is kept. The runner's next nudge starts the step at once. Also when the folder "Shared with
/// me" came to Finder or left it: Finder's copies went with it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn kept_changed_by_a_press() {
    PRESSED.store(true, Ordering::SeqCst);
}

/// macOS: is there a press the step has not taken up?
#[cfg(target_os = "macos")]
pub(crate) fn press_waits() -> bool {
    PRESSED.load(Ordering::SeqCst)
}

/// A batch is running while this lives; dropped (a panic included), the next step may start one.
#[cfg_attr(not(any(target_os = "windows", target_os = "macos", test, feature = "test-support")), allow(dead_code))]
pub struct RunningGuard(Arc<KeptRefetch>);

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.0.running.store(false, Ordering::SeqCst);
    }
}

/// Step runs skipped after the `failures`-th failure: 0, 1, 3, 7, … at most 63, so a failing file is tried again at
/// runs +1, +2, +4, +8, … and at most every 64 runs.
fn skip(failures: u32) -> u64 {
    (1u64 << failures.saturating_sub(1).min(6)) - 1
}

impl KeptRefetch {
    /// `None` while a batch runs (one at a time: whole-file and direct downloads are paced per transfer).
    #[cfg_attr(not(any(target_os = "windows", target_os = "macos", test, feature = "test-support")), allow(dead_code))]
    pub fn try_start(self: &Arc<Self>) -> Option<RunningGuard> {
        (!self.running.swap(true, Ordering::SeqCst)).then(|| RunningGuard(Arc::clone(self)))
    }

    /// Fetch `batch`, one file at a time; `go_on()` is asked before each file (pause, stop), and `false` ends it. An
    /// attempt counts as done only when the row reads `local` afterwards; anything else backs the file off.
    #[cfg_attr(not(any(target_os = "windows", test, feature = "test-support")), allow(dead_code))]
    pub fn run_batch(
        &self,
        db: &StateDb,
        batch: Vec<KeptPlace>,
        fetch: &dyn Fn(&Path) -> KeptFetch,
        go_on: &dyn Fn() -> bool,
    ) -> KeptBatch {
        let mut done = KeptBatch::default();
        for kept in batch {
            if !go_on() {
                done.stopped = true;
                break;
            }
            match fetch(&kept.place) {
                KeptFetch::NotThere => done.not_there += 1,
                KeptFetch::Done if Self::reads_local(db, &kept.file_id) => {
                    self.lock_backoff().remove(&kept.file_id);
                    done.fetched += 1;
                }
                KeptFetch::Done | KeptFetch::Failed => {
                    self.failed(&kept.file_id);
                    done.failed += 1;
                }
            }
        }
        if done != KeptBatch::default() {
            tracing::info!(
                fetched = done.fetched,
                failed = done.failed,
                not_there = done.not_there,
                stopped = done.stopped,
                "kept files: fetched again"
            );
        }
        done
    }

    #[cfg_attr(not(any(target_os = "windows", test, feature = "test-support")), allow(dead_code))]
    fn reads_local(db: &StateDb, file_id: &str) -> bool {
        db.get_file(file_id)
            .ok()
            .flatten()
            .is_some_and(|row| row.status == FileStatus::Local)
    }

    /// One more failure: the file waits [`skip`] step runs.
    fn failed(&self, file_id: &str) {
        let round = self.round.load(Ordering::SeqCst);
        let mut backoff = self.lock_backoff();
        let entry = backoff.entry(file_id.to_string()).or_insert((0, 0));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = round + 1 + skip(entry.0);
    }

    /// A file `depth` folders down that Finder learns of one folder per step: its first `depth` tries follow each other.
    #[cfg(any(target_os = "macos", test, feature = "test-support"))]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn soon(&self, file_id: &str, depth: usize) {
        let round = self.round.load(Ordering::SeqCst);
        if let Some((failures, next)) = self.lock_backoff().get_mut(file_id)
            && *failures as usize <= depth
        {
            *next = round + 1;
        }
    }

    fn lock_backoff(&self) -> std::sync::MutexGuard<'_, HashMap<String, (u32, u64)>> {
        self.backoff.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl EngineBridge {
    /// One step run's kept files: `extra` first (the stale pass's kept files, already capped by its own pass), then at
    /// most [`KEPT_REFETCH_PER_TICK`] of the rule's rows that are not backed off, by file id once each.
    pub fn kept_refetch_plan(
        &self,
        sync_root: &Path,
        state: &KeptRefetch,
        extra: Vec<KeptPlace>,
    ) -> Result<Vec<KeptPlace>, EngineError> {
        let round = state.round.fetch_add(1, Ordering::SeqCst) + 1;
        let mut plan: Vec<KeptPlace> = Vec::new();
        for kept in extra {
            if !plan.iter().any(|planned| planned.file_id == kept.file_id) {
                plan.push(kept);
            }
        }
        let rows = self
            .db
            .kept_files_to_fetch(KEPT_REFETCH_READ_PER_TICK, cfg!(target_os = "windows"))?;
        let backoff = state.lock_backoff();
        let mut new = 0;
        for row in rows {
            if new == KEPT_REFETCH_PER_TICK {
                break;
            }
            let backed_off = backoff.get(&row.file_id).is_some_and(|(_, next)| *next > round);
            if backed_off || plan.iter().any(|planned| planned.file_id == row.file_id) {
                continue;
            }
            let Some(place) = entry_place(&self.db, sync_root, &row.file_id, &row.path) else {
                continue;
            };
            plan.push(KeptPlace {
                file_id: row.file_id,
                place,
            });
            new += 1;
        }
        Ok(plan)
    }

    /// macOS: what one step does for the kept files. Items that came into a kept folder or left one are settled and
    /// Finder is told; then the system is asked for each kept file whose bytes are not here, at most
    /// [`FINDER_ASKS_PER_STEP`]: the ones the engine holds no copy of first (a file the person marked before the files
    /// of a kept folder), then the ones Finder let go of. `pressed`:
    /// a person just asked, so nothing is backed off and every copy is looked at again. `go_on()` is asked before each
    /// file. Returns how many downloads the system took. Blocks (the database, the system): a worker's.
    #[cfg(any(target_os = "macos", test, feature = "test-support"))]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(super) fn ask_finder_for_kept(
        &self,
        state: &KeptRefetch,
        pressed: bool,
        go_on: &dyn Fn() -> bool,
    ) -> Result<usize, EngineError> {
        use crate::file_provider_port as finder;
        if !self.db.settle_inherited_pins()?.is_empty() {
            finder::tell_finder_of_kept(Vec::new());
        }
        let round = state.round.fetch_add(1, Ordering::SeqCst) + 1;
        if pressed {
            state.lock_backoff().clear();
            state.looked.store(0, Ordering::SeqCst);
        }
        let waits = {
            let mut backoff = state.lock_backoff();
            // A file whose time came and that was not asked again is here, or not kept any more.
            backoff.retain(|_, (_, next)| next.saturating_add(64) > round);
            backoff.clone()
        };
        let backed_off = |id: &str| waits.get(id).is_some_and(|(_, next)| *next > round);
        // A backup's own hidden file is never in Finder.
        let backups = crate::backup_protect::BackupsTree::read(&self.db);
        let mut ask: Vec<String> = self
            .db
            .kept_files_for_finder(waits.len() + KEPT_REFETCH_READ_PER_TICK)?
            .into_iter()
            .filter(|row| !backed_off(&row.file_id) && !backups.is_hidden(&row.path))
            .take(FINDER_ASKS_PER_STEP)
            .map(|row| row.file_id)
            .collect();
        let from = state.looked.load(Ordering::SeqCst);
        if from != LOOKED_AT_ALL {
            let held = self.db.kept_files_held_after(from, FINDER_ASKS_PER_STEP)?;
            let last_rows = held.len() < FINDER_ASKS_PER_STEP;
            for (at, row) in held {
                if !go_on() {
                    return Ok(0);
                }
                if !backups.is_hidden(&row.path) && !finder::finder_holds_the_bytes(&row.file_id) {
                    state.missed.store(true, Ordering::SeqCst);
                    if !backed_off(&row.file_id) {
                        ask.push(row.file_id);
                    }
                }
                state.looked.store(at, Ordering::SeqCst);
            }
            if last_rows {
                let again = state.missed.swap(false, Ordering::SeqCst);
                state.looked.store(if again { 0 } else { LOOKED_AT_ALL }, Ordering::SeqCst);
            }
        }
        let (mut taken, mut refused, mut in_a_row) = (0usize, 0usize, 0usize);
        let mut unknown = false;
        let mut folders = HashMap::new();
        for id in &ask {
            if !go_on() || in_a_row == FINDER_REFUSALS {
                break;
            }
            // Not done until its bytes are here: asked again at a later step.
            state.failed(id);
            let first = !waits.contains_key(id);
            let mut took = finder::request_download(id);
            if !took {
                // Finder may not know the item yet: it knows only what is in a folder it has listed.
                let way = self.list_the_way_to(id, first, &mut folders, go_on)?;
                unknown |= way.named;
                took = way.whole && finder::request_download(id);
                if way.listed {
                    // The system answers, and lists a folder in its own time: the next level follows at the next step.
                    in_a_row = 0;
                    state.soon(id, way.depth);
                }
            }
            if took {
                (taken, in_a_row) = (taken + 1, 0);
                continue;
            }
            (refused, in_a_row) = (refused + 1, in_a_row + 1);
            if first {
                self.db
                    .record_file_change(id, crate::state_db::FpChangeKind::Kept, None)?;
                unknown = true;
            }
        }
        if unknown {
            finder::tell_finder_of_kept(Vec::new());
        }
        if taken + refused > 0 {
            tracing::info!(taken, refused, "kept files: the system was asked to download them");
        }
        Ok(taken)
    }

    /// macOS: asks the system to list the folders that hold the file `id`, from the top down (the system's request for a
    /// folder brings in one level of it, and no bytes). It stops at the first folder the system refuses, which is named
    /// to Finder when `name`. `asked`: this step's folders and their answers, so each is asked once.
    #[cfg(any(target_os = "macos", test, feature = "test-support"))]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn list_the_way_to(
        &self,
        id: &str,
        name: bool,
        asked: &mut HashMap<String, bool>,
        go_on: &dyn Fn() -> bool,
    ) -> Result<WayInFinder, EngineError> {
        let parent_of = |id: &str| self.db.get_file(id).map(|row| row.and_then(|row| row.parent_id));
        let mut folders: Vec<String> = Vec::new();
        let mut at = parent_of(id)?;
        // A folder met twice is a loop: it ends there.
        while let Some(folder) = at.filter(|folder| !folders.contains(folder)) {
            at = parent_of(&folder)?;
            folders.push(folder);
        }
        // What another person shares hangs under the folder "Shared with me": last here, so asked for first. Finder
        // knows nothing in it before it has listed it.
        if self.db.get_file_contract_state(id)?.is_some_and(|contract| contract.is_shared()) {
            folders.push(crate::state_db::fp_shared::FP_SHARED_WITH_ME.to_string());
        }
        let mut way = WayInFinder {
            depth: folders.len(),
            ..Default::default()
        };
        for folder in folders.into_iter().rev() {
            if !go_on() {
                return Ok(way);
            }
            let known = asked.get(&folder).copied();
            let took = known.unwrap_or_else(|| crate::file_provider_port::request_download(&folder));
            way.listed |= took && known.is_none();
            if !took && name && known.is_none() {
                self.db
                    .record_file_change(&folder, crate::state_db::FpChangeKind::Kept, None)?;
                way.named = true;
            }
            asked.insert(folder, took);
            if !took {
                return Ok(way);
            }
        }
        way.whole = way.depth > 0;
        Ok(way)
    }

    /// Linux: queue a fetch (`HydrateFile`, reason [`KEPT_REASON`]) for each kept file the plan names whose place holds
    /// nothing at all. Anything there (an empty file is the person's too), or a place that cannot be read, is skipped
    /// and backed off, so it never holds back the files behind it. It never downloads. Returns how many it queued.
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    pub fn queue_kept_fetches(&self, sync_root: &Path, state: &KeptRefetch) -> Result<usize, EngineError> {
        // Dm-72: where the system's own fetch brings a kept file's bytes (a Mac), none is queued here.
        if kept_bytes_come_by_the_systems_fetch() {
            return Ok(0);
        }
        let mut queued = 0;
        for kept in self.kept_refetch_plan(sync_root, state, Vec::new())? {
            let empty =
                matches!(std::fs::symlink_metadata(&kept.place), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
            let Some(entry) = self.db.get_file(&kept.file_id)?.filter(|_| empty) else {
                state.failed(&kept.file_id);
                continue;
            };
            self.enqueue_hydrate_operation(&entry, now_secs(), KEPT_REASON)?;
            queued += 1;
        }
        if queued > 0 {
            tracing::info!(queued, "kept files: fetches queued");
        }
        Ok(queued)
    }
}

/// Windows: the fetch of one kept file, `hydrate_placeholder` (it blocks until the bytes are on disk, through the
/// paced callback, and never writes over bytes on disk).
#[cfg(target_os = "windows")]
pub(crate) fn fetch_kept_placeholder(place: &Path) -> KeptFetch {
    if std::fs::symlink_metadata(place).is_err() {
        return KeptFetch::NotThere;
    }
    match crate::windows_cf::placeholders::hydrate_placeholder(place) {
        Ok(()) => KeptFetch::Done,
        Err(error) => {
            tracing::warn!(%error, "a kept file was not fetched again; a later tick tries again");
            KeptFetch::Failed
        }
    }
}

/// Windows, the tick's step: start ONE batch off the tick unless one runs. It plans with the stale pass's kept files
/// first and fetches one file at a time while sync is not paused and the engine not stopping. Not awaited: the
/// thread is detached, as the pin sweep's is; an in-flight fetch ends when the callbacks are revoked at stop.
#[cfg(target_os = "windows")]
pub(crate) fn spawn_kept_batch(
    bridge: Arc<EngineBridge>,
    sync_root: PathBuf,
    state: Arc<KeptRefetch>,
    extra: Vec<KeptPlace>,
    sync_paused: Arc<AtomicBool>,
) {
    let Some(running) = state.try_start() else {
        return;
    };
    drop(tokio::task::spawn_blocking(move || {
        let _running = running;
        let plan = match bridge.kept_refetch_plan(&sync_root, &state, extra) {
            Ok(plan) => plan,
            Err(error) => return tracing::warn!(%error, "kept files: the plan did not complete; next tick retries"),
        };
        let go_on = || !sync_paused.load(Ordering::Relaxed) && !bridge.is_stopping();
        state.run_batch(&bridge.db, plan, &fetch_kept_placeholder, &go_on);
    }));
}

/// macOS: start ONE step off the tick unless one runs ([`EngineBridge::ask_finder_for_kept`]). Not awaited. A press that
/// comes while it runs ends the batch and starts the next.
#[cfg(target_os = "macos")]
pub(crate) fn spawn_finder_step(bridge: Arc<EngineBridge>, state: Arc<KeptRefetch>, sync_paused: Arc<AtomicBool>) {
    let Some(running) = state.try_start() else {
        return;
    };
    drop(tokio::task::spawn_blocking(move || {
        let _running = running;
        let may_run = || !sync_paused.load(Ordering::Relaxed) && !bridge.is_stopping();
        loop {
            let pressed = PRESSED.swap(false, Ordering::SeqCst);
            if let Err(error) = bridge.ask_finder_for_kept(&state, pressed, &|| may_run() && !press_waits()) {
                tracing::warn!(%error, "kept files: the step did not complete; next tick retries");
                return;
            }
            if !press_waits() || !may_run() {
                return;
            }
        }
    }));
}

/// Linux, the tick's step: queue this tick's kept fetches off the async workers (the plan reads the database and
/// each place); this tick's queue step runs them.
#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
pub(crate) async fn queue_kept_step(bridge: &Arc<EngineBridge>, sync_root: &Path, state: &Arc<KeptRefetch>) {
    let (bridge, sync_root, state) = (Arc::clone(bridge), sync_root.to_path_buf(), Arc::clone(state));
    match tokio::task::spawn_blocking(move || bridge.queue_kept_fetches(&sync_root, &state)).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => tracing::warn!(%error, "kept files: the step did not complete; next tick retries"),
        Err(error) => tracing::warn!(%error, "kept files: the step panicked; next tick retries"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// The status a failed fetch leaves on a row the plan selects again: Windows `error` (R1). Elsewhere the batch
    /// does not run in production and the plan never selects `error`, so the row stays `cloud_only`.
    const FAILED: FileStatus = if cfg!(target_os = "windows") {
        FileStatus::Error
    } else {
        FileStatus::CloudOnly
    };

    fn bridge() -> (tempfile::TempDir, EngineBridge) {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(StateDb::open(dir.path().join("state.db")).unwrap());
        let api = Arc::new(ApiClient::new(
            "https://api.beebeeb.io".into(),
            "token".into(),
            [7u8; 32],
        ));
        (dir, EngineBridge::new(&crate::identity::TEST, db, api))
    }

    /// A kept (own pin) cloud-only file `<id>.txt`.
    fn kept(bridge: &EngineBridge, id: &str) {
        let entry = FileEntry {
            file_id: id.into(),
            path: format!("{id}.txt"),
            status: FileStatus::CloudOnly,
            size_bytes: 10,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: ItemKind::File,
        };
        bridge
            .db
            .upsert_file_with_contract(&entry, |contract| contract.item_kind = ItemKind::File)
            .unwrap();
        bridge.db.set_recursive_pin(id, true, 1).unwrap();
    }

    fn ids(plan: &[KeptPlace]) -> Vec<String> {
        plan.iter().map(|kept| kept.file_id.clone()).collect()
    }

    fn id_of(place: &Path) -> String {
        place.file_stem().unwrap().to_string_lossy().into_owned()
    }

    /// Runs `rounds` step runs with `fetch` (given the round and the file id); returns each file's attempted rounds.
    fn run_rounds(
        bridge: &EngineBridge,
        root: &Path,
        rounds: u64,
        fetch: impl Fn(&str) -> KeptFetch,
    ) -> HashMap<String, Vec<u64>> {
        let state = KeptRefetch::default();
        let attempts = RefCell::new(HashMap::<String, Vec<u64>>::new());
        let round = Cell::new(0);
        for r in 1..=rounds {
            round.set(r);
            let plan = bridge.kept_refetch_plan(root, &state, Vec::new()).unwrap();
            let fake = |place: &Path| {
                let id = id_of(place);
                attempts.borrow_mut().entry(id.clone()).or_default().push(round.get());
                fetch(&id)
            };
            state.run_batch(&bridge.db, plan, &fake, &|| true);
        }
        attempts.into_inner()
    }

    /// S6 R3: a step starts at most the cap of the rule's files; the stale pass's kept files come first, once, and do
    /// not count against it.
    #[test]
    fn s6_kept_a_tick_starts_at_most_the_cap() {
        let (dir, bridge) = bridge();
        for n in 0..20 {
            kept(&bridge, &format!("k{n:02}"));
        }
        let plan = bridge
            .kept_refetch_plan(dir.path(), &KeptRefetch::default(), Vec::new())
            .unwrap();
        let extra = KeptPlace {
            file_id: "k05".into(),
            place: dir.path().join("k05.txt"),
        };
        let with_extra = bridge
            .kept_refetch_plan(dir.path(), &KeptRefetch::default(), vec![extra.clone(), extra.clone()])
            .unwrap();
        println!(
            "s6 kept cap: {} planned; with a stale extra {:?}",
            plan.len(),
            ids(&with_extra)
        );
        assert_eq!(plan.len(), KEPT_REFETCH_PER_TICK, "at most the cap");
        assert_eq!(plan[0].place, dir.path().join("k00.txt"), "the file's place");
        assert_eq!(with_extra.len(), KEPT_REFETCH_PER_TICK + 1, "the extra beside the cap");
        assert_eq!(with_extra[0], extra, "the extra first");
        assert_eq!(ids(&with_extra).iter().filter(|id| *id == "k05").count(), 1, "once");
    }

    /// Dm-72: by the Mac rule (the system's fetch brings a kept file's bytes) the step queues no fetch of its own.
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    #[test]
    fn dm72_kept_by_the_mac_rule_the_step_queues_no_engine_fetch() {
        let (dir, bridge) = bridge();
        kept(&bridge, "a");
        system_fetch_for_test(true);
        let on_a_mac = bridge.queue_kept_fetches(dir.path(), &KeptRefetch::default());
        system_fetch_for_test(false);
        assert_eq!(on_a_mac.unwrap(), 0, "nothing queued");
        assert!(bridge.db.list_operations_for_file("a").unwrap().is_empty());
        let elsewhere = bridge.queue_kept_fetches(dir.path(), &KeptRefetch::default());
        assert_eq!(elsewhere.unwrap(), 1, "Linux keeps its queued fetch");
    }

    /// S6 R6: a file whose fetch failed once is fetched at the next step run; a fetch that lands clears its backoff.
    #[test]
    fn s6_kept_fails_once_then_the_next_tick_fetches_it() {
        let (dir, bridge) = bridge();
        kept(&bridge, "a");
        let state = KeptRefetch::default();
        let first = bridge.kept_refetch_plan(dir.path(), &state, Vec::new()).unwrap();
        let failing = |_: &Path| {
            bridge.db.set_status("a", FAILED).unwrap();
            KeptFetch::Failed
        };
        let one = state.run_batch(&bridge.db, first, &failing, &|| true);
        let second = bridge.kept_refetch_plan(dir.path(), &state, Vec::new()).unwrap();
        println!("s6 kept retry: round 1 {one:?}, round 2 plans {:?}", ids(&second));
        assert_eq!(one.failed, 1);
        assert_eq!(ids(&second), ["a"], "the next step run fetches it again");
        let landing = |_: &Path| {
            bridge.db.set_status("a", FileStatus::Local).unwrap();
            KeptFetch::Done
        };
        let two = state.run_batch(&bridge.db, second, &landing, &|| true);
        assert_eq!(two.fetched, 1);
        assert!(
            state.lock_backoff().is_empty(),
            "a fetch that landed clears the backoff"
        );
    }

    /// S6 R6: files that keep failing back off (runs 1, 2, 4, 8, 16), and never hold back the file behind them.
    #[test]
    fn s6_kept_repeated_failures_back_off_and_never_starve_the_rest() {
        let (dir, bridge) = bridge();
        for n in 0..8 {
            kept(&bridge, &format!("bad{n}"));
        }
        kept(&bridge, "good");
        let attempts = run_rounds(&bridge, dir.path(), 20, |id| {
            if id == "good" {
                bridge.db.set_status(id, FileStatus::Local).unwrap();
                KeptFetch::Done
            } else {
                bridge.db.set_status(id, FAILED).unwrap();
                KeptFetch::Failed
            }
        });
        println!(
            "s6 kept backoff: bad0 {:?}, good {:?}",
            attempts.get("bad0"),
            attempts.get("good")
        );
        for n in 0..8 {
            assert_eq!(attempts[&format!("bad{n}")], [1, 2, 4, 8, 16], "bad{n} backs off");
        }
        assert_eq!(attempts["good"], [3], "the good file is fetched by run 3, once");
    }

    /// S6 R6: an attempt counts only when the row reads `local` afterwards; a place not there yet is no failure.
    #[test]
    fn s6_kept_an_attempt_counts_only_when_the_row_reads_local() {
        let (dir, bridge) = bridge();
        kept(&bridge, "stuck");
        kept(&bridge, "absent");
        let attempts = run_rounds(&bridge, dir.path(), 4, |id| {
            if id == "stuck" {
                bridge.db.set_status(id, FAILED).unwrap();
                KeptFetch::Done
            } else {
                KeptFetch::NotThere
            }
        });
        println!(
            "s6 kept counts: stuck {:?}, absent {:?}",
            attempts["stuck"], attempts["absent"]
        );
        assert_eq!(
            attempts["stuck"],
            [1, 2, 4],
            "`Done` with the row not local backs off like a failure"
        );
        assert_eq!(
            attempts["absent"],
            [1, 2, 3, 4],
            "not there: planned again at the next run"
        );
    }

    /// S6 R2 / L3: pause or stop, read before each file, ends the batch; the file being fetched finishes.
    #[test]
    fn s6_kept_the_batch_stops_at_pause_or_stop() {
        let (dir, bridge) = bridge();
        let batch: Vec<KeptPlace> = ["a", "b", "c"]
            .iter()
            .map(|id| KeptPlace {
                file_id: id.to_string(),
                place: dir.path().join(format!("{id}.txt")),
            })
            .collect();
        let fetches = Cell::new(0);
        let fetch = |_: &Path| {
            fetches.set(fetches.get() + 1);
            KeptFetch::NotThere
        };
        let done = KeptRefetch::default().run_batch(&bridge.db, batch, &fetch, &|| fetches.get() == 0);
        println!("s6 kept pause: {} fetches, {done:?}", fetches.get());
        assert_eq!(fetches.get(), 1, "paused after the first file");
        assert!(done.stopped);
    }

    /// macOS: the system is asked for each kept file that is not here, again only when its backoff says so, at once after
    /// a press, after a restart too, and never once it is here.
    #[test]
    fn on_a_mac_the_system_is_asked_for_each_kept_file_until_it_is_here() {
        use crate::file_provider_port::{FinderCopiesPort, with_finder_copies};
        let (dir, bridge) = bridge();
        kept(&bridge, "a");
        kept(&bridge, "b");
        let port = Arc::new(FinderCopiesPort::default());
        with_finder_copies(port.clone(), || {
            let state = KeptRefetch::default();
            let step = |state: &KeptRefetch, pressed| bridge.ask_finder_for_kept(state, pressed, &|| true).unwrap();
            assert_eq!(step(&state, false), 2);
            assert_eq!(port.requested(), ["a", "b"]);
            assert_eq!(step(&state, false), 2, "still not here: asked at the next step");
            assert_eq!(step(&state, false), 0, "then it waits longer");
            assert_eq!(step(&state, true), 2, "a press asks at once");
            // "a" landed: Finder holds its bytes and the engine's record says so.
            let copy = dir.path().join("a.txt");
            std::fs::write(&copy, b"0123456789").unwrap();
            port.put("a", &copy);
            bridge.db.set_status("a", FileStatus::Local).unwrap();
            let before = port.requested().len();
            assert_eq!(step(&KeptRefetch::default(), false), 1, "after a restart: only what is not here");
            assert_eq!(port.requested()[before..], ["b".to_string()]);
        });
    }

    /// macOS: a file marked after a kept folder with more files than one step asks for is in the first step.
    #[test]
    fn on_a_mac_a_marked_file_does_not_wait_behind_a_big_folder() {
        use crate::file_provider_port::{FinderCopiesPort, with_finder_copies};
        let (_dir, bridge) = bridge();
        let put = |id: &str, path: &str, parent: Option<&str>, kind: ItemKind| {
            let entry = FileEntry {
                file_id: id.into(),
                path: path.into(),
                status: FileStatus::CloudOnly,
                size_bytes: 10,
                modified_at: 1,
                content_hash: None,
                remote_updated_at: 1,
                parent_id: parent.map(str::to_string),
                item_kind: kind.clone(),
            };
            bridge
                .db
                .upsert_file_with_contract(&entry, |contract| {
                    contract.item_kind = kind;
                    contract.parent_id = parent.map(str::to_string);
                })
                .unwrap();
        };
        put("d", "D", None, ItemKind::Folder);
        for n in 0..FINDER_ASKS_PER_STEP + 6 {
            put(&format!("in-{n:03}"), &format!("D/{n:03}.txt"), Some("d"), ItemKind::File);
        }
        bridge.db.set_recursive_pin("d", true, 1).unwrap();
        kept(&bridge, "marked");
        let port = Arc::new(FinderCopiesPort::default());
        with_finder_copies(port.clone(), || {
            let state = KeptRefetch::default();
            let taken = bridge.ask_finder_for_kept(&state, false, &|| true).unwrap();
            assert_eq!(taken, FINDER_ASKS_PER_STEP);
            assert_eq!(port.requested()[..2], ["marked".to_string(), "in-000".to_string()]);
        });
    }

    /// macOS: a kept file the engine records a copy of and Finder let go is asked for too; paused, nothing is.
    #[test]
    fn on_a_mac_a_copy_finder_let_go_is_asked_for_and_nothing_while_paused() {
        use crate::file_provider_port::{FinderCopiesPort, with_finder_copies};
        let (_dir, bridge) = bridge();
        kept(&bridge, "gone");
        bridge.db.set_status("gone", FileStatus::Local).unwrap();
        kept(&bridge, "cloud");
        let port = Arc::new(FinderCopiesPort::default());
        with_finder_copies(port.clone(), || {
            let state = KeptRefetch::default();
            assert_eq!(bridge.ask_finder_for_kept(&state, true, &|| false).unwrap(), 0);
            assert!(port.requested().is_empty(), "paused");
            assert_eq!(bridge.ask_finder_for_kept(&state, true, &|| true).unwrap(), 2);
            assert_eq!(port.requested(), ["cloud", "gone"]);
        });
    }

    /// macOS: a file deep in folders nobody opened: the system refuses an item it does not know, so the folders above it
    /// are listed from the top down, one more each step, and then the file is taken.
    #[test]
    fn on_a_mac_the_folders_above_a_refused_file_are_listed_from_the_top_down() {
        use crate::file_provider_port::*;
        /// Knows the top level and what is in a folder it was asked for, from the next step on.
        #[derive(Default)]
        struct Unopened {
            known: Mutex<Vec<String>>,
            listed: Mutex<Vec<String>>,
            asked: Mutex<Vec<String>>,
        }
        impl FileProviderPort for Unopened {
            fn signal_working_set(
                &self,
            ) -> Result<WorkingSetSignalOutcome, crate::finder_setup::error::FpError> {
                Ok(WorkingSetSignalOutcome::Delivered)
            }
            fn request_download(&self, item_id: &str) -> bool {
                self.asked.lock().unwrap().push(item_id.into());
                let known = self.known.lock().unwrap().iter().any(|id| id == item_id);
                if known {
                    self.listed.lock().unwrap().push(item_id.into());
                }
                known
            }
        }
        let (_dir, bridge) = bridge();
        for (id, path, parent, kind) in [
            ("top", "Top", None, ItemKind::Folder),
            ("sub", "Top/Sub", Some("top"), ItemKind::Folder),
            ("f", "Top/Sub/f.txt", Some("sub"), ItemKind::File),
        ] {
            let entry = FileEntry {
                file_id: id.into(),
                path: path.into(),
                status: FileStatus::CloudOnly,
                size_bytes: 10,
                modified_at: 1,
                content_hash: None,
                remote_updated_at: 1,
                parent_id: parent.map(str::to_string),
                item_kind: kind,
            };
            bridge
                .db
                .upsert_file_with_contract(&entry, |contract| {
                    contract.item_kind = entry.item_kind.clone();
                    contract.parent_id = entry.parent_id.clone();
                })
                .unwrap();
        }
        bridge.db.set_recursive_pin("f", true, 1).unwrap();
        let port = Arc::new(Unopened::default());
        port.known.lock().unwrap().push("top".into());
        with_finder_copies(Default::default(), || {
            with_port(port.clone(), || {
                let state = KeptRefetch::default();
                let step = || {
                    let taken = bridge.ask_finder_for_kept(&state, false, &|| true).unwrap();
                    // The system lists the folders it took once the step is over.
                    for folder in port.listed.lock().unwrap().drain(..) {
                        let child = if folder == "top" { "sub" } else { "f" };
                        port.known.lock().unwrap().push(child.into());
                    }
                    (taken, std::mem::take(&mut *port.asked.lock().unwrap()))
                };
                let of = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
                assert_eq!(step(), (0, of(&["f", "top", "sub"])), "refused at the folder it does not know yet");
                assert_eq!(step(), (0, of(&["f", "top", "sub", "f"])), "the next step, one folder further");
                let mut steps = 0;
                while step().0 == 0 {
                    steps += 1;
                    assert!(steps < 4, "the file is taken");
                }
            });
        });
    }

    /// macOS: the way to a file another person shares begins with the folder "Shared with me"; to one shared by itself it
    /// is that folder alone, and the file is asked for again at once.
    #[test]
    fn on_a_mac_the_way_to_a_shared_file_begins_with_the_folder_shared_with_me() {
        use crate::file_provider_port::*;
        use crate::state_db::{Namespace, fp_shared::FP_SHARED_WITH_ME};
        /// Takes the request for the folder "Shared with me" and for nothing else.
        #[derive(Default)]
        struct OnlyTheFolder(Mutex<Vec<String>>);
        impl FileProviderPort for OnlyTheFolder {
            fn signal_working_set(
                &self,
            ) -> Result<WorkingSetSignalOutcome, crate::finder_setup::error::FpError> {
                Ok(WorkingSetSignalOutcome::Delivered)
            }
            fn request_download(&self, item_id: &str) -> bool {
                self.0.lock().unwrap().push(item_id.into());
                item_id == FP_SHARED_WITH_ME
            }
        }
        let asked_for = |kept: &str| {
            let (_dir, bridge) = bridge();
            for (id, path, parent, kind) in [
                ("share", "Shared with me/Notes", None, ItemKind::Folder),
                ("in", "Shared with me/Notes/in.txt", Some("share"), ItemKind::File),
                ("alone", "Shared with me/alone.txt", None, ItemKind::File),
            ] {
                let entry = FileEntry {
                    file_id: id.into(),
                    path: path.into(),
                    status: FileStatus::CloudOnly,
                    size_bytes: 10,
                    modified_at: 1,
                    content_hash: None,
                    remote_updated_at: 1,
                    parent_id: parent.map(str::to_string),
                    item_kind: kind,
                };
                bridge
                    .db
                    .upsert_file_with_contract(&entry, |contract| {
                        contract.item_kind = entry.item_kind.clone();
                        contract.parent_id = entry.parent_id.clone();
                        contract.namespace = Namespace::SharedWithMe;
                    })
                    .unwrap();
            }
            assert!(bridge.db.settle_fp_shared(true).unwrap());
            bridge.db.set_recursive_pin(kept, true, 1).unwrap();
            let port = Arc::new(OnlyTheFolder::default());
            with_finder_copies(Default::default(), || {
                with_port(port.clone(), || {
                    let state = KeptRefetch::default();
                    assert_eq!(bridge.ask_finder_for_kept(&state, false, &|| true).unwrap(), 0);
                });
            });
            port.0.lock().unwrap().clone()
        };
        assert_eq!(asked_for("in"), ["in", FP_SHARED_WITH_ME, "share"]);
        assert_eq!(asked_for("alone"), ["alone", FP_SHARED_WITH_ME, "alone"]);
    }

    /// macOS: a keep and its release each tell Finder at once, and neither queues a fetch of the engine's own.
    #[test]
    fn on_a_mac_a_keep_and_its_release_tell_finder_at_once() {
        use crate::file_provider_port::{BusyGatePort, FinderCopiesPort, with_finder_copies, with_port};
        let (dir, bridge) = bridge();
        kept(&bridge, "a");
        let port = Arc::new(FinderCopiesPort::default());
        system_fetch_for_test(true);
        with_finder_copies(port.clone(), || {
            bridge.set_recursive_pin(dir.path(), "a", false).unwrap();
            assert_eq!(port.signals(), 1);
            let kept = bridge.set_recursive_pin(dir.path(), "a", true).unwrap();
            assert_eq!((port.signals(), kept.hydrate_operations), (2, 0));
            // Finder is busy: the change stands, and the telling was tried (it is owed to the next tick).
            let busy = Arc::new(BusyGatePort::default());
            with_port(busy.clone(), || bridge.set_recursive_pin(dir.path(), "a", false).unwrap());
            assert!(busy.asked() > 0);
        });
        system_fetch_for_test(false);
        assert!(bridge.db.kept_rows().unwrap().is_empty());
    }

    /// S6 R5: one batch at a time; the guard frees the next one when dropped, after a panic too.
    #[test]
    fn s6_kept_one_batch_at_a_time() {
        let state = Arc::new(KeptRefetch::default());
        let running = state.try_start();
        assert!(running.is_some(), "the first batch starts");
        assert!(state.try_start().is_none(), "none while it runs");
        drop(running);
        assert!(state.try_start().is_some(), "the next one after it ended");
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _running = state.try_start().unwrap();
            panic!("s6: a batch panicked");
        }));
        assert!(panicked.is_err());
        assert!(state.try_start().is_some(), "and after one panicked");
    }
}
