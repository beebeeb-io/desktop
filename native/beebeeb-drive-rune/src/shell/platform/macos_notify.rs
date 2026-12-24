//! Beebeeb's notices as Mac notifications (`UNUserNotificationCenter`), honouring the alert switches.
//!
//! The host calls [`show`] for every notice the window drains from the engine (`engine_host::LiveEngine::drain`),
//! as it calls `windows_toast::show` on Windows. Both decide in `notice_rules` (which switch lets a notice through,
//! and the board's words): only the last step, the OS call, is this file's. The words are fixed text: no file name,
//! no folder, no account (a banner shows on the lock screen), and nothing of it is logged.
//!
//! Authorization: macOS asks the person once, the first time the app asks. Beebeeb asks (a) when "Allow
//! notifications" is turned on in Settings ([`ask_permission`]) and (b) when a notice is about to be shown and macOS
//! has not been asked yet ([`show`]). Asking again after the person decided shows no prompt: macOS answers with
//! what they chose. When they said no, [`allowed`] is `false`: Settings says so and offers "Open System Settings",
//! and a notice posts nothing.
//!
//! The seam is [`Center`]: the real one is `UNUserNotificationCenter` (needs a signed app bundle; in a unit test
//! binary there is none and it would abort), a test puts a spy in its place.
//!
//! A click on a banner: the kind of the notice went along in `userInfo` ([`KIND_KEY`], a fixed name from
//! [`Kind::key`], nothing a person named). The centre's one delegate ([`take_clicks`], set before the app's loop runs)
//! reads it back. The one about files not shared yet opens its question (`engine_host::notifications::clicked`); of any
//! other the place ([`Kind::route`]) waits in a queue, and the window is woken to empty it
//! (`shell::host::follow_notification_clicks`), also when it was closed.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use beebeeb_engine::config::DesktopConfig;
use beebeeb_engine::host::Notice;

use super::notice_rules::{Kind, Switches, Words, kind_of, to_show};
use crate::shell::app::Route;

/// The key in a notification's `userInfo` that carries the kind's name. Nothing else goes in `userInfo`.
pub(crate) const KIND_KEY: &str = "kind";

/// What macOS says of this app's notifications.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Auth {
    /// Not read yet.
    #[cfg_attr(test, allow(dead_code))]
    Unknown,
    /// macOS has not asked the person yet.
    NotDetermined,
    /// The person said no (or turned them off in System Settings).
    Denied,
    Allowed,
}

impl Auth {
    fn code(self) -> u8 {
        match self {
            Auth::Unknown => 0,
            Auth::NotDetermined => 1,
            Auth::Denied => 2,
            Auth::Allowed => 3,
        }
    }
    #[cfg_attr(test, allow(dead_code))]
    fn from_code(code: u8) -> Self {
        match code {
            1 => Auth::NotDetermined,
            2 => Auth::Denied,
            3 => Auth::Allowed,
            _ => Auth::Unknown,
        }
    }
    /// `UNAuthorizationStatus`: 0 not determined, 1 denied, 2 authorized, 3 provisional, 4 ephemeral.
    fn from_status(status: isize) -> Self {
        match status {
            0 => Auth::NotDetermined,
            1 => Auth::Denied,
            _ => Auth::Allowed,
        }
    }
}

/// The seam: what the delivery asks of the system.
pub(crate) trait Center: Send + Sync {
    /// What macOS said last (cached; `Unknown` before the first answer).
    fn status(&self) -> Auth;
    /// Reads what macOS says now, then calls `done`.
    fn read_status(&self, done: Box<dyn FnOnce(Auth) + Send>);
    /// Asks for permission (a prompt only the first time), then calls `done` with the answer.
    fn authorize(&self, done: Box<dyn FnOnce(bool) + Send>);
    /// Posts one banner of `kind`. `false`: macOS could not take it.
    fn post(&self, kind: Kind, words: &Words) -> bool;
}

/// The places clicked notifications ask for, waiting for the window's next turn ([`take_route`]). A click can
/// come while no window is open: the route stays here until the window's poll takes it.
static CLICKS: Mutex<VecDeque<Route>> = Mutex::new(VecDeque::new());

/// A click on a notification of `kind` (from the delegate, or a test): its place waits for the window, which is woken
/// for it. A closed window draws nothing by itself, so leaving the place in the queue alone would open nothing.
pub(crate) fn click(kind: Kind) {
    if kind == Kind::NotSharedYet {
        crate::engine_host::notifications::clicked();
        return;
    }
    CLICKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push_back(kind.route());
    crate::engine_host::notifications::follow_clicks();
}

