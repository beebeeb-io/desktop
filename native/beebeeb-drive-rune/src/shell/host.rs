//! The running shell: the part of the root state that owns the route machine, the b and the
//! two windows' handles, and the hooks Rune calls (keys, close, quit, reopen, links).
//!
//! Frames change the route with [`dispatch`]; anything outside the main window (the tray, the
//! flyout, a link) asks with [`request`]. Nothing else moves the window.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use rune::{AppHandle, Key, KeyEvent, Tx, WindowHandle};

use super::actions::{Away, FixtureEngine, HostActions, ShellActions};
use super::app::{AppMachine, Dialog, Event, Intent, Outcome, Route, Section, SettingsPane};
use super::control::Request;
use super::flyout::{self, Toggle};
use super::flyout_window::FlyoutState;
use super::instance::{self, Forwarded};
use super::platform::windows_hello::{self, HelloWindow};
use super::platform::{self, Platform, PlatformError, TrayEvent, TrayHandler, TrayIcon};
use super::surfaces::WindowKind;
use super::tray::{EngineState, LeftClick, MenuAction, NotShared, ReadAgain, TrayInputs, TrayModel, tray_model};
use super::tray_tip_window::{self, TipState};
use super::window_state::{self, Observed, SavedWindows};
use super::{registry, surfaces};
use crate::State;
use crate::frames::files::reread::{Opening, ReadFor};
use crate::frames::global::sync_off::SyncOff;
use crate::ui::sidebar::SidebarSection;

/// One line for the developer's console. Never a link, a path of the person's, or a secret.
///
/// Also a line of the log file (`log_file`): a launch from the Dock has no stderr, and these lines say why a page,
/// a picker or a window did nothing. The file's own redaction masks any word it does not know.
pub(crate) fn log(message: impl AsRef<str>) {
    eprintln!("beebeeb shell: {}", message.as_ref());
    tracing::warn!("{}", message.as_ref());
}

fn unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What the shell needs from outside to run for real. Tests and headless runs leave it empty.
#[derive(Default)]
pub struct Wiring {
    pub main: Option<AppHandle<State>>,
    pub flyout: Option<AppHandle<FlyoutState>>,
    /// The main window's native handle, filled by `App::on_window`.
    pub window: Arc<Mutex<Option<WindowHandle>>>,
    pub flyout_hidden_at: Arc<Mutex<Option<Instant>>>,
    /// The first-run tray tip's window (DW-0380, `tray_tip_window`).
    pub tray_tip: Option<AppHandle<TipState>>,
    /// The display the b is on: the primary display's at start (`shell::run`), then the one a click on the b
    /// reported. The tray tip opens by it.
    pub tray_anchor: Arc<Mutex<Option<flyout::Anchor>>>,
    pub saved: SavedWindows,
    /// Where window places are saved; None: nowhere (tooling runs, tests).
    pub state_file: Option<PathBuf>,
    /// Where the "hide from capture" switch is stored; None: nowhere (tooling runs, tests).
    pub capture_file: Option<PathBuf>,
    /// The stored switch at start (`shell::capture_setting`). Off unless the person turned it on.
    pub hide_from_capture: bool,
}

pub struct Shell {
    /// Where the main window is. Read it freely; change it with [`dispatch`] or [`request`].
    pub app: AppMachine,
    pub actions: Arc<dyn ShellActions>,
    platform: Arc<dyn Platform>,
    tray: Option<Box<dyn TrayIcon>>,
    tray_model: TrayModel,
    tray_inputs: TrayInputs,
    /// Files in shared folders only the person can open yet, as the last poll's window state had them: the one part of
    /// `tray_inputs` the engine does not say ([`Shell::refresh`] puts it in).
    not_shared: Vec<NotShared>,
    wiring: Wiring,
    /// The sidebar's own selection as the shell last saw it (see [`poll`]).
    sidebar_seen: SidebarSection,
    /// Which kind the one window currently has the size of (`surfaces::kind_for`).
    window_kind: WindowKind,
    /// The quit hook stopped the engine; a cancelled Windows shutdown starts it again.
    stopped_for_quit: bool,
    /// What the platform was last **successfully** told about capture exclusion. `false` at
    /// startup: the platform has not been told anything until the first `poll` calls it.
    capture_excluded: bool,
    /// The person's switch: hide every window from capture and remote desktop. Off by default.
    hide_from_capture: bool,
    /// The gate and the account the last poll saw (`poll` ends the account lane's flows when
    /// the session ends under them).
    session_seen: Option<(super::app::GateState, Option<String>)>,
    /// The last poll saw the session gate open (`session_gate::open`).
    gate_open_seen: bool,
    /// Consecutive failures of the capture-exclusion platform call. Reset on success or when
    /// the desired state changes. Capped at 3: after 3 failures the call is not retried until
    /// the desired state changes (a navigation away and back resets it).
    capture_exclusion_retries: u8,
    /// The platform is taking Unicode packets' text for the main window (`Platform::watch_packet_text`).
    packets_watched: bool,
    /// The b's inputs changed since the flyout last read them. A hidden flyout is not read
    /// ([`Shell::refresh`]); this says it reads them once it shows.
    flyout_behind: bool,
    /// How many reads the shell asked of the flyout ([`Shell::read_flyout`]), for the tests.
    #[cfg(test)]
    flyout_reads: u32,
    /// The tray tip's window was opened and not hidden since ([`Shell::show_tray_tip`]).
    tray_tip_open: bool,
    /// How often the tray tip was opened and hidden, for the tests.
    #[cfg(test)]
    pub(crate) tray_tip_counts: (u32, u32),
    /// The refused start the refusal modal shows ([`open_sync_refusal`]).
    sync_off: Option<SyncOff>,
    /// The attempt the refusal modal was last opened for, or seen without a gate to open over: once per attempt.
    refusal_seen: Option<u64>,
    /// How often the refusal modal opened, for the tests.
    #[cfg(test)]
    sync_off_opened: u32,
    /// The away lock's host half (`away.rs`): what it measured, and the one wake it armed.
    pub(crate) away: super::away::AwayLock,
    /// What the flyout was last told of the away lock's cover (`registry::covered`): `Some(sync runs)` while covered.
    pub(crate) flyout_covered: Option<bool>,
    /// The engine finished a check since [`poll`] last looked (the b's engine state turned Idle, or it reported a new
    /// `TrayInputs::changes`: a check that changed something, [`TrayInputs::read_again`]): Photos reads its library again, and the Files window the folder it shows
    /// ([`read_again_after_a_check`]).
    check_finished: bool,
    /// Beebeeb answered the engine since the last round of [`super::ask_again`] (`TrayInputs::server_answers`).
    pub(super) reached: bool,
    /// When that round last asked for something.
    pub(super) asked_again: Option<std::time::Instant>,
    /// w31: the last [`poll`] saw the account's first file list still on its way (or failed). When it is no longer,
    /// the list landed: the windows read again at once, not at the end of the (long) tick that brought it.
    first_list_awaited: bool,
    /// This PC's date at the last poll: "Today" on a row is yesterday's once it moves ([`a_new_day`]).
    day: Option<chrono::NaiveDate>,
    /// How long the messages of the open file, Settings and Photos still stay (`message_clock`).
    pub(super) messages: super::message_clock::MessageClock,
    /// A finished check whose read of the folder shown waits for what is open over the rows to close
    /// (`State::reread_waits`).
    files_reread_due: bool,
    /// Carries out what the player asked of the OS's media controls (`media::os_controls::UiControls::pump`), on
    /// the UI thread, at the end of every poll. Held so a test counts the calls; the real one reads the main
    /// window's handle from the slot and does nothing while there is none.
    media_pump: Arc<dyn Fn() + Send + Sync>,
    /// Stops what plays when the session closes under the window (`media::stop_all`). Held so a test sees the stop.
    media_stop: Arc<dyn Fn(crate::media::StopReason) + Send + Sync>,
    /// what the views read from the engine as the last ring left it (`redraw::follow_engine`).
    pub(super) seen: Option<super::redraw::Seen>,
}

impl Shell {
    /// The engine's sync is running (or finishing a check): the lock screen's line says so.
    pub fn sync_runs(&self) -> bool {
        self.tray_inputs.engine != EngineState::NotRunning
    }

    /// The main window is on screen, not closed to the b (a minimized or covered one counts as shown). Without a
    /// window (tests, tooling): yes.
    pub(crate) fn main_is_shown(&self) -> bool {
        self.wiring.main.as_ref().is_none_or(AppHandle::is_visible)
    }

    /// The main window is on screen, not closed to the notification area and not minimized. Without a window (tests,
    /// tooling): yes.
    pub fn main_is_visible(&self) -> bool {
        let minimized = || {
            let placement = unpoisoned(&self.wiring.window).as_ref().and_then(WindowHandle::placement);
            placement.is_some_and(|placement| placement.minimized)
        };
        self.wiring.main.as_ref().is_none_or(AppHandle::is_visible) && !minimized()
    }

