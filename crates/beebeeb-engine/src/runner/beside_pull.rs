//! The pull beside a queue step. A step runs for as long as there is something to send, hours for a large upload, and
//! the loop's own pull waits for it: until the step ends, this asks for the other devices' changes every
//! [`PULL_EVERY`] and applies them. On a Mac the wait for the next tick is such a step too: what changed elsewhere is in
//! Finder within ten seconds, for one small request each time. With the live line open ([`super::live`]) a look comes
//! when the server says so, and the timed one only every [`LIVE_EVERY`].
//!
//! It is polled with the step, on the runner's own task: it ends with it, and holds nothing after it.
//!
//! A pull that applied something tells Finder in the same look, wakes the windows and, on Windows, may run the
//! placeholder pass over the places it wrote (throttled like a tick's). What a busy bridge gate dropped is carried by
//! the next look beside the step, and by the loop if the step ends first. The keys and the questions of the shared
//! folders (`owner_keys/publish.rs`) are looked at as often as a tick does.
//!
//! So is what others put in the folders they share with this account ([`BesidePull::refresh_shares`]): it comes in as this
//! account's own changes do, one look at a time over all steps. A share that ended, what its owner took out and the search
//! index are the tick's.

use super::live::{GAP_AT_REST, GAP_IN_A_STEP, LIVE_EVERY, LiveLink};
use super::*;
use crate::engine_bridge::SharesBeside;
use std::future::Future;

/// How often the change log is asked for beside a step: with the request and the apply, a change is here well within
/// half a minute.
pub(super) const PULL_EVERY: Duration = Duration::from_secs(10);
/// Windows: how long at least between two placeholder passes beside a step. They list every folder of the sync folder,
/// so they also never take more than a tenth of the time ([`next_places_at`]).
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
const PLACES_EVERY: Duration = Duration::from_secs(60);

/// Who holds the lock of the pulls ([`LoopState::pull`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PullLock {
    /// The step's caller already does (the step beside a running tick).
    Held,
    /// Nobody: it is taken for each apply, and an apply that finds it taken is left to the next one.
    Free,
}

/// What a pull beside a step works with.
#[derive(Clone)]
pub(super) struct BesidePull {
    pub(super) bridge: Arc<EngineBridge>,
    pub(super) sync_root: PathBuf,
    pub(super) state: Arc<LoopState>,
    pub(super) paused: Arc<AtomicBool>,
    pub(super) tracker: Arc<StatusTracker>,
    pub(super) app: Host,
    pub(super) live: Arc<LiveLink>,
    /// This run's first pull came back: no queue step runs before it, so no step sends with the log unread.
    pub(super) pulled: Arc<AtomicBool>,
    /// Held by who looks through the shared folders: a look beside a step, or the tick's refresh, which begins them anew.
    pub(super) shares: Arc<tokio::sync::Mutex<SharesBeside>>,
    #[cfg(target_os = "windows")]
    pub(super) kept: Arc<crate::engine_bridge::KeptRefetch>,
}

impl BesidePull {
    /// Run `step` to its end, with a pull every [`PULL_EVERY`] beside it. How many items those pulls changed is kept for
    /// the tick ([`LoopState::changed_beside`]).
    pub(super) async fn beside<T>(&self, lock: PullLock, step: impl Future<Output = T>) -> T {
        self.beside_every(PULL_EVERY, TICK_INTERVAL, lock, step).await
    }

    /// `shares_every`: how often the shared folders are looked through.
    pub(super) async fn beside_every<T>(
        &self,
        every: Duration,
        shares_every: Duration,
        lock: PullLock,
        step: impl Future<Output = T>,
    ) -> T {
        self.first_pull_before_a_step(lock).await;
        let (over, ended) = tokio::sync::watch::channel(false);
        let step = async {
            let out = step.await;
            let _ = over.send(true);
            out
        };
        // Under the caller's lock the pulls and the looks at the shares still take turns with each other.
        let apart = tokio::sync::Mutex::new(());
        let turn = match lock {
            PullLock::Held => &apart,
            PullLock::Free => &self.state.pull,
        };
        let (looked, came) = tokio::sync::mpsc::unbounded_channel();
        let looks = self.looks(shares_every, turn, ended.clone(), looked);
        tokio::join!(step, self.pulls(every, turn, ended, came), looks).0
    }

