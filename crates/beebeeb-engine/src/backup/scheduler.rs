//! LD-0113 Task D4: when the backup passes run. It replaces the old mirror (task 0797), which copied the known
//! folders into the sync root; a pass reads each folder in place and queues uploads into `Backups/<device>`.
//!
//! - A full pass of every folder that is on, every [`FULL_PASS_EVERY`].
//! - A pass soon after a change: a file-system watcher on each source marks it changed, and the next tick once the
//!   folder has been quiet for the debounce runs the pass.
//! - One pass at a time (the runner's tick waits for it, as it did for the mirror). Uploads run in the normal queue.
//!
//! Logs carry counts and categories, never paths or names.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use beebeeb_backup::PassReport;
use beebeeb_core::backup::{PassBudget, SkipReason, normalize_key};
use beebeeb_types::backup::Category;

use crate::engine_bridge::EngineBridge;

/// A full pass of every folder that is on.
pub const FULL_PASS_EVERY: Duration = Duration::from_secs(10 * 60);
/// A check that failed (no connection) is tried again after this.
const CHECK_RETRY: Duration = Duration::from_secs(60);
/// How long a source must be quiet after a change before its pass runs.
pub const DEBOUNCE: Duration = Duration::from_secs(5);
/// What one pass of one folder may queue (core plans a prefix in key order; the next pass takes the rest).
/// Every pass reads the whole folder, so the number of files decides how often that happens: with 2,000 a first backup
/// of 300,000 files takes 150 passes. The bytes keep a pass of large files short.
pub const PASS_BUDGET: PassBudget = PassBudget {
    max_uploads: 2_000,
    max_bytes: 4 << 30,
};

/// Which sign-in the two flags below belong to: moved on whenever sync stops (a stop, a lock, a sign-out), so a flag
/// stamped with an earlier value belongs to no one now and reads as not set.
static FLAGS_EPOCH: AtomicU64 = AtomicU64::new(1);
/// A pass is being prepared or run now: the epoch it began in (0: none). Cleared when it ends however it ends.
static PASS_RUNNING: AtomicU64 = AtomicU64::new(0);
/// "Back up now" was asked: the epoch it was asked in (0: none). The next tick runs a pass of every folder that is on,
/// without waiting for the cadence.
static RUN_NOW: AtomicU64 = AtomicU64::new(0);

fn epoch() -> u64 {
    FLAGS_EPOCH.load(Ordering::SeqCst)
}

/// Sync stopped (a stop, a lock, a sign-out): no pass is running and none is asked for, for whoever signs in next.
pub fn clear_pass_flags() {
    FLAGS_EPOCH.fetch_add(1, Ordering::SeqCst);
    // RE3-a: the kept listings belong to the sign-in that ended.
    super::tree_cache::clear();
    PASS_RUNNING.store(0, Ordering::SeqCst);
    RUN_NOW.store(0, Ordering::SeqCst);
    super::nothing_unanswered();
}

/// Holds [`PASS_RUNNING`] while a pass runs; cleared on drop, so a pass that ends early or is cancelled never leaves
/// the card saying "Backing up".
struct RunningGuard(u64);

