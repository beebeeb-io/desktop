//! What a Mac says when nobody is at it: its screen was locked, its display went to sleep, it goes to sleep itself. Said
//! to the away lock as Windows' own lock is. Nothing of a notification is read, kept or logged.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::OnceLock;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2_app_kit::{NSWorkspace, NSWorkspaceScreensDidSleepNotification, NSWorkspaceWillSleepNotification};
use objc2_foundation::{NSNotification, NSString};

use crate::shell::platform::{TrayEvent, TrayHandler};

/// Sent by the system to every app of the session when its screen is locked.
const SCREEN_IS_LOCKED: &str = "com.apple.screenIsLocked";
/// `CFNotificationSuspensionBehaviorDeliverImmediately`: also while Beebeeb is not the app in front.
const DELIVER_IMMEDIATELY: isize = 4;

type Callback = extern "C" fn(*const c_void, *mut c_void, *const c_void, *const c_void, *const c_void);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFNotificationCenterGetDistributedCenter() -> *const c_void;
    fn CFNotificationCenterAddObserver(
        center: *const c_void,
        observer: *const c_void,
        callback: Callback,
        name: *const c_void,
        object: *const c_void,
        suspension: isize,
    );
}

/// Who is told. Set once: the observers live as long as the app.
static TOLD: OnceLock<TrayHandler> = OnceLock::new();

/// Only queues the event on the window's thread (`Shell::start_tray`): nothing waits in a callback.
fn tell(event: TrayEvent) {
    if let Some(told) = TOLD.get() {
        told(event);
    }
}

extern "C" fn screen_locked(_: *const c_void, _: *mut c_void, _: *const c_void, _: *const c_void, _: *const c_void) {
    tell(TrayEvent::SessionLocked);
}

/// Listens from now until the app ends. On the main thread, once its loop runs. A second b adds no second observer.
pub(super) fn watch(on_event: TrayHandler) {
    if TOLD.set(on_event).is_err() {
        return;
    }
    let name = NSString::from_str(SCREEN_IS_LOCKED);
    // SAFETY: the declared signatures of CoreFoundation. An `NSString` is a `CFString`, and the centre keeps its own copy
    // of the name. The observer is only an address that tells it from others, of a static; the callback reads none of what
    // it is given.
    unsafe {
        let center = CFNotificationCenterGetDistributedCenter();
        if !center.is_null() {
            CFNotificationCenterAddObserver(
                center,
                (&raw const TOLD).cast(),
                screen_locked,
                Retained::as_ptr(&name).cast(),
                std::ptr::null(),
                DELIVER_IMMEDIATELY,
            );
        }
    }
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let block = RcBlock::new(|_: NonNull<NSNotification>| tell(TrayEvent::ScreenOff));
    // SAFETY: two constant names of AppKit. The block holds nothing, so it may run on any thread.
    unsafe {
        for name in [NSWorkspaceScreensDidSleepNotification, NSWorkspaceWillSleepNotification] {
            // What it returns is the observer: kept as long as the app lives.
            std::mem::forget(center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block));
        }
    }
}
