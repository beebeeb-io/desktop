//! How often the main window draws, in the log, for a test run that asks for it (`BEEBEEB_FRAME_STATS`): an idle window
//! draws nothing. 2026-12-22: the idle Files page used 40% of a core on a PC without a GPU.
//! One line every ten seconds that a poll runs in: polls, polls that found something new, frames presented, wakes.

use std::cell::Cell;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(10);

/// What was counted since the last line.
#[derive(Clone, Copy)]
struct Counted {
    since: Instant,
    polls: u64,
    changed: u64,
    presents_then: u64,
    wakes_then: u64,
}

thread_local! {
    static COUNTED: Cell<Option<Counted>> = const { Cell::new(None) };
}

fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| std::env::var_os("BEEBEEB_FRAME_STATS").is_some())
}

/// At the end of every poll of the main window.
pub(crate) fn note(shell: &super::host::Shell, changed: bool) {
    if !asked() {
        return;
    }
    let slot = shell.main_window_slot();
    let Some(stats) = slot.lock().ok().and_then(|main| main.as_ref().map(rune::WindowHandle::surface_stats)) else {
        return;
    };
    let (presents, wakes, now) = (stats.totals.presents, stats.totals.wakes, Instant::now());
    let fresh = Counted {
        since: now,
        polls: 0,
        changed: 0,
        presents_then: presents,
        wakes_then: wakes,
    };
    let mut c = COUNTED.get().unwrap_or(fresh);
    c.polls += 1;
    c.changed += u64::from(changed);
    if now.duration_since(c.since) < EVERY {
        COUNTED.set(Some(c));
        return;
    }
    tracing::info!(
        ms = now.duration_since(c.since).as_millis() as u64,
        polls = c.polls,
        changed = c.changed,
        presents = presents.saturating_sub(c.presents_then),
        wakes = wakes.saturating_sub(c.wakes_then),
        "window frames"
    );
    COUNTED.set(Some(fresh));
}
