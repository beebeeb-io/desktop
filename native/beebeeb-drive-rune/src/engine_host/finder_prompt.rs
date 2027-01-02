//! The Files window's prompt for a Finder that is turned off in System Settings (macOS): the one rule for when it
//! stands, and the two lines the app writes when it appears and when it goes.
//!
//! The Finder setup reconciler (`finder_setup`) lands `UserDisabled` when Beebeeb's File Provider extension is
//! switched off in System Settings; Settings › Beebeeb in Finder already says so. This reads the same state for the
//! window's banner (`GlobalStatus::finder_off`, `frames::global::finder_off`): [`turned_off`] is the rule, [`Watch`]
//! reads it for `EngineGlobalSource` and writes the lines. The state is read on every draw and after every ring of
//! the reconciler's publish, so the prompt goes by itself once the person turned the switch on (the reconciler reads
//! the switch when the app comes forward, and every few seconds while a window shows: `finder_setup`).
//!
//! Must not: decide a Finder state (the reconciler does), read an OS error, or log a path or a name: the lines hold
//! state words only.

use std::sync::atomic::{AtomicBool, Ordering};

use beebeeb_engine::finder_setup::driver::FinderSetupView;
use beebeeb_engine::surfaces::phase::{FinderFailureReason, FinderSetup};

/// The reconciler's own words for "turned off in System Settings": `UserDisabled`, and a failure whose reason is
/// that (Settings › Beebeeb in Finder gives both the same sentence and the same button).
pub fn is_off(view: &FinderSetupView) -> bool {
    view.setup == FinderSetup::UserDisabled
        || (view.setup == FinderSetup::Failed && view.reason == Some(FinderFailureReason::UserDisabled))
}

/// Does the Files window prompt? `open`: the window shows Files, so the app is signed in and unlocked. Never while
/// Finder is still being set up, not known yet, ready or failed for another reason, and never signed out or locked.
pub fn turned_off(open: bool, view: &FinderSetupView) -> bool {
    open && is_off(view)
}

/// What the prompt was at the last look, so a change is written once.
#[derive(Default)]
pub struct Watch {
    shown: AtomicBool,
}

impl Watch {
    /// The prompt now, for a window that is `open` (signed in and unlocked): the reconciler's published view, read
    /// without waiting. A change since the last look writes one line (stderr and the log file). Never on another system.
    pub fn read(&self, open: bool) -> bool {
        let view = super::finder_setup::view();
        let off = cfg!(target_os = "macos") && turned_off(open, &view);
        self.note(off, open, view.setup);
        off
    }

    /// Writes the line for a change of `off` since the last look; nothing when it did not change.
    fn note(&self, off: bool, open: bool, setup: FinderSetup) {
        if self.shown.swap(off, Ordering::SeqCst) != off {
            say(off, open, setup);
        }
    }
}

/// The line for the prompt appearing (`shown`) or going, on stderr (the real-app test keeps the app's stderr) and in
/// the log file (a launch from the Dock has no stderr). State words only: never a path, a name or an OS message. When
/// it goes it says why: Finder is being set up or ready (the person turned the switch on), the window is locked or
/// signed out, or Finder is in another state. Each log call carries its own literal: the log file keeps a word only
/// when `log_file/vocabulary.txt` has it, and that list is made from the literals at these calls.
fn say(shown: bool, open: bool, setup: FinderSetup) {
    if shown {
        eprintln!("beebeeb files: the Finder prompt is shown (Finder is turned off in System Settings)");
        tracing::info!("files: the Finder prompt is shown, Finder is turned off in System Settings");
    } else if !open {
        eprintln!("beebeeb files: the Finder prompt is gone (signed out or locked)");
        tracing::info!("files: the Finder prompt is gone, signed out or locked");
    } else if setup == FinderSetup::Ready {
        eprintln!("beebeeb files: the Finder prompt is gone (Finder is ready)");
        tracing::info!("files: the Finder prompt is gone, Finder is ready");
    } else if setup == FinderSetup::Adding {
        eprintln!("beebeeb files: the Finder prompt is gone (Finder is being set up)");
        tracing::info!("files: the Finder prompt is gone, Finder is being set up");
    } else {
        eprintln!("beebeeb files: the Finder prompt is gone (Finder is not turned off)");
        tracing::info!("files: the Finder prompt is gone, Finder is not turned off");
    }
}

#[cfg(test)]
#[path = "finder_prompt_tests.rs"]
mod tests;