impl RunningGuard {
    fn start() -> Self {
        let stamp = epoch();
        PASS_RUNNING.store(stamp, Ordering::SeqCst);
        Self(stamp)
    }
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        // Only this pass's own flag: a later sign-in's pass keeps its own.
        let _ = PASS_RUNNING.compare_exchange(self.0, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// Whether the runner is passing the backed-up folders now.
pub fn pass_running() -> bool {
    PASS_RUNNING.load(Ordering::SeqCst) == epoch()
}

/// Ask the runner for a pass of every folder that is on at its next tick ("Back up now"). The runner honours it in
/// [`BackupScheduler::due`]; with no folder on, or no runner, the ask is dropped at the next tick, never kept; a stop
/// or a sign-out drops it too ([`clear_pass_flags`]).
pub fn request_pass_now() {
    RUN_NOW.store(epoch(), Ordering::SeqCst);
}

/// Whether a "run now" is waiting for the runner's next tick.
pub fn pass_requested() -> bool {
    RUN_NOW.load(Ordering::SeqCst) == epoch()
}

/// The files a pass found and left for the next one. 0: every file it found is backed up, queued, or on the list of
/// what could not be backed up.
fn left_of(pass: &PassReport) -> u64 {
    (pass.deferred + pass.deferred_unknown) as u64
}

/// One folder this device backs up now and where it is read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupSource {
    pub category: Category,
    pub path: PathBuf,
}

/// What one tick did.
#[derive(Debug, Default)]
pub struct TickReport {
    /// The categories passed, with what each pass reported (or why it could not run).
    pub passes: Vec<(Category, Result<PassReport, String>)>,
    /// LD-0139: the notice check failed, so no pass ran (the card says "Couldn't check — will retry.").
    pub check_failed: bool,
}

pub struct BackupScheduler {
    debounce: Duration,
    last_full: Option<Instant>,
    /// Beebeeb could not be asked for the notices or the layout: when a pass is tried again.
    retry_at: Option<Instant>,
    /// When a watched source last changed, until a pass takes it.
    changed: Arc<Mutex<Option<Instant>>>,
    watcher: Option<notify::RecommendedWatcher>,
    watched: Vec<PathBuf>,
    /// LD-0139: the stopped backups' switches were reconciled since this scheduler started.
    reconciled: bool,
    /// fd-12, fd-18: the backups' folder digest caches (read back from the state DB on the first round of a run,
    /// written by every pass; a sign-out empties them).
    digests: super::digest_cache::SharedDigestCache,
    /// fd-25: the last pass ended with work left (its budget cut it), so the next pass is due at once, not after
    /// [`FULL_PASS_EVERY`]. Cleared when a pass ends with nothing left, and by a pause.
    backlog: bool,
    /// M12: files changed with their size and date kept.
    #[cfg(target_os = "windows")]
    changes: super::change_check::ChangeCheck,
}

/// fd-25: whether the passes of one tick left work for the next pass: a pass that queued or moved something and
/// deferred more (the budget). A pass that made no progress (a deferred move that never lands) does not chain, so
/// it cannot spin; a failed check never chains.
pub fn backlog_left(report: &TickReport) -> bool {
    !report.check_failed
        && report
            .passes
            .iter()
            .any(|(_, pass)| pass.as_ref().is_ok_and(|p| p.deferred > 0 && p.queued + p.moved > 0))
}

impl Default for BackupScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl BackupScheduler {
    pub fn new() -> Self {
        Self::with_debounce(DEBOUNCE)
    }

    pub fn with_debounce(debounce: Duration) -> Self {
        // LD-0139: a new session starts with no failed notice check to show.
        super::stop::set_check_failed(false);
        Self {
            debounce,
            last_full: None,
            retry_at: None,
            changed: Arc::default(),
            watcher: None,
            watched: Vec::new(),
            reconciled: false,
            digests: Arc::default(),
            backlog: false,
            #[cfg(target_os = "windows")]
            changes: Default::default(),
        }
    }

    /// fd-25: sync is paused (by the user, a metered or battery hold): the chain of back-to-back passes stops. The
    /// next pass comes at the normal cadence.
    pub fn pause(&mut self) {
        self.backlog = false;
        #[cfg(target_os = "windows")]
        self.changes.stop();
    }

    /// fd-25: record what a tick's passes left, so [`BackupScheduler::due`] chains the next pass at once.
    pub fn note_passes(&mut self, report: &TickReport) {
        self.backlog = backlog_left(report);
    }

