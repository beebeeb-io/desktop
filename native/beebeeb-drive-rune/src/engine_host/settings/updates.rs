//! About › Updates (DW-0751) and the Release channel (DW-0789): this PC's updater (`beebeeb-updater`) behind
//! Check now and the channel menu.
//!
//! The updater is one state machine (`beebeeb_updater::Updater`). Here is its host and the part of Settings that
//! drives it:
//! - **The host.** The network is the crate's `HttpsClient` (feature `net`: https only, no redirect followed, a fixed
//!   user agent and nothing else about the person); the clock is the system's; the record is the crate's JSON file
//!   (`updater.json`) and the staging folder (`updates`) in this app's local data folder; the hand-off is
//!   [`EngineApply`]: the engine stops before the NSIS installer starts, and the installer is started only through the
//!   crate's `VerifiedInstaller` (verified again, and held, at that moment).
//! - **What is trusted is fixed in the build.** One key (`keys/updater-v2.pub`, through
//!   `host::windows_release_trust`), one host (`host::RELEASE_BASE_URL`), never below 0.9.0, nothing signed before the
//!   build itself. Nothing here reads a host, a key or a channel address from a setting, a flag or the environment.
//! - **The route follows this PC's proxy settings; the host and the signatures do not.** The client uses reqwest's
//!   defaults, as the engine's own client does (`HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, and Windows' system proxy):
//!   a proxy can see that this PC asks the release server and can hold updates back (after 14 days the words say
//!   that no update has been verified), but it cannot change the host TLS checks, nor what the signatures, the
//!   not-before time and the per-channel mark let install.
//! - **One worker owns the updater.** Every request and every chunk of a download runs there, never on the window's
//!   thread; the window takes what it reported in [`UpdatesPart::pump`], and the worker wakes the window after each
//!   report (`Engine::wake_host`). It checks once at launch and then whenever `Updater::background_check_due` says so
//!   (every 4 hours; 15 minutes after a failure), which is what About's foot line says.
//! - **Nothing is installed by a check, and nothing without "Restart to update".** A check only asks, in the
//!   background or not: it never downloads and never hands off. An older version on a channel is said
//!   (`About::older`) and never offered: its notes are never the dialog's, and the press does not act on it.
//! - **One press** (owner ruling, 2026-11-15: download, then restart by itself the moment the file is verified).
//!   "Restart to update" ([`UpdatesPart::restart_to_update`]) sends ONE order for the version on offer, and the
//!   worker runs it to its end (`worker::one_press`): the download, the signature check, and, only on the file
//!   that this order's download verified, for that version, the hand-off: the file is verified again, sync stops,
//!   the installer starts, and the window quits (`Pumped::restart`). The caption says each step while it runs. A step
//!   that fails installs nothing and stops there: the button says "Try again" (a press runs the order again); the
//!   installer did not start: sync starts again if the hand-off had stopped it (`Pumped::start_sync`, also when the
//!   worker ended in the middle of the hand-off: [`EngineApply`]'s drop). A stop of sync that was not confirmed in
//!   this process (this hand-off's, a vault lock's, a sign-out's): no installer starts until Beebeeb restarts, the
//!   words say so (never that sync runs), and the button waits. The hand-off runs only for the person who pressed
//!   ([`Presence`], review of #444): Beebeeb locked, or the session changed (a sign-out, another sign-in) since the
//!   press, and nothing stops and nothing starts; the verified file waits, and the press is offered again once the
//!   lock is open. No press is taken while the lock is not open.
//! - **A build that is not a release has no updater and asks nothing.** Without a build time
//!   (`host::BUILD_NOT_BEFORE`) or a release version the updater would refuse every manifest (`NoBuildTime`), after
//!   two requests: it is not built ([`release_config`] is `None`), not one request leaves this PC, and About draws the
//!   versions only, as it does on macOS and Linux (no Check now beside a foot line that says Beebeeb checks). The
//!   release workflow refuses a binary without the build time, so no published build is in this state.
//! - **Not per account.** The updater is this PC's: no request carries an account, an email, a file or a token, and
//!   its answers are not an account's, so they are not stamped with the session the way account reads are.
//!
//! - **A Mac does the same press** (`updates_mac`): it asks first what keeps it from installing, then hands the
//!   verified archive to the app's install service, which replaces the app once it has quit and starts it again with
//!   `--updated-from` (the row says so) or `--update-refused` (the failed card, with the reason). After a refusal the
//!   way out is the download page. A channel downgrade is never installed there.
//!
//! Release builds of Windows and macOS only. On Linux no updater is built ([`UpdatesPart::for_this_pc`] is `None`)
//! and About draws the versions only.
//!
//! Must not: log a path, a URL, or a server's words; show a string from the network other than a release's own
//! version number and notes.

// On Linux the part is never built in a build that ships (no release line there yet): its code is compiled, and
// unused.
#![cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]

use std::cell::Cell;
#[cfg(any(windows, target_os = "macos", test))]
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

#[cfg(any(windows, target_os = "macos", test))]
use beebeeb_engine::app::SyncStop;
use beebeeb_engine::app::{CredentialStores, Engine};
use beebeeb_engine::config::{DesktopConfig, ReleaseChannel};
use beebeeb_engine::identity::EngineIdentity;
#[cfg(any(windows, target_os = "macos", test))]
use beebeeb_updater::{Apply, EngineStopped, Offer, VerifiedInstaller};
use beebeeb_updater::{
    Clock, Event, Failure, Freshness, Http, Intent, Persisted, Refusal, State, Store, Updater, Version,
};
use chrono::{DateTime, Local};

use super::{STILL_SAVING, log};
use crate::frames::settings::source::{About, Channel, OlderChannel, Press, Pumped, ReleaseNotes, Update, UpdateCheck};

/// How often the worker asks the updater whether a background check is due (the updater's own rule decides).
const LOOK_EVERY: Duration = Duration::from_secs(60);
/// Download progress is reported at most this often; the state it settles in always is.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// What About says, word for word. Fixed sentences: no text from the network is ever shown.
pub const NOT_A_RELEASE: &str = "This build is not a release, so it takes no updates.";
pub const NO_UPDATER: &str = "The updater did not start. Restart Beebeeb to check for updates.";
pub const NOT_CHECKED: &str = "Not checked yet.";
pub const CHANNEL_NOT_SAVED: &str = concat!("Couldn't save the release channel on ", beebeeb_engine::device_word!(), ".");
pub const NOT_VERIFIED: &str = "The update information could not be verified, so nothing was downloaded.";
pub const UNREADABLE: &str = "The update information could not be read, so nothing was downloaded.";
pub const OUT_OF_DATE: &str = "The release server sent out-of-date update information, so nothing was downloaded.";
pub const FUTURE: &str = concat!(
    "The update information is dated ahead of ",
    beebeeb_engine::device_word!(),
    "'s clock, so nothing was downloaded. Check the date and time."
);
pub const OTHER_HOST: &str = "The update is not on Beebeeb's release server, so nothing was downloaded.";
pub const NO_BUILD: &str = concat!("This channel has no build for ", beebeeb_engine::device_word!(), ".");
pub const BELOW_FLOOR: &str = "This channel offers a version this app cannot go back to, so nothing was downloaded.";
pub const NOTHING_PUBLISHED: &str = "The release server has no update information for this channel.";
pub const NOT_SIGNED_FILE: &str =
    "The download was not the file Beebeeb signed. It was deleted and nothing was installed.";