    pub fn new(actions: Arc<dyn ShellActions>, platform: Arc<dyn Platform>, wiring: Wiring) -> Shell {
        let app = AppMachine::for_session(actions.session());
        let window_kind = surfaces::kind_for(&app.screen());
        let tray_inputs = actions.tray_inputs();
        let tray_model = tray_model(&tray_inputs);
        let hide_from_capture = wiring.hide_from_capture;
        let window_slot = wiring.window.clone();
        let media_pump: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let window = window_slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(window) = window.as_ref() {
                crate::media::os_controls::shell_controls().pump(window);
            }
        });
        Shell {
            media_pump,
            media_stop: Arc::new(crate::media::stop_all),
            app,
            actions,
            platform,
            tray: None,
            tray_model,
            tray_inputs,
            not_shared: Vec::new(),
            wiring,
            sidebar_seen: SidebarSection::Files,
            window_kind,
            stopped_for_quit: false,
            // The platform has not been told anything yet. The first poll that sees a secret
            // route (or any route, if a window handle exists) will apply it.
            capture_excluded: false,
            hide_from_capture,
            session_seen: None,
            gate_open_seen: false,
            capture_exclusion_retries: 0,
            packets_watched: false,
            flyout_behind: false,
            #[cfg(test)]
            flyout_reads: 0,
            tray_tip_open: false,
            #[cfg(test)]
            tray_tip_counts: (0, 0),
            sync_off: None,
            refusal_seen: None,
            #[cfg(test)]
            sync_off_opened: 0,
            check_finished: false,
            reached: false,
            asked_again: None,
            first_list_awaited: false,
            day: None,
            messages: Default::default(),
            files_reread_due: false,
            away: super::away::AwayLock::default(),
            flyout_covered: None,
            seen: None,
        }
    }

    /// A shell on the fixture engine with nothing wired: for tests and headless renders.
    pub fn fixture() -> Shell {
        Shell::fixture_on(Arc::new(FixtureEngine::ready()), platform::current())
    }

    pub fn fixture_on(engine: Arc<FixtureEngine>, platform: Arc<dyn Platform>) -> Shell {
        Shell::new(
            Arc::new(HostActions::new(engine, platform.clone())),
            platform,
            Wiring::default(),
        )
    }

    /// Tests: put a fake OS seam under a shell that was made on the real one.
    #[cfg(test)]
    pub(crate) fn use_platform(&mut self, platform: Arc<dyn Platform>) {
        self.platform = platform;
    }

    /// The OS seam this shell runs on.
    pub fn platform(&self) -> Arc<dyn Platform> {
        self.platform.clone()
    }

    pub fn tray_model(&self) -> &TrayModel {
        &self.tray_model
    }

    /// Whether the b is IN the notification area right now: the platform's own answer, not
    /// "a tray object exists". Without it, closing the window must quit: there would be no
    /// way back to the app, and no way to quit it.
    pub fn has_tray(&self) -> bool {
        self.tray.as_ref().is_some_and(|tray| tray.present())
    }

    /// Which kind of window the one window is right now (main, or first-run).
    pub fn window_kind(&self) -> WindowKind {
        self.window_kind
    }

    /// The refused start the refusal modal shows.
    pub fn sync_off(&self) -> Option<&SyncOff> {
        self.sync_off.as_ref()
    }

    /// How often the refusal modal opened.
    #[cfg(test)]
    pub(crate) fn sync_off_opened(&self) -> u32 {
        self.sync_off_opened
    }

    /// Replaces what the poll calls for the media controls (a test's counting fake).
    #[cfg(test)]
    pub(crate) fn set_media_pump_for_test(&mut self, pump: Arc<dyn Fn() + Send + Sync>) {
        self.media_pump = pump;
    }

    /// Replaces what the poll calls to stop playback when the session closes (a test's recording fake).
    #[cfg(test)]
    pub(crate) fn set_media_stop_for_test(&mut self, stop: Arc<dyn Fn(crate::media::StopReason) + Send + Sync>) {
        self.media_stop = stop;
    }

    /// The slot the main window's native handle is put in once it exists: the lock screen's Windows Hello
    /// prompt is owned by that window (`engine_host::hello`).
    pub(crate) fn main_window_slot(&self) -> Arc<Mutex<Option<WindowHandle>>> {
        self.wiring.window.clone()
    }

    /// The update on offer changed (`update_notice::follow`): the next [`Shell::refresh`] shows it.
    pub(crate) fn set_update(&self, update: Option<super::update_notice::UpdateNotice>) {
        self.actions.set_update(update);
    }

    /// Asks the engine to start syncing; refused while another agent holds the profile.
    pub fn start_sync(&self) {
        if let Err(error) = self.actions.start_sync() {
            log(format!("sync was not started ({error:?})"));
        }
    }

    /// Reads the session and the engine again and brings the gate, the b and the flyout in
    /// line. The engine lane calls this (through `AppHandle::update`) on every status event.
    /// True when the window's screen changed.
    /// The folder the Files window shows is read again at the next [`poll`], as after a finished check (w36: a file
    /// made here is listed by the source at once, and no check announces it).
    pub(crate) fn reread_files(&mut self) {
        self.files_reread_due = true;
    }

    pub fn refresh(&mut self) -> bool {
        let changed = self.app.apply(Event::Session(self.actions.session())) == Outcome::Changed;
        let mut inputs = self.actions.tray_inputs();
        // Folder names: nothing of them while the app is locked or signed out.
        if inputs.signed_in && !inputs.locked {
            inputs.not_shared.clone_from(&self.not_shared);
        }
        // Taken by itself: an answer alone moves nothing the b or the flyout shows.
        let answers = inputs.server_answers;
        self.reached |= std::mem::replace(&mut self.tray_inputs.server_answers, answers) != answers;
        if inputs != self.tray_inputs {
            // RC2-6b: not every check: on a large idle account the lists read after each one were 16 MB of state.db
            // every 30 s.
            match self.tray_inputs.read_again(&inputs) {
                ReadAgain::Nothing => {}
                ReadAgain::Folder => self.files_reread_due = true,
                ReadAgain::Everything => self.check_finished = true,
            }
            // The flyout reads the inputs themselves (counts), not only what the b shows.
            self.tray_inputs = inputs;
            self.flyout_behind = true;
        }
        // A hidden flyout is not read: each read opens this PC's state database and may ask
        // Beebeeb for the storage. The click that opens it reads it first (`toggle_flyout`); a
        // change that came while it opened is read here once it shows.
        if self.flyout_behind && self.wiring.flyout.as_ref().is_some_and(AppHandle::is_visible) {
            self.read_flyout();
        }
        let model = tray_model(&self.tray_inputs);
        if model != self.tray_model {
            self.tray_model = model;
            if let Some(tray) = &self.tray {
                tray.apply(&self.tray_model);
            }
            // Signed out, a click on the b opens the window on sign-in: the flyout has
            // nothing to show for an account that is gone.
            if self.tray_model.left_click == LeftClick::OpenSignIn {
                self.hide_flyout();
            }
        }
        changed
    }

    /// The person's "Hide Beebeeb from screen capture and remote desktop" switch.
    pub fn hide_from_capture(&self) -> bool {
        self.hide_from_capture
    }

    /// Turns the switch on or off and stores it for this PC. The next poll tells the platform.
    pub fn set_hide_from_capture(&mut self, hide: bool) {
        self.hide_from_capture = hide;
        self.capture_exclusion_retries = 0;
        if let Some(path) = self.wiring.capture_file.clone()
            && let Err(error) = super::capture_setting::save(&path, hide)
        {
            log(format!("the capture setting was not saved ({})", error.kind()));
        }
    }

    /// Applies capture exclusion to the window. `desired`: the person's switch. Called from the ONE choke point at the end of `poll`.
    ///
    /// `self.capture_excluded` tracks what the platform was last **successfully** told, not what
    /// the route wants. When `desired != capture_excluded`, the platform is called. On failure
    /// the flag stays at the old value and the call is retried on the next poll, up to 3 times.
    /// A change of `desired` resets the retry counter.
    ///
    /// Content always stays drawn: a failure to exclude is a privacy leak, but not drawing would
    /// deny the person access to their own data.
    pub fn apply_capture_exclusion(&mut self, desired: bool) {
        if desired == self.capture_excluded {
            // Already applied. Reset retries in case a previous desired state was failing.
            self.capture_exclusion_retries = 0;
            // A window made since (a viewer, the flyout) takes it too.
            if desired {
                self.platform.refresh_capture_exclusion();
            }
            return;
        }
        if self.capture_exclusion_retries >= 3 {
            return; // Gave up. Resets when the user navigates away and back.
        }
        let window = unpoisoned(&self.wiring.window);
        let handle = window.as_ref();
        match self.platform.set_capture_exclusion(handle, desired) {
            Ok(()) => {
                self.capture_excluded = desired;
                self.capture_exclusion_retries = 0;
            }
            Err(error) => {
                // No window yet (a start in the notification area): not a failed try, it is asked again at every poll.
                if handle.is_none() && self.wiring.main.is_some() {
                    return;
                }
                self.capture_exclusion_retries += 1;
                if self.capture_exclusion_retries == 1 {
                    log(format!("capture exclusion could not be set ({error})"));
                }
            }
        }
    }

    /// Adds the b. Runs on the UI thread once the event loop is up, so the process is
    /// DPI-aware by the time the icon's size is read.
    pub fn start_tray(&mut self) {
        let Some(main) = self.wiring.main.clone() else { return };
        self.attach_tray(Arc::new(move |event: TrayEvent| {
            main.update(move |s: &mut State, tx| on_tray(s, event, tx))
        }));
    }

    /// Whether closing the main window ends the app: when there is no b in the notification
    /// area to come back through (and to quit from).
    pub fn close_quits(&self) -> bool {
        !self.has_tray()
    }

    pub(crate) fn attach_tray(&mut self, handler: TrayHandler) {
        match self.platform.create_tray(&self.tray_model, handler) {
            Ok(tray) => {
                let present = tray.present();
                // Kept also when the icon could not be added: it retries by itself (a timer,
                // and `TaskbarCreated` when Explorer comes back) and reports `Presence`.
                self.tray = Some(tray);
                if !present {
                    log("the b is not in the notification area yet; until it is, closing the window quits");
                    // A start at login has no window; without a b the app would be unreachable.
                    self.open_main();
                }
            }
            Err(error) => {
                match error {
                    PlatformError::NotBuilt(what) => log(format!("not built yet: {what}; closing the window quits")),
                    error => log(format!("the b could not be added ({error}); closing the window quits")),
                }
                // A start at login has no window; without a b the app would be unreachable.
                self.open_main();
            }
        }
    }

    pub(crate) fn open_main(&self) {
        if let Some(main) = &self.wiring.main {
            // A Mac: the Dock icon goes on before the window shows; `open` shows it and activates the app after
            // (`macos_lifecycle::open_steps`).
            if macos_lifecycle::open_steps(cfg!(target_os = "macos"), false).contains(&macos_lifecycle::Step::DockIconOn) {
                main.set_dock_icon(true);
            }
            // A Mac: a hidden app (Cmd+H) stays hidden through `open`, and the window may hold a question.
            super::macos_quit::unhide();
            main.open();
        }
    }

    fn hide_flyout(&self) {
        if let Some(flyout) = &self.wiring.flyout {
            flyout.hide();
        }
    }

    /// Asks the flyout to read the engine and the tray inputs again: one read of the engine and
    /// of this PC's state database, when Rune runs it on the flyout's turn.
    /// Tells the flyout whether the window is covered (`registry::covered`), when that changed: covered, it shows the
    /// lock's state, no file name and no activity (`frames::tray::Ui::cover`), in one commit with no exit fade.
    fn tell_flyout_covered(&mut self, covered: Option<bool>) {
        if self.flyout_covered == covered {
            return;
        }
        self.flyout_covered = covered;
        if let Some(flyout) = &self.wiring.flyout {
            flyout.update(move |s, tx| {
                s.tray.cover(covered);
                tx.instant();
            });
        }
    }

    fn read_flyout(&mut self) {
        if let Some(flyout) = &self.wiring.flyout {
            let not_shared = self.tray_inputs.not_shared.clone();
            flyout.update(move |s, _| s.refresh_with(not_shared));
            self.flyout_behind = false;
            #[cfg(test)]
            {
                self.flyout_reads += 1;
            }
        }
    }

    /// Opens the tray tip by the b (`wanted`) or hides it; once per change. Opening sets its `dismissed` back, so the
    /// guide started again from Settings shows it again.
    pub(crate) fn show_tray_tip(&mut self, wanted: bool) {
        let Some(tip) = self.wiring.tray_tip.clone() else {
            return;
        };
        if wanted == self.tray_tip_open {
            return;
        }
        self.tray_tip_open = wanted;
        if wanted {
            if let Some(anchor) = *unpoisoned(&self.wiring.tray_anchor) {
                tip.set_position(tray_tip_window::position(&anchor));
            }
            tip.update(|t, _| t.dismissed = false);
            tip.open();
        } else {
            tip.hide();
        }
        #[cfg(test)]
        if wanted {
            self.tray_tip_counts.0 += 1;
        } else {
            self.tray_tip_counts.1 += 1;
        }
    }

    pub(crate) fn toggle_flyout(&mut self, anchor: Option<flyout::Anchor>) {
        if let Some(anchor) = anchor {
            *unpoisoned(&self.wiring.tray_anchor) = Some(anchor);
        }
        let Some(flyout) = self.wiring.flyout.clone() else {
            return;
        };
        let since_hide = unpoisoned(&self.wiring.flyout_hidden_at).map(|at| at.elapsed().as_millis() as u64);
        match flyout::on_tray_click(flyout.is_visible(), since_hide) {
            Toggle::Hide => flyout.hide(),
            Toggle::Ignore => {}
            Toggle::Show => {
                if let Some(anchor) = anchor {
                    flyout.set_position(flyout::position(&anchor));
                }
                // The cover first (review of #463, P3-15): a wake the main window's poll has not found yet is covered
                // now, and the flyout is told before it reads and shows, so it never opens on file names or activity.
                // That poll comes after this click (it runs on the main window's turn) and says the wake.
                self.away.cover_a_gap_not_yet_found();
                self.tell_flyout_covered(self.covered().then(|| self.sync_runs()));
                // Read before it shows: a hidden flyout was not kept current.
                self.read_flyout();
                flyout.open();
            }
        }
    }

    /// The window is covered by the away lock's cover over an open engine's gate: the same predicate as
    /// `registry::covered`, read where only the shell is at hand (a click on the b).
    pub(crate) fn covered(&self) -> bool {
        registry::covered_over(&self.away, &self.app)
    }

    /// Remembers where the main window is, for the next start. Called before it closes.
    pub fn save_window_place(&mut self) {
        // The first-run window's place is not the main window's.
        if self.window_kind != WindowKind::Main {
            return;
        }
        let Some(path) = self.wiring.state_file.clone() else {
            return;
        };
        let Some(placement) = unpoisoned(&self.wiring.window)
            .as_ref()
            .and_then(WindowHandle::placement)
        else {
            return;
        };
        let now = Observed {
            x: placement.position.0,
            y: placement.position.1,
            w: placement.content_size.0,
            h: placement.content_size.1,
            scale: placement.scale,
            maximized: placement.maximized,
            minimized: placement.minimized,
            full_screen: placement.full_screen,
        };
        let key = surfaces::MAIN_KEY.to_owned();
        let merged = window_state::merge_for_save(self.wiring.saved.get(&key).copied(), now);
        let Some(merged) = merged.filter(|m| self.wiring.saved.get(&key) != Some(m)) else {
            return;
        };
        self.wiring.saved.insert(key, merged);
        if let Err(error) = window_state::save(&path, &self.wiring.saved) {
            log(format!("the window's place was not saved ({})", error.kind()));
        }
    }
}

