//! What the shell and the frames may ask for, as traits, so nothing here links the engine or
//! the session yet.
//!
//! - [`EngineActions`]: the engine's and the session's side. The engine lane implements it;
//!   until then [`FixtureEngine`] stands in (in memory, nothing leaves the process).
//! - [`ShellActions`]: what a frame, the tray menu and the flyout call. [`HostActions`]
//!   implements it from an [`EngineActions`] and the [`Platform`].

use std::sync::{Arc, Mutex};

use super::app::{AccountId, GateState, Session};
use super::instance::ProfileHolder;
use super::platform::{Platform, PlatformError};
use super::tray::{EngineState, TrayInputs};
use super::update_notice::UpdateNotice;
use crate::frames::global::sync_off::SyncOff;
use crate::frames::signin::discard_switch::Ask as DiscardAsk;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionError {
    /// The gate is closed, or the state does not allow it (Explorer before Beebeeb is in it).
    NotAvailable(&'static str),
    /// This platform's half is not built yet.
    NotBuilt(&'static str),
    Failed(String),
}

impl From<PlatformError> for ActionError {
    fn from(error: PlatformError) -> ActionError {
        match error {
            PlatformError::NotBuilt(what) => ActionError::NotBuilt(what),
            PlatformError::NotOurs(what) => ActionError::NotAvailable(what),
            PlatformError::Os(message) => ActionError::Failed(message),
        }
    }
}

/// What the shell saw, for the away lock (decision 2519). The shell measures; the engine compares with the delay
/// the person chose and locks through core (`engine_host`'s [`EngineActions::away_job`]): the shell holds no rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Away {
    /// No input on this PC for this long, counted from no earlier than the session last opened.
    Idle(std::time::Duration),
    /// The person left Beebeeb: the main window closed to the tray, or the display went off.
    LeftTheApp,
    /// The operating system's session was locked (Windows: Win+L, or its own lock; a Mac: its locked screen).
    SessionLocked,
}

/// The engine's answer to one look of the away lock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AwayAnswer {
    /// The screen locked because of it.
    pub locked: bool,
    /// For an idle time: how long before one could lock, so when to look again (zero: measure again now).
    /// `None`: nothing an idle time says could lock now (app lock off, the app not open, or it just locked).
    pub check_again_in: Option<std::time::Duration>,
}

/// One look of the away lock, made on the window's thread (it holds the session it is for) and run on a worker:
/// it reads the credential store and waits for the lock's write hold.
pub type AwayJob = Box<dyn FnOnce() -> AwayAnswer + Send>;