/// A click read from `userInfo`'s [`KIND_KEY`]: only a kind this version knows opens anything.
pub(crate) fn click_key(key: &str) {
    if let Some(kind) = Kind::from_key(key) {
        click(kind);
    }
}

/// The next route a click asked for, or `None` when the queue is empty.
pub(crate) fn take_route() -> Option<Route> {
    CLICKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .pop_front()
}

/// What the last answer of macOS was, for [`SystemCenter::status`].
static STATUS: AtomicU8 = AtomicU8::new(0);
/// Set when [`STATUS`] changed, so the pane draws again ([`take_changed`]).
static CHANGED: AtomicBool = AtomicBool::new(false);

fn remember(auth: Auth) {
    if STATUS.swap(auth.code(), Ordering::SeqCst) != auth.code() {
        CHANGED.store(true, Ordering::SeqCst);
    }
}

/// Whether the status moved since the last call (the window's poll draws the pane again when so).
pub(crate) fn take_changed() -> bool {
    CHANGED.swap(false, Ordering::SeqCst)
}

#[cfg(test)]
thread_local! {
    /// The centre a test runs [`show`] and the rest against: nothing of the system is touched in a test build.
    pub(crate) static SPY: std::cell::RefCell<Option<Arc<dyn Center>>> = const { std::cell::RefCell::new(None) };
}

fn the_center() -> Arc<dyn Center> {
    #[cfg(test)]
    if let Some(spy) = SPY.with(|s| s.borrow().clone()) {
        return spy;
    }
    #[cfg(test)]
    {
        Arc::new(Inert)
    }
    #[cfg(not(test))]
    {
        Arc::new(SystemCenter)
    }
}

/// A test build without a spy: no bundle, nothing asked, nothing posted.
#[cfg(test)]
struct Inert;

#[cfg(test)]
impl Center for Inert {
    fn status(&self) -> Auth {
        Auth::Allowed
    }
    fn read_status(&self, done: Box<dyn FnOnce(Auth) + Send>) {
        done(Auth::Allowed);
    }
    fn authorize(&self, done: Box<dyn FnOnce(bool) + Send>) {
        done(true);
    }
    fn post(&self, _: Kind, _: &Words) -> bool {
        false
    }
}

/// Whether macOS lets Beebeeb notify (`false` only when the person said no: not asked yet reads as allowed, the
/// switch is theirs to turn on).
pub(crate) fn allowed() -> bool {
    the_center().status() != Auth::Denied
}

/// Reads what macOS says now; [`take_changed`] tells the pane when the answer moved.
pub(crate) fn refresh() {
    the_center().read_status(Box::new(remember));
}

/// "Allow notifications" was turned on: asks macOS (its prompt shows the first time only).
pub(crate) fn ask_permission() {
    let center = the_center();
    center.authorize(Box::new(|granted| {
        remember(if granted { Auth::Allowed } else { Auth::Denied })
    }));
}

/// One notice of the engine: a banner when its switch is on (Security: always) and macOS allows it. The switches
/// are read now; a settings file that cannot be read means the defaults (as on Windows).
pub(crate) fn show(notice: &Notice) {
    let switches =
        Switches::from_config(&DesktopConfig::load_for(crate::shell::identity::engine_identity()).unwrap_or_default());
    show_with(the_center(), &switches, notice);
}

/// Clicks on Beebeeb's notifications come to this app's delegate from here on. A test build has no centre.
pub(crate) fn take_clicks() {
    #[cfg(not(test))]
    real::take_clicks();
}

/// [`show`] on a given centre and switches.
pub(crate) fn show_with(center: Arc<dyn Center>, switches: &Switches, notice: &Notice) {
    let Some(words) = to_show(notice, switches) else {
        return;
    };
    let kind = kind_of(notice);
    let post = move |center: &Arc<dyn Center>| {
        if !center.post(kind, &words) {
            tracing::warn!("notification not shown");
        }
    };
    match center.status() {
        Auth::Allowed => post(&center),
        Auth::Denied => {}
        // Not asked, or not read yet: ask (decided already: no prompt, macOS answers what the person chose).
        Auth::Unknown | Auth::NotDetermined => {
            let again = center.clone();
            center.authorize(Box::new(move |granted| {
                remember(if granted { Auth::Allowed } else { Auth::Denied });
                if granted {
                    post(&again);
                }
            }));
        }
    }
}