pub const STOPPED_DOWNLOAD: &str = "The download stopped before it was complete. Nothing was installed.";
/// The release server answered the download with a status instead of the file (a check that failed has nothing to
/// resume, so these words are a download's alone).
pub const NOT_SENT: &str = "The release server did not send the update. Nothing was installed. Try again in a moment.";
pub const OFFER_CHANGED: &str = "The version on offer changed. Nothing was installed.";
/// Any write of the download that failed; a full disk is the usual one.
pub const NO_DISK: &str = concat!(
    "The update could not be saved on ",
    beebeeb_engine::device_word!(),
    ". Check that there is enough free space, then try again. Nothing was installed."
);
/// The hand-off's stop was not confirmed. On Windows this is also a stop whose task ended while File Explorer's
/// connection did not let go (the engine says `Unconfirmed` for both): so these words never say that sync runs, nor
/// that it stopped, only what is known. A new start of sync needs a restart of Beebeeb in both cases.
pub const SYNC_UNCONFIRMED: &str =
    "Beebeeb could not confirm that sync stopped, so the update was not started. Restart Beebeeb, then update.";
pub const PAGE_NOT_OPENED: &str = "The download page did not open. Nothing was downloaded.";
pub const INSTALLER_DID_NOT_START: &str = "The installer did not start. Nothing was installed.";
/// The press was taken; the worker has not reported its first step yet.
pub const STARTING: &str = "Starting the update…";
pub const VERIFYING: &str = "Checking the download's signature…";
/// The file is verified and the hand-off runs: sync stops (up to a few seconds while it runs), then the installer
/// starts. Never "Restarting" before the installer started.
pub const HANDING_OFF: &str = "Signature checked. Stopping sync, then starting the installer…";
pub const RESTARTING: &str = "Restarting to update…";
/// Nothing is installed over a document with unsaved edits.
pub const UNSAVED: &str = "A document has unsaved changes. Save or close it, then press Try again.";
/// The quit for an update was held back by the unsaved-changes question. The installer waits only so long.
pub const HELD_BACK: &str = "The update waits for your unsaved changes. If it does not install, save them, restart Beebeeb and choose Restart to update.";
/// [`HELD_BACK`] on a Mac, until the install service has given up and the press is offered again.
pub const HELD_BACK_MAC: &str = "The update waits for your unsaved changes. If it does not install, you can try again in a few minutes.";
/// A Mac: the install service gave up on that wait.
pub const HELD_TOO_LONG: &str = "The update did not install because a document had unsaved changes. Press Try again.";
/// A Mac: how long after the install service took the update a quit still counts for it. Well inside the service's own
/// wait, so that the app has really quit by then.
pub(crate) const QUIT_WITHIN: Duration = Duration::from_secs(90);
/// A Mac: from when the service takes an update again: its wait is over and its files are cleared.
const SERVICE_FREE_AFTER: Duration = Duration::from_secs(130);
#[cfg(target_os = "macos")]
const _: () = {
    let bound = beebeeb_update_install::finish::QUIT_BOUND.as_secs();
    assert!(QUIT_WITHIN.as_secs() + 30 <= bound && bound + 10 <= SERVICE_FREE_AFTER.as_secs());
};
/// [`HANDING_OFF`] on a Mac, where no installer starts: the install service takes the file.
pub const HANDING_OFF_MAC: &str = "Signature checked. Stopping sync, then installing…";
/// The press's hand-off did not run: Beebeeb was locked, or the session changed (a sign-out, another sign-in) since
/// the press. Nothing stopped, nothing started; the verified file is kept for the person's next press. Also when that
/// was seen only right before the installer (during the hand-off's stop): no installer was asked to start, and the
/// sync the stop ended is started again.
pub const WAITS_FOR_YOU: &str = "It waits for you: it installs when you choose Restart to update.";
/// A channel chosen while the press's order runs: not saved (the order checks the channel it started on).
pub const UPDATE_UNDER_WAY: &str = "An update is under way. Choose the channel once it is done.";

/// What the worker does with the updater. A trait so the worker runs the real updater and a test's alike; each is
/// built on the worker's thread, so it need not be `Send`.
pub(crate) trait Drive {
    fn step(&mut self, event: Event) -> State;
    fn background_check_due(&self) -> bool;
    fn freshness(&self) -> Freshness;
    /// When the last check that passed every rule was answered (Unix seconds): what "checked <time>" says.
    fn last_verified(&self) -> Option<u64>;
}

/// The updater's record, watched: the time of the last check that passed every rule, as the machine wrote it
/// (`Persisted::last_check`: saved only after such a check, and read when the updater starts). The machine keeps
/// that time to itself; the record it writes is the one place it shows.
pub(crate) struct Watched<S> {
    store: S,
    verified: Rc<Cell<Option<u64>>>,
}

impl<S: Store> Store for Watched<S> {
    fn load(&self) -> Persisted {
        let persisted = self.store.load();
        self.verified.set(persisted.last_check);
        persisted
    }
    fn save(&mut self, persisted: &Persisted) -> bool {
        let saved = self.store.save(persisted);
        if saved {
            self.verified.set(persisted.last_check);
        }
        saved
    }
}

/// The updater, with the time of its last verified check ([`Watched`]).
pub(crate) struct Watching<H: Http, C: Clock, S: Store, A: beebeeb_updater::Apply> {
    updater: Updater<H, C, Watched<S>, A>,
    verified: Rc<Cell<Option<u64>>>,
}

impl<H: Http, C: Clock, S: Store, A: beebeeb_updater::Apply> Watching<H, C, S, A> {
    pub(crate) fn new(config: beebeeb_updater::Config, http: H, clock: C, store: S, apply: A) -> Self {
        let verified = Rc::new(Cell::new(None));
        let store = Watched {
            store,
            verified: verified.clone(),
        };
        Self {
            updater: Updater::new(config, http, clock, store, apply),
            verified,
        }
    }
}

impl<H: Http, C: Clock, S: Store, A: beebeeb_updater::Apply> Drive for Watching<H, C, S, A> {
    fn step(&mut self, event: Event) -> State {
        self.updater.step(event).clone()
    }
    fn background_check_due(&self) -> bool {
        self.updater.background_check_due()
    }
    fn freshness(&self) -> Freshness {
        self.updater.freshness()
    }
    fn last_verified(&self) -> Option<u64> {
        self.verified.get()
    }
}

/// The hand-off stopped a running sync and the installer did not start: [`EngineApply::resume_engine`] asks, the
/// window's [`UpdatesPart::pump`] takes it (`Pumped::start_sync`), and the shell starts sync with its own start.
#[derive(Clone, Default)]
pub(crate) struct SyncBack(Arc<AtomicBool>);

impl SyncBack {
    pub(crate) fn ask(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    fn take(&self) -> bool {
        self.0.swap(false, Ordering::SeqCst)
    }
}

/// Builds the updater on the worker's thread; its hand-off asks for sync back through the [`SyncBack`] it is given.
pub(crate) type MakeDrive = Box<dyn FnOnce(SyncBack) -> Box<dyn Drive> + Send>;

/// How the worker paces itself and tells the window it has something.
pub(crate) struct Tuning {
    /// How often it asks the updater whether a background check is due.
    pub(crate) look_every: Duration,
    /// Wakes the window after a report (the engine's wake target in the app).
    pub(crate) wake: Box<dyn Fn() + Send>,
    /// How long the worker waits before it asks for the rest of a download again, by the try: a computer that just
    /// woke has no network yet.
    pub(crate) pauses: &'static [Duration],
}

/// The app's [`Tuning::pauses`], one before each further try.
const DOWNLOAD_PAUSES: &[Duration] = &[
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
];

impl Tuning {
    fn standard(wake: Box<dyn Fn() + Send>) -> Self {
        Self {
            look_every: LOOK_EVERY,
            wake,
            pauses: DOWNLOAD_PAUSES,
        }
    }
}

/// One state the worker reached, for the order numbered `serial` (0: the launch check and every background check).
pub(crate) struct Report {
    serial: u64,
    state: State,
    freshness: Freshness,
    /// When the last verified check was answered (Unix seconds), as the record holds it at this report.
    verified: Option<u64>,
    at: DateTime<Local>,
    /// The last report of its order: the window stops waiting on it. A press's order reports a verified file
    /// (`ReadyToRestart`) on its way to the hand-off, not done.
    done: bool,
}

/// What the worker is asked to do.
enum Work {
    /// One event for the machine: a check (Check now, a channel, a test's event).
    Event(Event),
    /// The press "Restart to update" for this version: `worker::one_press`.
    Update(Version),
}

/// An order for the worker, numbered.
struct Order {
    serial: u64,
    work: Work,
}

/// What the order the window waits on is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A check: Check now, or the check after a channel was saved.
    Check,
    /// The press, for this version.
    Update(Version),
}

