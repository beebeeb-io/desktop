//! The window of a start that first has work to do (`Platform::while_preparing`): a system window with two lines of
//! words, a bar without a measure and no buttons. Rune's windows need the engine, and its event loop does not run yet,
//! so this one is AppKit's and takes its own events.
//!
//! The work runs on a worker; the main thread keeps the window until the work is done. Work that is done at once shows
//! none. The window is not forced over other apps: after an open by the person the app is in front and so is its
//! window, after a start at login it stays behind what the person does until they open Beebeeb.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::time::Duration;

use objc2::MainThreadOnly;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSEventMask, NSEventTrackingRunLoopMode, NSProgressIndicator,
    NSProgressIndicatorStyle, NSTextField, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSDate, NSPoint, NSRect, NSSize, NSString};

/// Work shorter than this shows no window.
const SHOWN_AFTER: Duration = Duration::from_millis(500);
/// How long one wait for an event lasts, so the end of the work is seen soon.
const TURN_SECONDS: f64 = 0.05;

const WIDTH: f64 = 420.0;
const HEIGHT: f64 = 128.0;
const SIDE: f64 = 20.0;

/// The person asked for the app while the window stands.
static ASKED: AtomicBool = AtomicBool::new(false);

pub(super) fn run(title: &str, words: [&str; 2], work: Box<dyn FnOnce() + Send>) {
    // AppKit is the main thread's: anywhere else the work runs without a window.
    let Some(mtm) = MainThreadMarker::new() else {
        work();
        return;
    };
    ASKED.store(false, Ordering::SeqCst);
    // Nothing is ever sent: the channel ends when the work does, also when it panics.
    let (running, ended) = mpsc::channel::<()>();
    let worker = std::thread::spawn(move || {
        let _running = running;
        work();
    });
    if ended.recv_timeout(SHOWN_AFTER) == Err(RecvTimeoutError::Timeout) {
        let app = NSApplication::sharedApplication(mtm);
        let window = autoreleasepool(|_| open(mtm, title, words));
        while ended.try_recv() == Err(TryRecvError::Empty) {
            autoreleasepool(|_| {
                if ASKED.swap(false, Ordering::SeqCst) {
                    #[allow(deprecated)] // `activate` is macOS 14's
                    app.activateIgnoringOtherApps(true);
                    window.orderFrontRegardless();
                }
                turn(&app);
            });
        }
        autoreleasepool(|_| {
            window.orderOut(None);
            // The window leaves the screen on a turn of the loop.
            turn(&app);
        });
    }
    let _ = worker.join();
}

/// Brings the window forward, when it stands. Any thread: the main one looks for the wish on its next turn.
pub(super) fn bring_forward() {
    ASKED.store(true, Ordering::SeqCst);
}

/// Waits a moment for one event and hands it on, so macOS sees the app answering. The mode is the one of event
/// tracking: the Apple events of the launch (the login item, a link, a quit from the Dock) stay waiting for the app's own
/// loop, which reads them.
fn turn(app: &NSApplication) {
    let until = NSDate::dateWithTimeIntervalSinceNow(TURN_SECONDS);
    // SAFETY: one constant name of AppKit.
    let mode = unsafe { NSEventTrackingRunLoopMode };
    if let Some(event) = app.nextEventMatchingMask_untilDate_inMode_dequeue(NSEventMask::Any, Some(&until), mode, true)
    {
        app.sendEvent(&event);
    }
}

fn open(mtm: MainThreadMarker, title: &str, words: [&str; 2]) -> Retained<NSWindow> {
    // SAFETY: a new window on the main thread, with a plain frame. It is never closed, only ordered out, so AppKit does
    // not release it behind our back.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame(0.0, 0.0, WIDTH, HEIGHT),
            NSWindowStyleMask::Titled,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: the window is ours; we keep the one reference to it.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str(title));
    if let Some(content) = window.contentView() {
        for (words, bottom) in words.into_iter().zip([82.0, 56.0]) {
            let line = NSTextField::wrappingLabelWithString(&NSString::from_str(words), mtm);
            line.setFrame(frame(SIDE, bottom, WIDTH - 2.0 * SIDE, 20.0));
            content.addSubview(&line);
        }
        let bar = NSProgressIndicator::initWithFrame(
            NSProgressIndicator::alloc(mtm),
            frame(SIDE, 22.0, WIDTH - 2.0 * SIDE, 20.0),
        );
        bar.setStyle(NSProgressIndicatorStyle::Bar);
        bar.setIndeterminate(true);
        // SAFETY: a bool by value; the bar then moves on its own thread.
        unsafe {
            bar.setUsesThreadedAnimation(true);
            bar.startAnimation(None);
        }
        content.addSubview(&bar);
    }
    window.center();
    window.orderFront(None);
    window
}

fn frame(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}
