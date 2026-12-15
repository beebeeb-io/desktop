//! "Hide Beebeeb from screen capture and remote desktop" on a Mac (SEC-15): every window of the app gets
//! `NSWindow.sharingType = NSWindowSharingNone`, so a screenshot, a recording or a screen share shows nothing of it;
//! the switch off puts `ReadOnly` back (AppKit's default). No entitlement, no new dependency.
//!
//! `NSApplication.windows` is the set: the main window, the flyout, the viewers and any later window. The switch
//! reaches the windows that exist when it changes; `refresh` reaches the ones made after it (the shell calls it from
//! its poll while the switch is on).

use std::sync::atomic::{AtomicBool, Ordering};

use super::PlatformError;

/// The switch as the platform was last told it: a window made later takes it.
static HIDDEN: AtomicBool = AtomicBool::new(false);

/// The app's windows, as far as this module needs them. The real one is `NSApplication`; a test is a list of
/// "is hidden from capture" flags.
pub(crate) trait AppWindows {
    fn count(&self) -> usize;
    /// Whether window `at` is hidden from capture (`sharingType` is none).
    fn hidden(&self, at: usize) -> bool;
    fn set_hidden(&self, at: usize, hidden: bool);
}

/// Sets every window that is not as `hide` says. How many it changed.
pub(crate) fn set_all(windows: &dyn AppWindows, hide: bool) -> usize {
    let mut changed = 0;
    for at in 0..windows.count() {
        if windows.hidden(at) != hide {
            windows.set_hidden(at, hide);
            changed += 1;
        }
    }
    changed
}

/// The switch changed: remember it and set every window of the app.
pub(crate) fn exclude(hide: bool) -> Result<(), PlatformError> {
    HIDDEN.store(hide, Ordering::SeqCst);
    with_windows(|windows| {
        set_all(windows, hide);
    })
}

/// The switch is on: a window made since is hidden too. Cheap when nothing changed.
pub(crate) fn refresh() {
    if HIDDEN.load(Ordering::SeqCst) {
        let _ = with_windows(|windows| {
            set_all(windows, true);
        });
    }
}

#[cfg(not(test))]
fn with_windows(body: impl FnOnce(&dyn AppWindows)) -> Result<(), PlatformError> {
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return Err(PlatformError::Os("the windows are set on the main thread only".into()));
    };
    body(&NsApp(mtm));
    Ok(())
}

#[cfg(not(test))]
struct NsApp(objc2::MainThreadMarker);

#[cfg(not(test))]
impl AppWindows for NsApp {
    fn count(&self) -> usize {
        objc2_app_kit::NSApplication::sharedApplication(self.0).windows().len()
    }
    fn hidden(&self, at: usize) -> bool {
        use objc2_app_kit::NSWindowSharingType;
        objc2_app_kit::NSApplication::sharedApplication(self.0)
            .windows()
            .iter()
            .nth(at)
            .is_some_and(|window| window.sharingType() == NSWindowSharingType::None)
    }
    fn set_hidden(&self, at: usize, hidden: bool) {
        use objc2_app_kit::NSWindowSharingType;
        if let Some(window) = objc2_app_kit::NSApplication::sharedApplication(self.0)
            .windows()
            .iter()
            .nth(at)
        {
            window.setSharingType(if hidden {
                NSWindowSharingType::None
            } else {
                NSWindowSharingType::ReadOnly
            });
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Tests only: the app's windows on this thread, each "hidden from capture" or not. A test build has no
    /// `NSApplication` to ask; `None`: no windows.
    pub(crate) static SPY_WINDOWS: std::cell::RefCell<Vec<bool>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn with_windows(body: impl FnOnce(&dyn AppWindows)) -> Result<(), PlatformError> {
    body(&Spy);
    Ok(())
}

#[cfg(test)]
struct Spy;

#[cfg(test)]
impl AppWindows for Spy {
    fn count(&self) -> usize {
        SPY_WINDOWS.with(|w| w.borrow().len())
    }
    fn hidden(&self, at: usize) -> bool {
        SPY_WINDOWS.with(|w| w.borrow().get(at).copied().unwrap_or(false))
    }
    fn set_hidden(&self, at: usize, hidden: bool) {
        SPY_WINDOWS.with(|w| {
            if let Some(flag) = w.borrow_mut().get_mut(at) {
                *flag = hidden;
            }
        });
    }
}

#[cfg(test)]
#[path = "macos_capture_tests.rs"]
mod tests;