/// `UNUserNotificationCenter`, through the Objective-C runtime (no new crate: the `UserNotifications` framework is
/// linked and called with `msg_send!`). Only a signed app bundle has one; anywhere else every call is a no-op.
#[cfg(not(test))]
struct SystemCenter;

#[cfg_attr(test, allow(dead_code))] // a test never calls the real centre: no bundle
mod real {
    use block2::{DynBlock, RcBlock};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject};
    use objc2::{AllocAnyThread, class, define_class, msg_send};
    use objc2_foundation::NSString;

    use super::{Auth, KIND_KEY, Kind, Words, click_key};

    /// The identifier of the notification about files not shared yet: the next one takes its place.
    const NOT_SHARED_YET: &str = "not-shared-yet";

    /// Whether a `UNNotification` is the one about files not shared yet.
    fn is_not_shared_yet(notification: &AnyObject) -> bool {
        // SAFETY: plain reads of a UNNotification's request and of its identifier.
        let id: Option<Retained<NSString>> = unsafe {
            let request: Option<Retained<AnyObject>> = msg_send![notification, request];
            request.and_then(|request| msg_send![&*request, identifier])
        };
        id.is_some_and(|id| id.to_string() == NOT_SHARED_YET)
    }

    /// The kind's name a `UNNotification` carries in its `userInfo` ([`post`]); `None` when it has none.
    fn kind_key(notification: &AnyObject) -> Option<String> {
        // SAFETY: plain reads of a UNNotification's request, content and dictionary; the value is checked to be a string.
        unsafe {
            let request: Option<Retained<AnyObject>> = msg_send![notification, request];
            let content: Option<Retained<AnyObject>> = msg_send![&*request?, content];
            let info: Option<Retained<AnyObject>> = msg_send![&*content?, userInfo];
            let key = NSString::from_str(KIND_KEY);
            let value: Option<Retained<AnyObject>> = msg_send![&*info?, objectForKey: &*key];
            let value = value?;
            let text: Bool = msg_send![&*value, isKindOfClass: class!(NSString)];
            if !text.as_bool() {
                return None;
            }
            Some((*Retained::as_ptr(&value).cast::<NSString>()).to_string())
        }
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements, and this class has no `Drop`.
        #[unsafe(super(NSObject))]
        #[name = "BeebeebNotificationClicks"]
        struct Clicks;

        /// `UNUserNotificationCenterDelegate`'s two methods. macOS calls them on a thread of its choice.
        impl Clicks {
            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn clicked(&self, _center: &AnyObject, response: &AnyObject, done: &DynBlock<dyn Fn()>) {
                // SAFETY: a plain read of the UNNotificationResponse macOS lends for this call.
                let notification: Option<Retained<AnyObject>> = unsafe { msg_send![response, notification] };
                if let Some(key) = notification.and_then(|notification| kind_key(&notification)) {
                    click_key(&key);
                }
                done.call(());
            }

            /// While Beebeeb is the app in front macOS shows none, unless asked: the one about files not shared yet is
            /// shown then too (something else is open over the window, so the question could not be).
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(&self, _center: &AnyObject, notification: &AnyObject, done: &DynBlock<dyn Fn(usize)>) {
                // List (8) and banner (16).
                done.call((if is_not_shared_yet(notification) { 8 | 16 } else { 0 },));
            }
        }
    );

    /// Makes a [`Clicks`] the centre's delegate.
    pub(super) fn take_clicks() {
        let Some(center) = center() else { return };
        let this = Clicks::alloc().set_ivars(());
        // SAFETY: NSObject's designated initialiser, then a setter that takes an object with the delegate's methods.
        unsafe {
            let clicks: Retained<Clicks> = msg_send![super(this), init];
            let _: () = msg_send![&*center, setDelegate: &*clicks];
            // The centre does not retain it: it lives as long as the app.
            std::mem::forget(clicks);
        }
    }

    #[link(name = "UserNotifications", kind = "framework")]
    unsafe extern "C" {}

    /// The app's notification centre, or `None` outside an app bundle (the call would raise an exception there).
    fn center() -> Option<Retained<AnyObject>> {
        // SAFETY: plain Objective-C reads of the main bundle and the class method of a framework class.
        unsafe {
            let bundle: Option<Retained<AnyObject>> = msg_send![class!(NSBundle), mainBundle];
            let path: Option<Retained<NSString>> = msg_send![&*bundle?, bundlePath];
            if !path?.to_string().ends_with(".app") {
                return None;
            }
            let class = AnyClass::get(c"UNUserNotificationCenter")?;
            msg_send![class, currentNotificationCenter]
        }
    }

    pub(super) fn read_status(done: Box<dyn FnOnce(Auth) + Send>) {
        let Some(center) = center() else {
            done(Auth::Allowed);
            return;
        };
        let done = std::sync::Mutex::new(Some(done));
        let handler = RcBlock::new(move |settings: *mut AnyObject| {
            let status: isize = if settings.is_null() {
                2
            } else {
                // SAFETY: `settings` is the UNNotificationSettings macOS lends for this call.
                unsafe { msg_send![settings, authorizationStatus] }
            };
            if let Some(done) = done.lock().ok().and_then(|mut d| d.take()) {
                done(Auth::from_status(status));
            }
        });
        // SAFETY: the selector takes one block, which macOS copies.
        let _: () = unsafe { msg_send![&*center, getNotificationSettingsWithCompletionHandler: &*handler] };
    }

    pub(super) fn authorize(done: Box<dyn FnOnce(bool) + Send>) {
        let Some(center) = center() else {
            done(false);
            return;
        };
        let done = std::sync::Mutex::new(Some(done));
        let handler = RcBlock::new(move |granted: Bool, _error: *mut AnyObject| {
            if let Some(done) = done.lock().ok().and_then(|mut d| d.take()) {
                done(granted.as_bool());
            }
        });
        // Alert (4) and sound (2): a banner, with the system's sound. No badge.
        let options: usize = 4 | 2;
        // SAFETY: the selector takes the options and one block, which macOS copies.
        let _: () =
            unsafe { msg_send![&*center, requestAuthorizationWithOptions: options, completionHandler: &*handler] };
    }

    pub(super) fn post(kind: Kind, words: &Words) -> bool {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let Some(center) = center() else { return false };
        // SAFETY: plain Objective-C object creation and one call that macOS completes on its own thread.
        unsafe {
            let content: Option<Retained<AnyObject>> = msg_send![class!(UNMutableNotificationContent), new];
            let Some(content) = content else { return false };
            let (title, body) = (NSString::from_str(words.title), NSString::from_str(words.body));
            let _: () = msg_send![&*content, setTitle: &*title];
            let _: () = msg_send![&*content, setBody: &*body];
            // Only the kind's name goes along: what a click reads back. No file name, no id.
            let key = NSString::from_str(KIND_KEY);
            let value = NSString::from_str(kind.key());
            let info: Option<Retained<AnyObject>> = msg_send![class!(NSMutableDictionary), dictionary];
            let Some(info) = info else { return false };
            let _: () = msg_send![&*info, setObject: &*value, forKey: &*key];
            let _: () = msg_send![&*content, setUserInfo: &*info];
            let id = match kind {
                Kind::NotSharedYet => NSString::from_str(NOT_SHARED_YET),
                _ => NSString::from_str(&format!("notice-{}", NEXT.fetch_add(1, Ordering::Relaxed))),
            };
            let none: *const AnyObject = std::ptr::null();
            let request: Option<Retained<AnyObject>> = msg_send![
                class!(UNNotificationRequest),
                requestWithIdentifier: &*id,
                content: &*content,
                trigger: none
            ];
            let Some(request) = request else { return false };
            let nothing: *const AnyObject = std::ptr::null();
            let _: () = msg_send![&*center, addNotificationRequest: &*request, withCompletionHandler: nothing];
        }
        true
    }
}

#[cfg(not(test))]
impl Center for SystemCenter {
    fn status(&self) -> Auth {
        Auth::from_code(STATUS.load(Ordering::SeqCst))
    }
    fn read_status(&self, done: Box<dyn FnOnce(Auth) + Send>) {
        real::read_status(done);
    }
    fn authorize(&self, done: Box<dyn FnOnce(bool) + Send>) {
        real::authorize(done);
    }
    fn post(&self, kind: Kind, words: &Words) -> bool {
        real::post(kind, words)
    }
}

#[cfg(test)]
#[path = "macos_notify_tests.rs"]
mod tests;