    /// The first pull of this run goes before any queue step: a step can take hours (a large upload), and until the
    /// log has been read once, what other devices put here stays unseen. Runs once; the loop's own first pull marks
    /// this too.
    async fn first_pull_before_a_step(&self, lock: PullLock) {
        if self.pulled.load(Ordering::SeqCst) || self.bridge.is_stopping() || self.paused.load(Ordering::Relaxed) {
            return;
        }
        let _turn = match lock {
            PullLock::Held => None,
            PullLock::Free => Some(self.state.pull.lock().await),
        };
        if self.pulled.load(Ordering::SeqCst) || self.bridge.is_stopping() || self.paused.load(Ordering::Relaxed) {
            return;
        }
        // The tick's own pull does all a first pull does: the whole tree, the key check, the placeholder passes. Only
        // when the loop is about to send before it (a queue step at a wake, or its nudge beside a tick) is this one
        // asked: it applies what the log says and signals it like any pull beside the step.
        let list_owed = first_list_owed(self.bridge.db());
        let pulled = super::sync_tick_outcome(&self.bridge, &self.sync_root).await;
        self.pulled.store(true, Ordering::SeqCst);
        match pulled {
            Ok(tick) => {
                // The tick that follows is not told of them a second time.
                for conflict in &tick.conflicts {
                    handle_new_conflict(&self.app, conflict);
                }
                let mut changed = !tick.conflicts.is_empty() || tick.rebuilt_agreed > 0;
                let ids = tick.applied_item_ids;
                changed |= !ids.is_empty();
                // This pull looked at the keys of the shared folders as a tick's does.
                changed |= self.bridge.take_noted_for_members();
                let mut owed = OwedWorkingSetSignal::owing(Vec::new());
                owed.take_command_debt();
                let first_listing = list_owed && self.first_list_is_in();
                changed |= first_listing;
                if !ids.is_empty() || owed.is_owing() || first_listing {
                    let mut told = ids.clone();
                    // Its lines are more than what this pull names: they are told whatever folder they are in.
                    told.extend(first_listing.then(|| OWED_SIGNAL_UNKNOWN_ID.to_string()));
                    signal_owing_beside(self.bridge.db(), &told, &mut owed);
                    #[cfg(target_os = "macos")]
                    if owed.is_owing() {
                        owe_working_set_signal(&owed.ids);
                    }
                }
                if changed {
                    self.lists_changed();
                } else if tick.reached_server {
                    self.app.wake();
                }
                if !ids.is_empty() {
                    self.state.changed_beside.fetch_add(ids.len(), Ordering::SeqCst);
                    self.stale_copies().await;
                }
            }
            Err(error) => {
                tracing::debug!(%error, "the first pull before a queue step failed; the step goes on and the tick retries");
            }
        }
    }

    /// The account's first list was owed before the pull that just ended. Is it here now, what a tick does with it is done
    /// here, and the tick that follows finds nothing left to tell. `true`: the change log got a line for each item of it
    /// that had none, and Finder is to hear of them.
    fn first_list_is_in(&self) -> bool {
        let db = self.bridge.db();
        if first_list_owed(db) {
            return false;
        }
        crate::state_db::first_walk_can_begin();
        self.bridge.transfers().set_first_list(first_list_after_pull(false, true));
        #[cfg(any(target_os = "macos", test))]
        match db.record_first_listing_changes() {
            Ok(lines) => return lines > 0,
            Err(error) => tracing::warn!(
                reason = crate::engine_bridge::error_category(&error),
                "first-listing change rows failed"
            ),
        }
        false
    }