fn sidebar_for(section: Section) -> Option<SidebarSection> {
    match section {
        Section::Files => Some(SidebarSection::Files),
        Section::Shared => Some(SidebarSection::Shared),
        Section::Photos => Some(SidebarSection::Photos),
        Section::Backups => Some(SidebarSection::Backups),
        Section::Trash => Some(SidebarSection::Trash),
        // `ui::sidebar` has no selection for the two "This PC" rows yet.
        Section::SyncHistory | Section::AvailableOffline => None,
    }
}

fn section_for(sidebar: SidebarSection) -> Section {
    match sidebar {
        SidebarSection::Files => Section::Files,
        SidebarSection::Shared => Section::Shared,
        SidebarSection::Photos => Section::Photos,
        SidebarSection::Backups => Section::Backups,
        SidebarSection::Trash => Section::Trash,
    }
}

/// Points the sidebar's highlight at the route's section.
fn sync_sidebar(s: &mut State) {
    if let Some(sidebar) = sidebar_for(s.shell.app.route().section) {
        s.sidebar_section = sidebar;
    }
    s.shell.sidebar_seen = s.sidebar_section;
}

/// The session moved the route by itself (a sign-out, another account, a link that waited for the unlock): the sidebar
/// marks the page that shows. A press that waits for this poll is left to it.
fn follow_the_route(s: &mut State) -> bool {
    let Some(shown) = sidebar_for(s.shell.app.route().section) else {
        return false;
    };
    if s.sidebar_section != s.shell.sidebar_seen || s.sidebar_section == shown {
        return false;
    }
    sync_sidebar(s);
    true
}

/// The one way a frame changes what the window shows: a click on a section, a folder, the
/// back chevron, the gear.
pub fn dispatch(s: &mut State, event: Event) -> Outcome {
    // A scene sets the gate on the engine so that `refresh()` reads it back as the authority.
    // `Event::Gate` via dispatch is used only by scene functions; the running app's gate comes
    // through `Event::Session` in `refresh`. The real engine ignores `set_gate_for_scene`.
    if let Event::Gate(gate) = &event {
        s.shell.actions.set_gate_for_scene(*gate);
    }
    // The session gate, before the route machine or any window sees the event.
    if super::session_gate::refuses_event(s, &event) {
        return Outcome::Refused;
    }
    let pressed_section = match &event {
        Event::Navigate(route) if *route == Route::section(route.section) => Some(route.clone()),
        _ => None,
    };
    let outcome = s.shell.app.apply(event);
    sync_sidebar(s);
    crate::frames::settings::sync(s); // what was open inside settings is forgotten when the route leaves it
    crate::frames::backups::sync(s); // the same for Backups, and its one-time code is wiped
    crate::frames::account::sync(s); // and what was open inside the account sections
    crate::frames::tray::shortcuts::sync(s); // a closed shortcuts list forgets its page
    crate::frames::files::reset::sync(s); // a route that left the Files window closes its dialogs, wiped
    // A press on a section, the current one too (Files while on Files), ends Search over the window.
    if let Some(route) = pressed_section
        && route.section == s.shell.app.route().section
    {
        crate::frames::files::reset::end_search(s);
    }
    outcome
}

/// Something from outside the window comes under the wake cover (`registry::covered`): the engine has not said whether
/// the wake locks. A gap the main window's poll has not found yet (an unannounced wake) is covered first, as for a click
/// on the b (P3-15), so what comes between the wake and that poll waits too. Asked where such an input acts: a picked
/// folder (`intents`), an ask to show a place ([`request`]), File Explorer's verbs (`windows_verbs`).
pub(crate) fn under_the_wake_cover(s: &mut State) -> bool {
    s.shell.away.cover_a_gap_not_yet_found();
    registry::covered(s)
}

/// Something outside the main window asks it to show a place. It is kept while the gate is
/// closed; the window comes forward either way. Under the wake cover it waits for the cover's end
/// (`intents::after_the_cover`): nothing is navigated, read or closed behind it (review of #464, P3-1).
pub fn request(s: &mut State, intent: Intent) -> Outcome {
    request_as(s, intent, false)
}

/// This start follows an update that was not installed (`--update-refused`): Settings, General says why. While the gate
/// is closed it waits, as every ask from outside does.
pub(crate) fn show_refused_update(s: &mut State) {
    dispatch(s, Event::Request(Intent::Settings(SettingsPane::General)));
}

/// The person asked for the question about files not shared yet (a click on its notification, "Review…" by the clock):
/// the window comes to the front, as a click on the b brings it, and the question opens as soon as it may
/// (`SharedUi::review_only_yours`): after unlocking, and not under the wake cover.
pub(crate) fn review_shares(s: &mut State) {
    s.shell.away.cover_a_gap_not_yet_found();
    s.frames.shared.review_only_yours();
    s.shell.open_main();
}

/// [`request`] for a `beebeeb://` link or a clicked notification (`link`): held under the wake cover the same way, but kept across a lock of the
/// same account (`intents::after_the_cover`: a link only opens a view).
fn request_as(s: &mut State, intent: Intent, link: bool) -> Outcome {
    if under_the_wake_cover(s) {
        super::intents::hold_under_the_cover(s, intent, link);
        s.shell.open_main();
        return Outcome::Deferred;
    }
    super::intents::a_later_ask_came();
    let outcome = dispatch(s, Event::Request(intent));
    s.shell.open_main();
    outcome
}

/// Runs at the start of every frame. `ui::sidebar` (not the shell's to edit) selects a
/// section by writing `State::sidebar_section`; this turns that write into a navigation, so
/// the sidebar already routes. A ui lane that calls [`dispatch`] itself makes this a no-op.
pub fn poll(s: &mut State, _seconds: f64, tx: &mut Tx) -> bool {
    crate::log_file::crash::panic_if_test_crash_due(); // test builds with BEEBEEB_TEST_CRASH only
    poll_packet_text(s, tx);
    let mut changed = poll_screen(s, _seconds, tx);
    changed |= poll_capture(s, tx);
    changed |= a_new_day(s, chrono::Local::now().date_naive());
    // Only the running app has the reader: a scene keeps its message for its picture.
    if s.folder_reads.reader.is_some() {
        changed |= super::message_clock::poll(s, tx, Instant::now());
    }
    // Last, so a clear that `media::stop_all` posted above (a lock, a sign-out) reaches Windows in this same poll.
    // The poll also runs for a hidden window whenever it is woken (rune's `poll_hidden`), so the tray case is covered.
    (s.shell.media_pump)();
    // what the views read from the engine while they draw (the status line's words), after a ring only.
    changed |= super::redraw::follow_engine(s, changed);
    #[cfg(target_os = "macos")]
    follow_menu(s);
    super::frame_stats::note(&s.shell, changed);
    changed
}

/// The date moved since the last poll: the words made from it while drawing ("Today, 14:02") are old, and a window that
/// draws nothing while idle would keep them. One draw a day; the engine's own rings bring the poll that finds it. The
/// lists whose date words are made when they are read (Photos, Shared, Trash) are read again, as after a check.
fn a_new_day(s: &mut State, today: chrono::NaiveDate) -> bool {
    let moved = s.shell.day.replace(today).is_some_and(|day| day != today);
    s.shell.check_finished |= moved;
    moved
}

thread_local! {
    /// The last gate edge was a lock of the screen that keeps the open documents under the lock screen (item 7b): the
    /// closed vault that may follow it ends them. Set at the edge, read by the polls of the lock (the window's loop runs
    /// on one thread).
    static SCREEN_LOCK_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// What the last poll saw the lock show ([`lock_face`]).
    static LOCK_FACE: std::cell::Cell<LockFace> = const { std::cell::Cell::new(LockFace::None) };
}

/// What the lock shows over the window.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LockFace {
    None,
    Screen,
    Password,
}

fn lock_face(s: &State) -> LockFace {
    if s.shell.app.gate() != super::app::GateState::Locked && !s.shell.covered() {
        LockFace::None
    } else if s.signin.as_ref().is_some_and(|ui| ui.lock_shows_password()) {
        LockFace::Password
    } else {
        LockFace::Screen
    }
}

/// The main window takes clicks and keys again when a question of Windows left it without them
/// ([`windows_hello::give_presses_back`]).
pub(super) fn give_presses_back(s: &State) {
    let window = unpoisoned(&s.shell.wiring.window).as_ref().and_then(HelloWindow::of);
    if let Some(window) = window {
        windows_hello::give_presses_back(window);
    }
}

/// macOS: the places clicked notifications ask for (`macos_notify::click`), on the window's own turn: [`request_as`] brings
/// the window forward, shows the place, and holds it under the wake cover and across a lock, as for a link: a section
/// names nothing of the account. Sync history opens on its problems, without an earlier search.
#[cfg(target_os = "macos")]
pub(crate) fn follow_notification_clicks(s: &mut State) {
    while let Some(route) = super::platform::macos_notify::take_route() {
        let section = route.section;
        if section == Section::SyncHistory {
            s.this_pc.start_on(true);
        }
        request_as(s, Intent::Go(route), true);
        // Only what was moved into a shared folder leads there: its question opens as soon as it may.
        if section == Section::Shared {
            s.frames.shared.review_only_yours();
        }
    }
}

/// macOS: the menu bar's pause item follows the engine's state, and View › Back, Forward and Enclosing Folder follow the
/// arrows of the window in front (`history::nav`): the menu is told only when the answer changes.
#[cfg(target_os = "macos")]
fn follow_menu(s: &State) {
    if let Some(main) = &s.shell.wiring.main {
        let (paused, nav) = (s.shell.tray_inputs.paused, super::history::nav(s));
        super::macos_menu::follow(main, super::macos_menu::Shown { paused, nav });
    }
}

