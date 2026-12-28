//! The Finder setup reconciler, run by the app (macOS; a no-op elsewhere). `start` spawns the engine crate's
//! driver (`finder_setup::driver`) on the macOS ports (`macos_fp::ports`) on its own thread; everything else here
//! is the app's side of it: the triggers (`trigger`, `lock`, `sign_out`, `repair`, `on_app_activated`), the edge
//! detector the session code calls (`session_changed`), the view for Settings and the popover (`view`,
//! `turn_on`, `turn_off`, `try_again`) and "Copy details" with the real lifecycle tail (`copy_details`).
//!
//! Rule 6: the engine start refuses while a removal is owed (`FinderHost::start_engine`); the driver removes
//! first and asks `Session::clear_removal_owed` once it is confirmed.
//!
//! Must not: decide a state, a retry or a transition (the driver's core does), read an OS error message, log a
//! path. Tests: `finder_setup_tests.rs`, with the driver on fake ports.

#![allow(dead_code)] // Settings (dm-18), the popover and the shell (dm-19) call the rest.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use beebeeb_engine::finder_setup::core::Trigger;
use beebeeb_engine::finder_setup::driver::FinderSetupView;
use beebeeb_engine::finder_setup::error::FpError;
use beebeeb_engine::finder_setup::launch_location::LaunchLocation;

/// How long a sign-out or Repair waits for the removal, and a Lock for its acknowledgement.
const REMOVE_WAIT: Duration = Duration::from_secs(30);
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// What the session looks like to the reconciler: the keys in memory and a stored session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) struct SessionFacts {
    pub keys: bool,
    pub auth: bool,
}

/// A change of [`SessionFacts`] that is a trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Edge {
    KeysArrived,
    Lock,
    SignOut,
}

/// Which trigger a change from `before` to `now` is, if any. A sign-out wins over a lock (no session left).
pub(crate) fn edge(before: SessionFacts, now: SessionFacts) -> Option<Edge> {
    if before.auth && !now.auth {
        Some(Edge::SignOut)
    } else if before.keys && !now.keys {
        Some(Edge::Lock)
    } else if !before.keys && now.keys {
        Some(Edge::KeysArrived)
    } else {
        None
    }
}

/// The app's session as the ports read and change it. The real one is over the engine; tests put a fake here.
pub(crate) trait Session: Send + Sync + 'static {
    fn facts(&self) -> SessionFacts;
    fn removal_owed(&self) -> bool;
    fn config_path(&self) -> Option<PathBuf>;
    /// Blocking. `Ok(true)`: a new engine was started; `Ok(false)`: one was running.
    fn start_engine(&self) -> Result<bool, FpError>;
    /// Blocking.
    fn finish_ready(&self) -> Result<(), FpError>;
    /// Blocking.
    fn stop_engine(&self) -> Result<(), FpError>;
    fn clear_removal_owed(&self);
    fn clear_domain_gone(&self);
    /// The view changed: wake the window.
    fn changed(&self);
    /// A Beebeeb window is on screen: the reconciler's slow read of the switch (every few seconds, §7) runs only
    /// then. The app's answer is [`window_on_screen`]; a test's session says what its test needs.
    fn window_visible(&self) -> bool {
        window_on_screen()
    }
    /// The person turned Beebeeb off in Finder while signed in.
    fn turned_off(&self) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// The one reconciler of this process
// ---------------------------------------------------------------------------

static WINDOW_VISIBLE: AtomicBool = AtomicBool::new(false);
static KEPT_FOLDER: Mutex<Option<String>> = Mutex::new(None);
/// The same folder until the window told the person of it ([`untold_folder`]). Mirrored in
/// `DesktopConfig::kept_unsynced_untold`.
static KEPT_UNTOLD: Mutex<Option<String>> = Mutex::new(None);
static LAST_FACTS: Mutex<SessionFacts> = Mutex::new(SessionFacts {
    keys: false,
    auth: false,
});
static CURRENT: OnceLock<Running> = OnceLock::new();
/// Rule 6's debt for this run: a sign-out whose Finder removal was not confirmed owes it; a confirmed removal (or
/// the driver's removal-first step) releases it. Mirrored in `DesktopConfig::finder_removal_owed` (dm-90), and read
/// back from there at launch before the driver's first check ([`restore_removal_owed`]), so a quit between a failed
/// removal and the next sign-in never lets that sign-in reuse the old domain.
static REMOVAL_OWED: AtomicBool = AtomicBool::new(false);
/// The person turned Beebeeb off in Finder while signed in: no start and no unlock adds it, only "Turn on", or a new
/// sign-in after a sign-out. Mirrored in `DesktopConfig::finder_turned_off`, read back at launch in `start_real`.
static TURNED_OFF: AtomicBool = AtomicBool::new(false);

