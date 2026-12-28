//! The notices outside the window: the one function that shows them ([`show`]), and what the one about files only the
//! person can open yet in a folder they share (DW-0531) says and does. One per batch
//! (`SharedUi::take_only_yours_notice`), and its click opens the question in the window ([`clicked`]).
//!
//! Must not: name a folder, a person, a file or an address. Holds no token, key or link.

use beebeeb_engine::host::Notice;

/// The notification's title.
pub const TITLE: &str = "Files in a folder you share aren't shared yet";
/// Its line: no folder name, no file name, no person.
pub const BODY: &str = "The others can't open them yet. Open Beebeeb if you want to share them.";
/// Settings' line for the switch this kind of notification is under.
pub const SETTING_WORDS: &str = "When a file changed in two places, or isn't shared yet";

/// A notice as a Windows toast (`windows_toast::show`) or a Mac notification (`macos_notify::show`): one rule
/// (`notice_rules`), two OS calls.
pub(crate) fn show(notice: &Notice) {
    #[cfg(windows)]
    crate::shell::platform::windows_toast::show(notice);
    #[cfg(target_os = "macos")]
    crate::shell::platform::macos_notify::show(notice);
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = notice;
}

/// The main window, which a click opens on the question. Empty until the app has one (`shell::run`).
#[cfg(any(windows, target_os = "macos"))]
static MAIN: std::sync::Mutex<Option<rune::AppHandle<crate::State>>> = std::sync::Mutex::new(None);

/// Clicks go to this window. On a Mac the system is told who takes them, before the app's loop runs: the click that
/// starts the app arrives as soon as it does.
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn clicks_go_to(main: rune::AppHandle<crate::State>) {
    *MAIN.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(main);
    #[cfg(target_os = "macos")]
    crate::shell::platform::macos_notify::take_clicks();
}

/// The notification about files not shared yet was clicked. Called on a thread of the system's: the window is reached on
/// its own turn.
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn clicked() {
    let main = MAIN.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    if let Some(main) = main {
        main.update(|s, _| crate::shell::host::review_shares(s));
    }
}

/// Another notification was clicked on a Mac: the window is woken and goes to its place.
#[cfg(target_os = "macos")]
pub(crate) fn follow_clicks() {
    let main = MAIN.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    if let Some(main) = main {
        main.update(|s, _| crate::shell::host::follow_notification_clicks(s));
    }
}