/// The engine and the session, as the shell needs them.
pub trait EngineActions: Send + Sync {
    /// The gate AND whose session it is (the user id), read together. The shell samples this;
    /// the account is what lets it see a change of account it never saw a sign-out for.
    fn session(&self) -> Session;
    /// The server's first answer about the plan is still out (`SyncView::plan_pending`): first-run setup waits for
    /// it. Asked on every poll: cheap, never a wait.
    fn plan_pending(&self) -> bool {
        false
    }
    /// Ask the server for the plan again, on a worker (the person came back to the app on the no-plan screen, where
    /// it says Beebeeb continues by itself). One request, no timer.
    fn check_plan_again(&self) {}
    /// What the b shows. Cheap: called on every refresh.
    fn tray_inputs(&self) -> TrayInputs;
    fn pause_sync(&self) -> Result<(), ActionError>;
    fn resume_sync(&self) -> Result<(), ActionError>;
    /// Sync anyway (DW-1222, DW-0746e): lift the metered or battery-saver hold that stands, until the connection
    /// changes (`beebeeb_engine::power::sync_anyway`), and run a tick now.
    fn sync_anyway(&self) -> Result<(), ActionError> {
        Err(ActionError::NotBuilt("sync anyway"))
    }
    /// Opens File Explorer at the Beebeeb location (DW-1180).
    fn open_in_file_explorer(&self) -> Result<(), ActionError>;
    /// Another agent holding this profile's sync lock (`lockfile.rs`), if one is alive: a
    /// Tauri 0.8.x app of the same identity, or `bb watch`.
    fn profile_holder(&self) -> Option<ProfileHolder>;
    /// Starts syncing. Only ever called through [`ShellActions::start_sync`], which refuses
    /// while [`EngineActions::profile_holder`] names another agent.
    fn start_sync(&self) -> Result<(), ActionError>;
    /// The app is quitting (the b's menu, the installer's `quit-for-update`, a Windows
    /// shutdown): stop the engine and park uploads. Must return promptly and be safe to call
    /// twice.
    fn stop_for_quit(&self);
    /// A Windows shutdown that ran [`EngineActions::stop_for_quit`] was cancelled: carry on.
    fn resume_after_cancelled_quit(&self);
    /// A scene function sets the gate on the engine so that `refresh()` reads it back. Only the
    /// fixture engine acts on this; the real engine is the authority and ignores it (the default).
    fn set_gate_for_scene(&self, _gate: GateState) {}
    /// The session ended (the list and the key are still on this PC) and the person pressed
    /// Sign in (DW-1109): the engine asks for the password, by closing its gate to the sign-in
    /// screen. The default does nothing: an engine that does not know the state keeps its gate.
    fn sign_in_again(&self) {}
    /// The wake cover's sign-in path (the engine's look failed, nothing passed): the engine closes its lock at the
    /// vault, so the window shows the engine's own password screen. The default does nothing.
    fn lock_vault_now(&self) {}
    /// The last start's refusal while it stands, with the attempt it was (the refusal modal, Q3). Cheap: asked on
    /// every frame.
    fn sync_refusal(&self) -> Option<SyncOff> {
        None
    }
    /// dc-111: what "Discard and switch" would lose (the previous account's unsent files). Only reads. BLOCKS briefly
    /// (the local state is read).
    fn discard_ask(&self) -> Result<DiscardAsk, ActionError> {
        Err(ActionError::NotBuilt("discard and switch"))
    }
    /// dc-111: discard exactly `ask` (each file kept first) and switch, on a worker. `Ok` means "asked".
    fn discard_and_switch(&self, _ask: DiscardAsk) -> Result<(), ActionError> {
        Err(ActionError::NotBuilt("discard and switch"))
    }
    /// dc-RC-b: move the files the previous account left into a dated folder beside the sync folder, then start, on
    /// a worker. `Ok` means "asked".
    fn keep_aside_and_switch(&self) -> Result<(), ActionError> {
        Err(ActionError::NotBuilt("keep aside"))
    }
    /// macOS: [`Self::keep_aside_and_switch`] without the files the card named as unreadable.
    fn keep_the_rest_and_switch(&self) -> Result<(), ActionError> {
        Err(ActionError::NotBuilt("keep the rest"))
    }
    /// win-35: the sync folder is gone. Make a new, empty one at the old path (the engine lets go of its record of the
    /// lost one, nothing is deleted anywhere) and start: sync fills it from Beebeeb. On a worker; `Ok` means "asked".
    fn make_new_sync_folder(&self) -> Result<(), ActionError> {
        Err(ActionError::NotBuilt("make a new sync folder"))
    }
    /// win-35: the sync folder is gone. Let go of it and show the first run's folder step again. On a worker; `Ok`
    /// means "asked".
    fn choose_another_sync_folder(&self) -> Result<(), ActionError> {
        Err(ActionError::NotBuilt("choose another sync folder"))
    }
    /// M11: the card about a lost folder's unsent changes opened: it is not shown again.
    fn lost_folder_told(&self) {}
    /// M11: open the folder those files were kept in. `Ok` means "asked".
    fn show_kept_folder(&self) -> Result<(), ActionError> {
        Err(ActionError::NotBuilt("show the kept files"))
    }
    /// The away lock's look at `seen`, as a job for a worker ([`AwayJob`]). `None`: this engine has no automatic
    /// lock (the fixture), and the shell asks nothing more.
    fn away_job(&self, _seen: Away) -> Option<AwayJob> {
        None
    }
    /// The engine's lock is open (core's `Open`: the key in memory, the screen not locked), whatever the window shows
    /// (the first-run steps, the no-plan screen too): the away lock counts idle time then. Asked on every poll: cheap, never a wait on a worker.
    fn screen_open(&self) -> bool {
        false
    }
    /// The engine's lock is the SCREEN lock (core's `ScreenLocked`): the account is signed in, its key is in memory and the
    /// window shows nothing of it. An open document stays held under the lock screen (item 7b); a closed vault is not
    /// this (its key is gone, and the documents go with it). Asked on every poll: cheap, never a wait.
    fn screen_lock_holds(&self) -> bool {
        false
    }
    /// A session showed up (a start with one, a sign-in): say what the app lock decided for it in the log (item 7a,
    /// the real-app lane). Reads, never writes, never waits. Default: nothing.
    fn log_app_lock(&self) {}
}

