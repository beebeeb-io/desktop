//! The switch reaches every window of the app through the platform call the shell makes, and a window made later.

use super::*;
use crate::shell::platform::macos::MacPlatform;
use crate::shell::platform::Platform;

fn windows(flags: &[bool]) {
    SPY_WINDOWS.with(|w| *w.borrow_mut() = flags.to_vec());
}

fn flags() -> Vec<bool> {
    SPY_WINDOWS.with(|w| w.borrow().clone())
}

/// SEC-15: `MacPlatform` did not override `set_capture_exclusion`: the switch said "On" and no window was hidden.
#[test]
fn the_platform_call_hides_every_window_and_shows_them_again() {
    windows(&[false, false, false]);
    assert_eq!(MacPlatform.set_capture_exclusion(None, true), Ok(()));
    assert_eq!(flags(), [true, true, true], "every window is hidden from capture");
    assert_eq!(MacPlatform.set_capture_exclusion(None, false), Ok(()));
    assert_eq!(flags(), [false, false, false], "and shown again");
}

/// A window made after the switch went on (a viewer, the flyout) takes it on the shell's next poll.
#[test]
fn a_window_made_later_is_hidden_on_the_next_refresh() {
    windows(&[false]);
    MacPlatform.set_capture_exclusion(None, true).unwrap();
    SPY_WINDOWS.with(|w| w.borrow_mut().push(false));
    assert_eq!(flags(), [true, false], "the new window starts visible");
    MacPlatform.refresh_capture_exclusion();
    assert_eq!(flags(), [true, true]);
    // Switched off: a refresh leaves windows alone.
    MacPlatform.set_capture_exclusion(None, false).unwrap();
    SPY_WINDOWS.with(|w| w.borrow_mut().push(true));
    MacPlatform.refresh_capture_exclusion();
    assert_eq!(flags(), [false, false, true]);
}

#[test]
fn a_window_already_as_asked_is_not_touched() {
    windows(&[true, false]);
    assert_eq!(set_all(&Spy, true), 1);
    assert_eq!(set_all(&Spy, true), 0);
}
