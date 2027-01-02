//! macOS open at login (DM-1203…): `SMAppService.mainAppService`, which works inside the App
//! Sandbox and shows under System Settings › Login Items. The calls sit behind [`LoginItems`] so
//! tests never register anything. A start at login is told from a manual one by the launch Apple
//! event (`instance::launch_event`), not by an argument.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_app_kit::NSApplicationDidBecomeActiveNotification;
use objc2_foundation::{NSNotification, NSNotificationCenter, NSError};

use super::PlatformError;

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

/// `SMAppServiceStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    NotRegistered,
    Enabled,
    RequiresApproval,
    NotFound,
    Unknown(isize),
}

impl Status {
    fn from_raw(raw: isize) -> Self {
        match raw {
            0 => Self::NotRegistered,
            1 => Self::Enabled,
            2 => Self::RequiresApproval,
            3 => Self::NotFound,
            other => Self::Unknown(other),
        }
    }

    /// "On" is registered, whether or not the person has approved it yet: the toggle shows what
    /// Beebeeb asked for. Not registered, not found and anything new read as off.
    pub(crate) fn is_on(self) -> bool {
        matches!(self, Self::Enabled | Self::RequiresApproval)
    }
}

pub(crate) trait LoginItems {
    fn status(&self) -> Status;
    fn register(&self) -> Result<(), ()>;
    fn unregister(&self) -> Result<(), ()>;
}

const REGISTER_FAILED: &str = "macOS did not allow open at login (an unsigned build cannot register it)";
const UNREGISTER_FAILED: &str = "macOS did not remove open at login";

pub(crate) fn enabled_with(items: &dyn LoginItems) -> bool {
    items.status().is_on()
}

/// Idempotent: asking for what is already so does nothing.
pub(crate) fn set_with(items: &dyn LoginItems, enabled: bool) -> Result<(), PlatformError> {
    if items.status().is_on() == enabled {
        return Ok(());
    }
    if enabled {
        items.register().map_err(|()| PlatformError::Os(REGISTER_FAILED.into()))
    } else {
        items
            .unregister()
            .map_err(|()| PlatformError::Os(UNREGISTER_FAILED.into()))
    }
}

/// Where a 0.8.x LaunchAgent for this program would sit (tauri-plugin-autostart: `<name>.plist`).
pub(crate) fn legacy_agent_in(launch_agents: &Path) -> Option<PathBuf> {
    ["Beebeeb.plist", "io.beebeeb.app.plist"]
        .iter()
        .map(|name| launch_agents.join(name))
        .find(|path| path.is_file())
}

/// Nothing of Beebeeb is in the login items. `NotFound` is what macOS answers before an app registered itself for the
/// first time; a file of 0.8.x is not counted here, since it is only adopted into the login items by the person.
pub(crate) fn left_off_with(status: Status) -> bool {
    matches!(status, Status::NotRegistered | Status::NotFound)
}

struct MainAppService;

impl MainAppService {
    fn object() -> Option<Retained<AnyObject>> {
        let class = AnyClass::get(c"SMAppService")?;
        unsafe { msg_send![class, mainAppService] }
    }
}

impl LoginItems for MainAppService {
    fn status(&self) -> Status {
        match Self::object() {
            Some(service) => {
                let raw: isize = unsafe { msg_send![&*service, status] };
                Status::from_raw(raw)
            }
            None => Status::NotFound,
        }
    }
    fn register(&self) -> Result<(), ()> {
        let service = Self::object().ok_or(())?;
        let result: Result<(), Retained<NSError>> = unsafe { msg_send![&*service, registerAndReturnError: _] };
        result.map_err(|_| ())
    }
    fn unregister(&self) -> Result<(), ()> {
        let service = Self::object().ok_or(())?;
        let result: Result<(), Retained<NSError>> = unsafe { msg_send![&*service, unregisterAndReturnError: _] };
        result.map_err(|_| ())
    }
}

pub fn autostart_enabled() -> Result<bool, PlatformError> {
    Ok(enabled_with(&MainAppService))
}

pub fn autostart_left_off() -> Result<bool, PlatformError> {
    Ok(left_off_with(MainAppService.status()))
}

pub fn set_autostart(enabled: bool) -> Result<(), PlatformError> {
    set_with(&MainAppService, enabled)?;
    reopening_follows(|| enabled && MainAppService.status() == Status::Enabled);
    Ok(())
}

/// Whether AppKit was asked to leave the reopening after a login to the login item.
static LEFT_TO_THE_LOGIN_ITEM: AtomicBool = AtomicBool::new(false);
/// One at a time: the status is read and followed before the next one reads it, so the last answer is the newest.
static FOLLOWING: Mutex<()> = Mutex::new(());