    /// Watch exactly `sources` (a folder switched on or off changes the set). A source that cannot be watched is
    /// still passed every [`FULL_PASS_EVERY`].
    fn watch(&mut self, sources: &[BackupSource]) {
        let wanted: Vec<PathBuf> = sources.iter().map(|s| s.path.clone()).collect();
        if wanted == self.watched && (self.watcher.is_some() || wanted.is_empty()) {
            return;
        }
        self.watcher = None;
        super::skips::set_watched(false);
        // A folder just switched on starts its backup on the next tick, not at the next 10-minute pass.
        if wanted.iter().any(|path| !self.watched.contains(path)) {
            self.last_full = None;
        }
        self.watched = wanted.clone();
        if wanted.is_empty() {
            return;
        }
        let changed = Arc::clone(&self.changed);
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            if event.as_ref().is_ok_and(|e| e.kind.is_access()) {
                return;
            }
            super::skips::note_change();
            let Ok(event) = event else { return };
            super::skips::note_paths(&event.paths);
            if let Ok(mut at) = changed.lock() {
                *at = Some(Instant::now());
            }
        });
        let Ok(mut watcher) = watcher else {
            tracing::warn!("backup: no file watcher; passes run on the 10-minute cadence only");
            return;
        };
        let mut watching = 0;
        for path in &wanted {
            if notify::Watcher::watch(&mut watcher, path, notify::RecursiveMode::Recursive).is_ok() {
                watching += 1;
            }
        }
        tracing::info!(
            watching,
            sources = wanted.len(),
            "backup: watching the backed-up folders"
        );
        super::skips::set_watched(watching == wanted.len());
        self.watcher = Some(watcher);
    }

    /// Test stand-in for the watcher's event: a source changed just now. The OS watcher is not a fixed latency
    /// (FSEvents under load, or not at all on a Mac whose fseventsd is stuck), so tests that check the debounce
    /// inject the event instead of waiting on wall time.
    #[cfg(test)]
    pub(crate) fn note_change_for_test(&self) {
        *self.changed.lock().unwrap() = Some(Instant::now());
    }

    /// Whether a pass is due at `now`: the first one, the 10-minute one, or a change that has settled.
    pub fn due(&self, now: Instant) -> bool {
        let full = pass_requested()
            || self.retry_at.is_some_and(|at| now >= at)
            || self
                .last_full
                .is_none_or(|at| now.duration_since(at) >= FULL_PASS_EVERY);
        let settled = self
            .changed
            .lock()
            .ok()
            .and_then(|at| *at)
            .is_some_and(|at| now.duration_since(at) >= self.debounce);
        full || settled || self.backlog
    }

    /// One runner tick: watch `sources`, and when a pass is due run one pass of each through `DesktopBackupHost`
    /// in the cached layout. `None`: nothing was due, or there is no layout yet.
    pub async fn tick(
        &mut self,
        bridge: &Arc<EngineBridge>,
        sync_root: &Path,
        sources: Vec<BackupSource>,
        now: Instant,
    ) -> Option<TickReport> {
        // LD-0139 (review 2026-11-08): when the scheduler starts, every stopped backup's switch is off, persisted (a
        // kill between a stop's commit and its switch-off, or a settings write that failed); a read that fails is
        // tried again on the next tick. Each pass reconciles again (`run_passes`).
        if !self.reconciled && super::stop::reconcile_stopped_switches(bridge.identity, bridge.db()).is_ok() {
            self.reconciled = true;
        }
        self.watch(&sources);
        bridge.abandon_orphaned_backup_sessions().await;
        if sources.is_empty() {
            // Nothing is on: a "Back up now" has nothing to run and is not kept for a folder switched on later.
            RUN_NOW.store(0, Ordering::SeqCst);
            #[cfg(target_os = "windows")]
            self.changes.stop();
            return None;
        }
        // M12: after this run's first pass, on its own thread; a file it finds changed makes a pass due.
        #[cfg(target_os = "windows")]
        if self.last_full.is_some() {
            self.backlog |= self.changes.tick(bridge, sync_root, &sources, now);
        }
        if !self.due(now) {
            return None;
        }
        RUN_NOW.store(0, Ordering::SeqCst);
        if let Ok(mut at) = self.changed.lock() {
            *at = None;
        }
        // A layout that cannot be resolved now is tried again after a minute or after the next change, never on every
        // tick.
        self.last_full = Some(now);
        self.retry_at = None;
        self.backlog = false;
        // LD-0139: a pass that cannot start (no layout, no device name) attempts no check, so none is shown as failed.
        super::stop::set_check_failed(false);
        let asked_in = epoch();
        // Only for the sign-in it ran in: a pass that ends late says nothing about the next one's folders.
        let not_looked_at = |category: &Category| {
            if epoch() == asked_in
                && let Err(error) = bridge.db().note_backup_not_looked_at(&category.key())
            {
                tracing::warn!(category = %category.key(), %error, "backup: a pass that did not run was not noted");
            }
        };
        let not_run = || sources.iter().for_each(|source| not_looked_at(&source.category));
        let layout = match bridge.db().backup_layout() {
            Ok(Some(layout)) => layout,
            Ok(None) => {
                let Some(me) = super::device::device_self(bridge.identity) else {
                    tracing::warn!("backup: this device has no usable name or machine id; no pass");
                    not_run();
                    return None;
                };
                let enabled: Vec<Category> = sources.iter().map(|s| s.category.clone()).collect();
                match super::layout::ensure_layout(bridge, &me, &enabled).await {
                    Ok(layout) => layout,
                    Err(error) => {
                        tracing::warn!(%error, "backup: the Backups layout could not be resolved; no pass");
                        // Beebeeb could not be asked: a first backup goes on soon after the connection is back too.
                        self.retry_at = Some(now + CHECK_RETRY);
                        not_run();
                        return None;
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, "backup: the layout could not be read; no pass");
                not_run();
                return None;
            }
        };
        let running = RunningGuard::start();
        let report = run_passes_with_digests(bridge, layout, sync_root, &sources, Some(&self.digests)).await;
        if report.passes.is_empty() {
            not_run();
        }
        report
            .passes
            .iter()
            .filter(|(_, pass)| pass.is_err())
            .for_each(|(category, _)| not_looked_at(category));
        drop(running);
        // Beebeeb could not be asked: tried again soon, so a backup goes on when the connection is back.
        self.retry_at = report.check_failed.then(|| now + CHECK_RETRY);
        super::stop::set_check_failed(report.check_failed);
        self.note_passes(&report);
        Some(report)
    }
}