/// Everything a poll does but the capture decision.
fn poll_screen(s: &mut State, _seconds: f64, tx: &mut Tx) -> bool {
    // The open file: the engine's answers, and a route that left it.
    let mut changed = crate::frames::viewers::poll(s, tx);
    // The unsaved-changes question of a quit or the gate's sign-out: Save's follow-up.
    changed |= crate::frames::viewers::unsaved_guard::poll(s, tx);
    // What the New file dialog asked for: the file made in the folder it was opened on (`frames::files::create_file`).
    changed |= crate::frames::files::create_file::poll(s, tx);
    // The engine's answers that arrive between presses (a sign-in that took a second, the other device).
    changed |= crate::frames::signin::poll(s, tx);
    // Sign-up's print panel: a lock of the app ends it; one that could not open is said on the screen.
    let locked = s.shell.app.gate() == super::app::GateState::Locked || s.shell.covered();
    changed |= s.signin.as_mut().is_some_and(|ui| ui.follow_print(locked));
    let can_print = s.shell.platform().can_print_key_sheet();
    if let Some(ui) = s.signin.as_mut().filter(|ui| ui.can_print() != can_print) {
        ui.offer_print(can_print);
        changed = true;
    }
    changed |= crate::frames::settings::poll(s, tx);
    changed |= super::update_notice::follow(s);
    changed |= super::crash_notice::poll(s, tx);
    // The account sections: the pane that shows is read when it opens; answers come in (`engine_host::account`).
    changed |= crate::frames::account::poll(s, tx);
    // The account switcher's list, when a request of it ended.
    changed |= crate::frames::account::switcher::poll();
    // Trash: a gate or account change drops its names; the section opening reads the list; answers come in.
    changed |= crate::frames::trash::poll(s, tx);
    // Shared: the same rule (`frames::shared::poll`).
    changed |= crate::frames::shared::poll(s, tx);
    // Files only the person can open yet that the window could not ask about: one notification per batch.
    if s.frames.shared.take_only_yours_notice() {
        crate::engine_host::notifications::show(&beebeeb_engine::host::Notice::NotSharedYet);
    }
    // And the line by the clock (`Shell::refresh`, below).
    s.shell.not_shared = s.frames.shared.only_yours_by_the_clock();
    // Photos: the same rule (`frames::photos::poll`); the library is read when the section opens.
    changed |= crate::frames::photos::poll(s, tx);
    // Search: a gate or account change drops its names; opening it and a new query ask the source; answers come in.
    changed |= crate::frames::search::poll(s, tx);
    // Backups: the engine's answers, the section opening, a pass that ended (`frames::backups::poll`).
    changed |= crate::frames::backups::poll(s, tx);
    // This PC's answers and refusals (`frames::this_pc::poll`).
    changed |= crate::frames::this_pc::poll(s, tx);
    // The speed test's steps (Settings, Bandwidth).
    changed |= crate::frames::settings::bandwidth::poll(s, _seconds, tx);
    // What the sign-in screens asked the shell for.
    changed |= drain_signin_intents(s);
    // What Settings asked for: web pages, the clipboard, Windows Settings.
    changed |= super::intents::drain_in_poll(s, tx);
    // An item's Details or Preview over Trash, Shared or Search: closed when its section, session or row went;
    // a Preview's answer (`frames::item::poll`).
    changed |= crate::frames::item::poll(s, tx);
    // "Open my Beebeeb" at the end of the first run starts the first-time guide (DW-0380).
    changed |= crate::frames::signin::setup::guide::poll(s, tx);
    // Its first step (DW-0380) is a window of its own by the b: open while the guide is on it.
    sync_tray_tip(s);
    // The first run's answers (File Explorer finished, a switch was set, the first run ended).
    changed |= crate::frames::signin::setup::poll(s, tx);
    // The session and the tray: the engine may have changed since the last frame.
    let gate_before = s.shell.app.gate();
    // (Only while a first run shows: whose it is.)
    let first_run_of = s.setup.is_some().then(|| s.shell.app.account().map(str::to_string));
    changed |= s.shell.refresh();
    changed |= follow_the_route(s);
    let first_run_shows = s.shell.app.gate() == super::app::GateState::FirstRun;
    if s.shell.app.gate() == gate_before && s.setup_source.is_some() {
        // Another account under the same gate: the first run is the new session's, from its first step. And a
        // gate that was moved by a refresh outside this poll (the b's menu) still gets, or loses, its first run,
        // and its start (the same condition `on_gate_change` uses).
        let another_account = first_run_of.is_some_and(|before| before.as_deref() != s.shell.app.account());
        let waits = s.setup.is_none() && s.shell.actions.plan_pending();
        if another_account || s.setup.is_some() != (first_run_shows && !waits) {
            start_first_run(s);
            let gate = s.shell.app.gate();
            if gate == super::app::GateState::FirstRun || gate == super::app::GateState::Ready {
                s.shell.start_sync();
            }
            changed = true;
        }
    }
    let read_by_the_gate = s.shell.app.gate() != gate_before;
    if read_by_the_gate {
        on_gate_change(s);
        changed = true;
    }
    // A refused sync start says so, once per attempt (the refusal modal, Q3).
    changed |= open_sync_refusal(s);
    // w31: the first file list landed since the last poll (the loading card or the failure banner goes): the lists
    // are read as after a finished check, now. The tick that brought the list goes on for minutes on a large account
    // (the reconcile pass, the queue), and until its end the rows would still be the ones from before the list.
    let first_list = s.global.source.status();
    let awaited = first_list.loading.is_some() || first_list.list_failed;
    if std::mem::replace(&mut s.shell.first_list_awaited, awaited) && !awaited {
        s.shell.check_finished = true;
    }
    // Dm-78: Finder's state changed (its list was read once Finder setup was ready, a file landed or went online
    // only): the lists are read as after a finished check, so the marks and the counts are Finder's state now.
    #[cfg(target_os = "macos")]
    if crate::engine_host::macos_downloaded::finder_state::take_changed() {
        s.shell.check_finished = true;
        // What reads Finder's state while drawing (the page of a file of another folder) is no part of those lists.
        changed = true;
    }
    // Photos reads its library again once a check finished (`frames::photos::after_a_check`).
    if s.shell.check_finished {
        crate::frames::photos::after_a_check(s);
        // Shared, This PC and Trash read their lists again too, each on the first poll with nothing open over it.
        crate::frames::shared::after_a_check(s);
        crate::frames::this_pc::after_a_check(s);
        crate::frames::trash::after_a_check(s);
        // What was sent or deleted counts in the storage figure of the sidebar.
        super::storage_view::after_a_check(s);
    }
    // The folder shown, read again once a check finished: the first sync's files (R1.1), and what arrived since.
    changed |= take_folder_read(s, tx);
    changed |= read_again_after_a_check(s, tx);
    // A lock, a sign-out or another account ends what was open inside the account sections: a
    // review of another device's sign-in, a typed code or password, a Windows Hello that is up.
    // Compared with what this poll saw last, not with this poll's own refresh: the engine's
    // status events refresh the session between polls too.
    let now = (s.shell.app.gate(), s.shell.app.account().map(str::to_owned));
    let seen = s.shell.session_seen.replace(now.clone());
    // A spare Office helper is made as soon as the session is Ready (the first poll, or the gate becoming Ready: a
    // sign-in, an unlock), so the first open finds one (dm-210). Never blocks.
    if now.0 == super::app::GateState::Ready && seen.as_ref().is_none_or(|(gate, _)| *gate != now.0) {
        crate::engine_host::office_host::prepare();
    }
    // What the app lock decided for a session that shows up (a start with one, a sign-in): biometrics yes or no, the
    // lock on or off, the default or the person's own choice. In the stderr and the file log, for the real-app lane.
    if now.0 != super::app::GateState::SignedOut
        && seen
            .as_ref()
            .is_none_or(|(gate, _)| *gate == super::app::GateState::SignedOut)
    {
        s.shell.actions.log_app_lock();
    }
    if let Some((gate, account)) = seen {
        let other_account = account.is_some() && now.1 != account;
        // No plan, and the same account: an editor stays open behind that screen with what was typed in it, sealed as at
        // a lock. When the session goes on from there to a lock or its end, it ends as from Ready.
        use super::app::GateState::{FirstRun, NoPlan, Ready};
        let no_plan = !other_account && now.0 == NoPlan && gate != NoPlan;
        let left_no_plan = gate == NoPlan && now.0 != NoPlan;
        let left_ready =
            (gate == Ready && now.0 != gate) || (left_no_plan && !matches!(now.0, Ready | FirstRun));
        if left_no_plan {
            crate::engine_host::office_host::without_plan_ended();
        }
        // The lock path's fade (review of #463; privacy): the content of a session that closed or changed leaves in
        // this frame's commit. Compared with what the last poll saw, so a gate a refresh moved between two polls
        // counts too. Otherwise every removed element fades out over 0.15 s under the lock screen.
        let open_gate = |gate: super::app::GateState| {
            matches!(
                gate,
                super::app::GateState::Ready | super::app::GateState::FirstRun | super::app::GateState::NoPlan
            )
        };
        let left_open = open_gate(gate) && !open_gate(now.0);
        if left_open || other_account {
            tx.instant();
        }
        // The storage figure is the account's: gone at a sign-out or another account, read again for the next.
        if (gate, &account) != (now.0, &now.1) {
            changed |= super::storage_view::session_moved(s, (gate, account.as_deref()), (now.0, now.1.as_deref()));
        }
        if left_ready || other_account {
            crate::frames::account::end_flows(s);
            // The same for the Files window: its dialogs (a link's password among them), what
            // Undo and Try again hold, the selection and where Back and Forward go.
            crate::frames::files::reset::end_session(s, now.1 != account);
            // An open file: its decrypted content goes with the account that leaves.
            crate::frames::viewers::end_session(s, now.1 != account);
            // Playback stops, on a lock too: the helper, the sound, Windows' media controls (`media::stop_all`).
            (s.shell.media_stop)(crate::media::StopReason::at_session_end(now.0, other_account));
            // An open Office document: its confined renderer is killed and what it rendered is wiped. NOT at a lock of the
            // screen (item 7b): the key stays in memory and so does the document, covered by the lock screen, until
            // the same lock opens (`engine_host/viewer_lock.rs`); a closed vault, a sign-out and another account end it.
            let screen_lock =
                !other_account && now.0 == super::app::GateState::Locked && s.shell.actions.screen_lock_holds();
            SCREEN_LOCK_HELD.set(screen_lock);
            if !other_account && now.0 == super::app::GateState::Locked {
                // What the person was looking at is kept for the first frame after the lock screen.
                crate::frames::viewers::lock_covers(s);
            }
            if !screen_lock && !no_plan {
                crate::engine_host::office_host::end_session(now.0 == super::app::GateState::Locked);
            }
            // An item's Details or Preview: the page and what its read decrypted go too.
            crate::frames::item::end_session(s);
            changed = true;
        }
        if no_plan {
            crate::frames::viewers::keep_without_plan(s);
        }
        // The rows are the session's too. `on_gate_change` reads them again when THIS poll's
        // refresh moved the gate; another account under a gate that stays Ready, and a change
        // first seen by a refresh between polls, come by here only: the rows are dropped and
        // the root is read again, so no name of the earlier account stays on screen.
        if (gate, account) != now && !read_by_the_gate {
            crate::frames::files::reset::read_the_root_again(s);
            changed = true;
        }
        // Another account starts at the top of Files: the folder shown was the earlier account's.
        if other_account {
            s.folder_reads.back_to = None;
        }
    }
    // A closed vault under a lock of the screen that was covering open documents (the lock screen's "Lock and pause
    // sync", or a session the server ended): the gate stays "locked", so no edge says it, and the key has left memory:
    // the renderers go now.
    if SCREEN_LOCK_HELD.get() {
        if s.shell.app.gate() != super::app::GateState::Locked {
            SCREEN_LOCK_HELD.set(false);
        } else if !s.shell.actions.screen_lock_holds() {
            SCREEN_LOCK_HELD.set(false);
            crate::engine_host::office_host::end_session(true);
        }
    }
    // The session gate closed under the window in any way (the above, or the session ended
    // while the gate stayed Ready): what was open in the Files window closes, wiped, and Search
    // over it ends. The rows are not touched here.
    let open_now = super::session_gate::open(s);
    if std::mem::replace(&mut s.shell.gate_open_seen, open_now) && !open_now {
        crate::frames::files::reset::session_closed(s);
        crate::frames::item::end_session(s);
        changed = true;
    }
    // The storage figure of the account that signed in, once its read answered.
    changed |= super::storage_view::poll(s);
    // Beebeeb was reached: what failed to load without it is asked again.
    super::ask_again::after_beebeeb_was_reached(s, tx);
    // Windows Hello's answer to an approval of another device's sign-in (DW-A14). Read after the
    // session: an answer that comes with a lock or a sign-out finds its wait already ended.
    changed |= crate::frames::account::approve::poll(s);
    // The away lock: how long this PC had no input, to the engine, while the engine's lock is open
    // (`away.rs`), whatever the window shows: the first-run steps and the no-plan screen too (a review
    // finding: no exception).
    let (open, idle) = (s.shell.actions.screen_open(), s.shell.platform.idle_for());
    // What is being typed is kept before the look that locks (as at a lock of Windows, and before sleep). The answers
    // that wait come first: the judgement and the look go by the same facts.
    s.shell.away.take_answers();
    if s.shell.away.may_lock_at_this_look(open, idle) {
        note_last_letters(s);
    }
    let shell = &mut s.shell;
    changed |= shell
        .away
        .poll(open, idle, &shell.actions, shell.wiring.main.as_ref(), tx);
    // While covered, the flyout shows the lock's state too.
    let covered = registry::covered(s).then(|| s.shell.sync_runs());
    s.shell.tell_flyout_covered(covered);
    // A File Explorer verb that came under the cover runs once it is gone, or goes with a lock (`windows_verbs`).
    #[cfg(windows)]
    {
        changed |= super::platform::windows_verbs::after_the_cover(s, tx);
    }
    // The same for a picked folder and an ask to show a place (`intents`, review of #464, P3-1).
    changed |= super::intents::after_the_cover(s);
    // The one window is the first-run window (960 x 640) or the main window, by the screen.
    let kind = surfaces::kind_for(&s.shell.app.screen());
    if kind != s.shell.window_kind {
        let saved_main = s.shell.wiring.saved.get(surfaces::MAIN_KEY);
        if let Some(size) = surfaces::size_on_change(s.shell.window_kind, kind, saved_main) {
            // Cut to the work area (the taskbar's room) and moved inside it: the plain resize keeps the
            // top edge, so a taller window ran under the taskbar. The handle's own queue keeps the two in order.
            let window = unpoisoned(&s.shell.wiring.window).clone();
            let fit = window.as_ref().and_then(WindowHandle::placement).and_then(|p| {
                super::work_area::fit_on_change(size, p.scale, p.position, &super::work_area::os_work_areas())
            });
            match (fit, window) {
                (Some((size, at)), Some(window)) => {
                    window.resize_instant(size);
                    window.set_position(at);
                }
                _ => tx.resize_window_instant(size),
            }
        }
        s.shell.window_kind = kind;
        changed = true;
    }
    if s.sidebar_section != s.shell.sidebar_seen {
        let event = Event::Navigate(Route::section(section_for(s.sidebar_section)));
        // The same session gate as `dispatch`: a refused section leaves the route (and the
        // sidebar's highlight, which `sync_sidebar` points back at it) where it was.
        let outcome = if super::session_gate::refuses_event(s, &event) {
            changed = true;
            Outcome::Refused
        } else {
            s.shell.app.apply(event)
        };
        sync_sidebar(s);
        // The sidebar's route event does not go through `dispatch`: the Files window still
        // closes what was open in it (a name being typed in a row is not modal).
        crate::frames::files::reset::sync(s);
        // A section press is the person going somewhere else: Search over the window ends (its typed word is in the
        // box of Photos and the viewer too). A result opened from Search keeps it, so Back shows the results again.
        crate::frames::files::reset::end_search(s);
        changed |= outcome == Outcome::Changed;
    }
    // The lock came, went or turned to its password: a question it asked is over.
    let face = lock_face(s);
    if LOCK_FACE.replace(face) != face {
        give_presses_back(s);
    }
    changed |= open_the_routes_folder(s);
    // A message that went takes what its Try again held with it.
    changed |= crate::frames::files::reset::poll(s);
    // Backups shows its own folder in the Files window (`frames::files::protected`, DW-0422).
    changed |= crate::frames::files::protected::poll(s);
    // A link the source answered since: only this `Tx` can put it on the clipboard (`frames::files::link`).
    changed |= crate::frames::files::link::poll(s, tx);
    changed
}