/// Marks or lifts the "Turn off" choice, in memory and in the settings file at `config`. Memory first, so this run
/// holds the choice even when the write fails.
fn set_turned_off(config: Option<&Path>, off: bool) {
    TURNED_OFF.store(off, Ordering::SeqCst);
    let saved = config.map(|path| {
        beebeeb_engine::config::DesktopConfig::try_update_at(path, |cfg| {
            let changed = cfg.finder_turned_off != off;
            cfg.finder_turned_off = off;
            (changed, ())
        })
    });
    if !matches!(saved, Some(Ok(_))) {
        tracing::warn!("finder setup: the Turn off choice could not be saved");
    }
}

fn removal_owed_now() -> bool {
    REMOVAL_OWED.load(Ordering::SeqCst)
}

/// Marks or releases the debt, in memory and in the settings file at `config`. Marking sets memory first, so this
/// run refuses an engine start even when the write fails; releasing writes the file first. A release whose write
/// fails leaves the file owing, and the next launch only checks again (the domain is gone, so the check releases it);
/// the reverse would forget a removal that never happened.
fn set_removal_owed(config: Option<&Path>, owed: bool) {
    if owed {
        REMOVAL_OWED.store(true, Ordering::SeqCst);
    }
    persist_removal_owed(config, owed);
    if !owed {
        REMOVAL_OWED.store(false, Ordering::SeqCst);
    }
}

/// One merge-only write of `finder_removal_owed`; a repeat writes nothing. Logs no path and no OS text.
fn persist_removal_owed(config: Option<&Path>, owed: bool) {
    let Some(path) = config else {
        tracing::warn!("finder setup: could not find the settings file for the removal debt");
        return;
    };
    let saved = beebeeb_engine::config::DesktopConfig::try_update_at(path, |cfg| {
        let changed = cfg.finder_removal_owed != owed;
        cfg.finder_removal_owed = owed;
        (changed, ())
    });
    if saved.is_err() {
        tracing::warn!("finder setup: could not save the removal debt");
    }
}

/// Launch: a debt a previous run saved is owed again, before the driver's first check reads it. Never releases one
/// (an unreadable file or a missing key leaves this run's memory as it is).
fn restore_removal_owed(config: Option<&beebeeb_engine::config::DesktopConfig>) {
    if config.is_some_and(|cfg| cfg.finder_removal_owed) {
        REMOVAL_OWED.store(true, Ordering::SeqCst);
    }
}

/// Launch: nobody is signed in and the app's own data in `state` is new, so a Beebeeb folder that Finder still has is of a
/// sign-in this data knows nothing of. It is taken out before the next account starts: a new start asks Finder to offer all
/// it has again, and that belongs to nobody here. What never reached the server stays on the Mac, as at a sign-out. With no
/// folder in Finder, a first install, the driver's first look releases it.
#[cfg(any(test, target_os = "macos"))]
fn owe_for_new_data(config: Option<&Path>, state: Option<&Path>, facts: SessionFacts) {
    if !facts.auth && state.is_some_and(|dir| !dir.join(REIMPORT_MARKER).exists()) {
        set_removal_owed(config, true);
    }
}

struct Running {
    handle: beebeeb_engine::finder_setup::driver::FinderSetupHandle,
    facts: Arc<dyn Fn() -> SessionFacts + Send + Sync>,
    /// The settings file the removal debt is saved in.
    config_path: Option<PathBuf>,
}

/// Waits for a future on a throwaway runtime: the callers are the app's worker threads, never the driver's.
fn wait<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a current-thread runtime builds")
        .block_on(future)
}