/// Everything a frame, the tray menu or the flyout may ask the shell to do beyond navigation.
pub trait ShellActions: Send + Sync {
    fn session(&self) -> Session;
    /// See [`EngineActions::plan_pending`].
    fn plan_pending(&self) -> bool {
        false
    }
    /// See [`EngineActions::check_plan_again`].
    fn check_plan_again(&self) {}
    /// Starts syncing, unless another agent (a Tauri 0.8.x app of the same identity, `bb
    /// watch`) holds the profile's sync lock: then it refuses and the engine is not asked.
    fn start_sync(&self) -> Result<(), ActionError>;
    /// The normal quit path's engine hook; see [`EngineActions::stop_for_quit`].
    fn stop_for_quit(&self);
    fn resume_after_cancelled_quit(&self);
    fn tray_inputs(&self) -> TrayInputs;
    /// The update the updater offers now: part of [`Self::tray_inputs`] from here on. The updater lives in the
    /// window's state, not in the engine.
    fn set_update(&self, _update: Option<UpdateNotice>) {}
    fn pause_sync(&self) -> Result<(), ActionError>;
    fn resume_sync(&self) -> Result<(), ActionError>;
    /// See [`EngineActions::sync_anyway`].
    fn sync_anyway(&self) -> Result<(), ActionError> {
        Err(ActionError::NotBuilt("sync anyway"))
    }
    fn open_in_file_explorer(&self) -> Result<(), ActionError>;
    /// "Open Beebeeb when you log in" (DW-0281, Settings).
    fn autostart_enabled(&self) -> bool;
    fn set_autostart(&self, enabled: bool) -> Result<(), ActionError>;
    /// A scene function sets the gate on the engine; see [`EngineActions::set_gate_for_scene`].
    fn set_gate_for_scene(&self, gate: GateState);
    /// See [`EngineActions::sign_in_again`].
    fn sign_in_again(&self) {}
    /// The wake cover's sign-in path (the engine's look failed, nothing passed): the engine closes its lock at the
    /// vault, so the window shows the engine's own password screen. The default does nothing.
    fn lock_vault_now(&self) {}
    /// See [`EngineActions::sync_refusal`].
    fn sync_refusal(&self) -> Option<SyncOff>;
    /// See [`EngineActions::discard_ask`].
    fn discard_ask(&self) -> Result<DiscardAsk, ActionError> {
        Err(ActionError::NotBuilt("discard and switch"))
    }
    /// See [`EngineActions::discard_and_switch`].
    fn discard_and_switch(&self, _ask: DiscardAsk) -> Result<(), ActionError> {
        Err(ActionError::NotBuilt("discard and switch"))
    }
    /// See [`EngineActions::keep_aside_and_switch`].
    fn keep_aside_and_switch(&self) -> Result<(), ActionError> {
        Err(ActionError::NotBuilt("keep aside"))
    }
    /// See [`EngineActions::keep_the_rest_and_switch`].
    fn keep_the_rest_and_switch(&self) -> Result<(), ActionError> {
        Err(ActionError::NotBuilt("keep the rest"))
    }
    /// See [`EngineActions::make_new_sync_folder`].
    fn make_new_sync_folder(&self) -> Result<(), ActionError> {
        Err(ActionError::NotBuilt("make a new sync folder"))
    }
    /// See [`EngineActions::choose_another_sync_folder`].
    fn choose_another_sync_folder(&self) -> Result<(), ActionError> {
        Err(ActionError::NotBuilt("choose another sync folder"))
    }
    /// See [`EngineActions::lost_folder_told`].
    fn lost_folder_told(&self) {}
    /// See [`EngineActions::show_kept_folder`].
    fn show_kept_folder(&self) -> Result<(), ActionError> {
        Err(ActionError::NotBuilt("show the kept files"))
    }
    /// See [`EngineActions::away_job`].
    fn away_job(&self, _seen: Away) -> Option<AwayJob> {
        None
    }
    /// See [`EngineActions::screen_open`].
    fn screen_open(&self) -> bool {
        false
    }
    /// See [`EngineActions::screen_lock_holds`].
    fn screen_lock_holds(&self) -> bool {
        false
    }
    /// See [`EngineActions::log_app_lock`].
    fn log_app_lock(&self) {}
}