    async fn pulls(
        &self,
        every: Duration,
        turn: &tokio::sync::Mutex<()>,
        mut ended: tokio::sync::watch::Receiver<bool>,
        mut looked: tokio::sync::mpsc::UnboundedReceiver<Vec<String>>,
    ) {
        // Windows: what the tick's own pull brought before this step has no placeholder yet, and does not wait for the
        // timed look.
        let mut soon = cfg!(target_os = "windows") && self.state.changed_beside.load(Ordering::SeqCst) > 0;
        #[cfg(target_os = "windows")]
        let mut places = Places { owed: soon, ..Default::default() };
        // The tick's pull looked at the keys of the shared folders: the next look is one tick later.
        let mut members_at = tokio::time::Instant::now() + TICK_INTERVAL;
        // Since when the next pull is waited for: what a look at the shares brought does not begin that wait anew.
        let mut waits_from = None;
        let mut told_down = false;
        let mut asked_last = tokio::time::Instant::now();
        // The last look did not get through: the next one comes after `every`, also with the live line open.
        let mut missed = false;
        // What a pull beside this step changed and Finder has not been told of yet: a busy gate keeps it here,
        // and the next look beside the step asks again. Delivered, it is cleared, so the step's end does not
        // signal the same change a second time.
        let mut beside_owed = OwedWorkingSetSignal::owing(Vec::new());
        loop {
            let gap = if self.state.is_busy() { GAP_IN_A_STEP } else { GAP_AT_REST };
            let every_now = if soon {
                gap.min(every)
            } else if self.live.is_open() && !missed {
                every.max(LIVE_EVERY)
            } else {
                every
            };
            let pull_at = *waits_from.get_or_insert_with(tokio::time::Instant::now) + every_now;
            // What a busy gate kept owed stays here and goes with the next look; the ask stays as timed.
            let from_shares = tokio::select! {
                biased;
                _ = ended.wait_for(|over| *over) => break,
                Some(ids) = looked.recv() => Some(ids),
                () = self.live.look_due(asked_last + gap) => None,
                () = tokio::time::sleep_until(pull_at) => None,
            };
            if let Some(ids) = from_shares {
                self.tell_changes(&ids, false, &mut beside_owed).await;
                #[cfg(target_os = "windows")]
                places.after_a_pull(&self.sync_root, true).await;
                continue;
            }
            if self.bridge.is_stopping() {
                break;
            }
            soon = false;
            waits_from = None;
            if self.paused.load(Ordering::Relaxed) {
                continue;
            }
            // Only the request is given up when the step ends (the tick that follows asks again), never an apply: that
            // one is short, and it is dropped by a stop alone.
            let asked_at = now_secs();
            self.live.looked();
            asked_last = tokio::time::Instant::now();
            let asked = tokio::select! {
                biased;
                _ = ended.wait_for(|over| *over) => {
                    // Not every step is followed by a tick: what the server said is left to the next look.
                    self.live.say();
                    break;
                }
                () = self.stopping() => break,
                asked = self.bridge.ask_ops_beside() => asked,
            };
            missed = asked.is_err();
            // A step can wait long for a line that is gone, and the tick says how it is only at its end: the windows hear
            // here that it went, and that it is back.
            match &asked {
                Err(error) if self.line_is_gone(asked_at) => {
                    told_down = self.tell(Pull::Failed(error), asked_at);
                }
                Ok(_) if told_down => told_down = self.tell(Pull::Reached, asked_at),
                _ => {}
            }
            let ids = match asked {
                Ok(None) => Vec::new(),
                Ok(Some(page)) => {
                    let Ok(_turn) = turn.try_lock() else {
                        self.live.say();
                        continue;
                    };
                    tokio::select! {
                        biased;
                        () = self.stopping() => break,
                        applied = self.bridge.apply_ops_beside(&self.sync_root, &page) => match applied {
                            Ok(ids) => {
                                // One answer holds 1,000 changes: when more wait, the next look comes right after this one.
                                if page.has_more() {
                                    self.live.say();
                                }
                                ids
                            }
                            Err(error) => {
                                tracing::warn!(%error, "the pull beside a queue step did not complete; the next one retries");
                                missed = true;
                                continue;
                            }
                        },
                    }
                }
                Err(error) => {
                    tracing::debug!(%error, "the pull beside a queue step got no answer; the next one retries");
                    continue;
                }
            };
            if !ids.is_empty() {
                tracing::info!(items = ids.len(), "changes of other devices applied beside a queue step");
            }
            let noted = self.bridge.take_noted_for_members();
            self.tell_changes(&ids, noted, &mut beside_owed).await;
            #[cfg(target_os = "windows")]
            places.after_a_pull(&self.sync_root, !ids.is_empty()).await;
            if tokio::time::Instant::now() >= members_at {
                members_at = tokio::time::Instant::now() + TICK_INTERVAL;
                if self.look_at_members(&mut ended).await {
                    self.lists_changed();
                }
            }
        }
        // The looks end with the step as well: what the last one wrote is told all the same.
        while let Some(ids) = looked.recv().await {
            self.tell_changes(&ids, false, &mut beside_owed).await;
        }
        // A signal still owed when the step ends stays with the loop: the next tick's signal carries it, and the
        // tick's end does not signal what this pull already delivered.
        #[cfg(target_os = "macos")]
        if beside_owed.is_owing() {
            owe_working_set_signal(&beside_owed.ids);
        }
    }

