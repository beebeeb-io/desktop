//! A quit the Mac asks for (⌘Q, the app menu, the Dock's Quit, another app's quit event, a log-out, restart or
//! shut-down) comes to AppKit's `applicationShouldTerminate:`. With nothing unsaved it quits at once. Else the answer
//! is "later": the one unsaved-changes question (`frames::viewers::unsaved_guard`) comes to the front, and its Save or
//! Discard says yes, its Cancel no (which also cancels a log-out).
//!
//! The quits the app starts itself (`Tx::quit`) do not come here: they ask before they call it.

#[cfg(target_os = "macos")]
pub(crate) use mac::{answer, install, unhide};

/// Off a Mac an app is not hidden as a whole.
#[cfg(not(target_os = "macos"))]
pub(crate) fn unhide() {}

/// Off a Mac the system waits for no answer.
#[cfg(not(target_os = "macos"))]
pub(crate) fn answer(_quit: bool) -> bool {
    false
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_char, c_void};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, PoisonError};

    use objc2::runtime::{AnyClass, AnyObject, Sel};
    use objc2::{msg_send, sel};
    use objc2_app_kit::NSApplication;
    use objc2_foundation::{MainThreadMarker, NSArray, NSRunLoop, NSRunLoopCommonModes};

    use crate::State;
    use crate::frames::viewers::unsaved_guard::{Then, ask, window_holds};

    /// `NSApplicationTerminateReply`.
    const CANCEL: usize = 0;
    const NOW: usize = 1;
    const LATER: usize = 2;

    /// The main window, where the question is asked.
    static MAIN: Mutex<Option<rune::AppHandle<State>>> = Mutex::new(None);
    /// AppKit waits for `replyToApplicationShouldTerminate:`.
    static OWED: AtomicBool = AtomicBool::new(false);

    unsafe extern "C" {
        fn class_replaceMethod(
            class: *const AnyClass,
            selector: Sel,
            implementation: *const c_void,
            types: *const c_char,
        ) -> *const c_void;
        fn CFRunLoopGetMain() -> *const c_void;
        fn CFRunLoopWakeUp(run_loop: *const c_void);
    }

    extern "C" fn should_terminate(_: *mut AnyObject, _: Sel, _: *mut AnyObject) -> usize {
        // Kept true after every turn of the window's events (`install`'s caller, `App::turn_scope`).
        if !window_holds() {
            return NOW;
        }
        let Some(main) = MAIN.lock().unwrap_or_else(PoisonError::into_inner).clone() else {
            return NOW;
        };
        // Here, not only through `open_main`: this call is outside the window's own handlers, and the log-out it holds
        // must show why.
        unhide();
        if OWED.swap(true, Ordering::SeqCst) {
            // Asked again while the question is up: it stays the one question.
            main.update(|s, _| s.shell.open_main());
            return CANCEL;
        }
        // The window's state is reached on its own turn, after this call returned.
        main.update(|s, _| {
            if !ask(s, Then::Quit) {
                answer(true);
            }
        });
        LATER
    }

    /// Brings a hidden app (Cmd+H, Hide Others) back and to the front. Off the main thread: nothing.
    pub(crate) fn unhide() {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let app = NSApplication::sharedApplication(mtm);
        app.unhide(None);
        #[allow(deprecated)] // `activate` is macOS 14's
        app.activateIgnoringOtherApps(true);
    }

    /// Gives AppKit the answer it waits for. `false`: it waits for none. The reply is sent from the run loop, never
    /// from inside a handler of the window's loop: a yes ends the app before the call returns.
    pub(crate) fn answer(quit: bool) -> bool {
        if !OWED.swap(false, Ordering::SeqCst) {
            return false;
        }
        let reply = block2::RcBlock::new(move || {
            if let Some(mtm) = MainThreadMarker::new() {
                NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(quit);
            }
        });
        // SAFETY: the block holds a bool only; the common modes include the modal one AppKit waits in.
        unsafe {
            let modes = NSArray::from_slice(&[NSRunLoopCommonModes]);
            NSRunLoop::mainRunLoop().performInModes_block(&modes, &reply);
            CFRunLoopWakeUp(CFRunLoopGetMain());
        }
        true
    }

    /// Puts the answer on the app's delegate, in place of Rune's (which always says now) or before it (Rune then leaves
    /// ours). On the main thread, once the app's loop runs.
    pub(crate) fn install(main: rune::AppHandle<State>) {
        let Some(mtm) = MainThreadMarker::new() else { return };
        *MAIN.lock().unwrap_or_else(PoisonError::into_inner) = Some(main);
        let app = NSApplication::sharedApplication(mtm);
        // SAFETY: AppKit calls and a runtime change on the main thread. The function has the selector's ABI (the reply is
        // an `NSUInteger`, `Q` on 64-bit), and only this one method of the delegate's class changes.
        unsafe {
            let delegate: *mut AnyObject = msg_send![&app, delegate];
            let Some(delegate) = delegate.as_ref() else { return };
            let imp = should_terminate as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize;
            class_replaceMethod(delegate.class(), sel!(applicationShouldTerminate:), imp as *const c_void, c"Q@:@".as_ptr());
            // AppKit notes which optional methods its delegate answers when it is set.
            let _: () = msg_send![&app, setDelegate: delegate];
        }
    }
}