/// The real [`ShellActions`]: the engine for what is the engine's, the OS for the rest.
pub struct HostActions {
    engine: Arc<dyn EngineActions>,
    platform: Arc<dyn Platform>,
    update: std::sync::Mutex<Option<UpdateNotice>>,
}

impl HostActions {
    pub fn new(engine: Arc<dyn EngineActions>, platform: Arc<dyn Platform>) -> HostActions {
        HostActions {
            engine,
            platform,
            update: Default::default(),
        }
    }
}

impl ShellActions for HostActions {
    fn session(&self) -> Session {
        self.engine.session()
    }
    fn plan_pending(&self) -> bool {
        self.engine.plan_pending()
    }
    fn check_plan_again(&self) {
        self.engine.check_plan_again()
    }
    fn start_sync(&self) -> Result<(), ActionError> {
        if self.engine.profile_holder().is_some() {
            return Err(ActionError::NotAvailable(
                "another Beebeeb program holds this profile's sync lock",
            ));
        }
        self.engine.start_sync()
    }
    fn stop_for_quit(&self) {
        self.engine.stop_for_quit();
    }
    fn resume_after_cancelled_quit(&self) {
        self.engine.resume_after_cancelled_quit();
    }
    fn tray_inputs(&self) -> TrayInputs {
        let mut inputs = self.engine.tray_inputs();
        inputs.update = self.update.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        inputs
    }
    fn set_update(&self, update: Option<UpdateNotice>) {
        *self.update.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = update;
    }
    fn pause_sync(&self) -> Result<(), ActionError> {
        self.engine.pause_sync()
    }
    fn resume_sync(&self) -> Result<(), ActionError> {
        self.engine.resume_sync()
    }
    fn sync_anyway(&self) -> Result<(), ActionError> {
        self.engine.sync_anyway()
    }
    fn open_in_file_explorer(&self) -> Result<(), ActionError> {
        self.engine.open_in_file_explorer()
    }
    fn autostart_enabled(&self) -> bool {
        // Unreadable reads as off: the switch then shows what a toggle would change.
        self.platform.autostart_enabled().unwrap_or(false)
    }
    fn set_autostart(&self, enabled: bool) -> Result<(), ActionError> {
        Ok(self.platform.set_autostart(enabled)?)
    }
    fn set_gate_for_scene(&self, gate: GateState) {
        self.engine.set_gate_for_scene(gate);
    }
    fn sign_in_again(&self) {
        self.engine.sign_in_again();
    }
    fn lock_vault_now(&self) {
        self.engine.lock_vault_now();
    }
    fn sync_refusal(&self) -> Option<SyncOff> {
        self.engine.sync_refusal()
    }
    fn discard_ask(&self) -> Result<DiscardAsk, ActionError> {
        self.engine.discard_ask()
    }
    fn discard_and_switch(&self, ask: DiscardAsk) -> Result<(), ActionError> {
        self.engine.discard_and_switch(ask)
    }
    fn keep_aside_and_switch(&self) -> Result<(), ActionError> {
        self.engine.keep_aside_and_switch()
    }
    fn keep_the_rest_and_switch(&self) -> Result<(), ActionError> {
        self.engine.keep_the_rest_and_switch()
    }
    fn make_new_sync_folder(&self) -> Result<(), ActionError> {
        self.engine.make_new_sync_folder()
    }
    fn choose_another_sync_folder(&self) -> Result<(), ActionError> {
        self.engine.choose_another_sync_folder()
    }
    fn lost_folder_told(&self) {
        self.engine.lost_folder_told();
    }
    fn show_kept_folder(&self) -> Result<(), ActionError> {
        self.engine.show_kept_folder()
    }
    fn away_job(&self, seen: Away) -> Option<AwayJob> {
        self.engine.away_job(seen)
    }
    fn screen_open(&self) -> bool {
        self.engine.screen_open()
    }
    fn screen_lock_holds(&self) -> bool {
        self.engine.screen_lock_holds()
    }
    fn log_app_lock(&self) {
        self.engine.log_app_lock();
    }
}