    /// A look at the shared folders every `every`, beside the pulls, so neither waits for the other's requests. What each
    /// changed goes to `told`. The first one is a tick later: its refresh looked at what is in them.
    async fn looks(
        &self,
        every: Duration,
        turn: &tokio::sync::Mutex<()>,
        mut ended: tokio::sync::watch::Receiver<bool>,
        told: tokio::sync::mpsc::UnboundedSender<Vec<String>>,
    ) {
        loop {
            // Also after a look that got no answer: the next one comes when a tick's would.
            tokio::select! {
                biased;
                _ = ended.wait_for(|over| *over) => return,
                () = self.stopping() => return,
                () = tokio::time::sleep(every) => {}
            }
            if self.paused.load(Ordering::Relaxed) {
                continue;
            }
            let ids = self.refresh_shares(turn, &mut ended).await;
            if !ids.is_empty() {
                tracing::info!(items = ids.len(), "changes in shared folders applied beside a queue step");
                // The pulls read until this end is gone.
                let _ = told.send(ids);
            }
        }
    }

    /// What others changed in the shared folders that are here, by [`EngineBridge::refresh_shared_folders_beside`]: the
    /// items that are not what they were. Never beside another look at the shares, and not begun while somebody has `turn`.
    /// Given up when the step ends or the engine stops; what it wrote until then is told all the same, and the tick that
    /// follows looks at everything.
    async fn refresh_shares(
        &self,
        turn: &tokio::sync::Mutex<()>,
        ended: &mut tokio::sync::watch::Receiver<bool>,
    ) -> Vec<String> {
        let mut changed = Vec::new();
        let Ok(mut looked) = self.shares.try_lock() else {
            return changed;
        };
        if turn.try_lock().is_err() {
            return changed;
        }
        tokio::select! {
            biased;
            _ = ended.wait_for(|over| *over) => {}
            () = self.stopping() => {}
            looked = self.bridge.refresh_shared_folders_beside(turn, &mut looked, &mut changed) => {
                if let Err(error) = looked {
                    tracing::debug!(
                        reason = crate::engine_bridge::error_category(error.as_ref()),
                        "the look at the shared folders beside a queue step ended early; the next one retries"
                    );
                }
            }
        }
        changed
    }

    /// Finder, the windows and the copies on this PC follow what a pull or a look at the shares beside the step changed.
    /// `noted`: something else changed that the windows show.
    async fn tell_changes(&self, ids: &[String], noted: bool, owed: &mut OwedWorkingSetSignal) {
        // Finder first: what comes below reads files and asks Beebeeb for keys. What commands could not deliver goes
        // along: the pull signals the debt and its own ids together, and clears them only when the signal went well.
        owed.take_command_debt();
        if !ids.is_empty() || owed.is_owing() {
            signal_owing_beside(self.bridge.db(), ids, owed);
        }
        if noted || !ids.is_empty() {
            self.lists_changed();
        }
        if !ids.is_empty() {
            self.state.changed_beside.fetch_add(ids.len(), Ordering::SeqCst);
            self.stale_copies().await;
        }
    }