/// One pass of each source, in order. A source at or under the sync root is refused (and reported), and every pass
/// excludes the sync root; a sync root with no clean spelling runs no pass at all.
///
/// LD-0139 (spec Amendments 12, 12c and 12d): the tick first reads the account's backup notices once, every page,
/// from core's `notices_since` of the oldest `last_pass_at` among the sources. Each source then goes to core's
/// `backup_pass_gate_v2` with its `last_pass_at` and the notice ids it acknowledged, before anything is planned:
/// - a check that failed on any page is core's `CheckFailed`: no pass (nothing is uploaded or turned off; the next
///   pass retries; the card says core's "Couldn't check — will retry.");
/// - a backup core turns off is stopped with core's reason, its stop and core's acknowledged set in one write;
/// - one that stays on records the check's `Date` as its `last_pass_at` with core's acknowledged set, in one write.
pub async fn run_passes(
    bridge: &Arc<EngineBridge>,
    layout: crate::state_db::BackupLayout,
    sync_root: &Path,
    sources: &[BackupSource],
) -> TickReport {
    run_passes_with_digests(bridge, layout, sync_root, sources, None).await
}

/// [`run_passes`] whose regular passes list only the folders whose digest changed (fd-12), the rest from `digests`
/// (the scheduler's cache for this engine run). `None`: every pass lists as RE3-a does.
pub async fn run_passes_with_digests(
    bridge: &Arc<EngineBridge>,
    layout: crate::state_db::BackupLayout,
    sync_root: &Path,
    sources: &[BackupSource],
    digests: Option<&super::digest_cache::SharedDigestCache>,
) -> TickReport {
    use super::stop::PassDecision;
    let mut report = TickReport::default();
    let Some(exclude) = super::sources::pass_excludes(sync_root) else {
        tracing::warn!("backup: the sync root has no clean absolute spelling; no pass");
        return report;
    };
    // Review (2026-11-07): a backup with a stop row is off until "Back up again", even when its switch could not be
    // turned off; it is never passed. Review (2026-11-08): the stops are read first (and any switch still on next to a
    // stop row goes off); a read that fails runs no pass, since it cannot tell a stopped backup from one that is on.
    let stopped = match super::stop::reconcile_stopped_switches(bridge.identity, bridge.db()) {
        Ok(stopped) => stopped,
        Err(error) => {
            tracing::warn!(%error, "backup: the stopped backups could not be read; no pass (the next pass retries)");
            report.check_failed = true;
            for source in sources {
                report
                    .passes
                    .push((source.category.clone(), Err("stops not read".into())));
            }
            return report;
        }
    };
    let enabled: Vec<Category> = sources.iter().map(|s| s.category.clone()).collect();
    // Review (2026-11-08): which backups this tick gates is decided ONCE, with each one's marks read once, and the
    // check's `since` comes from exactly those marks: the loop gates this set and nothing else, so no backup is decided
    // on a listing that started after its window (a source refused here and accepted a moment later waits for the
    // next tick). `decide` also refuses a check that does not cover a window (`since_ms`).
    let mut gated: Vec<(&BackupSource, crate::state_db::BackupPassMark)> = Vec::new();
    for source in sources {
        let category = source.category.clone();
        if stopped.contains(&category.key()) {
            report
                .passes
                .push((category, Err("stopped: waiting for Back up again".into())));
            continue;
        }
        if let Err(refusal) = super::sources::check_source(&source.path, sync_root) {
            tracing::warn!(category = %category.key(), ?refusal, "backup: source refused");
            report
                .passes
                .push((category, Err(format!("source refused: {refusal:?}"))));
            continue;
        }
        // Marks that cannot be read are the default (no pass yet, nothing acknowledged): the check then asks from 0
        // and every notice in the window counts, which errs toward stopping, never toward an upload.
        let mark = bridge.db().backup_pass_mark(&category.key()).unwrap_or_default();
        gated.push((source, mark));
    }
    let check = if gated.is_empty() {
        None
    } else {
        let since = super::stop::check_since(gated.iter().map(|(_, mark)| mark));
        match bridge.backup_notice_check(since).await {
            Ok(check) => Some(check),
            Err(error) => {
                tracing::warn!(%error, "backup: the notices could not be checked; no pass (the next pass retries)");
                report.check_failed = true;
                None
            }
        }
    };
    let check_clock = check
        .as_ref()
        .map_or(beebeeb_core::backup::RebuildClock::UNKNOWN, |check| check.clock);
    let device_folder_id = uuid::Uuid::parse_str(&layout.device_folder_id).ok();
    let mut host = super::host::DesktopBackupHost::new(Arc::clone(bridge), layout.clone(), enabled);
    if let Some(digests) = digests {
        // fd-18: the caches belong to this account and this device folder, and outlive a stop, a lock and a restart
        // (kept in the state DB); a sign-out or a new layout empties them. The first round of a run reads them back.
        if let Ok(mut cache) = digests.lock() {
            cache.for_run(bridge.db(), &layout.device_folder_id);
        }
        host = host.with_digest_cache(Arc::clone(digests));
    }
    for (source, mark) in gated {
        let category = source.category.clone();
        let last_pass_at = super::stop::last_pass_at(&mark, check_clock);
        let folder_id = || {
            let id = bridge.db().backup_category_folder(&category.key()).ok().flatten();
            id.and_then(|id| uuid::Uuid::parse_str(&id).ok())
        };
        // Decided twice: from the notices alone before the listing (which can create the category folder, a server
        // write), then with the folders as the listing found them (step 3).
        let mut listed = super::stop::ListedBackup {
            category: &category,
            device_folder_id,
            device_folder_live: true,
            category_folder_id: folder_id(),
            category_folder_live: None,
        };
        let mut decision = super::stop::decide(check.as_ref(), last_pass_at, &mark.acknowledged, &listed);
        let mut tree_and_clock = None;
        if matches!(decision, PassDecision::Run { .. }) {
            // One tree per pass: the stop decision, the records' rebuild and (cached) the pass all read it. RE3-a: it is
            // the kept listing of an earlier pass (one `/sync/ops` read, no listing) unless the records are to be
            // rebuilt or the kept one cannot be used; a full listing is one snapshot, never one request per folder.
            let records_empty = host.has_records(&category).map_or(true, |has| !has);
            let rebuild = records_empty && !folder_id().is_some_and(|id| super::tree_cache::rebuilt(&id.to_string()));
            let (tree, clock) = match host.device_tree_for_pass(&category, rebuild).await {
                Ok(listed) => listed,
                Err(error) => {
                    tracing::warn!(category = %category.key(), %error, "backup: not listed; no pass");
                    report.passes.push((category, Err(error.to_string())));
                    continue;
                }
            };
            listed.device_folder_live = tree.device_folder_live;
            listed.category_folder_id = folder_id();
            listed.category_folder_live = tree.category_folder_live;
            decision = super::stop::decide(check.as_ref(), last_pass_at, &mark.acknowledged, &listed);
            tree_and_clock = Some((tree, clock));
        }
        let (tree, clock, acknowledged) = match (decision, tree_and_clock) {
            (PassDecision::CheckFailed, _) => {
                report.check_failed = true;
                tracing::warn!(category = %category.key(), "backup: the notices were not read completely; no pass");
                report.passes.push((category, Err("notices not checked".into())));
                continue;
            }
            (
                PassDecision::Stop {
                    reason,
                    every_backup,
                    acknowledged,
                },
                _,
            ) => {
                let device_gone = !listed.device_folder_live;
                let gate = check
                    .as_ref()
                    .map(|check| super::host::GateStop { check, acknowledged });
                let stopped = host
                    .stop_backups(&category, reason, device_gone, every_backup, gate)
                    .await;
                let ok = stopped.is_ok();
                tracing::info!(category = %category.key(), reason = reason.as_str(), every_backup, ok, "backup: stopped");
                report
                    .passes
                    .push((category, Err(format!("turned off: {}", reason.as_str()))));
                if every_backup {
                    break; // every backup of this device is off now
                }
                continue;
            }
            (PassDecision::Run { acknowledged }, Some((tree, clock))) => (tree, clock, acknowledged),
            (PassDecision::Run { .. }, None) => continue, // not reached: a run is decided after the listing
        };
        if let Some(check) = &check {
            let record = crate::state_db::BackupPassRecord {
                category: category.key(),
                last_pass_at_ms: check.server_now_ms,
                acknowledged,
            };
            if let Err(error) = bridge.db().record_backup_pass(&record) {
                tracing::warn!(category = %category.key(), %error, "backup: last_pass_at not recorded");
            }
        }
        // LD-127: build output, caches and VCS internals are skipped by default (counted by the walk, not uploaded).
        // Folders an account switch keeps files in belong to that account, not this one: left out before any skip.
        let mut exclude = exclude.clone();
        exclude.extend(super::sources::kept_aside_folders(bridge.db(), sync_root, &[&source.path]));
        super::skips::sync_overrides(bridge.db(), &source.path); // LD-142: "back this up anyway" survives a restart
        let Some((scan, fresh)) = scan_of(bridge, &category, &source.path, &exclude).await else {
            tracing::warn!(category = %category.key(), "backup: the scan failed and no skips are known; no pass");
            report.passes.push((category, Err("folder scan failed".into())));
            continue;
        };
        if scan.not_here {
            tracing::warn!(category = %category.key(), "backup: the folder is not on this device; no pass");
            report.passes.push((category, Err("folder not on this device".into())));
            continue;
        }
        tracing::info!(category = %category.key(), skipped_folders = scan.skips.len(), "backup: default skips");
        let left_out = exclude.clone();
        let exclude: Vec<PathBuf> = left_out.iter().chain(&scan.skips).cloned().collect();
        // In whole seconds, as the queue notes an upload that gives up: one that did so since is never taken for gone.
        let began_at_ms = chrono::Utc::now().timestamp() * 1000;
        if let Err(error) = rebuild_records_if_empty(&host, &source.path, &exclude, &category, &tree, clock).await {
            tracing::warn!(category = %category.key(), %error, "backup: records not rebuilt; the pass plans without them");
        }
        let pass = beebeeb_backup::run_pass(&host, &source.path, &exclude, &category, PASS_BUDGET).await;
        match &pass {
            Ok(done) => tracing::info!(
                category = %category.key(),
                queued = done.queued,
                moved = done.moved,
                unchanged = done.unchanged,
                held = done.held,
                turned_off = done.turned_off.is_some(),
                "backup: pass done"
            ),
            Err(error) => tracing::warn!(category = %category.key(), %error, "backup: pass failed"),
        }
        if let Ok(done) = &pass {
            let mut scan = scan;
            let mut could_not = could_not_back_up(&source.path, &scan.unread, done);
            // The walk met more it could not read than a scan of some minutes ago names: look again, so it is listed.
            let unreadable = done.skipped.get(&SkipReason::Unreadable).copied().unwrap_or(0);
            if !fresh && unreadable > could_not.len() {
                super::skips::forget_scan(&category.key());
                if let Some((again, true)) = scan_of(bridge, &category, &source.path, &left_out).await {
                    scan = again;
                    could_not = could_not_back_up(&source.path, &scan.unread, done);
                }
            }
            let went_online_only = done.held_back.iter().filter(|(_, reason)| *reason == SkipReason::NotLocal);
            let end = crate::state_db::BackupPassEnd {
                left: left_of(done),
                not_looked_at: false,
                online_files: scan.online_files + went_online_only.count() as u64,
                online_folders: scan.online_folders,
            };
            // The page's "last backup" is noted here, once the pass is through, never before the folder was looked at.
            // The time is the check's at its start: what changed after that is the next pass's.
            let checked = check.as_ref().map(|check| check.server_now_ms);
            if let Err(error) = note_outcome(bridge, &category, done, &end, &could_not, checked, began_at_ms) {
                tracing::warn!(category = %category.key(), %error, "backup: what the pass left was not noted");
            }
        }
        report.passes.push((category, pass.map_err(|e| e.to_string())));
        if bridge.db().backup_layout().ok().flatten().is_none() {
            // The device folder was deleted elsewhere: every backup turned off, nothing more to pass.
            break;
        }
    }
    report
}

