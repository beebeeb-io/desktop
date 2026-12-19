//! The Files window's prompt for a Finder that is turned off (macOS). After a first install macOS leaves Beebeeb's
//! File Provider extension switched off in System Settings: nothing shows in Finder, nothing is kept on this Mac, and
//! until now only Settings › Beebeeb in Finder said so. The prompt is one more banner of the window's one banner
//! (`BannerKind::FinderOff`): what is wrong, what it means, the three steps, and one button for System Settings.
//!
//! The words are plain and name what the Mac's own screen says (System Settings › General › Login Items &
//! Extensions, the (i) next to Beebeeb under Extensions, the File Provider switch: run 1 of the real-app test).
//! Whether it shows is `GlobalStatus::finder_off`, which the engine host sets from the reconciler's own state
//! (`engine_host::finder_prompt`); it goes by itself once that state moves, and nothing dismisses it.
//!
//! Must not: decide a Finder state, or read the OS. The button asks the shell for the page the Settings page's own
//! button asks for (`Intent::Open(OPEN_SYSTEM_SETTINGS)`); nothing here starts a process.

use crate::ui::banner::Run;
use crate::State;

/// What is wrong.
pub const TITLE: &str = "Beebeeb is turned off in Finder on this Mac.";
/// What it means for the person.
pub const MEANING: &str = "Your files do not show in Finder and are not kept on this Mac. Beebeeb itself still works.";
/// What to do: three short steps, the names System Settings gives on macOS 26.
pub const STEPS: [&str; 3] = [
    "1. Open System Settings \u{203A} General \u{203A} Login Items & Extensions.",
    "2. Under Extensions, press the (i) next to Beebeeb.",
    "3. Switch File Provider on.",
];
/// The one button: it opens System Settings where Login Items & Extensions is (step 1).
pub const BUTTON: &str = "Open System Settings";
/// What the status line says of the copies on this Mac while the prompt stands: no count of files "on this Mac",
/// "available offline" or "online only" that Finder cannot back (Finder is the source of those marks).
pub const STATUS_WORDS: &str = "Not in Finder";

/// The prompt's paragraphs, one run each: the headline with what it means, then each step on a line of its own.
pub fn paragraphs() -> Vec<Run> {
    let mut runs = vec![Run::Words(format!("{TITLE} {MEANING}"))];
    runs.extend(STEPS.iter().map(|step| Run::Words((*step).to_string())));
    runs
}

/// The button's press: System Settings, through the shell, as the Settings page's "Open System Settings" does.
pub fn open_system_settings(s: &mut State) {
    eprintln!("beebeeb files: the Finder prompt asked for System Settings");
    tracing::info!("files: the Finder prompt asked for System Settings");
    s.settings.ask(crate::frames::settings::Intent::Open(
        crate::frames::settings::finder::OPEN_SYSTEM_SETTINGS,
    ));
}
