//! The pull beside a queue step. A step runs for as long as there is something to send, hours for a large upload, and
//! the loop's own pull waits for it: until the step ends, this asks for the other devices' changes every
//! [`PULL_EVERY`] and applies them. On a Mac the wait for the next tick is such a step too: what changed elsewhere is in
//! Finder within ten seconds, for one small request each time. With the live line open ([`super::live`]) a look comes
//! when the server says so, and the timed one only every [`LIVE_EVERY`].
//!
//! It is polled with the step, on the runner's own task: it ends with it, and holds nothing after it.

use super::live::{GAP_AT_REST, GAP_IN_A_STEP, LIVE_EVERY, LiveLink};
use super::*;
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
    #[cfg(target_os = "windows")]
    pub(super) kept: Arc<crate::engine_bridge::KeptRefetch>,
}

impl BesidePull {
    /// Run `step` to its end, with a pull every [`PULL_EVERY`] beside it. How many items those pulls changed is kept for
    /// the tick ([`LoopState::changed_beside`]).
    pub(super) async fn beside<T>(&self, lock: PullLock, step: impl Future<Output = T>) -> T {
        self.beside_every(PULL_EVERY, lock, step).await
    }

    pub(super) async fn beside_every<T>(
        &self,
        every: Duration,
        lock: PullLock,
        step: impl Future<Output = T>,
    ) -> T {
        let (over, ended) = tokio::sync::watch::channel(false);
        let step = async {
            let out = step.await;
            let _ = over.send(true);
            out
        };
        tokio::join!(step, self.pulls(every, lock, ended)).0
    }

    async fn pulls(&self, every: Duration, lock: PullLock, mut ended: tokio::sync::watch::Receiver<bool>) {
        #[cfg(target_os = "windows")]
        let mut places = Places::default();
        let mut told_down = false;
        let mut asked_last = tokio::time::Instant::now();
        // The last look did not get through: the next one comes after `every`, also with the live line open.
        let mut missed = false;
        loop {
            let gap = if self.state.is_busy() { GAP_IN_A_STEP } else { GAP_AT_REST };
            let every_now = if self.live.is_open() && !missed { every.max(LIVE_EVERY) } else { every };
            tokio::select! {
                biased;
                _ = ended.wait_for(|over| *over) => break,
                () = self.live.look_due(asked_last + gap) => {}
                () = tokio::time::sleep(every_now) => {}
            }
            if self.bridge.is_stopping() {
                break;
            }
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
                    let _turn = match lock {
                        PullLock::Held => None,
                        PullLock::Free => match self.state.pull.try_lock() {
                            Ok(turn) => Some(turn),
                            Err(_) => {
                                self.live.say();
                                continue;
                            }
                        },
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
                self.state.changed_beside.fetch_add(ids.len(), Ordering::SeqCst);
                tracing::info!(items = ids.len(), "changes of other devices applied beside a queue step");
                // The windows read their lists again now; while files move a later report says it.
                if let Some(status) = self.tracker.note_change_now() {
                    emit_payload(&self.app, status);
                }
                if signal_file_provider_working_set(self.bridge.db(), "remote_changes_applied", &ids) {
                    #[cfg(target_os = "macos")]
                    owe_working_set_signal(&ids);
                }
                self.stale_copies().await;
            }
            #[cfg(target_os = "windows")]
            places.after_a_pull(&self.sync_root, !ids.is_empty()).await;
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
}