/// The pre-scan of `root` (its default skips, what cannot be read, what is not on this device), and whether it was made
/// now: a scan made in the last minutes is reused, core's walk is the pass's own. A failed scan gives the last known
/// skips; `None`: none are known, and the pass must not run.
async fn scan_of(
    bridge: &Arc<EngineBridge>,
    category: &Category,
    root: &Path,
    left_out: &[PathBuf],
) -> Option<(super::skips::SourceScan, bool)> {
    let key = category.key();
    // Kept per account: what has a copy in the backup is that account's.
    let whose = bridge.db().backup_owner_key().ok().flatten().unwrap_or_default();
    let kept_as = format!("{whose}/{key}");
    let (scan_bridge, scan_key, kept_key, source, left_out) =
        (Arc::clone(bridge), key.clone(), kept_as.clone(), root.to_path_buf(), left_out.to_vec());
    let scanned = tokio::task::spawn_blocking(move || {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        // Read only once something is not on this device: the keys of what is backed up (a folder's: what is in it).
        let copies = std::cell::OnceCell::new();
        let has_copy = |inside: &Path| {
            let key = key_of(inside);
            let copies: &BTreeSet<String> = copies.get_or_init(|| {
                let records = scan_bridge.db().backup_records(&scan_key).unwrap_or_default();
                records.iter().map(|record| normalize_key(&record.key)).collect()
            });
            let below = format!("{key}/");
            copies.contains(&key) || copies.range(below.clone()..).next().is_some_and(|next| next.starts_with(&below))
        };
        super::skips::scan_for_pass(&kept_key, &source, home.as_deref(), &left_out, &has_copy)
    })
    .await;
    match scanned {
        Ok((known, fresh)) => {
            let (scan, skipped) = known?;
            if fresh {
                super::stats::record_and_persist(bridge.db(), &key, (&scan).into()); // LD-130/133: the card's numbers
                super::stats::record_skipped(&key, skipped);
            }
            Some((scan, fresh))
        }
        Err(_) => {
            let (scan, _) = super::skips::skips_for_pass(&kept_as, None).filter(|(scan, _)| scan.is_of(root))?;
            Some((scan, false))
        }
    }
}