/// The order the window waits on.
#[derive(Clone, Copy, Debug)]
struct Asked {
    serial: u64,
    kind: Kind,
}

/// The window's end of the worker.
struct Worker {
    orders: mpsc::Sender<Order>,
    reports: mpsc::Receiver<Report>,
}

enum Mode {
    /// The updater runs on its worker.
    Live(Worker),
    /// The worker could not be started, or it ended.
    NoWorker,
}

/// The release channel the person chose was written to this PC's settings file, or not.
struct Saved {
    channel: Channel,
    saved: bool,
}

/// About's updates, on the updater. See the module's doc.
pub(crate) struct UpdatesPart {
    mode: Mode,
    identity: &'static EngineIdentity,
    /// The channel this PC's settings file holds (what the menu shows).
    channel: Channel,
    /// The channel the running build came from: `installed_release_channel`, else the channel chosen when this app
    /// started (where the running build was taken from, as far as this PC knows).
    from: Channel,
    /// This build's version, as About says it.
    installed: String,
    /// The worker's last report.
    last: Option<Report>,
    /// The number of the last order sent, and the one the window waits on (Check now, a channel's check, the press).
    sent: u64,
    asked: Option<Asked>,
    /// The last press: its order's number and version. Its failure keeps the banner, with "Try again", while that
    /// failure is the last report, also when the machine dropped the offer (a file that was not the signed one).
    pressed: Option<(u64, Version)>,
    /// A stop of sync was not confirmed in this process (a press's hand-off said so): no press can install until
    /// Beebeeb restarts, whatever a later check offers, so the button waits and the words say why.
    sync_unconfirmed: bool,
    /// A channel on its way to the settings file: no second one starts until it is answered.
    saving: Option<Channel>,
    saves: mpsc::Sender<Saved>,
    saved: mpsc::Receiver<Saved>,
    toast_next: Option<&'static str>,
    /// The hand-off asks for sync back here.
    sync_back: SyncBack,
    /// The person and the session the press is taken in (shared with the worker and the hand-off).
    presence: Arc<Presence>,
    /// `Restarting` was seen and the quit asked for: once.
    quit_asked: bool,
    /// That quit was held back ([`UpdatesPart::held_back`]).
    held_back: bool,
    /// A Mac: when the install service has given up on that quit.
    gives_up_at: Option<Instant>,
    /// This part serves a Mac.
    mac: bool,
    /// This start is the one after an installed update (`--updated-from`): the row says so.
    updated: bool,
}

fn channel_of(channel: ReleaseChannel) -> Channel {
    match channel {
        ReleaseChannel::Stable => Channel::Stable,
        ReleaseChannel::Beta => Channel::Beta,
        ReleaseChannel::Alpha => Channel::Alpha,
    }
}

fn release_channel(channel: Channel) -> ReleaseChannel {
    match channel {
        Channel::Stable => ReleaseChannel::Stable,
        Channel::Beta => ReleaseChannel::Beta,
        Channel::Alpha => ReleaseChannel::Alpha,
    }
}

fn line(channel: Channel) -> beebeeb_updater::Channel {
    match channel {
        Channel::Stable => beebeeb_updater::Channel::Stable,
        Channel::Beta => beebeeb_updater::Channel::Beta,
        Channel::Alpha => beebeeb_updater::Channel::Alpha,
    }
}

fn busy(state: &State) -> bool {
    matches!(
        state,
        State::Checking { .. } | State::Rechecking { .. } | State::Downloading { .. } | State::Verifying { .. }
    )
}

/// Fixed words for the updater's log (no path, no URL, no server words: only a status number).
pub(crate) const LOG_NO_UPDATER_TEST: &str = "updater: no updater: test build";
pub(crate) const LOG_NO_UPDATER_NOT_RELEASE: &str = "updater: no updater: not a release build";

/// The line for a build that has no updater (a test build, or a build that is not a release).
pub(crate) fn no_updater_words() -> &'static str {
    if cfg!(test) { LOG_NO_UPDATER_TEST } else { LOG_NO_UPDATER_NOT_RELEASE }
}

/// Where the channel a start used came from.
#[cfg(any(windows, target_os = "macos", test))]
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn channel_origin(config: Option<&DesktopConfig>, built: Option<ReleaseChannel>) -> &'static str {
    match config {
        Some(c)
            if built.is_some()
                && c.installed_release_channel.is_none()
                && c.release_channel == ReleaseChannel::Stable =>
        {
            "this build's channel"
        }
        Some(_) => "the settings file",
        None => "the default",
    }
}

/// The start line of a build with an updater, or of one that has none (`NotARelease`).
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn setup_words(setup: &ReleaseSetup, version: Option<&str>, channel: Channel, origin: &str) -> String {
    match setup {
        ReleaseSetup::NotARelease => no_updater_words().to_string(),
        ReleaseSetup::Broken => "updater: could not start".to_string(),
        ReleaseSetup::Ready { .. } => format!(
            "updater: started, version {}, channel {} (from {origin})",
            version.unwrap_or("unknown"),
            line(channel).as_str()
        ),
    }
}

fn failure_words(failure: Failure) -> String {
    match failure {
        Failure::Offline => "no answer from the release server".to_string(),
        Failure::ServerStatus(404) => "nothing published on this channel (status 404)".to_string(),
        Failure::ServerStatus(n) => format!("the release server answered with status {n}"),
        Failure::Refused(r) => format!("refused: {r:?}"),
        Failure::WrongSize => "wrong size".to_string(),
        Failure::BadSignature => "not the signed file".to_string(),
        Failure::DownloadInterrupted { .. } => "download interrupted".to_string(),
        Failure::DowngradeChanged => "the older version on offer changed".to_string(),
        Failure::Disk => "could not write to disk".to_string(),
        Failure::EngineStillRunning => "sync did not stop".to_string(),
        Failure::InstallerDidNotStart => "the installer did not start".to_string(),
        Failure::InstallUnsupported => "installing in place is not supported".to_string(),
        Failure::DownloadPageDidNotOpen => "the download page did not open".to_string(),
    }
}

/// The line when the worker takes `event` up: a check (its channel, by a person or in the background), a download,
/// the hand-off.
pub(crate) fn start_words(event: &Event) -> Option<String> {
    match event {
        Event::Check { channel, intent } => Some(format!(
            "updater: check started, channel {}, {}",
            channel.as_str(),
            if *intent == Intent::Manual { "by a person" } else { "in the background" }
        )),
        Event::Download => Some("updater: download started".to_string()),
        Event::Apply => Some("updater: handing off to the installer".to_string()),
        _ => None,
    }
}

/// The line when `event` settled in `state`.
pub(crate) fn end_words(event: &Event, state: &State) -> Option<String> {
    match (event, state) {
        (Event::Check { .. }, State::UpToDate { .. }) => Some("updater: check ended, up to date".to_string()),
        (Event::Check { .. }, State::Available { offer }) => {
            Some(format!("updater: check ended, update offered, version {}", offer.version))
        }
        (Event::Check { .. }, State::Failed { failure, .. }) => {
            Some(format!("updater: check ended, failed: {}", failure_words(*failure)))
        }
        (Event::Download, State::ReadyToRestart { .. }) => Some("updater: download ended, signature checked".to_string()),
        (Event::Download, State::Failed { failure, .. }) => {
            Some(format!("updater: download ended, failed: {}", failure_words(*failure)))
        }
        (Event::Apply, State::Restarting { .. }) => Some("updater: the installer started".to_string()),
        (Event::Apply, State::Failed { failure, .. }) => {
            Some(format!("updater: hand-off failed: {}", failure_words(*failure)))
        }
        _ => None,
    }
}