fn current() -> Option<&'static Running> {
    CURRENT.get()
}

/// A Beebeeb window is on screen: the poll tick runs only then. Pushed by a caller that knows (a test); the app's
/// window is asked through [`watch_window`].
pub fn set_window_visible(visible: bool) {
    WINDOW_VISIBLE.store(visible, Ordering::SeqCst);
}

/// What the shell answers to "is the main window on screen?" (`AppHandle::is_visible`: shown, not hidden or closed;
/// minimised and covered windows count as shown). Asked on the reconciler's own thread at each tick, never held.
static WINDOW_PROBE: OnceLock<Box<dyn Fn() -> bool + Send + Sync>> = OnceLock::new();

/// The shell hands over its window's own answer, once (a second call changes nothing). Before the reconciler's slow
/// read of the switch had one, no window ever counted as on screen, so only bringing the app forward read it.
pub fn watch_window(probe: impl Fn() -> bool + Send + Sync + 'static) {
    let _ = WINDOW_PROBE.set(Box::new(probe));
}

/// A Beebeeb window is on screen: pushed by [`set_window_visible`], or what the shell's probe says now.
pub(crate) fn window_on_screen() -> bool {
    WINDOW_VISIBLE.load(Ordering::SeqCst) || WINDOW_PROBE.get().is_some_and(|probe| probe())
}

/// A folder macOS kept on a removal, for Settings › Sync, once. That page shows it, so the window has nothing to tell.
pub fn take_kept_folder() -> Option<String> {
    let folder = KEPT_FOLDER.lock().unwrap_or_else(PoisonError::into_inner).take();
    if folder.is_some() {
        folder_told();
    }
    folder
}

/// macOS kept files in `location`: saved at once in the settings file at `config` (the app can be closed before anybody
/// opens Settings), and to be told by the window.
fn note_kept(config: Option<&Path>, location: Option<String>) {
    let Some(location) = location else { return };
    let saved = config.is_some_and(|path| {
        beebeeb_engine::config::DesktopConfig::try_update_at(path, |cfg| {
            cfg.kept_unsynced_folder = Some(location.clone());
            cfg.kept_unsynced_untold = true;
            (true, ())
        })
        .is_ok()
    });
    if !saved {
        tracing::warn!("finder setup: the kept folder could not be saved");
    }
    *KEPT_UNTOLD.lock().unwrap_or_else(PoisonError::into_inner) = Some(location.clone());
    *KEPT_FOLDER.lock().unwrap_or_else(PoisonError::into_inner) = Some(location);
}