    /// The windows read their lists again now; while files move a later report says it.
    fn lists_changed(&self) {
        if let Some(status) = self.tracker.note_change_now() {
            emit_payload(&self.app, status);
        }
        self.app.wake();
    }

    /// The keys and the questions of the shared folders, under the same rules as at a tick, so the question comes while
    /// the step still runs. One look at a time, given up when the step ends or the engine stops: the tick that follows
    /// looks again. `true`: something was noted for the person to be asked about.
    async fn look_at_members(&self, ended: &mut tokio::sync::watch::Receiver<bool>) -> bool {
        let Ok(_one_look) = self.state.members.try_lock() else {
            return false;
        };
        tokio::select! {
            biased;
            _ = ended.wait_for(|over| *over) => false,
            () = self.stopping() => false,
            noted = self.bridge.maintain_members_after_a_pull_beside(now_secs()) => noted,
        }
    }

    /// Whether the line failed and nothing was answered since `asked_at`: a pull that is slow beside a file that goes up
    /// is no line that is gone.
    fn line_is_gone(&self, asked_at: i64) -> bool {
        let link = self.bridge.api().link().snapshot();
        link.failure.is_some() && link.last_ok_at.is_none_or(|at| at < asked_at)
    }

    /// The windows hear how a pull ended, in the words of a tick's own. `true`: that it did not get through.
    fn tell(&self, pull: Pull<'_>, asked_at: i64) -> bool {
        use crate::engine_status::State;
        let link = self.bridge.api().link();
        let status = finish_pulled_tick_payload(
            &self.tracker,
            pull,
            &link,
            asked_at,
            self.bridge.db(),
            self.bridge.transfers(),
        );
        let is_down = matches!(status.state, State::Offline | State::Error);
        emit_payload(&self.app, status);
        is_down
    }

    async fn stopping(&self) {
        while !self.bridge.is_stopping() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Task 2523 (F1), as the tick runs it: another device's version reaches the copy on this PC. On Linux it queues
    /// downloads, which the running step takes up.
    async fn stale_copies(&self) {
        // Windows: freeing work, so it waits for the start-up guard's pass (spec U4).
        #[cfg(target_os = "windows")]
        if !crate::unknown_check::STARTUP_GUARD.allows_freeing() {
            return;
        }
        let (bridge, root) = (self.bridge.clone(), self.sync_root.clone());
        match tokio::task::spawn_blocking(move || bridge.refresh_stale_copies(&root)).await {
            #[cfg(target_os = "windows")]
            Ok(Ok(pass)) if !pass.refetch.is_empty() => crate::engine_bridge::spawn_kept_batch(
                self.bridge.clone(),
                self.sync_root.clone(),
                self.kept.clone(),
                pass.refetch,
                self.paused.clone(),
            ),
            Ok(Ok(_)) => {}
            Ok(Err(error)) => tracing::warn!(%error, "stale copies: the pass did not complete; next tick retries"),
            Err(error) => tracing::warn!(%error, "stale copies: the pass panicked; next tick retries"),
        }
    }
}

/// One signal for what a pull beside a step applied: the debt it carried, this pull's ids and what a command left.
/// `true`: still owed because the shared bridge gate was busy, kept for the next look beside the step.
fn signal_owing_beside(db: &StateDb, ids: &[String], owed: &mut OwedWorkingSetSignal) -> bool {
    owed.take_command_debt();
    let merged = owed.merged_with(ids);
    if merged.is_empty() {
        return false;
    }
    let dropped = signal_file_provider_working_set(db, "remote_changes_applied", &merged);
    owed.record(dropped, merged);
    owed.is_owing()
}

/// When the next placeholder pass beside a step may run, after one that took `took` ended at `now`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn next_places_at(now: std::time::Instant, took: Duration) -> std::time::Instant {
    now + PLACES_EVERY.max(took.saturating_mul(10))
}

/// Windows: the placeholders of what the pulls beside a step brought.
#[cfg(target_os = "windows")]
#[derive(Default)]
struct Places {
    owed: bool,
    not_before: Option<std::time::Instant>,
}