/// An open document holds edits no save has landed and nobody agreed to drop.
#[cfg(all(any(windows, target_os = "macos"), not(test)))]
fn unsaved_now() -> bool {
    crate::frames::viewers::unsaved_guard::update_loses_edits()
}

#[path = "updates_worker.rs"]
mod worker;
#[cfg(any(windows, target_os = "macos", test))]
use worker::work;

#[path = "updates_presence.rs"]
mod presence;
pub(crate) use presence::Presence;

impl UpdatesPart {
    /// The updater of this computer, when this build has one: a release build of the Windows or Mac app. `None` on
    /// Linux, and in every test build of this crate (a test hands in its own with [`UpdatesPart::live`]): no test
    /// can reach the release server through it.
    pub(crate) fn for_this_pc<C: CredentialStores + 'static>(
        engine: &Arc<Engine<C>>,
        identity: &'static EngineIdentity,
        config: Option<&DesktopConfig>,
    ) -> Option<Self> {
        #[cfg(all(windows, not(test)))]
        {
            use beebeeb_updater::host::{BUILD_MARK, BUILD_NOT_BEFORE};
            // Keeps the build's mark in the binary: the release workflow reads it there (as `windows_release_trust`
            // does).
            std::hint::black_box(BUILD_MARK);
            if let Ok(path) = DesktopConfig::path_for(identity)
                && !seed_first_run(&path, built_channel())
            {
                log("settings: the release channel of a fresh install was not written down");
            }
            let (channel, from) = channels(config, built_channel());
            let folder = rune::dirs::AppDirs::new(crate::shell::identity::AppIdentity::CURRENT.state_dir_id())
                .map(|dirs| crate::shell::local_data_of(&dirs, "windows"));
            let version = option_env!("BEEBEEB_RELEASE_VERSION");
            let setup = release_setup(BUILD_NOT_BEFORE, version, folder);
            log(setup_words(
                &setup,
                version,
                channel,
                channel_origin(config, built_channel()),
            ));
            match setup {
                ReleaseSetup::NotARelease => None,
                ReleaseSetup::Broken => {
                    log("settings: this release build could not set its updater up");
                    Some(Self::with_mode(
                        Mode::NoWorker,
                        identity,
                        channel,
                        from,
                        super::version_words(),
                    ))
                }
                ReleaseSetup::Ready { config, record } => {
                    let presence = Presence::of_engine(engine.clone());
                    presence.guard_unsaved(unsaved_now);
                    let (held, asks) = (engine.clone(), presence.clone());
                    let make = release::updater(config, record, move |sync_back| {
                        EngineApply::new(held, identity, sync_back, asks)
                    });
                    let woken = engine.clone();
                    let tuning = Tuning::standard(Box::new(move || woken.wake_host()));
                    Some(Self::live_tuned(
                        make,
                        identity,
                        channel,
                        from,
                        super::version_words(),
                        tuning,
                        presence,
                    ))
                }
            }
        }
        #[cfg(all(target_os = "macos", not(test)))]
        {
            use beebeeb_updater::host::{BUILD_MARK, BUILD_NOT_BEFORE};
            std::hint::black_box(BUILD_MARK);
            let built = built_channel();
            if let Ok(path) = DesktopConfig::path_for(identity)
                && !seed_mac_first_run(&path, built)
            {
                log("settings: the release channel of a fresh install was not written down");
            }
            let followed = config.cloned().map(|mut config| {
                let chosen = config.release_channel != ReleaseChannel::Stable;
                let origin = channel_origin(Some(&config), built.filter(|_| !chosen));
                follow_build(&mut config, built);
                (config, origin)
            });
            let (channel, from) = channels(followed.as_ref().map(|(config, _)| config), None);
            let origin = followed.as_ref().map_or_else(|| channel_origin(None, built), |(_, origin)| *origin);
            let folder = rune::dirs::AppDirs::new(crate::shell::identity::AppIdentity::CURRENT.state_dir_id())
                .map(|dirs| crate::shell::local_data_of(&dirs, "macos"));
            let started = updates_mac::take_started_after();
            let version = option_env!("BEEBEEB_RELEASE_VERSION");
            let setup = mac_release_setup(BUILD_NOT_BEFORE, version, folder);
            log(setup_words(&setup, version, channel, origin));
            match setup {
                ReleaseSetup::NotARelease => None,
                ReleaseSetup::Broken => {
                    log("settings: this release build could not set its updater up");
                    Some(
                        Self::with_mode(Mode::NoWorker, identity, channel, from, super::version_words())
                            .for_mac()
                            .after(started),
                    )
                }
                ReleaseSetup::Ready { config, record } => {
                    let presence = Presence::of_engine(engine.clone());
                    let asked = engine.clone();
                    presence.guard(move || {
                        updates_mac::refusal_now(
                            &asked,
                            updates_mac::place_refusal,
                            || usize::from(unsaved_now()),
                        )
                    });
                    presence.guard_unsaved(unsaved_now);
                    let early = engine.clone();
                    presence.guard_before_asking(move || {
                        updates_mac::refusal_now(&early, updates_mac::place_refusal, || 0)
                    });
                    let (held, asks) = (engine.clone(), presence.clone());
                    let make = release::updater(config, record, move |sync_back| {
                        let hand_over = updates_mac::hand_over(asks.clone(), updates_mac::service_install());
                        EngineApply::handing_over(held, identity, sync_back, asks, hand_over, MacApply::new())
                    });
                    let woken = engine.clone();
                    let tuning = Tuning::standard(Box::new(move || woken.wake_host()));
                    Some(
                        Self::live_tuned(make, identity, channel, from, super::version_words(), tuning, presence)
                            .for_mac()
                            .after(started),
                    )
                }
            }
        }
        #[cfg(not(any(all(windows, not(test)), all(target_os = "macos", not(test)))))]
        {
            let _ = (engine, identity, config);
            log(no_updater_words());
            None
        }
    }

    /// The part on an updater `make` builds on the worker's thread, looking every minute, waking nothing.
    #[cfg(test)]
    pub(crate) fn live(
        make: MakeDrive,
        identity: &'static EngineIdentity,
        channel: Channel,
        from: Channel,
        installed: String,
    ) -> Self {
        Self::live_tuned(
            make,
            identity,
            channel,
            from,
            installed,
            Tuning::standard(Box::new(|| {})),
            Presence::open(),
        )
    }

    /// The part on an updater `make` builds on the worker's thread, paced and waking as `tuning` says; the press is
    /// taken with `presence` (the hand-off `make` builds asks the same one).
    #[cfg(any(windows, target_os = "macos", test))]
    pub(crate) fn live_tuned(
        make: MakeDrive,
        identity: &'static EngineIdentity,
        channel: Channel,
        from: Channel,
        installed: String,
        tuning: Tuning,
        presence: Arc<Presence>,
    ) -> Self {
        let (orders, inbox) = mpsc::channel();
        let (reports, taken) = mpsc::channel();
        let first = line(channel);
        let sync_back = SyncBack::default();
        let handed = sync_back.clone();
        let asks = presence.clone();
        let started = std::thread::Builder::new()
            .name("settings-updates".into())
            .spawn(move || work(make, handed, asks, first, inbox, reports, tuning));
        let mode = match started {
            Ok(_) => Mode::Live(Worker { orders, reports: taken }),
            Err(_) => {
                log("settings: could not start a thread for the updater");
                Mode::NoWorker
            }
        };
        let mut part = Self::with_mode(mode, identity, channel, from, installed);
        part.sync_back = sync_back;
        part.presence = presence;
        part
    }

    fn with_mode(
        mode: Mode,
        identity: &'static EngineIdentity,
        channel: Channel,
        from: Channel,
        installed: String,
    ) -> Self {
        let (saves, saved) = mpsc::channel();
        Self {
            mode,
            identity,
            channel,
            from,
            installed,
            last: None,
            sent: 0,
            asked: None,
            pressed: None,
            sync_unconfirmed: false,
            saving: None,
            saves,
            saved,
            toast_next: None,
            sync_back: SyncBack::default(),
            presence: Presence::closed(),
            quit_asked: false,
            held_back: false,
            gives_up_at: None,
            mac: false,
            updated: false,
        }
    }

    /// This part serves a Mac.
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn for_mac(mut self) -> Self {
        self.mac = true;
        self
    }

    /// What the install service's start of this app said (`updates_mac::AfterUpdate`).
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn after(mut self, started: Option<updates_mac::AfterUpdate>) -> Self {
        match started {
            Some(updates_mac::AfterUpdate::Updated) => self.updated = true,
            Some(updates_mac::AfterUpdate::Refused(words)) => self.presence.say(words),
            None => {}
        }
        self
    }

    /// A Mac's way out after a step of the press failed or was refused: the download page of the newer version, in the
    /// browser, and nothing else. No button of the card reaches it yet: the card has one, "Try again".
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn download_update(&mut self) {
        if !self.mac || self.press() != Press::Retry || self.upgrade().is_none() {
            return;
        }
        self.send(Work::Event(Event::OpenDownloadPage));
    }

    /// Sends `work` to the worker as the order the window waits on. `false`: no worker takes it.
    fn send(&mut self, work: Work) -> bool {
        let Mode::Live(worker) = &self.mode else {
            return false;
        };
        self.sent += 1;
        let kind = match &work {
            Work::Event(_) => Kind::Check,
            Work::Update(version) => Kind::Update(*version),
        };
        let sent = worker
            .orders
            .send(Order {
                serial: self.sent,
                work,
            })
            .is_ok();
        if sent {
            self.asked = Some(Asked {
                serial: self.sent,
                kind,
            });
        } else {
            log("settings: the updater's worker has ended");
            self.mode = Mode::NoWorker;
        }
        sent
    }

    /// The press's order is out: its version.
    pub(crate) fn updating(&self) -> Option<Version> {
        match self.asked {
            Some(Asked {
                kind: Kind::Update(version),
                ..
            }) => Some(version),
            _ => None,
        }
    }

    /// Check now: a check the person asked for (it also reports an older channel build, which is never offered).
    /// Not while the press's order runs: it would come after it and blank what the order ended on.
    pub(crate) fn check_now(&mut self) {
        if self.updating().is_some() {
            return;
        }
        self.presence.unsay();
        let event = Event::Check {
            channel: line(self.channel),
            intent: Intent::Manual,
        };
        self.send(Work::Event(event));
    }

    /// "Restart to update": ONE press for the newer version on offer (owner ruling 2026-11-15). The worker downloads
    /// it, checks its signature, and hands the verified file off by itself (`worker::one_press`); `pump` then asks the
    /// window to quit. After a step that failed, the same press tries again. Nothing while an order or a channel is
    /// out, while the lock is not open, or after a stop of sync that was not confirmed in this process (asked HERE,
    /// before anything is downloaded); never an older version (the machine would need `DownloadDowngrade`, which
    /// nothing here sends). The press is taken in the session of now ([`Presence::press`]): the hand-off runs only in
    /// that one, with its lock open.
    pub(crate) fn restart_to_update(&mut self) {
        if matches!(self.press(), Press::Wait | Press::DownloadPage) {
            return;
        }
        let Some(version) = self.upgrade().map(|offer| offer.version).or_else(|| self.retry()) else {
            return;
        };
        if self.presence.stop_unconfirmed() {
            log("settings: a stop of sync was not confirmed; the update waits for a restart of Beebeeb");
            self.sync_unconfirmed = true;
            return;
        }
        if !self.presence.press() {
            return;
        }
        if self.send(Work::Update(version)) {
            self.pressed = Some((self.sent, version));
        }
    }

    /// Asked before the unsaved-changes question: `true` when the update cannot be installed whatever the person
    /// answers, and the row says why.
    pub(crate) fn refused_before_asking(&self) -> bool {
        self.presence.refused_before_asking()
    }

    /// The last press failed and the machine dropped its offer (the file was not the signed one): its version, while
    /// that failure is what the window shows. The banner stays, with "Try again".
    fn retry(&self) -> Option<Version> {
        let (serial, version) = self.pressed?;
        let report = self.last.as_ref()?;
        let failed = matches!(report.state, State::Failed { resume: None, .. });
        (report.serial == serial && failed).then_some(version)
    }

    /// Writes the channel to this PC's settings file on a worker. The menu shows it at the press ([`Self::fill`]); the
    /// new channel is checked only once the file took it. A refusal brings the old channel back and says so. Not while
    /// the press's order runs.
    pub(crate) fn set_channel(&mut self, channel: Channel) {
        if self.updating().is_some() || self.gives_up_at.is_some() {
            self.toast_next = Some(UPDATE_UNDER_WAY);
            return;
        }
        if self.saving.is_some() {
            self.toast_next = Some(STILL_SAVING);
            return;
        }
        if channel == self.channel {
            return;
        }
        let (identity, saves) = (self.identity, self.saves.clone());
        let from = self.mac.then(|| release_channel(self.from));
        let started = std::thread::Builder::new()
            .name("settings-channel".into())
            .spawn(move || {
                let saved = std::panic::catch_unwind(|| {
                    DesktopConfig::update_for(identity, |config| {
                        (choose_channel(config, release_channel(channel), from), ())
                    })
                    .is_ok()
                })
                .unwrap_or(false);
                let _ = saves.send(Saved { channel, saved });
            });
        if started.is_ok() {
            self.saving = Some(channel);
        } else {
            log("settings: could not start a thread to save the release channel");
            self.toast_next = Some(CHANNEL_NOT_SAVED);
        }
    }

    /// The window did not quit for the started installer: with something `unsaved`, the rows say the update waits. A
    /// Mac's service gives up after a while, and the press is offered again then.
    pub(crate) fn held_back(&mut self, unsaved: bool) {
        self.held_back = unsaved;
        self.gives_up_at = self.mac.then(|| self.presence.accepted_at() + SERVICE_FREE_AFTER);
    }

    /// Take what the worker and the channel's writer answered; and, from the hand-off, the quit (the installer
    /// started) or sync back (it did not, after sync was stopped for it).
    pub(crate) fn pump(&mut self) -> Pumped {
        let mut toast = self.toast_next.take();
        let mut changed = toast.is_some() | self.presence.unsay_saved();
        while let Ok(Saved { channel, saved }) = self.saved.try_recv() {
            changed = true;
            self.saving = None;
            if saved {
                self.channel = channel;
                // Another channel: what the last check said is not about it. Asked as Check now asks, so that an
                // older build on it is said (and, as ever, not offered).
                self.last = None;
                self.check_now();
            } else {
                log("settings: the release channel was not saved");
                toast = toast.or(Some(CHANNEL_NOT_SAVED));
            }
        }
        if self.gives_up_at.is_some_and(|at| Instant::now() >= at) {
            self.gives_up_at = None;
            self.send(Work::Event(Event::AppStayed));
        }
        let mut ended = false;
        let mut restarting = false;
        if let Mode::Live(worker) = &self.mode {
            loop {
                match worker.reports.try_recv() {
                    Ok(report) => {
                        changed = true;
                        restarting |= matches!(report.state, State::Restarting { .. });
                        self.sync_unconfirmed |= matches!(
                            report.state,
                            State::Failed {
                                failure: Failure::EngineStillRunning,
                                ..
                            }
                        );
                        if self.asked.is_some_and(|asked| report.serial >= asked.serial) && report.done {
                            self.asked = None;
                        }
                        self.last = Some(report);
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    // The worker ended (a panic in the updater): never left saying Checking… for good.
                    Err(mpsc::TryRecvError::Disconnected) => {
                        ended = true;
                        break;
                    }
                }
            }
        }
        if ended {
            log("settings: the updater's worker has ended");
            self.mode = Mode::NoWorker;
            self.asked = None;
            self.last = None;
            changed = true;
        }
        // Before the launch check's first report About says Checking… too: the window keeps looking until it came.
        let working = matches!(self.mode, Mode::Live(_)) && self.last.as_ref().is_none_or(|report| busy(&report.state));
        let restart = restarting && !self.quit_asked;
        self.quit_asked |= restart;
        // The machine left `Restarting` ([`Event::AppStayed`]): the next press may quit the app again.
        if self.quit_asked && matches!(self.last, Some(Report { state: State::Failed { .. }, .. })) {
            self.quit_asked = false;
            if std::mem::take(&mut self.held_back) {
                self.presence.say(HELD_TOO_LONG);
            }
        }
        let start_sync = self.sync_back.take();
        Pumped {
            changed: changed || restart || start_sync,
            toast,
            busy: self.asked.is_some() || self.saving.is_some() || self.gives_up_at.is_some() || working,
            restart,
            restart_by: (restart && self.mac).then(|| self.presence.accepted_at() + QUIT_WITHIN),
            start_sync,
        }
    }

    /// About's update rows: the check's words, the channel the settings file holds (or is about to: the person's last
    /// choice), an older channel build (said, never offered), and the notes of a NEWER version on offer, with what the
    /// dialog's button does now. An older version's notes are never put here: DW-0789b's button would offer it.
    pub(crate) fn fill(&self, about: &mut About) {
        about.channel = self.saving.unwrap_or(self.channel);
        about.check = self.check();
        about.older = self.older();
        if let Some(offer) = self.upgrade() {
            about.notes = ReleaseNotes {
                version: offer.version.to_string(),
                channel: self.channel,
                released: String::new(),
                lines: offer
                    .notes
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(str::to_string)
                    .collect(),
                press: self.press(),
            };
        }
    }

    /// General's "a new version" (DW-0781): a newer version on offer (or the one the last press failed on), what its
    /// button does now, and, while the press is worked on or after it did not go through, the row's words in the
    /// caption's place. Never an older version.
    pub(crate) fn update(&self) -> Update {
        // While the press's order runs, its version stays in sight at every leg (its check after a dropped offer
        // included).
        let version = self.upgrade().map(|offer| offer.version);
        let Some(version) = version.or_else(|| self.retry()).or_else(|| self.updating()) else {
            return Update::Current;
        };
        let press = self.press();
        let says = if self.sync_unconfirmed && self.asked.is_none() {
            Some(SYNC_UNCONFIRMED.to_string())
        } else if matches!(self.shown(), Some(State::Available { .. })) && press == Press::Restart {
            None
        } else {
            Some(self.check().says().to_string())
        };
        Update::Available {
            version: version.to_string(),
            press,
            says,
        }
    }

    /// The release notes (DW-0789b) have something real to show: a newer version is on offer.
    pub(crate) fn has_notes(&self) -> bool {
        self.upgrade().is_some()
    }

    /// What the update's button does now: wait while an order or a channel is out, while the machine works, and after
    /// a stop of sync that was not confirmed in this process (no press can install until Beebeeb restarts); "Try
    /// again" after a step of the press failed, or the download page where trying again cannot help; otherwise the one
    /// press.
    fn press(&self) -> Press {
        if self.asked.is_some() || self.saving.is_some() || self.sync_unconfirmed || !self.presence.lock_open() {
            return Press::Wait;
        }
        if let Some(words) = self.presence.said() {
            return if page_only(words) { Press::DownloadPage } else { Press::Retry };
        }
        match self.shown() {
            // A verified file at rest: the press's hand-off waited for the person (the session changed or locked).
            Some(State::Available { .. } | State::ReadyToRestart { .. }) => Press::Restart,
            // The hand-off was refused right before the installer for the same reason: the press the words offer.
            Some(State::Failed {
                failure: Failure::InstallerDidNotStart,
                resume: Some(_),
            }) if self.presence.waited() => Press::Restart,
            Some(State::Failed { .. }) => Press::Retry,
            _ => Press::Wait,
        }
    }

    /// The step the press's order is at, in the row's words (the order is out).
    fn step_words(&self) -> String {
        match self.shown() {
            Some(State::Checking { .. } | State::Rechecking { .. }) => UpdateCheck::Checking.says().to_string(),
            Some(State::Downloading {
                offer, received, total, ..
            }) => downloading(offer, *received, *total),
            Some(State::Verifying { .. }) => VERIFYING.into(),
            Some(State::ReadyToRestart { .. }) if self.mac => HANDING_OFF_MAC.into(),
            Some(State::ReadyToRestart { .. }) => HANDING_OFF.into(),
            Some(State::Restarting { .. }) => RESTARTING.into(),
            // Not reported yet: the order has not begun its first step.
            _ => STARTING.into(),
        }
    }

    /// The state About draws: what a background check keeps on screen while it runs.
    fn shown(&self) -> Option<&State> {
        let mut state = &self.last.as_ref()?.state;
        while let State::Rechecking { kept, .. } = state {
            state = kept;
        }
        Some(state)
    }

    /// A NEWER version on offer, at any step of its way (a failed download it can resume included). Never a downgrade.
    fn upgrade(&self) -> Option<&beebeeb_updater::Offer> {
        let offer = match self.shown()? {
            State::Available { offer }
            | State::Downloading { offer, .. }
            | State::Verifying { offer }
            | State::ReadyToRestart { offer, .. }
            | State::Restarting { offer }
            | State::Failed {
                resume: Some(offer), ..
            } => offer,
            _ => return None,
        };
        (!offer.downgrade).then_some(offer)
    }

    fn older(&self) -> Option<OlderChannel> {
        match self.shown()? {
            State::Available { offer } if offer.downgrade => Some(OlderChannel {
                channel: self.channel,
                version: offer.version.to_string(),
                runs: self.installed.clone(),
                from: self.from,
            }),
            _ => None,
        }
    }

    fn check(&self) -> UpdateCheck {
        match &self.mode {
            Mode::NoWorker => return UpdateCheck::Checked(NO_UPDATER.into()),
            Mode::Live(_) => {}
        }
        if self.held_back {
            return UpdateCheck::Checked(if self.mac { HELD_BACK_MAC } else { HELD_BACK }.into());
        }
        // The press's order says its step, never "Checking…" for the whole of it.
        if self.updating().is_some() {
            return UpdateCheck::Working(self.step_words());
        }
        // Why a Mac did not install, also before the launch check after a refused update has answered.
        if let Some(words) = self.presence.said() {
            return UpdateCheck::Said(words.into());
        }
        if self.asked.is_some() || self.saving.is_some() {
            return UpdateCheck::Checking;
        }
        let (Some(report), Some(state)) = (self.last.as_ref(), self.shown()) else {
            // The launch check is on its way.
            return UpdateCheck::Checking;
        };
        // The time of the last VERIFIED check: a background check that got no answer, or a refused one, keeps the
        // offer on screen and does not make it look newer.
        let at = report
            .verified
            .and_then(|secs| DateTime::from_timestamp(i64::try_from(secs).ok()?, 0))
            .map_or(report.at, |at| at.with_timezone(&Local));
        let when = when(at, Local::now());
        let checked = |words: String| UpdateCheck::Checked(words);
        match state {
            State::Idle => checked(NOT_CHECKED.into()),
            State::Checking { .. } | State::Rechecking { .. } => UpdateCheck::Checking,
            State::UpToDate { installed, .. } if self.updated => {
                checked(format!("Updated to {installed} · checked {when}"))
            }
            State::UpToDate { installed, .. } => checked(format!("{installed} is the newest version · checked {when}")),
            State::Available { offer } if offer.downgrade => checked(format!(
                "No newer version on the {} channel · checked {when}",
                self.channel.label()
            )),
            State::Available { offer } => checked(format!("Version {} is available · checked {when}", offer.version)),
            State::Downloading {
                offer, received, total, ..
            } => checked(downloading(offer, *received, *total)),
            State::Verifying { .. } => checked(VERIFYING.into()),
            // At rest only when the press's hand-off waited for the person (while the order runs it says HANDING_OFF).
            State::ReadyToRestart { offer, .. } => checked(waits_for_you(offer)),
            // The hand-off was refused right before the installer (locked, or the session ended or changed, during the
            // stop): no installer was asked to start, so not "did not start"; the verified file is kept for the person.
            State::Failed {
                failure: Failure::InstallerDidNotStart,
                resume: Some(offer),
            } if self.presence.waited() => checked(waits_for_you(offer)),
            State::Restarting { .. } => checked(RESTARTING.into()),
            // A download the server did not send: never "couldn't check", nor "no update information" for a 404.
            State::Failed {
                failure: Failure::ServerStatus(_),
                resume: Some(_),
            } => checked(NOT_SENT.into()),
            State::Failed { failure, .. } => failed(*failure, report.freshness),
        }
    }
}

