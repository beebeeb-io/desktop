//! What does not wait for the next tick ([`TICK_INTERVAL`]): a change made here, and what changed elsewhere while this
//! computer slept.

use super::*;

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

/// Asks the loop for a queue step once a change made here rested ([`crate::engine_bridge::new_change_is_due`]), and for a
/// whole tick right after this computer woke up: the interval of the ticks does not count the time a Mac sleeps. A step
/// waits out a pause, as the change does. Never returns; the runner aborts it when it ends.
pub(super) async fn run_soon(
    send_phase: Arc<SendPhaseLink>,
    transfers: Arc<crate::transfer_progress::TransferBoard>,
    sync_paused: Arc<AtomicBool>,
) {
    let mut ticker = tokio::time::interval(LOOK_EVERY);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut looked_at = now_secs();
    let mut woke: Option<(tokio::time::Instant, usize)> = None;
    loop {
        ticker.tick().await;
        let now = now_secs();
        if now - std::mem::replace(&mut looked_at, now) >= SLEPT_SECS {
            transfers.ask_pull_now();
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
        let paused = sync_paused.load(Ordering::Relaxed) || crate::power::current().is_some();
        if !paused && crate::engine_bridge::new_change_is_due(now) {
            send_phase.nudge();
        }
    }
}