/// AppKit counts these calls, so each is made only when the answer changes. `Some(true)`: ask it now, `Some(false)`:
/// take it back.
fn change(left: &AtomicBool, on: bool) -> Option<bool> {
    (left.swap(on, Ordering::SeqCst) != on).then_some(on)
}

/// Follows `on` with `tell`, only when it changes the answer AppKit was last given.
fn follow(left: &AtomicBool, on: bool, tell: impl FnOnce(bool)) {
    if let Some(on) = change(left, on) {
        tell(on);
    }
}

/// `on`: whether the login item really starts the app, asked while no other answer is being followed.
fn reopening_follows(on: impl FnOnce() -> bool) {
    let _one = FOLLOWING.lock().unwrap_or_else(PoisonError::into_inner);
    let on = on();
    let Some(class) = AnyClass::get(c"NSApplication") else { return };
    // SAFETY: `sharedApplication` answers the app's one object; the two calls take and answer nothing, and AppKit
    // allows both on any thread.
    unsafe {
        let app: Option<Retained<AnyObject>> = msg_send![class, sharedApplication];
        let Some(app) = app else { return };
        follow(&LEFT_TO_THE_LOGIN_ITEM, on, |on| {
            if on {
                let _: () = msg_send![&*app, disableRelaunchOnLogin];
            } else {
                let _: () = msg_send![&*app, enableRelaunchOnLogin];
            }
        });
    }
}

/// The shortest time between two reads of the login item for reopening.
const AT_MOST_EVERY: Duration = Duration::from_secs(10);
/// When the login item is read for reopening (`leave_reopening_to_the_login_item`): the last time, or the next when a
/// read waits for its turn.
static LAST_READ: Mutex<Option<Instant>> = Mutex::new(None);

/// How long a read asked for at `now` waits, so that one goes at most every [`AT_MOST_EVERY`]. `None`: one waits
/// already, and what it reads answers this one too.
fn wait_from(last: Option<Instant>, now: Instant) -> Option<Duration> {
    match last {
        None => Some(Duration::ZERO),
        Some(at) if at > now => None,
        Some(at) => Some((at + AT_MOST_EVERY).saturating_duration_since(now)),
    }
}

fn take_turn(now: Instant) -> Option<Duration> {
    let mut last = LAST_READ.lock().unwrap_or_else(PoisonError::into_inner);
    let wait = wait_from(*last, now)?;
    *last = Some(now + wait);
    Some(wait)
}

/// While the login item is on, macOS leaves the reopening after a login to it. One that waits for approval starts
/// nothing: then the system's own reopening stays. The status can take a moment, so it is read on a thread of its own.
/// Asked at most once in ten seconds: at start, when the app comes to the front and when the Settings page with the
/// switch opens. One that comes sooner is read when the ten seconds are over.
pub fn leave_reopening_to_the_login_item() {
    let Some(wait) = take_turn(Instant::now()) else { return };
    // Without the thread nothing is asked: the system reopens as it does by itself.
    let _ = std::thread::Builder::new()
        .name("beebeeb-login-item".into())
        .spawn(move || {
            std::thread::sleep(wait);
            reopening_follows(|| MainAppService.status() == Status::Enabled);
        });
}

/// Set once: the app listens for coming to the front.
static WATCHING: OnceLock<()> = OnceLock::new();

/// Listens for the app coming to the front, from now until it ends: each time, the login item is read again (at most
/// once in ten seconds). A second call adds no second observer.
pub fn watch_relaunch() {
    if WATCHING.set(()).is_err() {
        return;
    }
    let center = NSNotificationCenter::defaultCenter();
    let block = RcBlock::new(|_: std::ptr::NonNull<NSNotification>| leave_reopening_to_the_login_item());
    // SAFETY: one constant name of AppKit. The block holds nothing, so it may run on any thread. What it returns is
    // the observer: kept as long as the app lives.
    unsafe {
        std::mem::forget(center.addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidBecomeActiveNotification),
            None,
            None,
            &block,
        ));
    }
}

/// A 0.8.x LaunchAgent for this program is in this person's own folder.
fn legacy_agent_here() -> bool {
    std::env::var_os("HOME")
        .is_some_and(|home| legacy_agent_in(&Path::new(&home).join("Library/LaunchAgents")).is_some())
}

/// A 0.8.x LaunchAgent is the owner's call: it is left alone and named in the log. Never rewrites, so
/// always false.
pub fn adopt_autostart() -> Result<bool, PlatformError> {
    if legacy_agent_here() {
        crate::shell::host::log("start at login: an earlier 0.8.x LaunchAgent is still there; left alone");
    }
    Ok(false)
}

#[cfg(test)]
#[path = "macos_autostart_tests.rs"]
mod tests;
