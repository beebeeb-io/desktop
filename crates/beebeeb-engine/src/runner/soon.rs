//! What does not wait for the next tick ([`TICK_INTERVAL`]): a change made here, what changed elsewhere while this
//! computer slept or the window was not in front, and what waited for the connection once it is back.

use super::live::LiveLink;
use super::*;
use crate::link_health::LinkFailureKind;

/// How often it looks: a clock and a short list in memory.
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// So many seconds between two looks: this computer slept. (A clock that was set forward looks the same and costs one
/// pull.)
const SLEPT_SECS: i64 = 10;
/// After a sleep the network can take a moment to come back: while the line is down, the pull is asked for again this
/// long after the wake-up. After the last of them the ticks go on as always.
const ASKED_AGAIN: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
];
/// Without a connection a pull fails at once, so it is asked for this often: the first one that gets through is not half
/// a minute late.
const NO_CONNECTION_EVERY: Duration = Duration::from_secs(10);
/// A window that comes to the front asks for what changed elsewhere, at most this often.
const FOR_THE_WINDOW_EVERY: Duration = Duration::from_secs(10);
/// A window came to the front since a pull was last asked for.
static WINDOW_CAME: AtomicBool = AtomicBool::new(false);
/// A line that was gone this long left changes waiting for minutes ([`crate::engine_bridge::line_is_back`]). A shorter
/// one did not, and one request the server is slow with is no line that is gone: others are answered meanwhile.
const GONE_SECS: i64 = 60;

/// The app's window came to the front: what it lists is asked for within a second, not at the next tick. Never waits, and
/// does nothing while no engine runs.
pub fn window_in_front() {
    WINDOW_CAME.store(true, Ordering::Relaxed);
}

/// Asks the loop for a queue step once a change made here rested ([`crate::engine_bridge::new_change_is_due`]) or the
/// line came back, and for a whole tick right after this computer woke up (the interval of the ticks does not count the
/// time a Mac sleeps) or the window came to the front, and now and then while there is no connection. A step waits out a
/// pause, as the change does. Never returns; the runner aborts it when it ends.
pub(super) async fn run_soon(
    send_phase: Arc<SendPhaseLink>,
    transfers: Arc<crate::transfer_progress::TransferBoard>,
    sync_paused: Arc<AtomicBool>,
    live: Arc<LiveLink>,
) {
    let mut ticker = tokio::time::interval(LOOK_EVERY);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut looked_at = now_secs();
    let mut woke: Option<(tokio::time::Instant, usize)> = None;
    let mut gone_since: Option<i64> = None;
    let mut asked_at = tokio::time::Instant::now();
    loop {
        ticker.tick().await;
        let now = now_secs();
        let paused = sync_paused.load(Ordering::Relaxed) || crate::power::current().is_some();
        if now - std::mem::replace(&mut looked_at, now) >= SLEPT_SECS {
            transfers.ask_pull_now();
            live.open_again();
            woke = Some((tokio::time::Instant::now(), 0));
        }
        if let Some((at, asked)) = woke {
            match ASKED_AGAIN.get(asked) {
                Some(wait) if at.elapsed() >= *wait => {
                    if send_phase.link_failure().is_some() {
                        transfers.ask_pull_now();
                    }
                    woke = Some((at, asked + 1));
                }
                Some(_) => {}
                None => woke = None,
            }
        }
        match send_phase.link_failure() {
            Some((failure, _)) => {
                gone_since.get_or_insert(now);
                if !paused && failure.kind == LinkFailureKind::Offline && asked_at.elapsed() >= NO_CONNECTION_EVERY {
                    asked_at = tokio::time::Instant::now();
                    transfers.ask_pull_now();
                }
            }
            None => {
                let was_gone = gone_since.take().is_some_and(|since| now - since >= GONE_SECS);
                if was_gone && crate::engine_bridge::line_is_back() {
                    send_phase.nudge();
                }
            }
        }
        if !paused && WINDOW_CAME.load(Ordering::Relaxed) && asked_at.elapsed() >= FOR_THE_WINDOW_EVERY {
            WINDOW_CAME.store(false, Ordering::Relaxed);
            asked_at = tokio::time::Instant::now();
            transfers.ask_pull_now();
        }
        if !paused && crate::engine_bridge::new_change_is_due(now) {
            send_phase.nudge();
        }
    }
}