/// The folder macOS kept files in that the person was not told of yet.
pub fn untold_folder() -> Option<String> {
    KEPT_UNTOLD.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The person was told of [`untold_folder`].
pub fn folder_told() {
    let was = KEPT_UNTOLD.lock().unwrap_or_else(PoisonError::into_inner).take();
    if was.is_some() {
        told_in(current().and_then(|running| running.config_path.as_deref()));
    }
}

fn told_in(config: Option<&Path>) {
    let saved = config.map(|path| {
        beebeeb_engine::config::DesktopConfig::try_update_at(path, |cfg| {
            (std::mem::take(&mut cfg.kept_unsynced_untold), ())
        })
    });
    if matches!(saved, Some(Err(_))) {
        tracing::warn!("finder setup: that the kept folder was told could not be saved");
    }
}

/// Launch: a folder a previous run kept and nobody was told of is told in this one.
fn restore_untold(config: Option<&beebeeb_engine::config::DesktopConfig>) {
    if let Some(folder) = config.filter(|cfg| cfg.kept_unsynced_untold).and_then(|cfg| cfg.kept_unsynced_folder.clone()) {
        *KEPT_UNTOLD.lock().unwrap_or_else(PoisonError::into_inner) = Some(folder);
    }
}

/// The engine's start for another account took the previous one's location out of Finder, or tried to
/// (`macos_fp::ports::remove_location`): what macOS kept is noted, and once the location is `gone` the reconciler runs a
/// fresh check, which adds it for this account.
#[cfg_attr(any(test, not(target_os = "macos")), allow(dead_code))]
pub(crate) fn location_taken_out(kept: Option<String>, gone: bool) {
    let config = current()
        .and_then(|running| running.config_path.clone())
        .or_else(|| beebeeb_engine::config::DesktopConfig::path_for(crate::shell::identity::engine_identity()).ok());
    note_kept(config.as_deref(), kept);
    if gone {
        set_removal_owed(config.as_deref(), false);
        trigger(Trigger::Repair);
    }
}

/// A start of the app's own worked after one that was refused: a check that gave up on that refusal runs again, or
/// Finder would have no location until the next launch.
pub fn after_a_start() {
    use beebeeb_engine::surfaces::phase::FinderSetup;
    if view().setup == FinderSetup::Failed {
        let _ = try_again();
    }
}

/// Sends one trigger. Quietly nothing when the reconciler is not running (another OS, a test build).
pub fn trigger(trigger: Trigger) {
    if let Some(running) = current()
        && let Err(sentence) = running.handle.trigger(trigger)
    {
        tracing::warn!("finder setup: trigger {} not delivered: {sentence}", trigger.as_str());
    }
}

/// Bringing the app forward: one read-only check (dm-19 calls this).
pub fn on_app_activated() {
    if let Some(running) = current() {
        running.handle.app_activated();
    }
}

/// What the edge detector remembers after a lock the app itself made: no keys (the screen lock leaves them in
/// memory on macOS, so without this the unlock is no edge and the hold is never lifted).
pub(crate) fn after_lock(facts: SessionFacts) -> SessionFacts {
    SessionFacts { keys: false, ..facts }
}

/// What the edge detector remembers after a sign-out the app itself made: no session at all.
pub(crate) fn after_sign_out(_facts: SessionFacts) -> SessionFacts {
    SessionFacts {
        keys: false,
        auth: false,
    }
}

fn remember(change: impl FnOnce(SessionFacts) -> SessionFacts) {
    let mut last = LAST_FACTS.lock().unwrap_or_else(PoisonError::into_inner);
    *last = change(*last);
}

/// Lock: cancels a running check and holds, acknowledged before this returns. The post-state is remembered, so
/// the next `session_changed` after an unlock sees keys arriving (same on the Windows Explorer setup).
pub fn lock() {
    remember(after_lock);
    if let Some(running) = current()
        && let Err(sentence) = wait(running.handle.lock(LOCK_WAIT))
    {
        tracing::warn!("finder setup: lock not acknowledged: {sentence}");
    }
}

/// Removes the domain (sign-out holds, Repair checks again); what macOS kept is shown through [`take_kept_folder`].
fn remove(trigger: Trigger) -> Result<(), String> {
    let Some(running) = current() else {
        return Err(beebeeb_engine::finder_setup::driver::NOT_RUNNING.to_string());
    };
    remove_on(&running.handle, running.config_path.as_deref(), trigger)
}

/// [`remove`] on one driver, the debt saved in the settings file at `config`. Blocking: never on the driver's thread.
fn remove_on(
    handle: &beebeeb_engine::finder_setup::driver::FinderSetupHandle,
    config: Option<&Path>,
    trigger: Trigger,
) -> Result<(), String> {
    // Owed from the start: the app can be quit while the removal still runs, and the next start then does it first.
    if matches!(trigger, Trigger::SignOut) {
        set_removal_owed(config, true);
    }
    match wait(handle.remove(trigger, REMOVE_WAIT)) {
        Ok(removal) => {
            set_removal_owed(config, false);
            note_kept(config, removal.kept_location("finder setup removal"));
            Ok(())
        }
        Err(failure) => {
            let message = failure.message.clone();
            note_kept(config, failure.kept_location("finder setup removal"));
            Err(message)
        }
    }
}

/// Sign-out: the Finder location is removed and stays removed until keys arrive.
pub fn sign_out() -> Result<(), String> {
    // Not in `remove`: Settings "Turn off" holds too but stays signed in, and must not look like keys arriving.
    remember(after_sign_out);
    remove(Trigger::SignOut)
}

/// Repair: removed, then added back by the next check.
pub fn repair() -> Result<(), String> {
    remove(Trigger::Repair)
}

/// Settings "Turn on": lifts the hold and checks.
pub fn turn_on() {
    if let Some(running) = current() {
        set_turned_off(running.config_path.as_deref(), false);
    }
    trigger(Trigger::KeysArrived);
}

/// Settings "Turn off": removes the location (keeping unsynced files) and holds.
pub fn turn_off() -> Result<(), String> {
    if let Some(running) = current() {
        set_turned_off(running.config_path.as_deref(), true);
    }
    remove(Trigger::SignOut)
}

/// "Try again" on a failure. `false`: held (locked or signed out), so it cannot add Beebeeb now.
pub fn try_again() -> bool {
    match current() {
        Some(running) if !running.handle.is_held() => {
            trigger(Trigger::TryAgain);
            true
        }
        _ => false,
    }
}

/// What Settings and the popover read; "Open in Finder" is offered on `Ready`.
pub fn view() -> FinderSetupView {
    match current() {
        Some(running) => running.handle.view(),
        None => FinderSetupView::initial(LaunchLocation::Applications),
    }
}

/// The domain is `Ready` (the popover's "Open in Finder" follows it, locked or not).
pub fn is_ready() -> bool {
    use beebeeb_engine::surfaces::phase::FinderSetup;
    view().setup == FinderSetup::Ready
}

/// The text of "Copy details", with the real lifecycle lines.
pub fn copy_details(view: &FinderSetupView, app_version: &str, macos_version: &str) -> String {
    beebeeb_engine::finder_setup::driver::copy_details_from(view, app_version, macos_version, lifecycle_tail)
}

#[cfg(target_os = "macos")]
fn lifecycle_tail(n: usize) -> Vec<String> {
    crate::shell::platform::macos::macos_fp::lifecycle_log::tail(n)
}

#[cfg(not(target_os = "macos"))]
fn lifecycle_tail(_n: usize) -> Vec<String> {
    Vec::new()
}

/// The session code calls this after any step that may have changed the keys or the session (the sign-in worker,
/// after each job): the edge from the last facts is the trigger. Keys arriving lift the hold, a lock cancels and
/// holds, a sign-out removes.
pub fn session_changed() {
    let Some(running) = current() else { return };
    let now = (running.facts)();
    if !now.auth && TURNED_OFF.load(Ordering::SeqCst) {
        set_turned_off(running.config_path.as_deref(), false);
    }
    let before = std::mem::replace(&mut *LAST_FACTS.lock().unwrap_or_else(PoisonError::into_inner), now);
    match edge(before, now) {
        Some(Edge::KeysArrived) => trigger(Trigger::KeysArrived),
        Some(Edge::Lock) => lock(),
        Some(Edge::SignOut) => {
            if let Err(message) = sign_out() {
                tracing::warn!("finder setup: the sign-out removal did not finish: {message}");
            }
        }
        None => {}
    }
}

// ---------------------------------------------------------------------------
// macOS: the host the ports call, and the start
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
#[cfg(test)]
pub(crate) use macos::{FinderHost, spawn_with, spawn_with_policy};

/// dm-215: the item identity / metadata format the system's replica holds. Bump it only when that format really
/// changes (the replica must then be listed again); an app version bump alone must not reimport.
#[cfg(any(test, target_os = "macos"))]
const REIMPORT_GENERATION: &str = "1";
/// Where the last one stands, in the state folder.
#[cfg(any(test, target_os = "macos"))]
const REIMPORT_MARKER: &str = "fp-reimport-generation";

/// dm-41 / dm-215: the system's replica may date from another format generation or from a state.db made fresh (the
/// marker lives in the state folder, so a wiped state takes it along). When the marker differs from
/// [`REIMPORT_GENERATION`], request one reimport and write the marker after the request whatever the call answers:
/// the call can report "did not go through" while fileproviderd did start the reimport (RC38), and retrying then
/// reimported on every launch. Returns whether a reimport was requested.
#[cfg(any(test, target_os = "macos"))]
fn reimport_if_generation_changed<E: std::fmt::Debug>(dir: &Path, request: impl FnOnce() -> Result<(), E>) -> bool {
    let marker = dir.join(REIMPORT_MARKER);
    if std::fs::read_to_string(&marker).is_ok_and(|seen| seen.trim() == REIMPORT_GENERATION) {
        return false;
    }
    match request() {
        Ok(()) => tracing::info!("finder setup: the reimport was requested"),
        Err(error) => tracing::warn!(
            ?error,
            "finder setup: the reimport request answered an error; not asked again"
        ),
    }
    let _ = std::fs::write(&marker, REIMPORT_GENERATION);
    true
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use crate::shell::platform::macos::macos_fp::lifecycle_log;
    use crate::shell::platform::macos::macos_fp::ports::{
        BRIDGE_GATE_WAIT, FpBridge, FpHost, MacosPorts, SystemBridge,
    };
    use beebeeb_engine::finder_setup::driver::{FinderSetupHandle, LifecycleEvent, SystemClock};
    use beebeeb_engine::finder_setup::error::{FailureRecord, app_code};
    use beebeeb_engine::finder_setup::policy::RetryPolicy;

    /// The ports' host over a [`Session`].
    pub(crate) struct FinderHost<S: Session> {
        session: Arc<S>,
    }

    impl<S: Session> FinderHost<S> {
        pub(crate) fn new(session: Arc<S>) -> Self {
            Self { session }
        }
    }

    impl<S: Session> FpHost for FinderHost<S> {
        fn vault_unlocked(&self) -> bool {
            !self.session.turned_off() && self.session.facts().keys
        }
        fn auth_present(&self) -> bool {
            !self.session.turned_off() && self.session.facts().auth
        }
        fn removal_owed(&self) -> bool {
            self.session.removal_owed()
        }
        fn config_path(&self) -> Option<PathBuf> {
            self.session.config_path()
        }
        /// Rule 6: no engine starts while a removal is owed.
        async fn start_engine(&self, _limit: Duration) -> Result<bool, FpError> {
            if self.session.removal_owed() {
                return Err(FpError::app(app_code::ENGINE_START, "a Finder removal is still owed"));
            }
            let session = self.session.clone();
            blocking(move || session.start_engine()).await
        }
        async fn finish_ready(&self) -> Result<(), FpError> {
            let session = self.session.clone();
            blocking(move || session.finish_ready()).await
        }
        async fn stop_engine(&self, _limit: Duration) -> Result<(), FpError> {
            let session = self.session.clone();
            blocking(move || session.stop_engine()).await
        }
        fn publish(&self, _view: &FinderSetupView) {
            self.session.changed();
        }
        fn window_visible(&self) -> bool {
            self.session.window_visible()
        }
        fn surface_kept_folder(&self, location: Option<String>) {
            note_kept(self.session.config_path().as_deref(), location);
            self.session.changed();
        }
        fn clear_removal_owed(&self) {
            self.session.clear_removal_owed();
        }
        fn clear_domain_gone(&self) {
            self.session.clear_domain_gone();
        }
    }

    async fn blocking<T: Send + 'static>(
        job: impl FnOnce() -> Result<T, FpError> + Send + 'static,
    ) -> Result<T, FpError> {
        tokio::task::spawn_blocking(job)
            .await
            .unwrap_or_else(|_| Err(FpError::app(app_code::ENGINE_START, "the engine task failed")))
    }

    /// Spawns the driver on the ambient runtime with the macOS ports over `bridge`; `Launch` is sent at once.
    pub(crate) fn spawn_with<S: Session, B: FpBridge>(
        session: Arc<S>,
        bridge: Arc<B>,
        launch: LaunchLocation,
        persisted: Option<FailureRecord>,
    ) -> FinderSetupHandle {
        spawn_with_policy(session, bridge, launch, persisted, RetryPolicy::default())
    }

    /// [`spawn_with`] on a retry policy of the caller's (a test shortens the slow poll's few seconds).
    pub(crate) fn spawn_with_policy<S: Session, B: FpBridge>(
        session: Arc<S>,
        bridge: Arc<B>,
        launch: LaunchLocation,
        persisted: Option<FailureRecord>,
        policy: RetryPolicy,
    ) -> FinderSetupHandle {
        let ports = MacosPorts::with_bridge(Arc::new(FinderHost::new(session)), bridge, BRIDGE_GATE_WAIT);
        let handle = beebeeb_engine::finder_setup::driver::spawn(ports, SystemClock, launch, persisted, policy);
        let _ = handle.trigger(Trigger::Launch);
        handle
    }

    /// The app's start: the lifecycle log, the launch line, the persisted failure, the driver on its own thread and
    /// runtime, the `Launch` trigger.
    pub(super) fn start_real<S: Session>(session: Arc<S>, identity: &'static beebeeb_engine::identity::EngineIdentity) {
        if CURRENT.get().is_some() {
            return;
        }
        if let Some(dir) = lifecycle_log::default_dir() {
            lifecycle_log::init(dir, beebeeb_engine::diagnostic_redaction::KnownNames::new);
        }
        let launch = beebeeb_engine::finder_setup::launch_location::current();
        lifecycle_log::event(LifecycleEvent::Launch {
            app_version: beebeeb_engine::finder_setup::driver::token(RELEASE_VERSION),
            macos_version: macos_version(),
            launch_location: launch,
        });
        let config_path = session.config_path();
        let config = config_path
            .as_deref()
            .and_then(|path| beebeeb_engine::config::DesktopConfig::load_from(path).ok());
        // Before the driver exists: its `Launch` check must already see a debt a previous run saved (dm-90).
        restore_untold(config.as_ref());
        restore_removal_owed(config.as_ref());
        let state = beebeeb_engine::state_paths::beebeeb_state_dir_for(identity).ok();
        owe_for_new_data(config_path.as_deref(), state.as_deref(), session.facts());
        TURNED_OFF.store(config.as_ref().is_some_and(|cfg| cfg.finder_turned_off), Ordering::SeqCst);
        let persisted = config.and_then(|cfg| cfg.finder_last_failure);
        *LAST_FACTS.lock().unwrap_or_else(PoisonError::into_inner) = session.facts();
        let (sent, received) = std::sync::mpsc::channel();
        let for_thread = session.clone();
        let started = std::thread::Builder::new().name("finder-setup".into()).spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_time().build() else {
                return;
            };
            runtime.block_on(async move {
                let _ = sent.send(spawn_with(for_thread, Arc::new(SystemBridge), launch, persisted));
                std::future::pending::<()>().await
            });
        });
        if started.is_err() {
            tracing::warn!("finder setup: the reconciler thread did not start");
            return;
        }
        if let Ok(handle) = received.recv() {
            let facts: Arc<dyn Fn() -> SessionFacts + Send + Sync> = Arc::new(move || session.facts());
            let _ = CURRENT.set(Running {
                handle,
                facts,
                config_path,
            });
        }
    }

    /// What the system hears once the engine answers and the location is there, from a thread of its own: the reconciler
    /// does not wait for it, so a lock or a sign-out does not either. First that Beebeeb answers again; then, once per
    /// [`REIMPORT_GENERATION`] and not per app version (dm-41 / dm-215), that it lists the whole tree again.
    pub(super) fn tell_the_system(identity: &'static beebeeb_engine::identity::EngineIdentity) {
        /// A lock and an unlock while the request is still running ask once, not twice.
        static ASKING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _ = std::thread::Builder::new()
            .name("finder-ready".into())
            .spawn(move || {
                let _ = crate::shell::platform::macos::macos_fp::bridge::signal_reachable();
                let _asking = ASKING.lock().unwrap_or_else(PoisonError::into_inner);
                let Ok(dir) = beebeeb_engine::state_paths::beebeeb_state_dir_for(identity) else {
                    return;
                };
                super::reimport_if_generation_changed(&dir, crate::shell::platform::macos::macos_fp::bridge::reimport);
            });
    }

    /// `ProductVersion` from the system's version file: no process is started.
    fn macos_version() -> String {
        std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist")
            .ok()
            .and_then(|plist| {
                let rest = plist.split("<key>ProductVersion</key>").nth(1)?;
                let value = rest.split("<string>").nth(1)?.split("</string>").next()?;
                Some(beebeeb_engine::finder_setup::driver::token(value.trim()))
            })
            .unwrap_or_else(|| "unknown".into())
    }
}