#[cfg(target_os = "windows")]
impl Places {
    async fn after_a_pull(&mut self, sync_root: &Path, changed: bool) {
        self.owed |= changed;
        let began = std::time::Instant::now();
        if !self.owed || self.not_before.is_some_and(|at| began < at) {
            return;
        }
        self.owed = false;
        let root = sync_root.to_path_buf();
        // The rows the pull wrote are known (`state_db/files_touched.rs`); no path is named.
        let scope = super::Scope::Around(Default::default());
        let pass = tokio::task::spawn_blocking(move || crate::windows_cf::placeholder_passes(&root, &scope));
        if let Err(error) = pass.await {
            tracing::warn!(%error, "placeholder pass panicked; next tick retries");
        }
        self.not_before = Some(next_places_at(std::time::Instant::now(), began.elapsed()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On an account whose folders take half a minute to list, the pass runs once in five minutes, not back to back.
    #[test]
    fn the_placeholder_pass_beside_a_step_takes_at_most_a_tenth_of_the_time() {
        let now = std::time::Instant::now();
        assert_eq!(next_places_at(now, Duration::from_millis(5)), now + PLACES_EVERY);
        assert_eq!(next_places_at(now, Duration::from_secs(30)), now + Duration::from_secs(300));
    }

    /// The debt beside a step: a busy gate keeps the ids for the next pull, and a delivered signal clears them at
    /// once, so the step's end does not signal the same change again.
    #[test]
    fn a_signal_beside_a_step_clears_the_debt_only_when_it_went_well() {
        let mut owed = OwedWorkingSetSignal::owing(Vec::new());
        let ids = vec!["f-1".to_string()];
        let merged = owed.merged_with(&ids);
        owed.record(true, merged);
        assert!(owed.is_owing());
        assert_eq!(owed.merged_with(&[]), ids);
        let merged = owed.merged_with(&[]);
        owed.record(false, merged);
        assert!(!owed.is_owing(), "delivered: nothing left for the step's end");
        assert!(owed.merged_with(&[]).is_empty());
    }

    /// A step that hangs: the change the pull applied is signalled while the step still runs, and once the signal
    /// went well the same change is not owed again when the step ends. The gate is busy first, so the ids stay owed
    /// between looks; the port then delivers.
    #[cfg(target_os = "macos")]
    #[tokio::test(start_paused = true)]
    async fn a_change_beside_a_hanging_step_is_signalled_while_it_hangs_and_not_again_at_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        let ids = vec!["f-1".to_string()];
        let mut owed = OwedWorkingSetSignal::owing(Vec::new());
        let step = std::future::pending::<()>();
        tokio::pin!(step);
        let asked = tokio::select! {
            _ = &mut step => unreachable!("the step hangs"),
            asked = async {
                crate::file_provider_port::with_busy_gate(|| {
                    let before = super::super::SIGNALS_ASKED.with(|asked| asked.get());
                    let still_owed = signal_owing_beside(&db, &ids, &mut owed);
                    assert!(still_owed, "the busy gate dropped it, so the pull keeps it");
                    assert!(owed.merged_with(&[]).contains(&ids[0]), "and asks for what it applied");
                    super::super::SIGNALS_ASKED.with(|asked| asked.get()) - before
                })
            } => asked,
        };
        assert_eq!(asked, 1, "the signal was asked for while the step still hangs");

        struct Delivers;
        impl crate::file_provider_port::FileProviderPort for Delivers {
            fn signal_working_set(
                &self,
            ) -> Result<
                crate::file_provider_port::WorkingSetSignalOutcome,
                crate::finder_setup::error::FpError,
            > {
                Ok(crate::file_provider_port::WorkingSetSignalOutcome::Delivered)
            }
        }
        crate::file_provider_port::with_port(Arc::new(Delivers), || {
            let still_owed = signal_owing_beside(&db, &ids, &mut owed);
            assert!(!still_owed, "delivered: paid");
        });
        assert!(
            owed.merged_with(&[]).is_empty(),
            "the same change is not signalled a second time as new when the step ends"
        );
    }
}
