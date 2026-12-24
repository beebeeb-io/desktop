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
//! [`Kind::key`], nothing a person named). The delegate class ([`real`]) reads it back on macOS's main thread
//! and puts the matching place ([`Kind::route`]) in a queue; the window's poll empties it at its next turn
//! (`shell::host::follow_notification_clicks`), also when the window was closed.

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

/// A click on a notification of `kind` (from the delegate, or a test): its place waits for the window.
pub(crate) fn click(kind: Kind) {
    if let Ok(mut clicks) = CLICKS.lock() {
        clicks.push_back(kind.route());
    }
}

/// A click read from `userInfo`'s [`KIND_KEY`]: only a kind this version knows opens anything.
pub(crate) fn click_key(key: &str) {
    if let Some(kind) = Kind::from_key(key) {
        click(kind);
    }
}

/// The next route a click asked for, or `None` when the queue is empty. The window's poll empties the queue
/// at its next turn, also when the window was closed: the click woke it.
pub(crate) fn take_route() -> Option<Route> {
    CLICKS.lock().ok()?.pop_front()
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
    use std::ffi::{c_char, c_void};
    use std::sync::Once;
    use std::sync::atomic::AtomicPtr;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;

    use super::{Auth, KIND_KEY, Kind, Words, click_key};

    #[link(name = "UserNotifications", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "objc")]
    unsafe extern "C" {}

    /// `IMP` of the delegate's click method.
    type Imp = unsafe extern "C" fn(*mut AnyObject, *mut c_void, *mut AnyObject, *mut AnyObject, *mut c_void);

    #[allow(improper_ctypes)]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_allocateClassPair(superclass: *mut c_void, name: *const c_char, extra_bytes: usize) -> *mut c_void;
        fn class_addMethod(cls: *mut c_void, name: *mut c_void, imp: Imp, types: *const c_char) -> bool;
        fn objc_registerClassPair(cls: *mut c_void);
    }

    /// The one delegate object, kept for the app's life: `UNUserNotificationCenter.delegate` is weak.
    static DELEGATE: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
    static CLASS: Once = Once::new();

    /// `userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:`, called on the main thread
    /// when the person clicks one of our banners. Reads the kind from `userInfo` and leaves its route for the
    /// window's poll; nothing of the response is kept or logged.
    unsafe extern "C" fn clicked(
        _this: *mut AnyObject,
        _cmd: *mut c_void,
        _center: *mut AnyObject,
        response: *mut AnyObject,
        completion: *mut c_void,
    ) {
        // SAFETY: macOS passes the response of our notification and a completion block that must be called.
        unsafe {
            let notification: *mut AnyObject = msg_send![response, notification];
            let request: *mut AnyObject = msg_send![notification, request];
            let content: *mut AnyObject = msg_send![request, content];
            let info: *mut AnyObject = msg_send![content, userInfo];
            if !info.is_null() {
                let key = NSString::from_str(KIND_KEY);
                let value: *mut AnyObject = msg_send![info, objectForKey: &*key];
                if !value.is_null() {
                    let name: &NSString = &*value.cast::<NSString>();
                    click_key(&name.to_string());
                }
            }
            call_block(completion);
        }
    }

    /// Calls an Objective-C block that takes no arguments: its invoke pointer is the third word on arm64.
    unsafe fn call_block(block: *mut c_void) {
        if block.is_null() {
            return;
        }
        // SAFETY: the caller hands us a block of the framework's own; the layout is the ABI's.
        unsafe {
            let invoke = *(block as *const *const c_void).add(2);
            let call: unsafe extern "C" fn(*mut c_void) = std::mem::transmute(invoke);
            call(block);
        }
    }

    /// Registers the delegate class once and makes `center` use its one object.
    pub(super) fn install(center: &AnyObject) {
        CLASS.call_once(|| {
            // SAFETY: the runtime registers the class once; NSObject is loaded before this runs.
            unsafe {
                let superclass = objc_getClass(c"NSObject".as_ptr());
                if superclass.is_null() {
                    return;
                }
                let cls = objc_allocateClassPair(superclass, c"BeebeebNotificationDelegate".as_ptr(), 0);
                if cls.is_null() {
                    return;
                }
                let selector = sel_registerName(
                    b"userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:\0".as_ptr().cast(),
                );
                class_addMethod(cls, selector, clicked, c"v@:@@@?".as_ptr());
                objc_registerClassPair(cls);
                let class_object = cls as *mut AnyClass;
                let object: *mut AnyObject = msg_send![class_object, alloc];
                let object: *mut AnyObject = msg_send![object, init];
                DELEGATE.store(object, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let delegate = DELEGATE.load(std::sync::atomic::Ordering::SeqCst);
        if !delegate.is_null() {
            // SAFETY: the centre holds its delegate weakly; [`DELEGATE`] keeps ours for the app's life.
            unsafe {
                let _: () = msg_send![center, setDelegate: delegate];
            }
        }
    }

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
            let id = NSString::from_str(&format!("notice-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
            let none: *const AnyObject = std::ptr::null();
            let request: Option<Retained<AnyObject>> = msg_send![
                class!(UNNotificationRequest),
                requestWithIdentifier: &*id,
                content: &*content,
                trigger: none
            ];
            let Some(request) = request else { return false };
            install(&center);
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
