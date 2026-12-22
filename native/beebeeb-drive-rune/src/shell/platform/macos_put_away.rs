//! "The person put Beebeeb away" on a Mac: the app was hidden (Cmd+H) or a window was minimised. Neither changes
//! what the window reports as visible, so the system's own notices are watched.

use std::ptr::NonNull;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use block2::RcBlock;
use objc2_app_kit::{NSApplicationDidHideNotification, NSWindowDidMiniaturizeNotification};
use objc2_foundation::{NSNotification, NSNotificationCenter};

static PUT_AWAY: AtomicBool = AtomicBool::new(false);

/// Starts watching, once for the process; `wake` runs after each notice.
pub fn watch(wake: impl Fn() + Send + Sync + 'static) {
    static ONCE: Once = Once::new();
    ONCE.call_once(move || {
        let block = RcBlock::new(move |_: NonNull<NSNotification>| {
            PUT_AWAY.store(true, Ordering::Release);
            wake();
        });
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: AppKit's own notification names. With no queue the block runs on the posting thread; it only
        // sets a flag and calls `wake`, which is `Send + Sync`.
        unsafe {
            for name in [NSApplicationDidHideNotification, NSWindowDidMiniaturizeNotification] {
                let observer = center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block);
                // Watched for as long as the app runs.
                std::mem::forget(observer);
            }
        }
    });
}

/// Whether a notice arrived since the last call.
pub fn take() -> bool {
    PUT_AWAY.swap(false, Ordering::AcqRel)
}