/// A path inside a backed-up folder as a record's key.
fn key_of(inside: &Path) -> String {
    let parts: Vec<_> = inside.iter().map(|part| part.to_string_lossy()).collect();
    normalize_key(&parts.join("/"))
}

/// What this pass could not back up, by its path inside the folder: the files it could not read at the handoff, and the
/// folders it could not go into. What is not on this device is counted apart (`BackupPassEnd`).
fn could_not_back_up(
    root: &Path,
    unread: &[(PathBuf, &'static str)],
    done: &PassReport,
) -> Vec<(String, &'static str)> {
    let root = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    let folders = unread.iter().filter_map(|(path, reason)| {
        let inside = path.strip_prefix(&root).ok()?;
        let key: Vec<_> = inside.iter().map(|part| part.to_string_lossy()).collect();
        (!key.is_empty()).then(|| (key.join("/"), *reason))
    });
    let files = done
        .held_back
        .iter()
        .filter(|(_, reason)| *reason == SkipReason::Unreadable)
        .map(|(key, _)| (key.clone(), "unreadable"));
    folders.chain(files).collect()
}

/// Keep what a pass that ran leaves: what it could not back up, and, when it was through, that it was.
fn note_outcome(
    bridge: &EngineBridge,
    category: &Category,
    done: &PassReport,
    end: &crate::state_db::BackupPassEnd,
    could_not: &[(String, &'static str)],
    checked_at_ms: Option<i64>,
    began_at_ms: i64,
) -> rusqlite::Result<()> {
    let now = chrono::Utc::now().timestamp_millis();
    bridge.db().note_backup_failures(&category.key(), could_not, now)?;
    bridge.db().note_backup_pass_ran(&category.key(), end)?;
    match checked_at_ms {
        Some(checked) if done.turned_off.is_none() && end.left == 0 => {
            bridge.db().finish_backup_pass(&category.key(), checked, began_at_ms)
        }
        _ => Ok(()),
    }
}

/// Spec §4.2 rule 10: a folder with no records yet (a first backup into an adopted folder, the old mirror's
/// `TestPC/Pictures`, or a reinstall) gets its records rebuilt from what the server already holds, so a copy made
/// after the file last changed is not uploaded a second time. Core's `records_from_remote_with_clock` decides, with
/// the clock the listing measured from the server's `Date` header (LD-0123): a copy counts when the server stamped it
/// later than the file's last change plus the device's offset and the measurement's margin. With no clock measured
/// core applies its 10-minute floor. The offset is measured now: a clock that was behind when a file changed and has
/// been corrected since is not covered (core's documented limit; a sealed source mtime, decision LD-0122, would be).
/// Nothing is uploaded or changed on the server here.
pub async fn rebuild_records_if_empty(
    host: &super::host::DesktopBackupHost,
    source: &Path,
    exclude: &[PathBuf],
    category: &Category,
    tree: &beebeeb_backup::DeviceTree,
    clock: beebeeb_core::backup::RebuildClock,
) -> Result<usize, beebeeb_backup::HostError> {
    if host.has_records(category)? {
        return Ok(0);
    }
    // RE3-a: rebuilt once per backup and process. Records that stay empty (nothing on the server matches the folder
    // now) are not rebuilt again on every pass, and do not ask for a full listing every pass either.
    let Some(folder) = tree.folders.get("").map(uuid::Uuid::to_string) else {
        return Ok(0);
    };
    if super::tree_cache::rebuilt(&folder) || !tree.device_folder_live || tree.category_folder_live == Some(false) {
        return Ok(0);
    }
    if tree.files.is_empty() {
        super::tree_cache::mark_rebuilt(&folder);
        return Ok(0);
    }
    let (root, exclude) = (source.to_path_buf(), exclude.to_vec());
    let walk = tokio::task::spawn_blocking(move || beebeeb_backup::walk_source(&root, &exclude))
        .await
        .map_err(|_| beebeeb_backup::HostError("the rebuild walk stopped before it finished".into()))?
        .map_err(|e| beebeeb_backup::HostError(format!("cannot read the backed-up folder ({:?})", e.kind())))?;
    let records = beebeeb_core::backup::records_from_remote_with_clock(&tree.files, &walk.entries, clock);
    // One transaction for the whole set: a rebuild of tens of thousands of records is one commit, not an fsync each.
    let batch: Vec<(beebeeb_core::backup::RecordRef, beebeeb_core::backup::BackupRecord)> = records
        .into_iter()
        .map(|record| {
            let expected = beebeeb_core::backup::RecordRef {
                key: record.key.clone(),
                remote_id: record.remote_id,
            };
            (expected, record)
        })
        .collect();
    let stored = host.put_records(category, &batch).await?;
    super::tree_cache::mark_rebuilt(&folder);
    tracing::info!(
        category = %category.key(),
        stored,
        remote = tree.files.len(),
        clock_offset_ms = ?clock.offset_ms,
        clock_margin_ms = clock.margin_ms,
        "backup: records rebuilt from the server"
    );
    Ok(stored)
}

#[cfg(test)]
mod pace_tests {
    use super::*;

    fn pass(queued: usize, deferred: usize) -> TickReport {
        let done = PassReport {
            queued,
            deferred,
            ..PassReport::default()
        };
        TickReport {
            passes: vec![(Category::Documents, Ok(done))],
            check_failed: false,
        }
    }

    /// Runs the scheduler's own decision: a pass at `now`, then whether the next is due at `now` + 1 s.
    fn run_pass(s: &mut BackupScheduler, now: Instant, report: &TickReport) {
        s.last_full = Some(now);
        s.backlog = false;
        s.note_passes(report);
    }

    #[test]
    fn a_backlog_of_6000_files_finishes_in_3_back_to_back_passes() {
        let mut s = BackupScheduler::new();
        let t0 = Instant::now();
        let tick = Duration::from_secs(1);
        let mut left = 6_000usize;
        let mut passes = 0;
        let mut now = t0;
        while s.due(now) && passes < 10 {
            let queued = left.min(PASS_BUDGET.max_uploads);
            left -= queued;
            run_pass(&mut s, now, &pass(queued, left));
            passes += 1;
            now += tick;
        }
        assert_eq!((passes, left), (3, 0));
        assert!(now.duration_since(t0) < FULL_PASS_EVERY, "no 10-minute wait between the passes");
        assert!(!s.due(now), "nothing left: the idle pace returns");
    }

    #[test]
    fn a_pass_with_no_backlog_waits_ten_minutes() {
        let mut s = BackupScheduler::new();
        let t0 = Instant::now();
        run_pass(&mut s, t0, &pass(10, 0));
        assert!(!s.due(t0 + Duration::from_secs(1)));
        assert!(!s.due(t0 + FULL_PASS_EVERY - Duration::from_secs(1)));
        assert!(s.due(t0 + FULL_PASS_EVERY));
    }

    #[test]
    fn pause_stops_the_chain() {
        let mut s = BackupScheduler::new();
        let t0 = Instant::now();
        run_pass(&mut s, t0, &pass(500, 1000));
        assert!(s.due(t0 + Duration::from_secs(1)));
        s.pause();
        assert!(!s.due(t0 + Duration::from_secs(1)));
    }

    #[test]
    fn a_pass_that_makes_no_progress_or_fails_the_check_does_not_chain() {
        assert!(!backlog_left(&pass(0, 5)));
        let mut failed = pass(500, 5);
        failed.check_failed = true;
        assert!(!backlog_left(&failed));
    }
}

#[cfg(test)]
mod pass_flag_tests {
    use super::*;

    /// One test: the flags are process-wide, so two tests would race on them.
    #[test]
    fn a_stop_or_sign_out_clears_an_ask_and_a_running_pass() {
        request_pass_now();
        let guard = RunningGuard::start();
        assert!(pass_requested() && pass_running());
        clear_pass_flags();
        assert!(!pass_requested(), "the ask belonged to the sign-in that ended");
        assert!(!pass_running());
        // The old pass ending late does not clear the next sign-in's own pass.
        let next = RunningGuard::start();
        drop(guard);
        assert!(pass_running());
        drop(next);
        assert!(!pass_running());
        // An ask of the next sign-in is its own.
        request_pass_now();
        assert!(pass_requested());
        clear_pass_flags();
        assert!(!pass_requested());
    }
}