/// A place that names a folder of Files (a shared folder opened from Shared, a kept one from This PC, a link): the Files
/// window opens it, as it opens a pinned folder. Before `protected::poll`, which keeps the section and the folder shown
/// together. `true`: the window changed.
fn open_the_routes_folder(s: &mut State) -> bool {
    let named =
        matches!(s.shell.app.screen(), super::app::Screen::Drive(route) if route.section == Section::Files && route.folder.is_some());
    // The gate's own read of the top of Files comes first: Back leads to it.
    let gate_reads = s.folder_reads.pending.as_ref().is_some_and(|read| read.kind == ReadFor::Gate);
    if !named || gate_reads || !super::session_gate::open(s) {
        return false;
    }
    let Some(folder) = s.shell.app.take_folder() else {
        return false;
    };
    crate::frames::files::reset::close_dialogs(s);
    crate::frames::files::reset::end_search(s);
    if s.listing.folder.id.as_ref() != Some(&folder) || s.list_error.is_some() {
        let name = crate::frames::shared::actions_items::name_of(s, &folder)
            .or_else(|| s.this_pc.kept().iter().find(|kept| kept.id == folder).map(|kept| kept.name.clone()));
        s.open_folder_elsewhere(folder, name);
    }
    true
}

/// The ONE place capture exclusion is decided, at the end of every poll: the person's switch "Hide Beebeeb from
/// screen capture and remote desktop" (`Shell::hide_from_capture`, off by default, on every identity). Off, nothing
/// asks the platform for exclusion and the windows show in captures, screen shares and remote desktop (RustDesk).
/// On, every window is excluded, on every screen. the owner, 2026-11-20: this replaces "the real build always hides its
/// secret screens" (a signed-in remote session could not see the sign-in screen).
fn poll_capture(s: &mut State, _tx: &mut Tx) -> bool {
    s.shell.apply_capture_exclusion(s.shell.hide_from_capture);
    false
}

/// Text typed as Unicode packets (a remote desktop such as RustDesk, an on-screen keyboard, a password manager's
/// auto-type): Rune drops it, so the platform takes it (`platform::packet_text`) and it is typed here, to the
/// field that has the keyboard and then the key handlers, as a key is.
fn poll_packet_text(s: &mut State, tx: &mut Tx) {
    let shell = &mut s.shell;
    if !shell.packets_watched {
        let wake: super::platform::PacketWake = match shell.wiring.main.clone() {
            Some(main) => Arc::new(move || main.wake()),
            None => Arc::new(|| {}),
        };
        shell.packets_watched = shell.platform.watch_packet_text(wake);
    }
    for text in shell.platform.take_packet_text() {
        if let Some(key) = super::platform::packet_text::key_of(&text) {
            tx.send_key(KeyEvent {
                key,
                mods: rune::Mods::default(),
            });
        }
    }
}

fn open_web_page(url: &str) {
    super::intents::open_for_signin(url);
}

fn open_named_page(name: &str) {
    match super::web_pages::url(name) {
        Some(address) => open_web_page(address),
        None => log("a web page has no address in this build"),
    }
}

/// Sign-up's "Save as file": the platform's save panel, then the twelve words to the chosen path, wiped after. The
/// words and the path are never logged. The worker says how it ended in a dialog: the path on success (the
/// person's own, shown, never logged), the reason on failure.
fn save_phrase(s: &mut State) {
    let Some(text) = s.signin.as_ref().and_then(crate::frames::signin::Ui::phrase_text) else {
        return;
    };
    let platform = s.shell.platform();
    // The save panel BLOCKS until it is closed: on a worker of its own, as the viewer's save does
    // (`viewer_save`), never on the window's thread.
    let worker = std::thread::Builder::new().name("save-secret".into()).spawn(move || {
        match super::secret_save::save_text(&*platform, "beebeeb-master-key.txt", text) {
            Ok(None) => {}
            Ok(Some(path)) => {
                let said = format!("Saved to {}", path.display());
                if platform.ask("Master key saved", &said, &["OK"]).is_err() {
                    log("the master key was saved");
                }
            }
            Err(words) => {
                log("the master key was not saved");
                if platform.ask("Master key not saved", &words, &["OK"]).is_err() {
                    log("the save failure could not be shown");
                }
            }
        }
    });
    if worker.is_err() {
        log("the master key was not saved: the save could not start");
    }
}

/// Sign-up's "Print": the platform's print panel with the one-page key sheet, on a worker of its own (the call
/// blocks until the panel closed). The words travel in the job only and are wiped when it ends.
fn print_phrase(s: &mut State) {
    let platform = s.shell.platform();
    if !platform.can_print_key_sheet() {
        log("NotWired(sign-up: print the phrase)");
        return;
    }
    let Some(job) = s.signin.as_mut().and_then(crate::frames::signin::Ui::begin_print) else {
        return;
    };
    let window = unpoisoned(&s.shell.wiring.window).clone();
    let main = s.shell.wiring.main.clone();
    let shown = job.clone();
    let worker = std::thread::Builder::new().name("print-secret".into()).spawn(move || {
        let answer = platform.print_key_sheet(window, &shown);
        shown.finish(answer);
        if let Some(main) = main {
            main.wake();
        }
    });
    if worker.is_err() {
        job.finish(super::platform::PrintAnswer::Failed);
        log("the print could not start");
    }
}

/// The update button outside Settings (the Files window's line, the sign-in window, the flyout): what Settings'
/// button does, with its question about an open document's unsaved changes.
pub(crate) fn install_update(s: &mut State) {
    let press = match s.global.update.as_ref().map(|update| update.stage) {
        Some(super::update_notice::Stage::Working) | None => return,
        Some(super::update_notice::Stage::DownloadPage) => crate::frames::settings::source::Press::DownloadPage,
        Some(_) => crate::frames::settings::source::Press::Restart,
    };
    crate::frames::settings::press_update_asking(s, press);
    super::update_notice::follow(s);
}

/// Takes every intent the sign-in screens queued (`signin::Ui::take_intents`) and acts on it. A finished
/// sign-in is not routed from here: the session's gate is the one authority on which screen shows, and
/// [`on_gate_change`] runs when it opens. What the shell cannot do yet is logged, never dropped silently.
/// `true`: something was taken.
pub fn drain_signin_intents(s: &mut State) -> bool {
    use crate::frames::signin::Intent as SignIn;
    let Some(intents) = s.signin.as_mut().map(crate::frames::signin::Ui::take_intents) else {
        return false;
    };
    for intent in &intents {
        match intent {
            // The session is read on this same poll; the gate decides (Ready opens the window on Files).
            SignIn::Next(_) => {}
            // Sign-up is a set of screens of the same window (DW-A31 to DW-A44), where the source has it.
            SignIn::CreateAccount => {
                if !s.signin.as_mut().is_some_and(crate::frames::signin::Ui::start_create) {
                    // No sign-up screens in this build: the web page creates the account.
                    open_web_page(super::web_pages::SIGN_UP_PAGE);
                }
            }
            SignIn::OpenRecoveryPage => open_web_page(super::web_pages::RECOVERY_PAGE),
            SignIn::OpenTerms => open_web_page(super::web_pages::TERMS_PAGE),
            SignIn::OpenPrivacy => open_web_page(super::web_pages::PRIVACY_PAGE),
            SignIn::SavePhraseAsFile => save_phrase(s),
            SignIn::PrintPhrase => print_phrase(s),
            SignIn::WriteToSupport => open_web_page(&super::web_pages::support_mailto("Help signing in")),
            // The web app holds these three; the addresses are `web_pages`' only.
            SignIn::CancelBilling => open_named_page("plan"),
            SignIn::EraseAllFiles | SignIn::DeleteAccount => open_named_page("delete-account"),
        }
    }
    !intents.is_empty()
}

