//! The Theme setting (Dark, Light, System) as every window reads it.
//!
//! The main window, the popover and the tray tip have their own state types on one UI thread, so the choice is kept
//! per UI thread, not in any of them (and so tests that run in parallel do not see each other's).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::Cx;

use crate::frames::settings::source::ThemeChoice;

thread_local! {
    static CHOICE: Cell<ThemeChoice> = const { Cell::new(ThemeChoice::System) };
    static ON_CHANGE: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
}

/// Whether a view draws dark: the person's choice, else the system's mode. The only place a view asks.
pub fn dark<S>(cx: &Cx<S>) -> bool {
    match CHOICE.get() {
        ThemeChoice::System => cx.system_dark(),
        ThemeChoice::Light => false,
        ThemeChoice::Dark => true,
    }
}

/// The setting as it is now: the settings source calls this at start, on a change, and when a failed save puts the
/// old choice back. A new value asks every window to draw again ([`on_change`]).
pub fn set_choice(choice: ThemeChoice) {
    if CHOICE.replace(choice) == choice {
        return;
    }
    // A Mac: AppKit's own drawing (tooltips, menus, scroll bars, the window frame) follows the app's appearance.
    #[cfg(target_os = "macos")]
    set_app_appearance(choice);
    if let Some(redraw) = ON_CHANGE.with_borrow(Clone::clone) {
        redraw();
    }
}

/// What a change of the choice does on this UI thread: the running app redraws its three windows (`shell::run`).
pub fn on_change(redraw: impl Fn() + 'static) {
    ON_CHANGE.set(Some(Rc::new(redraw)));
}

/// The app's own appearance; nothing is set for System, so the app follows macOS again. AppKit is the main thread's:
/// off it (tests) nothing happens.
#[cfg(target_os = "macos")]
fn set_app_appearance(choice: ThemeChoice) {
    use objc2::runtime::AnyObject;
    use objc2::{MainThreadMarker, class, msg_send};
    use objc2_foundation::ns_string;

    if MainThreadMarker::new().is_none() {
        return;
    }
    let name = match choice {
        ThemeChoice::System => None,
        ThemeChoice::Light => Some(ns_string!("NSAppearanceNameAqua")),
        ThemeChoice::Dark => Some(ns_string!("NSAppearanceNameDarkAqua")),
    };
    // SAFETY: main thread (checked above). NSApplication's shared instance lives for the process; `appearanceNamed:`
    // returns an autoreleased NSAppearance or nil, and `setAppearance:` takes either and retains it.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let appearance: *mut AnyObject = match name {
            Some(name) => msg_send![class!(NSAppearance), appearanceNamed: name],
            None => std::ptr::null_mut(),
        };
        let _: () = msg_send![app, setAppearance: appearance];
    }
}