/// A Mac's refusal that no further press can cure (`updates_mac`).
fn page_only(words: &str) -> bool {
    #[cfg(any(target_os = "macos", test))]
    {
        updates_mac::only_the_page_helps(words)
    }
    #[cfg(not(any(target_os = "macos", test)))]
    {
        let _ = words;
        false
    }
}

/// A verified file that waits for the person's press, as the row says it.
fn waits_for_you(offer: &beebeeb_updater::Offer) -> String {
    format!("Version {} is downloaded and verified. {WAITS_FOR_YOU}", offer.version)
}

/// A download on its way, as the row says it.
fn downloading(offer: &beebeeb_updater::Offer, received: u64, total: u64) -> String {
    format!(
        "Downloading version {}: {} %",
        offer.version,
        received.saturating_mul(100) / total.max(1)
    )
}

/// When a check was answered, as the row says it: "today, 09:12", or "13 Nov, 09:12".
fn when(at: DateTime<Local>, now: DateTime<Local>) -> String {
    if at.date_naive() == now.date_naive() {
        format!("today, {}", at.format("%H:%M"))
    } else {
        at.format("%-d %b, %H:%M").to_string()
    }
}

/// Why a check, a download or the hand-off did not go through, in fixed words. "Try again in a moment" only where a
/// moment can help (no answer, or the server's own trouble); a refusal says what was refused and that nothing was
/// downloaded or installed. With nothing verified for 14 days, it says that too.
pub(crate) fn failed(failure: Failure, freshness: Freshness) -> UpdateCheck {
    let words: &str = match failure {
        Failure::Offline => "",
        Failure::ServerStatus(404) => NOTHING_PUBLISHED,
        Failure::ServerStatus(_) => "",
        Failure::Refused(refusal) => refused(refusal),
        Failure::WrongSize | Failure::BadSignature => NOT_SIGNED_FILE,
        Failure::DownloadInterrupted { .. } => STOPPED_DOWNLOAD,
        Failure::DowngradeChanged => OFFER_CHANGED,
        Failure::Disk => NO_DISK,
        Failure::EngineStillRunning => SYNC_UNCONFIRMED,
        Failure::InstallerDidNotStart => INSTALLER_DID_NOT_START,
        Failure::InstallUnsupported => beebeeb_updater::INSTALL_UNSUPPORTED,
        Failure::DownloadPageDidNotOpen => PAGE_NOT_OPENED,
    };
    match (words, freshness) {
        ("", Freshness::Verified) => UpdateCheck::Failed,
        ("", Freshness::Unverified { days }) => UpdateCheck::Checked(format!(
            "Couldn’t reach the release server. No update has been verified for {days} days."
        )),
        (words, Freshness::Verified) => UpdateCheck::Checked(words.into()),
        (words, Freshness::Unverified { days }) => {
            UpdateCheck::Checked(format!("{words} No update has been verified for {days} days."))
        }
    }
}