/// The session's gate changed (a sign-in finished, the vault was locked, the account signed out). The
/// folder the window holds was read under the old gate: read it again from the root, so a sign-in shows the
/// account's files and a sign-out shows none of them. A gate that closed asks the source for
/// nothing. A gate that opened also starts sync (refused, and
/// logged, while another agent holds the profile).
fn on_gate_change(s: &mut State) {
    crate::frames::files::reset::keep_the_place(s);
    // A gate that closed reads nothing: the window holds the empty root until it opens again.
    // A read still out was asked under the old gate: its answer is dropped.
    s.folder_reads.drop_pending();
    let ready = s.shell.app.gate() == super::app::GateState::Ready;
    let account = s.shell.app.account().map(str::to_owned);
    if ready {
        s.actions.sort = s.actions.source.sort_of(None).unwrap_or_default();
    }
    let (listing, list_error) = if ready
        && !s
            .folder_reads
            .ask_sorted(None, account, ReadFor::Gate, Some(s.actions.sort))
    {
        super::state::load(s.source.as_ref(), None)
    } else {
        // A gate that opened in the running app: its root is read on the worker ([`take_folder_read`]); until it
        // answers the window holds the empty root, never the earlier session's rows, and says nothing of how many
        // items it has, as at a folder's opening.
        if ready {
            s.folder_reads.opening = Some(Opening { cached: false, known: None });
        }
        let root = crate::source::Crumb {
            id: None,
            name: "Files".into(),
        };
        let nothing = crate::source::Listing {
            folder: root.clone(),
            path: vec![root],
            items: Vec::new(),
        };
        (nothing, None)
    };
    s.listing = listing;
    s.list_error = list_error;
    s.selected = None;
    // The root was just read: a read a finished check still owed is done.
    s.shell.files_reread_due = false;
    let gate = s.shell.app.gate();
    start_first_run(s);
    // The first run's File Explorer step is about the sync folder: a start is asked for with it, as when the main
    // window opens (the start worker holds it back until the first run has a folder). A start refused during
    // the first run is said by that step and by the refusal modal (`open_sync_refusal`). Sync is the app's work:
    // it also starts behind a lock (the engine refuses it for a closed vault).
    if matches!(
        gate,
        super::app::GateState::Ready | super::app::GateState::Locked | super::app::GateState::FirstRun
    ) {
        s.shell.start_sync();
    }
}

/// The first run's state follows the gate, in the running app (a scene sets its own): made for the session that
/// is signed in when the gate shows the first run, dropped the moment the gate shows anything else, and made
/// again when the account under it changed. Nothing of one session's first run is drawn or pressed in another.
fn start_first_run(s: &mut State) {
    let Some(make) = &s.setup_source else {
        return;
    };
    // The server may still say that there is no plan, which would take the first run away again: it waits for that
    // answer ("Checking your plan…", `setup::frame`).
    let due = s.shell.app.gate() == super::app::GateState::FirstRun && !s.shell.actions.plan_pending();
    s.setup = due.then(|| crate::frames::signin::setup::Ui::new(make()));
}

/// The refusal modal (the owner's ruling Q3 on the sync-start contract): it opens once per refused start attempt,
/// over whatever the window shows, only while the gate is Ready or the first run shows ("the first run uses the
/// same modal", S2). An attempt refused while the gate is closed is never shown later (a stale refusal); another
/// dialog in front keeps it waiting until that one closes. `true`: it opened.
fn open_sync_refusal(s: &mut State) -> bool {
    let Some(refusal) = s.shell.actions.sync_refusal() else {
        return false;
    };
    if s.shell.refusal_seen == Some(refusal.attempt) {
        return false;
    }
    let gate = s.shell.app.gate();
    // M11: what was kept (from a lost folder, another account or by macOS) is no refusal of a start: it waits for the window.
    let kept = refusal.kind.is_a_word();
    if gate != super::app::GateState::Ready && gate != super::app::GateState::FirstRun {
        if !kept {
            s.shell.refusal_seen = Some(refusal.attempt);
        }
        return false;
    }
    if s.shell.app.dialog().is_some() {
        return false;
    }
    if kept {
        s.shell.actions.lost_folder_told();
    } else {
        s.shell.refusal_seen = Some(refusal.attempt);
    }
    s.shell.sync_off = Some(refusal);
    #[cfg(test)]
    {
        s.shell.sync_off_opened += 1;
    }
    dispatch(s, Event::OpenDialog(Dialog::SyncOff)) == Outcome::Changed
}

/// A scene's refusal modal: `off` over the window, as [`open_sync_refusal`] puts it there.
pub fn show_refusal_for_scene(s: &mut State, off: SyncOff) {
    s.shell.sync_off = Some(off);
    dispatch(s, Event::OpenDialog(Dialog::SyncOff));
}

/// win-35: Settings' "Sync is off" asks for the refusal modal again (the way out of a lost sync folder: make a new
/// folder, choose another). Only while a start's refusal stands and no other dialog is open.
pub fn reopen_sync_refusal(s: &mut State) {
    let Some(refusal) = s.shell.actions.sync_refusal() else {
        return;
    };
    if s.shell.app.dialog().is_some() {
        return;
    }
    if refusal.kind.is_a_word() {
        s.shell.actions.lost_folder_told();
    }
    s.shell.sync_off = Some(refusal);
    dispatch(s, Event::OpenDialog(Dialog::SyncOff));
}

/// Each check the running engine finishes (the b's engine state turns Idle) reads the folder the Files window shows
/// again, so what arrived since (synced from this PC's folder, or from another device), was renamed or left shows
/// without a click, and so do the first sync's files (R1.1 of the sync-start contract: the gate opened before anything
/// had synced, and the window said so). A finished check is the engine's state turning Idle, or a new time of its last
/// finished check (a check that moved no file never leaves Idle). The engine gives the window no other sign that a
/// folder changed: its status is the one event the window reads (`engine_host::fold`). The read is merged into the
/// view (`frames::files::reread`):
/// the selection, the focused row, the sort and the rows in view stay with their items; an item that left goes from
/// the selection. While something is open over the rows (a name typed in a row, a menu, a drag, a dialog) the read
/// waits, and runs on the first poll after it closed. Nothing is read while the session gate is closed: a gate that
/// opens reads the root itself ([`on_gate_change`]). `true`: it was read here, and the window changed.
fn read_again_after_a_check(s: &mut State, tx: &mut Tx) -> bool {
    s.shell.files_reread_due |= std::mem::take(&mut s.shell.check_finished);
    if !s.shell.files_reread_due {
        return false;
    }
    if !super::session_gate::open(s) {
        s.shell.files_reread_due = false;
        return false;
    }
    if s.reread_waits() {
        return false;
    }
    // A read out already (an open, or the last re-read): this one is asked once it answered.
    if s.folder_reads.pending.is_some() {
        return false;
    }
    s.shell.files_reread_due = false;
    let folder = s.listing.folder.id.clone();
    let account = s.shell.app.account().map(str::to_owned);
    // The running app reads on a worker: the rows shown stay until [`take_folder_read`] merges its answer.
    if s.folder_reads.ask(folder.clone(), account, ReadFor::Reread) {
        return false;
    }
    let (read, error) = super::state::load(s.source.as_ref(), folder.as_deref());
    let (moved, scroll) = s.take_reread(read, error);
    scroll_files_to(s, tx, scroll);
    moved
}

/// Only while the Files list shows: the lists of other sections use the same key.
fn scroll_files_to(s: &State, tx: &mut Tx, scroll: Option<f32>) {
    if let Some(y) = scroll.filter(|_| files_shown(s)) {
        tx.scroll_to_y("rows", y);
    }
}

fn files_shown(s: &State) -> bool {
    matches!(s.shell.app.screen(), super::app::Screen::Drive(route) if route.section == Section::Files)
}

/// The answer of a folder read made on the worker (task 050), taken on the first poll after it came. Taken only while
/// the session that asked is still open, for the same account. A re-read is merged by id, and only into the folder
/// it read (a folder no longer shown drops it); one that came while something opened over the rows is asked again
/// once that closed. An open or a gate's root replaces the rows. `true`: the window changed.
fn take_folder_read(s: &mut State, tx: &mut Tx) -> bool {
    let Some((asked, read, error)) = s.folder_reads.take() else {
        return s.lose_read();
    };
    if asked.kind == ReadFor::Gate {
        s.folder_reads.opening = None;
    }
    if !super::session_gate::open(s) || asked.account.as_deref() != s.shell.app.account() {
        return false;
    }
    if asked.kind != ReadFor::Reread {
        // Milliseconds and a count only: never a name or an id. The read is made from this PC's own state
        // (`EngineDriveSource::list`); a read that failed shows no rows, so it says `from=none`.
        let rows = read.items.len();
        let from = if error.is_none() { "local" } else { "none" };
        let complete_ms = asked.read_ms.load(std::sync::atomic::Ordering::Relaxed);
        let first_rows_ms = asked.asked_at.elapsed().as_millis() as u64;
        eprintln!(
            "beebeeb files: folder shown rows={rows} from={from} first_rows_ms={first_rows_ms} complete_ms={complete_ms}"
        );
        // The same numbers in the log file: a launch from Finder or the Dock has no stderr to read.
        tracing::info!(rows, from, first_rows_ms, complete_ms, "files: folder shown");
    }
    match asked.kind {
        ReadFor::Reread => {
            if asked.folder != s.listing.folder.id {
                return false;
            }
            if s.reread_waits() {
                s.shell.files_reread_due = true;
                return false;
            }
            let (moved, scroll) = s.take_reread(read, error);
            scroll_files_to(s, tx, scroll);
            // The same rows: a thumbnail that came after its row is asked for again.
            let pictures = files_shown(s)
                && (crate::frames::global::grid::on(s) || s.global.grid.thumbs.real())
                && s.global.grid.thumbs.ask_again();
            return moved || pictures;
        }
        ReadFor::Open => {
            let scroll = s.take_opened(read, error);
            scroll_files_to(s, tx, scroll);
        }
        ReadFor::Gate => {
            (s.listing, s.list_error) = (read, error);
            s.selected = None;
            // In the sort that is set now: another one can be picked while the root is read.
            s.apply_sort();
            // The folder shown when the screen locked, over the top of Files just read.
            let back = s.folder_reads.back_to.take();
            let back = back.filter(|b| s.list_error.is_none() && b.account.as_deref() == s.shell.app.account());
            if let Some(back) = back {
                s.return_after_a_lock(back);
                if files_shown(s) {
                    s.place_list(tx);
                }
            }
        }
    }
    true
}

/// The refusal modal's "Try again": it closes, and one start is asked for (the start worker runs one at a time).
pub fn try_sync_again(s: &mut State) {
    if s.shell.app.dialog() == Some(&Dialog::SyncOff) {
        dispatch(s, Event::Escape);
    }
    s.shell.start_sync();
}

/// The shell's own keys, then the current frame's (DW-1232, DW-1233: Windows' words).
///
/// Alt+Left / Alt+Right: back and forward. Ctrl+,: Settings. Ctrl+/: the shortcuts list. Ctrl+1…7: the sections.
/// Esc: closes the front-most thing. Everything else goes to the frame.
///
/// A build with the `feedback` feature gives the live feedback mode the key first: its two
/// hotkeys (F8, Shift+F8; none of the shell's or the board's), and every key while its comment
/// mode is on. Otherwise the key goes on to [`shell_keys`] unchanged.
pub fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    #[cfg(feature = "feedback")]
    return crate::feedback::on_key(s, ev, tx, shell_keys);
    #[cfg(not(feature = "feedback"))]
    shell_keys(s, ev, tx)
}