/// The app's start: runs the reconciler on `engine`. A no-op off macOS and in unit tests (they never touch the
/// File Provider; the driver's own tests use `spawn_with` on fake ports).
#[cfg_attr(any(test, not(target_os = "macos")), allow(unused_variables))]
pub fn start<C>(
    engine: Arc<beebeeb_engine::app::Engine<C>>,
    identity: &'static beebeeb_engine::identity::EngineIdentity,
) where
    C: beebeeb_engine::app::CredentialStores + 'static,
{
    #[cfg(all(target_os = "macos", not(test)))]
    macos::start_real(Arc::new(LiveSession { engine, identity }), identity);
}

/// The real session, over the engine.
struct LiveSession<C: beebeeb_engine::app::CredentialStores> {
    engine: Arc<beebeeb_engine::app::Engine<C>>,
    identity: &'static beebeeb_engine::identity::EngineIdentity,
}

impl<C: beebeeb_engine::app::CredentialStores + 'static> Session for LiveSession<C> {
    fn facts(&self) -> SessionFacts {
        use beebeeb_engine::signin::gate::GateState;
        let gate = self.engine.gate();
        SessionFacts {
            keys: super::sync::may_start(gate),
            auth: !matches!(gate, GateState::SignedOut),
        }
    }
    /// The debt (`REMOVAL_OWED`, restored from the settings file at launch). The driver's removal-first step and
    /// `start_engine`'s refusal work from what this says.
    fn removal_owed(&self) -> bool {
        removal_owed_now()
    }
    fn turned_off(&self) -> bool {
        TURNED_OFF.load(Ordering::SeqCst)
    }
    fn config_path(&self) -> Option<PathBuf> {
        beebeeb_engine::config::DesktopConfig::path_for(self.identity).ok()
    }
    fn start_engine(&self) -> Result<bool, FpError> {
        use beebeeb_engine::app::SyncStart;
        use beebeeb_engine::finder_setup::error::app_code;
        let config = beebeeb_engine::config::DesktopConfig::load_for(self.identity)
            .map_err(|_| FpError::app(app_code::ENGINE_START, "the settings could not be read"))?;
        let root = config
            .sync_root
            .unwrap_or_else(|| beebeeb_engine::config::default_sync_root_suggestion(self.identity));
        match self.engine.start_sync(root) {
            Ok(SyncStart::Started) => Ok(true),
            Ok(SyncStart::AlreadyRunning) => Ok(false),
            Ok(SyncStart::NoSession) | Err(_) => Err(FpError::app(app_code::ENGINE_START, "the engine did not start")),
        }
    }
    /// The engine answers and the location is there, after a start or an unlock: what Finder could not hand over in
    /// between (a save made while Beebeeb was closed) goes on now. Best effort: the system tries again by itself too.
    fn finish_ready(&self) -> Result<(), FpError> {
        // The new listing now too, not at the start: the system lists the tree at once, and here it gets its answers.
        #[cfg(all(target_os = "macos", not(test)))]
        macos::tell_the_system(self.identity);
        Ok(())
    }
    fn stop_engine(&self) -> Result<(), FpError> {
        use beebeeb_engine::app::SyncStop;
        use beebeeb_engine::finder_setup::error::app_code;
        match self.engine.stop() {
            SyncStop::Unconfirmed => Err(FpError::app(
                app_code::ENGINE_STOP_UNCONFIRMED,
                "the engine stop was not confirmed",
            )),
            _ => Ok(()),
        }
    }
    /// The driver confirmed the removal (`Effect::DomainRemovalConfirmed`, only on a removal that worked or a check
    /// that found the domain gone): the debt is released, in the settings file and in memory.
    fn clear_removal_owed(&self) {
        set_removal_owed(self.config_path().as_deref(), false);
    }
    fn clear_domain_gone(&self) {}
    fn changed(&self) {
        self.engine.wake_host();
    }
}

/// dm-43: the release version (`BEEBEEB_RELEASE_VERSION`, set by the release build), not the crate's 0.0.1.
pub(super) const RELEASE_VERSION: &str = match option_env!("BEEBEEB_RELEASE_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

#[cfg(test)]
#[path = "finder_setup_tests.rs"]
mod tests;
