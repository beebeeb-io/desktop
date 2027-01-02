//! The live line in the loop: the server says that something changed, and the change log is asked at once.
//! It only says "look now": what changed is read from the change log and applied as before.
//! Without the line every timed look goes on as before, and nobody is told that it is not there.

use super::*;
use crate::api_client::live::{LiveLines, Said};

/// How often the change log is still asked for while the line is open.
pub(super) const LIVE_EVERY: Duration = Duration::from_secs(30);
/// Changes come in groups: this long after the first word the change log is asked, once for all of them.
const SETTLE: Duration = Duration::from_millis(300);
/// How long at least between two looks while the loop rests.
pub(super) const GAP_AT_REST: Duration = Duration::from_secs(2);
/// How long at least between two looks beside a step that sends.
pub(super) const GAP_IN_A_STEP: Duration = Duration::from_secs(5);
/// What others share is asked for with a whole tick, at most this often.
const SHARES_GAP: Duration = Duration::from_secs(5);
/// A line that was open this long worked: when it ends, the next one is opened soon.
const STEADY: Duration = Duration::from_secs(60);
/// How often it looks whether sync is paused.
const HELD_EVERY: Duration = Duration::from_secs(1);
/// The longest wait between two tries, before the spread.
const BACK_OFF_CAP_MS: u64 = 300_000;

/// What the line and the loop tell each other.
#[derive(Default)]
pub(super) struct LiveLink {
    /// Something changed since the last look began.
    said: AtomicBool,
    came: tokio::sync::Notify,
    open: AtomicBool,
    again: tokio::sync::Notify,
}

impl LiveLink {
    pub(super) fn say(&self) {
        self.said.store(true, Ordering::SeqCst);
        self.came.notify_one();
    }

    /// A look starts now: what was said before it is answered by it.
    pub(super) fn looked(&self) {
        self.said.store(false, Ordering::SeqCst);
    }

    pub(super) fn is_open(&self) -> bool {
        self.open.load(Ordering::SeqCst)
    }

    /// This computer slept: the line that was open is most likely dead, and nobody has told us yet.
    pub(super) fn open_again(&self) {
        self.again.notify_one();
    }

    /// Returns when something was said, [`SETTLE`] later, and never before `not_before`. Dropped earlier it loses
    /// nothing: the word stays.
    pub(super) async fn look_due(&self, not_before: tokio::time::Instant) {
        while !self.said.load(Ordering::SeqCst) {
            self.came.notified().await;
        }
        tokio::time::sleep(SETTLE).await;
        tokio::time::sleep_until(not_before).await;
        self.looked();
    }
}

/// How the wait on one line ended.
enum Over {
    Held,
    Again,
    /// The line ended or did not open; whether it was open.
    Ended(bool),
}

/// Keeps one live line open while sync runs, and opens the next one when it ends. Never returns; the runner aborts it
/// when it ends.
pub(super) async fn run_live(
    api: Arc<ApiClient>,
    live: Arc<LiveLink>,
    transfers: Arc<crate::transfer_progress::TransferBoard>,
    sync_paused: Arc<AtomicBool>,
) {
    let mut failed = 0u32;
    loop {
        while is_held(&sync_paused) {
            tokio::time::sleep(HELD_EVERY).await;
        }
        let began = tokio::time::Instant::now();
        let over = tokio::select! {
            biased;
            () = held(&sync_paused) => Over::Held,
            () = live.again.notified() => Over::Again,
            was_open = one_line(&api, &live, &transfers) => Over::Ended(was_open),
        };
        if live.open.swap(false, Ordering::SeqCst) {
            tracing::debug!("the live line ended");
        }
        let wait = match over {
            Over::Held => continue,
            Over::Again => {
                failed = 0;
                continue;
            }
            Over::Ended(true) if began.elapsed() >= STEADY => {
                failed = 0;
                // A server that restarts is not asked by everybody in one second.
                let spread_ms = rand::Rng::gen_range(&mut rand::thread_rng(), 500..=5000);
                Duration::from_millis(spread_ms)
            }
            Over::Ended(_) => {
                failed = failed.saturating_add(1);
                let permille = rand::Rng::gen_range(&mut rand::thread_rng(), 0..=1000);
                back_off(failed, permille)
            }
        };
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = live.again.notified() => failed = 0,
        }
    }
}

/// Sync is paused, by the person or by this computer (a metered network, the battery saver).
fn is_held(sync_paused: &AtomicBool) -> bool {
    sync_paused.load(Ordering::Relaxed) || crate::power::current().is_some()
}

/// Returns once sync is paused.
async fn held(sync_paused: &AtomicBool) {
    while !is_held(sync_paused) {
        tokio::time::sleep(HELD_EVERY).await;
    }
}

/// How long to wait after `failed` lines in a row that did not hold: 2 s, doubled each time, at most five minutes, and
/// spread from half of it (`permille` 0) to one and a half times it (1000). Every failure waits like this, whatever the
/// server answered.
pub(super) fn back_off(failed: u32, permille: u32) -> Duration {
    let base = 2_000u64
        .saturating_mul(2u64.saturating_pow(failed.saturating_sub(1)))
        .min(BACK_OFF_CAP_MS);
    Duration::from_millis(base * (500 + u64::from(permille)) / 1000)
}

/// One line, from its key to its end. Whether it was open.
async fn one_line(api: &ApiClient, live: &LiveLink, transfers: &crate::transfer_progress::TransferBoard) -> bool {
    let Ok(token) = api.stream_token().await else {
        return false;
    };
    let opened = api.open_live_line(&token).await;
    drop(token);
    let Ok(mut resp) = opened else {
        return false;
    };
    live.open.store(true, Ordering::SeqCst);
    tracing::debug!("the live line is open");
    // What changed while no line was open is asked for once.
    live.say();
    let mut lines = LiveLines::default();
    let mut shares_asked: Option<tokio::time::Instant> = None;
    let mut owes_shares = false;
    while let Ok(Some(bytes)) = resp.chunk().await {
        for said in lines.feed(&bytes) {
            match said {
                Said::Change => live.say(),
                Said::Shares => owes_shares = true,
            }
        }
        // Within the gap it stays owed: the next bytes ask for it, and the server says something every 30 s.
        if owes_shares && shares_asked.is_none_or(|at| at.elapsed() >= SHARES_GAP) {
            owes_shares = false;
            shares_asked = Some(tokio::time::Instant::now());
            transfers.ask_pull_now();
        }
    }
    true
}