/// The shell's own shortcuts, then the frame's keys. While the window is covered (`registry::covered`), only the lock
/// screen's: no shortcut of the shell and no key of the frame behind the cover, which the person does not see.
fn shell_keys(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if registry::covered(s) {
        if let Some(keys) = registry::frame(registry::FrameGroup::Locked).and_then(|frame| frame.on_key) {
            keys(s, ev, tx);
        }
        return true;
    }
    // The question before sharing stands over every section: no key reaches what is behind it.
    if s.frames.shared.dialog == Some(crate::frames::shared::dialogs::Dialog::OnlyYours)
        && s.shell.app.dialog().is_none()
        && s.viewer.leave.is_none()
    {
        return crate::frames::shared::dialogs::on_section_key(s, ev, tx);
    }
    let plain_alt = ev.mods.alt && !ev.mods.cmd && !ev.mods.shift;
    let plain_cmd = !ev.mods.alt && !ev.mods.shift;
    // "/" is a shifted key on many layouts (Shift+7 on German): Shift is part of typing it.
    let slash_cmd = !ev.mods.alt;
    // Search shows no place of its own: Back and Forward are off until Esc ends it (DW-0802).
    let searching = crate::frames::search::holds_back(s);
    // While a tip of the first-time guide shows, Esc (Skip), Tab and Enter are its card's (DW-0301).
    if crate::frames::signin::setup::guide::on_key(s, ev, tx) {
        return true;
    }
    // The account switcher at the sidebar's foot: Enter on its pill, the arrows into it, Esc out (RC2-8).
    if crate::frames::account::switcher::key(ev, tx) {
        return true;
    }
    // Esc on a presentation that is on leaves Present, not the file.
    if matches!(ev.key, Key::Escape)
        && (crate::frames::viewers::leave_present(s) || crate::frames::viewers::close_find(s))
    {
        return true;
    }
    let event = match ev.key {
        Key::Left if plain_alt && !searching => Some(Event::Back),
        Key::Right if plain_alt && !searching => Some(Event::Forward),
        Key::Command(',') if plain_cmd => Some(Event::OpenSettings(SettingsPane::General)),
        Key::Command('/') if slash_cmd => Some(Event::OpenDialog(Dialog::Shortcuts)),
        // Ctrl+1…7: the sidebar's sections, from every section, Settings and Account included (RC2-8).
        // A dialog, a name being typed in a row, an open menu or a message in front keeps them (they are modal).
        Key::Command(c @ '1'..='7') if plain_cmd && !files_modal(s) => {
            Some(Event::Navigate(Route::section(Section::ALL[c as usize - '1' as usize])))
        }
        Key::Escape => Some(Event::Escape),
        _ => None,
    };
    if let Some(event) = event {
        let escape = event == Event::Escape;
        let section = matches!(event, Event::Navigate(_));
        match dispatch(s, event) {
            // Esc with nothing of the shell's to close belongs to the frame (a selection, a menu).
            Outcome::Unchanged | Outcome::Refused if escape => {}
            outcome => {
                // A section press is the person going somewhere else: Search over the window ends, as for the sidebar.
                if section && outcome == Outcome::Changed {
                    crate::frames::files::reset::end_search(s);
                }
                return true;
            }
        }
    }
    // F6 / Shift+F6 from outside every pane: the first / last pane (a pane moves on itself).
    if registry::dialog_group_for(&s.shell.app).is_none() && crate::ui::focus::cycle(ev, tx) {
        return true;
    }
    let delete = trash_key(ev, cfg!(target_os = "macos")).filter(|_| list_in_front(s));
    let ev = delete.as_ref().unwrap_or(ev);
    // A dialog in front takes the keys; the frame behind it gets none.
    let keys = match registry::dialog_group_for(&s.shell.app) {
        Some(dialog) => registry::dialog_frame(dialog).and_then(|frame| frame.on_key),
        None => registry::frame(registry::group_for(&s.shell.app)).and_then(|frame| frame.on_key),
    };
    match keys {
        Some(keys) => keys(s, ev, tx),
        None => false,
    }
}

/// ⌘⌫, the Mac's Move to Trash, as the plain Delete the lists know. `None`: another key, or not a Mac. A text field never
/// gets here with it (Rune's editor takes it, also when the field is empty), and a list's own handler leaves it to the
/// shell (`frames::files::keys::goes_back`).
fn trash_key(ev: &KeyEvent, mac: bool) -> Option<KeyEvent> {
    let m = ev.mods;
    let cmd_alone = m.cmd && !m.ctrl && !m.alt && !m.shift;
    (mac && cmd_alone && ev.key == Key::Backspace).then(|| KeyEvent {
        key: Key::Delete,
        mods: rune::Mods::default(),
    })
}

/// A list that takes Delete is what the window shows, with no dialog, name being typed, or open menu in front of it.
/// An open file, Settings and the dialogs keep ⌘⌫ as it was pressed.
fn list_in_front(s: &State) -> bool {
    use registry::FrameGroup;
    let list = matches!(
        registry::group_for(&s.shell.app),
        FrameGroup::Section(Section::Files | Section::Shared | Section::Photos | Section::Backups | Section::Trash)
    );
    list && s.shell.app.dialog().is_none() && !files_modal(s) && !crate::frames::account::switcher::is_open()
}

/// Something modal of the Files window is in front: its dialog, a name typed in a row, an open menu, a message.
pub(crate) fn files_modal(s: &State) -> bool {
    let a = &s.actions;
    a.dialog.is_some() || a.rename.is_some() || a.menu.is_some() || a.protected.alert.is_some()
}

/// The tray tip's window shows while the guide is on its first step, and only then.
fn sync_tray_tip(s: &mut State) {
    let wanted = s.guide.step == Some(crate::frames::signin::setup::guide::Step::Tray);
    s.shell.show_tray_tip(wanted);
}

/// "Got it" or Esc in the tray tip's window (`tray_tip_window`), on the main window's turn: the tip hides and the
/// guide goes on to its first tip, as "Got it" did in the main window.
pub fn on_tray_tip_dismissed(s: &mut State, tx: &mut Tx) {
    if s.guide.step == Some(crate::frames::signin::setup::guide::Step::Tray) {
        crate::frames::signin::setup::guide::go_on(s, tx);
    }
    sync_tray_tip(s);
}

/// A click or a menu pick on the b, delivered on the UI thread.
pub fn on_tray(s: &mut State, event: TrayEvent, tx: &mut Tx) {
    match event {
        TrayEvent::Activate { anchor } => match s.shell.tray_model.left_click {
            // Signed out: the window on sign-in, never the flyout (DW-1201).
            LeftClick::OpenSignIn => s.shell.open_main(),
            LeftClick::ToggleFlyout => s.shell.toggle_flyout(anchor),
        },
        TrayEvent::Menu(action) => on_menu(s, action, tx),
        // The icon went (Explorer stopped) while the window is closed: never a live process
        // with no surface. It came back: nothing to do.
        TrayEvent::Presence(false) => {
            let hidden = s.shell.wiring.main.as_ref().is_some_and(|main| !main.is_visible());
            if hidden {
                log("the b left the notification area; opening the window");
                s.shell.open_main();
            }
        }
        TrayEvent::Presence(true) => {}
        TrayEvent::ShutdownCancelled => {
            crate::log_file::crash::quit_cancelled();
            if std::mem::take(&mut s.shell.stopped_for_quit) {
                s.shell.actions.resume_after_cancelled_quit();
            }
        }
        // `taskkill` without /F, Restart Manager: quit cleanly instead of ignoring it.
        // It asks as every quit does; who asked may not wait for the answer, so what is unsaved is sealed first.
        TrayEvent::CloseRequested => {
            // Before the seal, so the words being typed in a cell are in it.
            crate::frames::office::edit::sheet::keep_typed(s);
            seal_drafts(s);
            if !crate::frames::viewers::unsaved_guard::ask(s, crate::frames::viewers::unsaved_guard::Then::Quit) {
                quit_now(tx);
            }
        }
        // The system locked this session: the engine decides whether the app locks (app lock on).
        TrayEvent::SessionLocked => {
            note_last_letters(s);
            let shell = &mut s.shell;
            shell
                .away
                .event(Away::SessionLocked, &shell.actions, shell.wiring.main.as_ref());
        }
        // The display went off, or the computer goes to sleep: the person left, which locks only with "Immediately".
        TrayEvent::ScreenOff => {
            note_last_letters(s);
            let shell = &mut s.shell;
            shell
                .away
                .event(Away::LeftTheApp, &shell.actions, shell.wiring.main.as_ref());
        }
        // The PC woke: how long it was away goes to the engine as idle time, before the wake's own
        // key press can count as input (a review finding).
        TrayEvent::Resumed { away } => {
            note_last_letters(s);
            let shell = &mut s.shell;
            shell
                .away
                .event(Away::Idle(away), &shell.actions, shell.wiring.main.as_ref());
        }
    }
}

/// One request from the control channel (a later launch, the installer), on the UI thread.
/// Untrusted: `Request` can only be one of four things, a link only ever navigates, and a File Explorer verb only
/// opens the window's own surface on an item of the account it shows (`platform::windows_verbs`).
pub fn on_control(s: &mut State, request: Request, tx: &mut Tx) {
    match request {
        // `ShowOn` is answered (and turned into `Show`) by the control handler before it gets here.
        Request::Show | Request::ShowOn(_) => s.shell.open_main(),
        Request::Open(link) => on_open_url(s, &link, tx),
        // Slice B6: the window comes forward (a locked one to its lock screen); the verb is checked again there.
        Request::Explorer { verb, item } => {
            s.shell.open_main();
            #[cfg(windows)]
            super::platform::windows_verbs::handle(s, verb, &item, tx);
            #[cfg(not(windows))]
            let _ = (verb, item);
        }
        // The normal quit path: `on_quit` stops the engine, then the app exits. An installer run by hand can ask
        // while the window holds something unsaved: that asks first.
        Request::QuitForUpdate => {
            s.shell.hide_flyout();
            if !crate::frames::viewers::unsaved_guard::ask(s, crate::frames::viewers::unsaved_guard::Then::Quit) {
                quit_now(tx);
            }
        }
    }
}

/// The Beebeeb folder could not be shown from outside the window: the window opens and says so.
pub(crate) fn place_refused(s: &mut State, tx: &mut Tx) {
    s.shell.open_main();
    crate::frames::place_did_not_open(s, crate::frames::files::source::ActionError::Unavailable, tx);
}

/// One item of the b's menu (DW-1231).
pub fn on_menu(s: &mut State, action: MenuAction, tx: &mut Tx) {
    s.shell.hide_flyout();
    let result = match action {
        // Brings the window forward where it is; a first open is on Files.
        MenuAction::OpenBeebeeb => {
            s.shell.open_main();
            Ok(())
        }
        MenuAction::OpenInFileExplorer => s.shell.actions.open_in_file_explorer(),
        MenuAction::PauseSyncing => s.shell.actions.pause_sync(),
        MenuAction::ResumeSyncing => s.shell.actions.resume_sync(),
        MenuAction::Settings => {
            request(s, Intent::Settings(SettingsPane::General));
            Ok(())
        }
        MenuAction::Quit => {
            if !crate::frames::viewers::unsaved_guard::ask(s, crate::frames::viewers::unsaved_guard::Then::Quit) {
                quit_now(tx);
            }
            Ok(())
        }
    };
    if let Err(error) = result {
        log(format!("the b's menu: {action:?} did not run ({error:?})"));
        if action == MenuAction::OpenInFileExplorer {
            place_refused(s, tx);
        }
    }
    if s.shell.refresh() {
        sync_sidebar(s);
    }
}