pub(crate) fn refused(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::ManifestSignature
        | Refusal::ArtifactSignature
        | Refusal::SignatureForOtherFile
        | Refusal::KeyNotValidForVersion
        | Refusal::WrongChannel => NOT_VERIFIED,
        Refusal::ManifestUnreadable | Refusal::BadSize => UNREADABLE,
        Refusal::StaleManifest | Refusal::OlderThanThisBuild => OUT_OF_DATE,
        Refusal::SignedInTheFuture => FUTURE,
        Refusal::UntrustedAddress => OTHER_HOST,
        Refusal::NoBuildForThisPc => NO_BUILD,
        Refusal::BelowFloor => BELOW_FLOOR,
        Refusal::NoBuildTime => NOT_A_RELEASE,
    }
}

/// The channel a new install of this build follows (`BEEBEEB_RELEASE_CHANNEL`), when it names one. On Windows the release
/// workflow sets it from its `starts_on` input, stable unless it says otherwise: not the channel the build is published
/// to. The Mac script uses its one channel for both.
#[cfg(all(any(windows, target_os = "macos"), not(test)))]
fn built_channel() -> Option<ReleaseChannel> {
    parse_built(option_env!("BEEBEEB_RELEASE_CHANNEL"))
}

#[cfg(any(windows, target_os = "macos", test))]
fn parse_built(word: Option<&str>) -> Option<ReleaseChannel> {
    match word?.trim() {
        "stable" => Some(ReleaseChannel::Stable),
        "beta" => Some(ReleaseChannel::Beta),
        "alpha" => Some(ReleaseChannel::Alpha),
        _ => None,
    }
}