/// What a [`FixtureEngine`] was asked to do, for tests.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixtureCall {
    Pause,
    Resume,
    OpenInFileExplorer,
    StartSync,
    KeepAside,
    KeepTheRest,
    StopForQuit,
    ResumeAfterCancelledQuit,
    CheckPlanAgain,
}

struct Fixture {
    gate: GateState,
    account: AccountId,
    inputs: TrayInputs,
    holder: Option<ProfileHolder>,
    calls: Vec<FixtureCall>,
    /// How many times the shell asked for the app lock's decision to be logged (not a `calls` entry: every start asks).
    app_lock_logged: usize,
    /// Whether `set_gate_for_scene` updates this engine's gate. True in fixture mode (scenes
    /// set the gate); false simulates a real engine that is the authority and ignores scene gates.
    accepts_scene_gate: bool,
    /// The plan's first answer is still out.
    plan_pending: bool,
    refusal: Option<SyncOff>,
}

/// An engine that is not there: a signed-in, up-to-date account in memory. Pause and resume
/// flip its own flag; nothing syncs, nothing is read from disk, nothing leaves the process.
pub struct FixtureEngine {
    state: Mutex<Fixture>,
}

impl FixtureEngine {
    /// Signed in, unlocked, in File Explorer, up to date.
    pub fn ready() -> FixtureEngine {
        FixtureEngine::with(
            GateState::Ready,
            TrayInputs {
                signed_in: true,
                explorer_ready: true,
                engine: EngineState::Idle,
                ..TrayInputs::default()
            },
        )
    }

    pub fn signed_out() -> FixtureEngine {
        FixtureEngine::with(GateState::SignedOut, TrayInputs::default())
    }

    pub fn with(gate: GateState, inputs: TrayInputs) -> FixtureEngine {
        FixtureEngine {
            state: Mutex::new(Fixture {
                gate,
                account: "fixture-account".into(),
                inputs,
                holder: None,
                calls: Vec::new(),
                app_lock_logged: 0,
                accepts_scene_gate: true,
                plan_pending: false,
                refusal: None,
            }),
        }
    }

    /// A fixture engine that ignores `set_gate_for_scene`: simulates a real engine where the
    /// engine is the authority on the gate and scene functions cannot override it.
    pub fn live_stand_in(gate: GateState) -> FixtureEngine {
        let engine = FixtureEngine::with(gate, TrayInputs::default());
        engine.lock().accepts_scene_gate = false;
        engine
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Fixture> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn set_gate(&self, gate: GateState) {
        let mut state = self.lock();
        state.gate = gate;
        state.inputs.signed_in = gate != GateState::SignedOut;
        state.inputs.locked = gate == GateState::Locked;
    }

    /// The plan's first answer is (still) out, or in.
    pub fn set_plan_pending(&self, pending: bool) {
        self.lock().plan_pending = pending;
    }

    /// Another account is signed in now (the gate stays as it is).
    pub fn set_account(&self, account: &str) {
        self.lock().account = account.to_owned();
    }

    pub fn set_inputs(&self, inputs: TrayInputs) {
        self.lock().inputs = inputs;
    }

    /// How many times the app lock's decision was asked to be logged.
    #[cfg(test)]
    pub fn app_lock_logged(&self) -> usize {
        self.lock().app_lock_logged
    }

    pub fn set_profile_holder(&self, holder: Option<ProfileHolder>) {
        self.lock().holder = holder;
    }

    pub fn calls(&self) -> Vec<FixtureCall> {
        self.lock().calls.clone()
    }

    /// A start's refusal stands (or none does), as the engine's view would say.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_sync_refusal(&self, refusal: Option<SyncOff>) {
        self.lock().refusal = refusal;
    }
}