/// How long a quit waits for a Windows Hello prompt's thread to ask Windows to close the prompt.
const QUIT_HELLO_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// The window is closing. It keeps running in the notification area (DW-1231: "closing the
/// window leaves the b running"); with no b to come back through, closing quits.
pub fn on_close(s: &mut State, tx: &mut Tx) {
    s.shell.save_window_place();
    // A window that hides keeps its editor: the last letters are the draft's to keep too.
    if let Some(ui) = &s.viewer.ui {
        ui.note_draft();
    }
    // Closing the window over a Mac quit's question is its Cancel: else the quit waits with nothing on screen.
    if super::macos_quit::answer(false) {
        s.viewer.leave = None;
    }
    // A Mac: the window is gone, so the Dock icon goes with it and the b stays (`macos_lifecycle::dock_icon_wanted`).
    if cfg!(target_os = "macos")
        && !macos_lifecycle::dock_icon_wanted(false)
        && let Some(main) = &s.shell.wiring.main
    {
        main.set_dock_icon(false);
    }
    if s.shell.close_quits() {
        // Unsaved changes in an open editor: the window stays and asks first.
        if !crate::frames::viewers::unsaved_guard::ask(s, crate::frames::viewers::unsaved_guard::Then::Quit) {
            quit_now(tx);
        }
        return;
    }
    // The window went to the tray: nothing typed into sign-in waits in it, nor a half-done step's proof.
    crate::frames::signin::wipe::on_window_closed(s);
    crate::frames::account::on_window_closed(s);
    // The person left Beebeeb ("Locks again after: Immediately" locks): what is typed is kept first, also in a cell.
    note_last_letters(s);
    let shell = &mut s.shell;
    shell
        .away
        .event(Away::LeftTheApp, &shell.actions, shell.wiring.main.as_ref());
}

/// The quit hook: every quit comes through here (the b's menu, the installer's
/// `quit-for-update`, a close with no b, a Windows shutdown).
///
/// Rune also runs it when Windows only ASKS to shut down (`WM_QUERYENDSESSION`), and another
/// app may refuse. So nothing here is final: the tray is asked to take its icon away (not
/// dropped: a dropped tray could never come back), and the engine is stopped through the one
/// hook that has a counterpart. If the shutdown is cancelled the tray puts the icon back and
/// sends `TrayEvent::ShutdownCancelled`, which resumes the engine. The icon is finally removed
/// when the shell is dropped with the root state.
pub fn on_quit(s: &mut State, _tx: &mut Tx) {
    crate::log_file::crash::note_quitting(); // a panic from here on is teardown, not a crash (mac-280)
    let started = Instant::now();
    let event = unpoisoned(&QUIT_EVENT).take();
    s.shell.save_window_place();
    // A Windows Hello prompt that is up goes with the app: the lock screen stops waiting for it (a shutdown Windows
    // then cancels leaves its Unlock working), and Windows is asked to close every prompt before the process ends. A
    // prompt whose owner is gone stays on screen with nobody to answer.
    crate::frames::signin::on_quit(s);
    if let Some(ui) = s.signin.as_mut() {
        ui.end_print();
    }
    windows_hello::take_away_for_quit(QUIT_HELLO_WAIT);
    // mac-256: an edited document's draft (a text's, an office document's) is sealed first. The process may end the moment this hook is done
    // (below), and no teardown after it writes one: a skipped flush is lost work.
    // A shutdown asks nobody: the words being typed in a cell go into the draft that is sealed now.
    crate::frames::office::edit::sheet::keep_typed(s);
    seal_drafts(s);
    // An edit the person just dropped is not offered again at the next start.
    crate::engine_host::viewer::viewer_office::wait_for_dropped_saves();
    s.shell.actions.stop_for_quit();
    s.shell.stopped_for_quit = true;
    if let Some(tray) = &s.shell.tray {
        tray.remove_for_quit();
    }
    let hook_end = Instant::now();
    let origin = event.unwrap_or(started);
    *unpoisoned(&QUIT_DONE) = Some(QuitDone {
        origin,
        event_to_hook_ms: event.map(|at| millis(started.saturating_duration_since(at))),
        hook_ms: millis(hook_end.saturating_duration_since(started)),
        hook_end,
    });
    // macOS: this hook is the quit's last word (AppKit's terminate; nothing cancels it), and everything after it only
    // tears down what holds nothing durable. Every durable step is done: the process ends now. Windows keeps going:
    // `WM_QUERYENDSESSION` may be cancelled, so it ends after the loop has really ended (`quit_finished`).
    if cfg!(target_os = "macos") && FAST_EXIT.load(Ordering::SeqCst) {
        let to_hook = event.map(|at| millis(started.saturating_duration_since(at)));
        eprintln!("{}", phases_line(to_hook, millis(hook_end - started), 0, 0, millis(hook_end - origin)));
        log_quit_phases(to_hook, millis(hook_end - started), 0, millis(hook_end - origin));
        end_process(0);
    }
}

/// The app may lock now, and the lock seals what is typed: the last letters too, also those in a cell. Those of a cell
/// become the cell's only where the app has its lock on; without it the person goes on typing where they were.
fn note_last_letters(s: &mut State) {
    if s.shell.away.wake_covers() {
        crate::frames::office::edit::sheet::keep_typed(s);
    }
    if let Some(ui) = &s.viewer.ui {
        ui.note_draft();
    }
}

/// The durable steps every quit finishes, in one place for the Windows path: what is unsaved in an open editor is sealed
/// as its draft, on the disk when this returns.
fn seal_drafts(s: &State) {
    if let Some(ui) = &s.viewer.ui {
        ui.note_draft();
    }
    #[cfg(test)]
    QUIT_STEPS.with(|steps| steps.borrow_mut().push("flush"));
    crate::engine_host::viewer::viewer_office::text_draft::seal_for_quit();
}

/// mac-256: the quit's clock. `QUIT_EVENT` is the first moment this shell saw (the b's Quit, the installer's
/// quit-for-update, a close with no b); a quit that starts in AppKit (Cmd-Q) has none, and says -1.
static QUIT_EVENT: Mutex<Option<Instant>> = Mutex::new(None);
static QUIT_DONE: Mutex<Option<QuitDone>> = Mutex::new(None);
/// Set by `run` for the real app only: tests and tooling runs never end the process.
static FAST_EXIT: AtomicBool = AtomicBool::new(false);

struct QuitDone {
    origin: Instant,
    event_to_hook_ms: Option<u128>,
    hook_ms: u128,
    hook_end: Instant,
}

#[cfg(test)]
thread_local! {
    static QUIT_STEPS: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn millis(d: std::time::Duration) -> u128 {
    d.as_millis()
}

/// Quit after this handler, with the quit's clock started.
fn quit_now(tx: &mut Tx) {
    note_quit_event();
    tx.quit();
}

/// The quit began: stamped once, by the first caller.
pub(crate) fn note_quit_event() {
    crate::log_file::crash::note_quitting();
    unpoisoned(&QUIT_EVENT).get_or_insert_with(Instant::now);
}

/// The real app ends its process after the quit's durable steps (see [`on_quit`], [`quit_finished`]).
pub(super) fn arm_fast_exit() {
    FAST_EXIT.store(true, Ordering::SeqCst);
}

/// The phases line: numbers only. `event_to_hook_ms` is -1 when the quit began outside this shell (Cmd-Q).
pub(crate) fn phases_line(event_to_hook: Option<u128>, hook: u128, loop_end: u128, teardown: u128, total: u128) -> String {
    let first = event_to_hook.map_or("-1".to_string(), |ms| ms.to_string());
    format!("beebeeb shell: quit phases event_to_hook_ms={first} hook_ms={hook} loop_end_ms={loop_end} teardown_ms={teardown} total_ms={total}")
}

/// The quit's phases in the log file (numbers only; -1: the quit began outside this shell): a launch from the Dock has
/// no stderr, and the file is written unbuffered, so the line is there when the process ends right after.
fn log_quit_phases(event_to_hook: Option<u128>, hook: u128, loop_end: u128, total: u128) {
    let event_to_hook_ms = event_to_hook.map_or(-1, |ms| ms as i64);
    tracing::info!(
        event_to_hook_ms,
        hook_ms = hook as u64,
        loop_end_ms = loop_end as u64,
        total_ms = total as u64,
        "quit phases"
    );
}

fn end_process(code: i32) -> ! {
    crate::log_file::crash::clean_end(); // the run ended on purpose: no "closed unexpectedly" next time (mac-280)
    #[cfg(test)]
    QUIT_STEPS.with(|steps| steps.borrow_mut().push("exit"));
    // macOS (mac-262): `std::process::exit` ran the thread-local destructors while AppKit's terminate stack still
    // borrowed them, and one read another already gone: SIGABRT on every quit. The POSIX immediate exit runs none of
    // them and no atexit handler. The log file writes unbuffered, so nothing is lost.
    // A unit test never reaches this arm, except the quit test's child process (`BB_QUIT_CHILD`): it runs the real end.
    #[cfg(target_os = "macos")]
    if !cfg!(test) || std::env::var_os("BB_QUIT_CHILD").is_some() {
        use std::io::Write;
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        unsafe extern "C" {
            fn _exit(code: i32) -> !;
        }
        // SAFETY: `_exit` takes an int and never returns; no Rust state is touched after it.
        unsafe { _exit(code) }
    }
    std::process::exit(code)
}

/// After `rune::run_windows` returned: the loop has really ended (a Windows shutdown another app refused never gets
/// here). Prints the phases and ends the process at once, so no static's drop or thread join holds it. Does nothing
/// when no quit hook ran, or in a run that is not the real app.
pub(super) fn quit_finished() {
    if !FAST_EXIT.load(Ordering::SeqCst) {
        return;
    }
    let Some(done) = unpoisoned(&QUIT_DONE).take() else { return };
    let loop_end = millis(done.hook_end.elapsed());
    eprintln!("{}", phases_line(done.event_to_hook_ms, done.hook_ms, loop_end, 0, millis(done.origin.elapsed())));
    log_quit_phases(done.event_to_hook_ms, done.hook_ms, loop_end, millis(done.origin.elapsed()));
    end_process(0);
}

/// A second launch without a link (Windows), or the Dock icon (macOS): the main window comes
/// forward. True: Rune's default would bring back "the window hidden last", which can be the
/// flyout.
pub fn on_reopen(s: &mut State, _has_visible: bool, _tx: &mut Tx) -> bool {
    // Said once per run: a window right after a login is then told from one the login itself brought.
    #[cfg(target_os = "macos")]
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::SeqCst) {
            log("start: the system asked for the window");
        }
    }
    s.shell.open_main();
    true
}

/// A `beebeeb://` link: from the first launch's arguments, a later launch's, or the OS.
/// Untrusted: only what `deeplink::parse` allows becomes a request, and a request only shows.
pub fn on_open_url(s: &mut State, url: &str, _tx: &mut Tx) {
    match instance::forwarded(url) {
        Forwarded::Show(intent) => {
            request_as(s, intent, true);
        }
        Forwarded::ShowOnly(error) => {
            log(format!("a link was not followed: {}", error.reason()));
            s.shell.open_main();
        }
    }
}

#[path = "macos_lifecycle.rs"]
pub(crate) mod macos_lifecycle;

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "host_tests_rc2_keys.rs"]
mod rc2_keys_tests;

#[cfg(test)]
#[path = "host_quit_end_tests.rs"]
mod quit_end_tests;