/// The channel the settings file holds, and the one the running build came from. A file that records no installed
/// channel is a fresh install (no update has ever been handed off): it follows the channel the build names
/// (`built`), as [`seed_first_run`] writes it down, unless the person had already chosen one ([`first_channel`]).
fn channels(config: Option<&DesktopConfig>, built: Option<ReleaseChannel>) -> (Channel, Channel) {
    if let (Some(built), Some(config)) = (built, config)
        && config.installed_release_channel.is_none()
    {
        return (channel_of(first_channel(config, built)), channel_of(built));
    }
    let chosen = config.map_or(ReleaseChannel::Stable, |config| config.release_channel);
    let from = config
        .and_then(|config| config.installed_release_channel)
        .unwrap_or(chosen);
    (channel_of(chosen), channel_of(from))
}

/// The channel a first start follows: the build's, unless the settings file already holds beta or alpha. 0.8.x wrote
/// down only the person's choice, so a tester who installs a stable-starting build over it stays where they were.
/// (Stable there is no sign of a choice: it is also what an untouched file says.)
fn first_channel(config: &DesktopConfig, built: ReleaseChannel) -> ReleaseChannel {
    match config.release_channel {
        ReleaseChannel::Stable => built,
        chosen => chosen,
    }
}

/// First start of a fresh install: writes the channel to follow ([`first_channel`]) and the build's own as the
/// installed one, once (only while no installed channel is recorded), so the person's later choice in About is never
/// overwritten.
/// `true` when the file now holds it.
#[cfg(any(windows, test))]
pub(crate) fn seed_first_run(path: &std::path::Path, built: Option<ReleaseChannel>) -> bool {
    built.is_some() && DesktopConfig::update_at(path, |config| (follow_build(config, built), ())).is_ok()
}