impl EngineActions for FixtureEngine {
    fn session(&self) -> Session {
        let state = self.lock();
        Session::of(state.gate, state.account.clone())
    }
    fn plan_pending(&self) -> bool {
        self.lock().plan_pending
    }
    fn check_plan_again(&self) {
        self.lock().calls.push(FixtureCall::CheckPlanAgain);
    }
    fn start_sync(&self) -> Result<(), ActionError> {
        self.lock().calls.push(FixtureCall::StartSync);
        Ok(())
    }
    fn stop_for_quit(&self) {
        self.lock().calls.push(FixtureCall::StopForQuit);
    }
    fn resume_after_cancelled_quit(&self) {
        self.lock().calls.push(FixtureCall::ResumeAfterCancelledQuit);
    }
    fn tray_inputs(&self) -> TrayInputs {
        self.lock().inputs.clone()
    }
    fn pause_sync(&self) -> Result<(), ActionError> {
        let mut state = self.lock();
        if !state.inputs.signed_in {
            return Err(ActionError::NotAvailable("signed out"));
        }
        state.inputs.paused = true;
        state.calls.push(FixtureCall::Pause);
        Ok(())
    }
    fn resume_sync(&self) -> Result<(), ActionError> {
        let mut state = self.lock();
        if !state.inputs.signed_in {
            return Err(ActionError::NotAvailable("signed out"));
        }
        state.inputs.paused = false;
        state.calls.push(FixtureCall::Resume);
        Ok(())
    }
    fn open_in_file_explorer(&self) -> Result<(), ActionError> {
        let mut state = self.lock();
        if !(state.inputs.signed_in && state.inputs.explorer_ready) {
            return Err(ActionError::NotAvailable(concat!("the app is not in ", beebeeb_engine::file_manager!())));
        }
        // The fixture has no folder to open; it records that it was asked.
        state.calls.push(FixtureCall::OpenInFileExplorer);
        Ok(())
    }
    fn profile_holder(&self) -> Option<ProfileHolder> {
        self.lock().holder.clone()
    }
    fn set_gate_for_scene(&self, gate: GateState) {
        let state = self.lock();
        if state.accepts_scene_gate {
            drop(state);
            self.set_gate(gate);
        }
    }
    fn sign_in_again(&self) {
        self.set_gate(GateState::SignedOut);
    }
    fn sync_refusal(&self) -> Option<SyncOff> {
        self.lock().refusal.clone()
    }
    fn keep_aside_and_switch(&self) -> Result<(), ActionError> {
        self.lock().calls.push(FixtureCall::KeepAside);
        Ok(())
    }
    fn keep_the_rest_and_switch(&self) -> Result<(), ActionError> {
        self.lock().calls.push(FixtureCall::KeepTheRest);
        Ok(())
    }
    fn log_app_lock(&self) {
        self.lock().app_lock_logged += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::super::platform::fake::FakePlatform;
    use super::*;

    fn host() -> (Arc<FixtureEngine>, Arc<FakePlatform>, HostActions) {
        let engine = Arc::new(FixtureEngine::ready());
        let platform = Arc::new(FakePlatform::default());
        let host = HostActions::new(engine.clone(), platform.clone());
        (engine, platform, host)
    }

    #[test]
    fn pause_and_resume_reach_the_engine_and_show_in_the_tray_inputs() {
        let (engine, _, host) = host();
        assert!(!host.tray_inputs().paused);
        host.pause_sync().unwrap();
        assert!(host.tray_inputs().paused);
        host.resume_sync().unwrap();
        assert!(!host.tray_inputs().paused);
        assert_eq!(engine.calls(), vec![FixtureCall::Pause, FixtureCall::Resume]);
    }

    #[test]
    fn engine_actions_are_refused_while_signed_out() {
        let engine = Arc::new(FixtureEngine::signed_out());
        let host = HostActions::new(engine.clone(), Arc::new(FakePlatform::default()));
        assert_eq!(host.session(), Session::signed_out());
        assert!(matches!(host.pause_sync(), Err(ActionError::NotAvailable(_))));
        assert!(matches!(host.resume_sync(), Err(ActionError::NotAvailable(_))));
        assert!(matches!(
            host.open_in_file_explorer(),
            Err(ActionError::NotAvailable(_))
        ));
        assert!(engine.calls().is_empty());
    }

    #[test]
    fn explorer_needs_beebeeb_to_be_in_file_explorer() {
        let (engine, _, host) = host();
        host.open_in_file_explorer().unwrap();
        engine.set_inputs(TrayInputs {
            signed_in: true,
            explorer_ready: false,
            ..TrayInputs::default()
        });
        assert!(host.open_in_file_explorer().is_err());
        assert_eq!(engine.calls(), vec![FixtureCall::OpenInFileExplorer]);
    }

    #[test]
    fn the_autostart_toggle_goes_to_the_platform_not_the_engine() {
        let (engine, platform, host) = host();
        assert!(!host.autostart_enabled());
        host.set_autostart(true).unwrap();
        assert!(host.autostart_enabled());
        host.set_autostart(false).unwrap();
        assert_eq!(platform.autostart_writes(), vec![true, false]);
        assert!(engine.calls().is_empty());
    }

    #[test]
    fn a_platform_without_autostart_says_not_built() {
        let host = HostActions::new(Arc::new(FixtureEngine::ready()), Arc::new(FakePlatform::unbuilt()));
        assert!(matches!(host.set_autostart(true), Err(ActionError::NotBuilt(_))));
        assert!(!host.autostart_enabled());
    }

    #[test]
    fn the_gate_follows_the_session() {
        let (engine, _, host) = host();
        engine.set_gate(GateState::Locked);
        assert_eq!(host.session(), Session::of(GateState::Locked, "fixture-account"));
        assert!(host.tray_inputs().locked);
        engine.set_gate(GateState::SignedOut);
        assert!(!host.tray_inputs().signed_in);
        assert_eq!(host.session(), Session::signed_out());
    }

    /// P2-9: the native app does not start syncing while a Tauri 0.8.x app of the same
    /// identity holds the sync lock; the engine is not even asked.
    #[test]
    fn sync_does_not_start_while_another_agent_holds_the_profile() {
        let (engine, _, host) = host();
        engine.set_profile_holder(Some(ProfileHolder {
            agent: "desktop".into(),
            pid: 4242,
        }));
        assert!(matches!(host.start_sync(), Err(ActionError::NotAvailable(_))));
        assert!(engine.calls().is_empty(), "the engine was not asked");
        engine.set_profile_holder(None);
        host.start_sync().unwrap();
        assert_eq!(engine.calls(), vec![FixtureCall::StartSync]);
    }

    #[test]
    fn the_session_names_its_account_and_signed_out_names_none() {
        let (engine, _, host) = host();
        assert_eq!(host.session().account.as_deref(), Some("fixture-account"));
        engine.set_account("user-b");
        assert_eq!(host.session(), Session::of(GateState::Ready, "user-b"));
        engine.set_gate(GateState::SignedOut);
        assert_eq!(host.session().account, None);
    }

    #[test]
    fn the_quit_hooks_reach_the_engine() {
        let (engine, _, host) = host();
        host.stop_for_quit();
        host.resume_after_cancelled_quit();
        assert_eq!(
            engine.calls(),
            vec![FixtureCall::StopForQuit, FixtureCall::ResumeAfterCancelledQuit]
        );
    }
}
