//! The line in Files that Beebeeb doesn't open at login, so nothing syncs until it is opened (`BannerKind::StartOff`).
//! Its button is the only thing here that turns the switch on: nothing does it by itself.
//! It is said once per computer: once it was on screen, the settings file holds that (`Engine::tell_start_off`).

use super::BannerKind;
use crate::State;
use crate::shell::app::{Screen, Section};

pub const WORDS: &str = "Beebeeb doesn't open when you log in, so nothing syncs until you open it.";
pub const BUTTON: &str = "Turn on";

/// The line is on screen now: it is not said again after this run. Asked by the window's poll.
pub(crate) fn seen(s: &mut State) {
    if !s.settings.drive.start_note_unseen() {
        return;
    }
    let files = matches!(s.shell.app.screen(), Screen::Drive(route) if route.section == Section::Files);
    // A line that gives way to another banner was not seen.
    if files && s.shell.main_is_visible() && matches!(s.banner(), Some((BannerKind::StartOff, _))) {
        s.settings.drive.start_note_shown();
    }
}
