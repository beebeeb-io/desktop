//! How often the main window draws, in the log, for a test run that asks for it (`BEEBEEB_FRAME_STATS`): an idle window
//! draws nothing. 2026-12-22: the idle Files page used 40% of a core on a PC without a GPU.
//! One line every ten seconds that a poll runs in: polls, polls that found something new, frames presented, wakes.

use std::cell::Cell;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(10);

thread_local! {
    /// (since, polls, polls that changed something, presents and wakes at `since`)
    static WINDOW: Cell<Option<(Instant, u64, u64, u64, u64)>> = const { Cell::new(None) };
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
    WINDOW.with(|w| {
        let (since, polls, news, presents_then, wakes_then) = w.get().unwrap_or((now, 0, 0, presents, wakes));
        let (polls, news) = (polls + 1, news + u64::from(changed));
        if now.duration_since(since) < EVERY {
            w.set(Some((since, polls, news, presents_then, wakes_then)));
            return;
        }
        tracing::info!(
            ms = now.duration_since(since).as_millis() as u64,
            polls,
            changed = news,
            presents = presents.saturating_sub(presents_then),
            wakes = wakes.saturating_sub(wakes_then),
            "window frames"
        );
        w.set(Some((now, 0, 0, presents, wakes)));
    });
}