/// The first start of an install, on both systems: it follows the build's channel, and that is written down as the
/// installed channel. An alpha or beta already in the file is the person's and stays ([`first_channel`]; a Mac's 0.9.2
/// kept a choice without an installed channel, as 0.8.x did). `true` when `config` changed.
#[cfg(any(windows, target_os = "macos", test))]
fn follow_build(config: &mut DesktopConfig, built: Option<ReleaseChannel>) -> bool {
    let Some(built) = built.filter(|_| config.installed_release_channel.is_none()) else {
        return false;
    };
    config.release_channel = first_channel(config, built);
    config.installed_release_channel = Some(built);
    true
}

/// [`follow_build`] on the settings file. `false`: the file did not take it.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn seed_mac_first_run(path: &std::path::Path, built: Option<ReleaseChannel>) -> bool {
    built.is_none() || DesktopConfig::update_at(path, |config| (follow_build(config, built), ())).is_ok()
}

/// The person's choice of a channel. A Mac hands in the channel its build came from: written down with the choice when
/// the first start could not, so the next start does not take the choice for a fresh install's. `true` when `config`
/// changed.
fn choose_channel(config: &mut DesktopConfig, wanted: ReleaseChannel, from: Option<ReleaseChannel>) -> bool {
    let unrecorded = from.is_some() && config.installed_release_channel.is_none();
    if unrecorded {
        config.installed_release_channel = from;
    }
    let changed = config.release_channel != wanted;
    config.release_channel = wanted;
    changed || unrecorded
}

#[cfg(any(target_os = "macos", test))]
#[path = "updates_mac.rs"]
pub(crate) mod updates_mac;

#[cfg(any(windows, target_os = "macos", test))]
#[path = "updates_apply.rs"]
mod apply;
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) use apply::EngineApply;
#[cfg(any(target_os = "macos", test))]
pub(crate) use apply::MacApply;
#[cfg(test)]
pub(crate) use apply::StartInstaller;

/// What a release build of this PC takes updates with: the pinned key (`keys/updater-v2.pub`) for 0.9.0 and later,
/// signed after `build_time`; the one host; the staging folder in `folder`. `None` without a build time or a release
/// version: no updater at all. (`host::windows_release_trust` is this trust with the build's own time.)
#[cfg(any(windows, test))]
pub(crate) fn release_config(
    build_time: Option<u64>,
    version: Option<&str>,
    folder: &std::path::Path,
) -> Option<beebeeb_updater::Config> {
    let not_before = build_time?;
    let installed = beebeeb_updater::Version::parse(version?)?;
    let trust = beebeeb_updater::host::windows_trust_built_at(not_before).ok()?;
    Some(beebeeb_updater::Config {
        trust,
        base_url: beebeeb_updater::host::RELEASE_BASE_URL.to_string(),
        installed,
        staging_dir: folder.join("updates"),
    })
}

/// A Mac's release config: the same key, host and floor, the target of this kind of Mac.
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)] // no caller yet in every build; kept with its tests
pub(crate) fn mac_release_config(
    build_time: Option<u64>,
    version: Option<&str>,
    folder: &std::path::Path,
) -> Option<beebeeb_updater::Config> {
    let not_before = build_time?;
    let installed = beebeeb_updater::Version::parse(version?)?;
    let trust = beebeeb_updater::host::darwin_trust_built_at(not_before).ok()?;
    Some(beebeeb_updater::Config {
        trust,
        base_url: beebeeb_updater::host::RELEASE_BASE_URL.to_string(),
        installed,
        staging_dir: folder.join("updates"),
    })
}

/// [`release_setup`] for a Mac.
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)] // no caller yet in every build; kept with its tests
pub(crate) fn mac_release_setup(build_time: Option<u64>, version: Option<&str>, folder: Option<PathBuf>) -> ReleaseSetup {
    if build_time.is_none() || version.is_none() {
        return ReleaseSetup::NotARelease;
    }
    let Some(folder) = folder else {
        return ReleaseSetup::Broken;
    };
    match mac_release_config(build_time, version, &folder) {
        Some(config) => ReleaseSetup::Ready {
            config,
            record: folder.join("updater.json"),
        },
        None => ReleaseSetup::Broken,
    }
}

/// What a build sets its updater up with, or why it has none.
#[cfg(any(windows, target_os = "macos", test))]
#[allow(clippy::large_enum_variant)] // one value per answer, moved once through a channel: boxing would only add a hop
pub(crate) enum ReleaseSetup {
    /// Not a release build (no build time, or no release version): no updater, and not one request.
    NotARelease,
    /// A release build that could not set its updater up (no local data folder; a version or a trust it cannot
    /// read): About says the updater did not start, never only the versions.
    Broken,
    /// The release's config, and where its record lives.
    Ready {
        config: beebeeb_updater::Config,
        record: PathBuf,
    },
}

/// The release glue, testable on every platform: the build's time and version (`host::BUILD_NOT_BEFORE`,
/// `BEEBEEB_RELEASE_VERSION`) and this app's local data folder, as [`UpdatesPart::for_this_pc`] passes them.
#[cfg(any(windows, test))]
pub(crate) fn release_setup(build_time: Option<u64>, version: Option<&str>, folder: Option<PathBuf>) -> ReleaseSetup {
    if build_time.is_none() || version.is_none() {
        return ReleaseSetup::NotARelease;
    }
    let Some(folder) = folder else {
        return ReleaseSetup::Broken;
    };
    match release_config(build_time, version, &folder) {
        Some(config) => ReleaseSetup::Ready {
            config,
            record: folder.join("updater.json"),
        },
        None => ReleaseSetup::Broken,
    }
}

/// The release build's updater: the trust baked into this build, the one host, this PC's record and folder.
#[cfg(all(any(windows, target_os = "macos"), not(test)))]
mod release {
    use std::path::PathBuf;
    use beebeeb_updater::host::{FileStore, SystemClock};
    use beebeeb_updater::net::HttpsClient;
    use beebeeb_updater::{Http, Response, Unreachable};

    use super::{Drive, MakeDrive, SyncBack, Watching};
    use crate::engine_host::log;

    /// The https client, or none when it could not be built: every check then ends offline, in sight.
    enum Client {
        Https(HttpsClient),
        None,
    }

    impl Http for Client {
        fn get(&mut self, url: &str, from: u64) -> Result<Response, Unreachable> {
            match self {
                Client::Https(client) => client.get(url, from),
                Client::None => Err(Unreachable),
            }
        }
    }

    /// The updater on the release host; `apply` makes this system's hand-off on the worker's thread.
    pub(super) fn updater<A: beebeeb_updater::Apply + 'static>(
        config: beebeeb_updater::Config,
        record: PathBuf,
        apply: impl FnOnce(SyncBack) -> A + Send + 'static,
    ) -> MakeDrive {
        Box::new(move |sync_back| {
            let client = HttpsClient::new().map_or_else(
                |_| {
                    log("settings: the updater's https client could not be built");
                    Client::None
                },
                Client::Https,
            );
            let store = FileStore::new(record);
            Box::new(Watching::new(config, client, SystemClock, store, apply(sync_back))) as Box<dyn Drive>
        })
    }
}

#[cfg(test)]
impl UpdatesPart {
    /// Sends any single event to the worker, as an order the window waits on (never the press's chain).
    pub(crate) fn send_for_test(&mut self, event: Event) {
        self.send(Work::Event(event));
    }

    /// The install service's wait is over now.
    pub(crate) fn service_gave_up_for_test(&mut self) {
        assert!(self.gives_up_at.is_some_and(|at| at > Instant::now()), "it still waits");
        self.gives_up_at = Some(Instant::now());
    }

    pub(crate) fn state_for_test(&self) -> Option<&State> {
        self.last.as_ref().map(|report| &report.state)
    }
}

#[cfg(test)]
#[path = "updates_mac_tests.rs"]
mod mac_tests;

#[cfg(test)]
#[path = "updates_tests.rs"]
pub(super) mod tests;
