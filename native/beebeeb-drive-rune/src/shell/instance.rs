//! One Beebeeb per identity, user AND Windows session (exclusivity across sessions comes from the
//! engine/profile lock, not linked yet): the pure half of starting up.
//!
//! Three mechanisms:
//! - **The control channel** (`control.rs`; a named pipe on Windows, open to this user only).
//!   Whoever serves it IS the running instance: a later launch hands it one request (`show`,
//!   `open <link>`, `quit-for-update`), waits for the acknowledgement and exits. Rune's
//!   `single_instance` is not used: its relaunch forwards links only and drops every other
//!   argument, so it cannot carry `--quit-for-update`, and it gives the caller no answer.
//! - **The sync lock** (`.beebeeb-sync.lock` in the state dir, `lockfile.rs`): the engine's.
//!   It is what keeps a 0.8.x Tauri app and the native app from syncing one profile together.
//!   The shell reads its verdict ([`ProfileHolder`]) through `EngineActions::profile_holder`,
//!   refuses to start over it, and `ShellActions::start_sync` refuses again at the moment sync
//!   would start.
//! - **The command line**, which is untrusted when the OS starts the app for a link:
//!   see [`parse_args`].
//!
//! One read leaves this file pure only in name: a launch File Explorer started for one of Beebeeb's menu items
//! (`--explorer-verb=<verb> "<path>"`, slice B6) asks the platform for the item's id at the path
//! ([`explorer_plan`]), and hands on the verb and the id, never the path. The running instance checks that verb
//! again (`control::explorer_verb`).

use std::path::{Path, PathBuf};

use super::app::{Intent, ItemId};
use super::autostart::AUTOSTART_FLAG;
use super::control::{ExplorerVerb, Request};
use super::deeplink::{self, DeepLinkError};
use super::identity::AppIdentity;

/// The installer's request to a running instance: stop the engine and exit (installer spec §5).
pub const QUIT_FOR_UPDATE_FLAG: &str = "--quit-for-update";
/// The ONLY form in which the app takes a link from its command line: `--open-link <link>`.
pub const OPEN_LINK_FLAG: &str = "--open-link";
/// One of Beebeeb's items in File Explorer's menu (DW-1183): `--explorer-verb=<verb> "<path>"`, the command its
/// registry entry runs (`platform::windows_verbs`). Glued: a bare `--explorer-verb` is not this flag.
pub const EXPLORER_VERB_FLAG: &str = "--explorer-verb=";
/// Development only: show the files of that `state.db` (read-only) instead of the fixture.
pub const DB_FLAG: &str = "--db";
/// The Mac install service's start of the new version: `--updated-from <version>`
/// (`beebeeb_update_install::UPDATED_FROM`).
pub const UPDATED_FROM_FLAG: &str = "--updated-from";
/// Its start of the old version again: `--update-refused <code>` (`beebeeb_update_install::UPDATE_REFUSED`).
pub const UPDATE_REFUSED_FLAG: &str = "--update-refused";
/// The API base URL (`engine_host::open::api_base`): read by a dev build and by the test build
///, never by the real app in a build that ships. Set BEFORE any engine thread
/// exists (it goes into `EngineConfig.api_base`).
pub const API_BASE_FLAG: &str = "--api-base";
/// `--api-base=<url>`: not a form the app reads. Where the build reads the flag, such an argument
/// is handed to the check whole, which refuses it (`Refused::Glued`), so the spelling never turns
/// into a run on the default server.
pub const API_BASE_GLUED: &str = "--api-base=";
/// Development only: draw the settings in another skin (`mac` or `win`) for `--snap` and `--gate-export`
/// (`ui::skin`). The app reads it itself: Rune is never handed it.
pub const SKIN_FLAG: &str = "--skin";
/// Development only: the frame gate's element export (`ui::gate::run_from_args`).
pub const GATE_EXPORT_FLAG: &str = "--gate-export";

/// Development only, and only in a build with the `feedback` feature: where the live feedback
/// mode writes its notes (`feedback/paths.rs`).
#[cfg(feature = "feedback")]
pub const FEEDBACK_DIR_FLAG: &str = "--feedback-dir";

/// Whether this build honours development and diagnostic flags (Rune's `--snap`, `--out`,
/// `--html`, `--script`, …, and `--db`): debug builds, and release builds made with the
/// `dev-tools` feature. A shipped build is neither, and ignores every one of them.
pub const DEV_BUILD: bool = cfg!(debug_assertions) || cfg!(feature = "dev-tools");

/// What this launch's arguments ask for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Launch {
    /// Started by Windows at login: stay in the notification area.
    pub autostart: bool,
    /// The installer asks the running instance to quit; with none running, exit at once.
    pub quit_for_update: bool,
    /// The argument after `--open-link`, unparsed and untrusted. When this is set, nothing
    /// else on the command line was honoured.
    pub link: Option<String>,
    /// A File Explorer verb and the path it was asked on, untrusted. When this is set, nothing else on the command
    /// line was honoured.
    pub explorer: Option<ExplorerAsk>,
    /// A Rune tooling run (`--snap`, `--tree`, `--script`, …): a renderer, not the app. It
    /// must not claim the instance, show a tray icon or touch saved state. Dev builds only.
    pub tooling: bool,
    /// `--db <path>` (dev builds only). `Err`: the flag was given without a path.
    pub db: Option<Result<PathBuf, &'static str>>,
    /// `--api-base <url>`, unchecked (`engine_host::open::api_base` checks it), when the build
    /// reads it (`engine_host::open::reads_api_base_flag`). Empty: nothing, or another flag,
    /// followed it. A whole `--api-base=<url>` argument ([`API_BASE_GLUED`]), which the check
    /// refuses.
    pub api_base: Option<String>,
    /// `--skin mac|win` (dev builds only), unchecked: `ui::skin::parse` reads it.
    pub skin: Option<String>,
    /// `--feedback-dir <path>` (dev builds with the `feedback` feature only).
    #[cfg(feature = "feedback")]
    pub feedback_dir: Option<PathBuf>,
    /// `--updated-from <version>`: only a word that reads as a version.
    pub updated_from: Option<String>,
    /// `--update-refused <code>`: only a word that reads as a refusal's code. It picks fixed words, nothing more.
    pub update_refused: Option<String>,
    /// What Rune may read (`App::args`): empty unless this is a dev build without a link.
    pub rune_args: Vec<String>,
}

/// What a launch File Explorer started asks: `--explorer-verb=<verb>` and the argument after it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExplorerAsk {
    /// `None`: a word that is not one of the board's four.
    pub verb: Option<ExplorerVerb>,
    /// The file Explorer named (`%1`). Empty when nothing followed the flag. Read once, here; never handed on.
    pub path: PathBuf,
}

/// Rune's headless tooling flags (`crates/rune/src/tooling/args.rs`). Only these make a run a
/// renderer, and only in a dev build: an unknown flag must never switch off the single
/// instance or the profile check.
const TOOLING_FLAGS: [&str; 25] = [
    GATE_EXPORT_FLAG,
    "--snap",
    "--tree",
    "--script",
    "--video",
    "--out",
    "--strip",
    "--html",
    "--trace",
    "--trace-all",
    "--frames",
    "--duration",
    "--playground",
    "--list-scenes",
    "--list-windows",
    "--first-pixels",
    "--desktop",
    "--scene",
    "--window",
    "--crop",
    "--native",
    "--realtime",
    "--chrome",
    "-h",
    "--help",
];

/// Reads the command line (without the program name). `dev`: [`DEV_BUILD`]; `api_base`: whether
/// this build reads [`API_BASE_FLAG`] (`engine_host::open::reads_api_base_flag`: a dev build or
/// the test build).
///
/// - **A link wins and silences everything else.** If `--open-link` appears anywhere, the
///   launch is that link and nothing more: no other flag is honoured, in any build. The OS
///   substitutes the link into the registered command line verbatim, so a link that closes
///   its quote can append arguments; they must do nothing. A bare `scheme://…` argument
///   without `--open-link` is not a link to this app.
/// - **Then a File Explorer verb** (`--explorer-verb=<verb>` and the path after it) silences everything else the same
///   way. It is read only after the link: a link that appends `--explorer-verb=…` stays a link launch.
/// - `--autostart` and `--quit-for-update` are the app's own flags.
/// - `--api-base` is read only when `api_base` is true; the other dev and diagnostic flags only
///   when `dev` is.
pub fn parse_args<I: IntoIterator<Item = String>>(args: I, dev: bool, api_base: bool) -> Launch {
    let args: Vec<String> = args.into_iter().collect();
    if let Some(at) = args.iter().position(|arg| arg == OPEN_LINK_FLAG) {
        return Launch {
            // Missing or oversized: still a link launch, of a link that will not parse.
            link: Some(
                args.get(at + 1)
                    .filter(|link| link.len() <= deeplink::MAX_LEN)
                    .cloned()
                    .unwrap_or_default(),
            ),
            ..Launch::default()
        };
    }
    if let Some(at) = args.iter().position(|arg| arg.starts_with(EXPLORER_VERB_FLAG)) {
        return Launch {
            explorer: Some(ExplorerAsk {
                verb: args[at]
                    .strip_prefix(EXPLORER_VERB_FLAG)
                    .and_then(ExplorerVerb::from_word),
                path: args.get(at + 1).map(PathBuf::from).unwrap_or_default(),
            }),
            ..Launch::default()
        };
    }
    let mut launch = Launch::default();
    let mut args = args.into_iter().peekable();
    while let Some(arg) = args.next() {
        #[cfg(feature = "feedback")]
        if dev && arg == FEEDBACK_DIR_FLAG {
            launch.feedback_dir = args
                .next()
                .filter(|dir| !dir.is_empty() && !dir.starts_with("--"))
                .map(PathBuf::from);
            continue;
        }
        if arg == AUTOSTART_FLAG {
            launch.autostart = true;
        } else if arg == QUIT_FOR_UPDATE_FLAG {
            launch.quit_for_update = true;
        } else if arg == UPDATED_FROM_FLAG {
            launch.updated_from = args.next_if(|word| is_version_word(word));
        } else if arg == UPDATE_REFUSED_FLAG {
            launch.update_refused = args.next_if(|word| is_code_word(word));
        } else if api_base && arg == API_BASE_FLAG {
            // Without a value it is an empty one, which the check refuses: never the default in
            // its place. A flag after it stays a flag.
            launch.api_base = Some(args.next_if(|url| !url.starts_with("--")).unwrap_or_default());
        } else if api_base && arg.starts_with(API_BASE_GLUED) {
            // Not read as the flag, and not ignored either: the check refuses it.
            launch.api_base = Some(arg);
        } else if !dev {
            // A shipped build: nothing else means anything.
        } else if arg == SKIN_FLAG {
            launch.skin = args.next_if(|word| !word.starts_with("--"));
            // A render's choice, made as soon as it is read (the settings draw in this skin from the first frame).
            if let Some(skin) = launch.skin.as_deref().and_then(crate::ui::skin::parse) {
                crate::ui::skin::set_override(Some(skin));
            }
        } else if arg == DB_FLAG {
            launch.db = Some(match args.next() {
                Some(path) if !path.is_empty() && !path.starts_with("--") => Ok(PathBuf::from(path)),
                _ => Err("--db needs the path of a state.db"),
            });
        } else {
            launch.tooling |= TOOLING_FLAGS.contains(&arg.as_str());
            launch.rune_args.push(arg);
        }
    }
    if launch.quit_for_update {
        // The installer's call is never a renderer and never opens a database.
        launch.tooling = false;
        launch.db = None;
        launch.skin = None;
        launch.api_base = None;
        launch.rune_args.clear();
        #[cfg(feature = "feedback")]
        {
            launch.feedback_dir = None;
        }
    }
    // macOS has no `--autostart`: the OS says it in the launch Apple event, which is not here yet (`launch_event`).
    launch
}

fn is_version_word(word: &str) -> bool {
    (1..=64).contains(&word.len())
        && word.starts_with(|c: char| c.is_ascii_digit())
        && word.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
}

fn is_code_word(word: &str) -> bool {
    (1..=32).contains(&word.len()) && word.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

/// What macOS said when it started the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only macOS says it
pub enum LaunchEvent {
    /// There was no event.
    None,
    /// An ordinary open: Finder, the Dock, the system itself.
    Open,
    /// The login item.
    AtLogin,
    /// An open with another code than the login's.
    OtherOpen,
    /// Another event than an open (a link, a file).
    Other,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl LaunchEvent {
    /// `event`: its class, its id, and the code under `keyAEPropData` (`prdt`).
    pub fn of(event: Option<(u32, u32, Option<u32>)>) -> Self {
        /// `keyAELaunchedAsLogInItem` (`lgit`).
        const LOGIN_ITEM: u32 = 0x6c67_6974;
        /// `kCoreEventClass` (`aevt`).
        const CORE: u32 = 0x6165_7674;
        /// `kAEOpenApplication` (`oapp`).
        const OPEN: u32 = 0x6f61_7070;
        match event {
            None => Self::None,
            Some((_, _, Some(LOGIN_ITEM))) => Self::AtLogin,
            Some((CORE, OPEN, None | Some(0))) => Self::Open,
            Some((CORE, OPEN, Some(_))) => Self::OtherOpen,
            Some(_) => Self::Other,
        }
    }

    /// Menu-bar only, no window, only when the event SAYS so: until it is known, every launch is manual.
    pub fn at_login(self) -> bool {
        self == Self::AtLogin
    }

    /// The line in the log: fixed words, nothing of the event itself.
    // words for the log
    pub fn words(self) -> &'static str {
        match self {
            Self::None => "start: there was no launch event",
            Self::Open => "start: an ordinary open",
            Self::AtLogin => "start: the login opened the app",
            Self::OtherOpen => "start: an open of another kind",
            Self::Other => "start: the launch event was another event",
        }
    }
}

/// macOS: what started the app. The launch Apple event is the current one only in the event loop's first turn
/// (`applicationDidFinishLaunching`, where Rune asks `shell::run` for its windows): asked before the loop runs, or after
/// that turn, the answer is [`LaunchEvent::None`].
#[cfg(target_os = "macos")]
pub fn launch_event() -> LaunchEvent {
    LaunchEvent::of(read_launch_event())
}

/// The current Apple event's class, its id and the code under `keyAEPropData` (`prdt`), when it has one.
#[cfg(target_os = "macos")]
fn read_launch_event() -> Option<(u32, u32, Option<u32>)> {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    let class = AnyClass::get(c"NSAppleEventManager")?;
    // SAFETY: the declared signatures of `NSAppleEventManager` and `NSAppleEventDescriptor`: objects that may be nil,
    // and `FourCharCode`s (`u32`).
    unsafe {
        let manager: Option<Retained<AnyObject>> = msg_send![class, sharedAppleEventManager];
        let event: Option<Retained<AnyObject>> = msg_send![&*manager?, currentAppleEvent];
        let event = event?;
        let event_class: u32 = msg_send![&*event, eventClass];
        let event_id: u32 = msg_send![&*event, eventID];
        let data: Option<Retained<AnyObject>> = msg_send![&*event, paramDescriptorForKeyword: 0x7072_6474u32];
        let code = data.map(|data| -> u32 {
            let code: u32 = msg_send![&*data, enumCodeValue];
            if code != 0 { code } else { msg_send![&*data, typeCodeValue] }
        });
        Some((event_class, event_id, code))
    }
}

/// What a later launch asks of the running instance.
pub fn request_for(launch: &Launch, identity: AppIdentity) -> Request {
    if launch.quit_for_update {
        return Request::QuitForUpdate;
    }
    match &launch.link {
        Some(link) => Request::open(link, identity),
        None => Request::Show,
    }
}

/// Another Beebeeb agent that holds this profile's sync lock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileHolder {
    /// The lock's `agent` field: "desktop" for the 0.8.x app, "cli" for `bb watch`.
    pub agent: String,
    pub pid: u32,
}

/// What asking to serve the control channel said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    /// This process serves the channel: it is the instance.
    First,
    /// Another process serves it.
    Running,
    /// The channel could not be created and nobody is known to serve it.
    Unavailable,
}

/// What handing a request to the running instance said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Acknowledged,
    /// It is there, and did not answer in time (or answered that its window thread is busy).
    NoAnswer,
    /// The channel exists and cannot be reached.
    Unreachable,
    /// It is there, and was started on another server than the launch named.
    OtherServer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Another agent (the 0.8.x app) is syncing this profile.
    HeldBy(ProfileHolder),
    /// A running instance did not answer.
    NotAnswering,
    /// The control channel is unusable. Fail closed: two instances on one identity would both
    /// write the window file and both show a b.
    ChannelUnavailable,
    /// `--api-base` was given while an instance runs: it keeps the server it started with, so
    /// handing this launch over would show that server as if it were the one asked for.
    ServerAlreadyChosen,
}

/// What to do once the channel has been asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// A tooling run: render and exit, none of the app's lifetime (the channel is not asked).
    Tooling,
    /// Be the app, if the profile is free ([`start`]).
    BeTheApp,
    /// Hand this to the running instance, then [`after_hand`].
    Hand(Request),
    /// `--quit-for-update` with nothing running: exit at once, successfully. Also a File Explorer verb that names
    /// no item of this app's sync folder ([`explorer_plan`]): nothing is handed and nothing starts.
    ExitQuietly,
    Refuse(Refusal),
}

pub fn plan(launch: &Launch, claim: Claim, identity: AppIdentity) -> Plan {
    if launch.tooling {
        return Plan::Tooling;
    }
    if let Some(ask) = &launch.explorer {
        return explorer_plan(ask, claim, |path| explorer_item(identity, path));
    }
    match claim {
        Claim::First if launch.quit_for_update => Plan::ExitQuietly,
        Claim::First => Plan::BeTheApp,
        // The running instance compares servers (`Request::ShowOn`): the same one just shows its window.
        Claim::Running if launch.api_base.is_some() && launch.link.is_none() && !launch.quit_for_update => {
            Plan::Hand(Request::ShowOn(launch.api_base.clone().unwrap_or_default()))
        }
        Claim::Running => Plan::Hand(request_for(launch, identity)),
        Claim::Unavailable => Plan::Refuse(Refusal::ChannelUnavailable),
    }
}

/// What a launch File Explorer started does (`--explorer-verb=<verb> "<path>"`). `item_of` reads the item id at the
/// path (the platform's, [`explorer_item`]); it is asked only for one of the board's four verbs and a path that is
/// there. What is handed on is the verb and the id (`Request::Explorer`), never the path. No item at the path
/// (outside the sync folder, not a placeholder of this app's, no id, an id that is no item id): nothing is handed
/// and nothing starts. With no instance running, a plain start: the verb is not carried into it.
pub fn explorer_plan(ask: &ExplorerAsk, claim: Claim, item_of: impl FnOnce(&Path) -> Option<ItemId>) -> Plan {
    let request = match ask.verb {
        Some(verb) if !ask.path.as_os_str().is_empty() => item_of(&ask.path)
            .filter(|item| deeplink::is_item_id(item))
            .map(|item| Request::Explorer { verb, item }),
        _ => None,
    };
    match (claim, request) {
        (_, None) => Plan::ExitQuietly,
        (Claim::Running, Some(request)) => Plan::Hand(request),
        (Claim::First, Some(_)) => Plan::BeTheApp,
        (Claim::Unavailable, Some(_)) => Plan::Refuse(Refusal::ChannelUnavailable),
    }
}

/// The item at `path` in this app's sync folder, as Windows holds it: the placeholder's identity, read without
/// fetching anything (`platform::windows_verbs::item_of`). There is no File Explorer verb anywhere else.
#[cfg(windows)]
fn explorer_item(_identity: AppIdentity, path: &Path) -> Option<ItemId> {
    super::platform::windows_verbs::item_of(super::identity::engine_identity(), path)
}

#[cfg(not(windows))]
fn explorer_item(_identity: AppIdentity, _path: &Path) -> Option<ItemId> {
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    /// Be the app. `show_window` is false for a start at login.
    Run { show_window: bool },
    /// The running instance took this launch's request.
    Forwarded,
    /// Say why (when there is someone to say it to) and exit with a failure code.
    Refuse(Refusal),
}

pub fn after_hand(delivery: Delivery) -> Start {
    match delivery {
        Delivery::Acknowledged => Start::Forwarded,
        Delivery::NoAnswer => Start::Refuse(Refusal::NotAnswering),
        Delivery::Unreachable => Start::Refuse(Refusal::ChannelUnavailable),
        Delivery::OtherServer => Start::Refuse(Refusal::ServerAlreadyChosen),
    }
}

/// The first instance: run, unless another agent holds the profile.
pub fn start(launch: &Launch, holder: Option<ProfileHolder>) -> Start {
    match holder {
        Some(holder) => Start::Refuse(Refusal::HeldBy(holder)),
        None => {
            use super::host::macos_lifecycle::{self as lifecycle, StartWindow};
            let how = if launch.autostart { lifecycle::Launch::LoginItem } else { lifecycle::Launch::Manual };
            Start::Run {
                show_window: lifecycle::start_window(how) == StartWindow::Open,
            }
        }
    }
}

/// Whether a refusal is shown in a native message box. Not for a start at login (a box at
/// every login), not for the installer's call (its exit code is the answer) and not for a
/// tooling run of a dev build (a renderer or a script: nobody there to close a box).
pub fn refusal_is_shown(launch: &Launch) -> bool {
    !launch.autostart && !launch.quit_for_update && !launch.tooling
}

/// Whether a START refusal of `refuse_start` is shown in a native message box. These (a refused
/// `--api-base`, data made for another server, credentials without data) stop the app until a person acts, so they
/// are shown at login too: once per login, until fixed. They exist only where `--api-base` or a test build's data
/// exists, never in a plain release start. Not for the installer's call and not for a tooling run.
pub fn start_refusal_is_shown(launch: &Launch) -> bool {
    !launch.quit_for_update && !launch.tooling
}

/// What the running instance does with one argument a later launch (or the OS) handed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Forwarded {
    /// A link on the allow-list: bring the window forward and ask the route machine.
    Show(Intent),
    /// Anything else: bring the window forward, and nothing more.
    ShowOnly(DeepLinkError),
}

pub fn forwarded(link: &str) -> Forwarded {
    match deeplink::parse(link) {
        Ok(intent) => Forwarded::Show(intent),
        Err(error) => Forwarded::ShowOnly(error),
    }
}

/// The words for a refused start.
pub fn refusal_message(refusal: &Refusal, identity: AppIdentity) -> String {
    let name = identity.product_name();
    match refusal {
        Refusal::HeldBy(holder) => {
            let who = match holder.agent.as_str() {
                "desktop" => format!("An earlier version of {name}"),
                "cli" => "The bb command line".to_owned(),
                _ => "Another Beebeeb program".to_owned(),
            };
            format!(
                concat!("{who} is already syncing on ", beebeeb_engine::device_word!(), " (process {}). Quit it first, then open {name} again."),
                holder.pid,
                who = who,
                name = name
            )
        }
        Refusal::NotAnswering => format!(
            concat!(
                "{name} is already running, but it is not answering. Wait a moment and try again. ",
                "If it stays like this, end {name} in ",
                beebeeb_engine::process_viewer!(),
                " and open it again."
            ),
            name = name
        ),
        Refusal::ChannelUnavailable => format!(
            "{name} could not check whether it is already running, so it did not start a second time. \
             {sign_out} and back in, then open {name} again.",
            sign_out = if cfg!(target_os = "macos") { "Log out of your Mac" } else { "Sign out of Windows" }
        ),
        Refusal::ServerAlreadyChosen => format!(
            "{name} is already running, on the server it started with: --api-base cannot change that. \
             Quit {name}, then start it again with --api-base."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::super::app::{Route, Section, SettingsPane};
    use super::*;

    const REAL: AppIdentity = AppIdentity::Real;

    /// dm-37: the not-answering refusal names the OS's own process list, never Windows' on a Mac.
    #[test]
    fn the_not_answering_refusal_names_this_systems_process_list() {
        let words = refusal_message(&Refusal::NotAnswering, REAL);
        if cfg!(target_os = "macos") {
            assert!(words.contains("end Beebeeb in Activity Monitor and open it again."), "{words}");
            assert!(!words.contains("Task Manager"), "{words}");
        } else if cfg!(target_os = "windows") {
            assert!(words.contains("in Task Manager and open it again."), "{words}");
        }
    }

    #[test]
    fn only_an_event_that_names_the_login_is_a_start_at_login() {
        const CORE: u32 = u32::from_be_bytes(*b"aevt");
        const OPEN: u32 = u32::from_be_bytes(*b"oapp");
        const LOGIN: u32 = u32::from_be_bytes(*b"lgit");
        const LINK: u32 = u32::from_be_bytes(*b"GURL");
        for (event, said) in [
            (None, LaunchEvent::None),
            (Some((CORE, OPEN, None)), LaunchEvent::Open),
            (Some((CORE, OPEN, Some(0))), LaunchEvent::Open),
            (Some((CORE, OPEN, Some(LOGIN))), LaunchEvent::AtLogin),
            (Some((LINK, LINK, Some(LOGIN))), LaunchEvent::AtLogin),
            (Some((CORE, OPEN, Some(1))), LaunchEvent::OtherOpen),
            (Some((LINK, LINK, None)), LaunchEvent::Other),
            (Some((CORE, LINK, None)), LaunchEvent::Other),
        ] {
            assert_eq!(LaunchEvent::of(event), said, "{event:?}");
            assert_eq!(said.at_login(), said == LaunchEvent::AtLogin, "{said:?}");
        }
        let words: std::collections::HashSet<_> = [
            LaunchEvent::None,
            LaunchEvent::Open,
            LaunchEvent::AtLogin,
            LaunchEvent::OtherOpen,
            LaunchEvent::Other,
        ]
        .into_iter()
        .map(LaunchEvent::words)
        .collect();
        assert_eq!(words.len(), 5, "each has its own line");
    }

    /// Task 2455: the control channel's name is taken by a server that is not this user's
    /// Beebeeb. Creating our own pipe fails (the name exists), so the launch tries to hand
    /// over, the platform refuses to write to a stranger (`Delivery::Unreachable`), and the
    /// start is refused with words and exit code 1: never a second instance, never "forwarded".
    #[test]
    fn a_channel_served_by_someone_else_refuses_the_start_with_a_clear_message() {
        for list in [
            &[][..],
            &["--open-link", "beebeeb://open/photos"],
            &["--quit-for-update"],
            &["--autostart"],
        ] {
            let launch = parse(list, false);
            let Plan::Hand(_) = plan(&launch, Claim::Running, REAL) else {
                panic!("{list:?}: a taken name is handed to, never started beside");
            };
            let start = after_hand(Delivery::Unreachable);
            assert_eq!(start, Start::Refuse(Refusal::ChannelUnavailable), "{list:?}");
            assert_ne!(start, Start::Forwarded);
        }
        let words = refusal_message(&Refusal::ChannelUnavailable, REAL);
        assert!(
            words.contains("could not check whether it is already running")
                && words.contains("did not start a second time"),
            "{words}"
        );
        // A person who opened the app is told; a start at login and the installer get the exit code.
        assert!(refusal_is_shown(&parse(&[], false)));
        assert!(refusal_is_shown(&parse(
            &["--open-link", "beebeeb://open/photos"],
            false
        )));
        assert!(!refusal_is_shown(&parse(&["--quit-for-update"], false)));
        assert!(!refusal_is_shown(&parse(&["--autostart"], false)));
    }

    /// R1 and R2: a start refusal is shown at login too; "held by another instance" still is not.
    #[test]
    fn a_start_refusal_is_shown_at_login() {
        assert!(start_refusal_is_shown(&parse(&["--autostart"], false)));
        assert!(start_refusal_is_shown(&parse(&[], false)));
        assert!(!start_refusal_is_shown(&parse(&["--quit-for-update"], false)));
        let mut tooling = parse(&[], false);
        tooling.tooling = true;
        assert!(!start_refusal_is_shown(&tooling));
        assert!(
            !refusal_is_shown(&parse(&["--autostart"], false)),
            "already running stays silent at login"
        );
    }

    /// A dev build, or the real app's shipped build: `--api-base` is read exactly when `dev` is.
    fn parse(list: &[&str], dev: bool) -> Launch {
        parse_as(list, dev, dev)
    }

    fn parse_as(list: &[&str], dev: bool, api_base: bool) -> Launch {
        parse_args(list.iter().map(|s| (*s).to_owned()), dev, api_base)
    }

    fn holder() -> ProfileHolder {
        ProfileHolder {
            agent: "desktop".into(),
            pid: 4242,
        }
    }

    #[test]
    fn a_plain_launch_opens_the_window() {
        let launch = parse(&[], false);
        assert_eq!(launch, Launch::default());
        assert_eq!(plan(&launch, Claim::First, REAL), Plan::BeTheApp);
        assert_eq!(start(&launch, None), Start::Run { show_window: true });
    }

    #[test]
    fn a_start_at_login_stays_in_the_notification_area() {
        let launch = parse(&["--autostart"], false);
        assert!(launch.autostart && !launch.tooling);
        assert_eq!(start(&launch, None), Start::Run { show_window: false });
        assert!(!refusal_is_shown(&launch), "no message box at every login");
    }

    /// P2-5: a shipped build ignores every development and diagnostic flag.
    #[test]
    fn a_release_configured_parse_ignores_every_dev_flag() {
        let dev_flags = [
            &["--snap", "C:\\x.png"][..],
            &["--out", "C:\\dir"],
            &["--html", "C:\\x.html"],
            &["--script", "C:\\s.json"],
            &["--db", "C:\\state.db"],
            &["--feedback-dir", "C:\\f"],
            &["--gate-export", "C:\\g.json", "--scene", "DW-0401"],
            &["--video", "v.mp4"],
            &["--tree", "t.json"],
            &["--list-windows"],
            &["--help"],
        ];
        for flags in dev_flags {
            let launch = parse(flags, false);
            assert_eq!(launch, Launch::default(), "{flags:?}");
            assert!(launch.rune_args.is_empty(), "Rune is handed nothing: {flags:?}");
            // The test build's shipped profile reads `--api-base` and none of these.
            assert_eq!(parse_as(flags, false, true), Launch::default(), "test build: {flags:?}");
        }
        for flag in TOOLING_FLAGS {
            assert_eq!(parse(&[flag, "x"], false), Launch::default(), "{flag}");
            assert_eq!(
                parse_as(&[flag, "x"], false, true),
                Launch::default(),
                "test build: {flag}"
            );
        }
        // The app's own two flags still work.
        assert!(parse(&["--snap", "x.png", "--autostart"], false).autostart);
        assert!(parse(&["--quit-for-update", "--db", "x"], false).quit_for_update);
    }

    /// Decision 2462: `--api-base` is read when the build reads it (a dev build or the test build,
    /// `engine_host::open::reads_api_base_flag`), kept as given (the check is
    /// `engine_host::open::api_base`), and never beside a link or on the installer's call.
    #[test]
    fn api_base_is_read_only_when_the_build_reads_it_and_never_beside_a_link() {
        let args = [
            "--snap",
            "x.png",
            "--api-base",
            "http://127.0.0.1:9",
            "--db",
            "s.db",
            "--autostart",
        ];
        let read = Some("http://127.0.0.1:9".to_string());
        // The test build in a shipped profile: `--api-base` and the app's own flags, nothing else.
        assert_eq!(
            parse_as(&args, false, true),
            Launch {
                autostart: true,
                api_base: read.clone(),
                ..Launch::default()
            }
        );
        // The real app's shipped build: not even the flag.
        assert_eq!(
            parse_as(&args, false, false),
            Launch {
                autostart: true,
                ..Launch::default()
            }
        );
        // A dev build: beside its other flags.
        let dev = parse_as(&args, true, true);
        assert_eq!(dev.api_base, read);
        assert!(dev.tooling && dev.db.is_some());
        // The flag with nothing after it, or with another flag after it: an empty value, which the
        // check refuses (never the default in its place), and the flag after it is still read.
        assert_eq!(parse_as(&["--api-base"], false, true).api_base.as_deref(), Some(""));
        let then_autostart = parse_as(&["--api-base", "--autostart"], false, true);
        assert_eq!(then_autostart.api_base.as_deref(), Some(""));
        assert!(then_autostart.autostart, "--autostart is not taken as the value");
        let then_installer = parse_as(&["--api-base", "--quit-for-update"], false, true);
        assert!(
            then_installer.quit_for_update,
            "--quit-for-update is not taken as the value"
        );
        assert_eq!(then_installer.api_base, None, "the installer's call reads no server");
        for (dev, api_base) in [(false, true), (true, true), (false, false)] {
            let link = parse_as(
                &[
                    "--api-base",
                    "http://127.0.0.1:9",
                    "--open-link",
                    "beebeeb://open/photos",
                ],
                dev,
                api_base,
            );
            assert_eq!(link.api_base, None, "a link: dev={dev} api_base={api_base}");
            let installer = parse_as(
                &["--api-base", "http://127.0.0.1:9", "--quit-for-update"],
                dev,
                api_base,
            );
            assert!(installer.quit_for_update);
            assert_eq!(installer.api_base, None, "the installer: dev={dev} api_base={api_base}");
        }
    }

    /// `--api-base=<url>`: where the build reads the flag it is handed to the
    /// check whole, which refuses it, so the spelling never becomes a run on the default server;
    /// where the build does not read the flag it means nothing, like `--api-base` itself.
    #[test]
    fn a_glued_api_base_is_refused_where_the_flag_is_read_and_means_nothing_elsewhere() {
        use crate::engine_host::open::{Refused, api_base};
        for glued in [
            "--api-base=http://127.0.0.1:9",
            "--api-base=",
            "--api-base=https://api.example.com",
        ] {
            for dev in [false, true] {
                let launch = parse_as(&[glued, "--autostart"], dev, true);
                assert_eq!(launch.api_base.as_deref(), Some(glued), "dev={dev}");
                assert!(launch.autostart && launch.rune_args.is_empty(), "dev={dev}");
                assert_eq!(
                    api_base(launch.api_base.as_deref(), true),
                    Err(Refused::Glued),
                    "dev={dev}"
                );
            }
            let real = parse_as(&[glued, "--autostart"], false, false);
            assert_eq!(real.api_base, None);
            assert_eq!(real.rune_args.len(), 0);
            let installer = parse_as(&[glued, "--quit-for-update"], false, true);
            assert_eq!(installer.api_base, None, "the installer's call reads no server");
        }
        // The spelled-out form after it is still the flag's value; a glued one after a flag is still refused.
        assert_eq!(
            parse_as(&["--api-base", "http://127.0.0.1:9"], false, true)
                .api_base
                .as_deref(),
            Some("http://127.0.0.1:9")
        );
        let both = parse_as(&["--api-base", "--api-base=http://127.0.0.1:9"], false, true);
        assert_eq!(api_base(both.api_base.as_deref(), true), Err(Refused::Glued));
    }

    /// A running instance keeps the server it started with. A later launch that names one with
    /// `--api-base` is refused (said, exit 1), never handed over: handing it over would bring
    /// that other server's window forward as if it were the one asked for.
    #[test]
    fn a_second_launch_with_api_base_is_refused_never_handed_over() {
        let named = parse_as(&["--api-base", "http://127.0.0.1:9"], false, true);
        assert_eq!(
            plan(&named, Claim::Running, AppIdentity::Test),
            Plan::Hand(Request::ShowOn("http://127.0.0.1:9".to_owned()))
        );
        assert_eq!(after_hand(Delivery::OtherServer), Start::Refuse(Refusal::ServerAlreadyChosen));
        assert!(refusal_is_shown(&named));
        // The first instance starts with it; a later launch without it is handed over as before.
        assert_eq!(plan(&named, Claim::First, AppIdentity::Test), Plan::BeTheApp);
        assert_eq!(
            plan(&parse_as(&[], false, true), Claim::Running, AppIdentity::Test),
            Plan::Hand(Request::Show)
        );
        let words = refusal_message(&Refusal::ServerAlreadyChosen, AppIdentity::Test);
        assert_eq!(
            words,
            "Beebeeb Test is already running, on the server it started with: --api-base cannot change \
             that. Quit Beebeeb Test, then start it again with --api-base."
        );
    }

    /// W20 bug 9: the same `--api-base` as the running instance's must just bring its window back. The launch
    /// is handed over (the running instance compares the server); only a different server is refused.
    #[test]
    fn w20_a_second_launch_with_api_base_is_handed_over_to_be_compared() {
        let named = parse_as(&["--api-base", "http://127.0.0.1:9"], false, true);
        assert!(matches!(plan(&named, Claim::Running, AppIdentity::Test), Plan::Hand(_)));
    }

    #[test]
    fn a_dev_build_reads_the_tooling_flags_and_db() {
        let launch = parse(&["--snap", "out.png", "--db", "a/state.db", "--scale", "2"], true);
        assert!(launch.tooling);
        assert_eq!(launch.db, Some(Ok(PathBuf::from("a/state.db"))));
        assert_eq!(launch.rune_args, ["--snap", "out.png", "--scale", "2"]);
        assert_eq!(plan(&launch, Claim::Running, REAL), Plan::Tooling);
        for bad in [&["--db"][..], &["--db", "--snap"], &["--db", ""]] {
            assert!(matches!(parse(bad, true).db, Some(Err(_))), "{bad:?}");
        }
        // An unknown flag never makes it a renderer.
        let launch = parse(&["--foo", "-x", "--snapshot", "C:\\file.txt"], true);
        assert!(!launch.tooling);
        assert_eq!(plan(&launch, Claim::Running, REAL), Plan::Hand(Request::Show));
    }

    /// P2-5: with a link, no other flag is honoured, in a dev build either.
    #[test]
    fn a_link_launch_honours_no_other_flag() {
        let injected = [
            &[
                "--open-link",
                "beebeeb://open/photos",
                "--snap",
                "C:\\home\\x\\Startup\\a.png",
            ][..],
            &["--snap", "C:\\a.png", "--open-link", "beebeeb://open/photos"],
            &[
                "--open-link",
                "beebeeb://open/photos",
                "--autostart",
                "--quit-for-update",
                "--db",
                "x",
            ],
            &[
                "--db",
                "x",
                "--out",
                "C:\\d",
                "--open-link",
                "beebeeb://open/photos",
                "--html",
                "h",
            ],
        ];
        for args in injected {
            for dev in [false, true] {
                let launch = parse(args, dev);
                assert_eq!(
                    launch,
                    Launch {
                        link: Some("beebeeb://open/photos".into()),
                        ..Launch::default()
                    },
                    "{args:?} dev={dev}"
                );
                assert_eq!(
                    request_for(&launch, REAL),
                    Request::Open("beebeeb://open/photos".into())
                );
            }
        }
        // The flag with nothing after it, or with an oversized link: a link launch of nothing.
        assert_eq!(parse(&["--snap", "x", "--open-link"], true).link, Some(String::new()));
        let long = "x".repeat(deeplink::MAX_LEN + 1);
        assert_eq!(parse(&["--open-link", &long], true).link, Some(String::new()));
        assert_eq!(request_for(&parse(&["--open-link"], false), REAL), Request::Show);
    }

    #[test]
    fn a_bare_link_argument_is_not_a_link_launch() {
        for dev in [false, true] {
            let launch = parse(&["beebeeb://open/photos"], dev);
            assert_eq!(launch.link, None);
            assert_eq!(request_for(&launch, REAL), Request::Show);
        }
    }

    /// P2-4: the installer's flag.
    #[test]
    fn quit_for_update_asks_the_running_instance_and_exits_at_once_without_one() {
        for dev in [false, true] {
            let launch = parse(&["--quit-for-update", "--snap", "x.png", "--db", "y"], dev);
            assert!(launch.quit_for_update && !launch.tooling && launch.db.is_none());
            assert!(launch.rune_args.is_empty());
            assert_eq!(plan(&launch, Claim::Running, REAL), Plan::Hand(Request::QuitForUpdate));
            assert_eq!(plan(&launch, Claim::First, REAL), Plan::ExitQuietly);
            assert_eq!(
                plan(&launch, Claim::Unavailable, REAL),
                Plan::Refuse(Refusal::ChannelUnavailable)
            );
            assert!(!refusal_is_shown(&launch), "the installer reads the exit code");
        }
    }

    /// P2-9: a first instance that does not answer is said, never a silent exit; an
    /// unreachable channel never lets a second full instance run.
    #[test]
    fn a_second_launch_is_handed_over_and_a_silent_first_instance_is_reported() {
        let launch = parse(&["--open-link", "beebeeb://settings/security"], false);
        assert_eq!(
            plan(&launch, Claim::Running, REAL),
            Plan::Hand(Request::Open("beebeeb://settings/security".into()))
        );
        assert_eq!(after_hand(Delivery::Acknowledged), Start::Forwarded);
        assert_eq!(after_hand(Delivery::NoAnswer), Start::Refuse(Refusal::NotAnswering));
        assert_eq!(
            after_hand(Delivery::Unreachable),
            Start::Refuse(Refusal::ChannelUnavailable)
        );
        for launch in [parse(&[], false), parse(&["--autostart"], false)] {
            assert_eq!(
                plan(&launch, Claim::Unavailable, REAL),
                Plan::Refuse(Refusal::ChannelUnavailable),
                "fail closed"
            );
        }
        assert!(refusal_is_shown(&parse(&[], false)));
        let words = refusal_message(&Refusal::NotAnswering, REAL);
        assert!(words.starts_with("Beebeeb is already running, but it is not answering."));
        let words = refusal_message(&Refusal::ChannelUnavailable, AppIdentity::Test);
        assert!(words.starts_with("Beebeeb Test could not check whether it is already running"));
    }

    #[test]
    fn a_profile_held_by_the_old_app_refuses_the_start_and_says_who() {
        assert_eq!(
            start(&parse(&[], false), Some(holder())),
            Start::Refuse(Refusal::HeldBy(holder()))
        );
        assert_eq!(
            start(&parse(&["--autostart"], false), Some(holder())),
            Start::Refuse(Refusal::HeldBy(holder()))
        );
        let message = refusal_message(&Refusal::HeldBy(holder()), REAL);
        assert!(message.starts_with("An earlier version of Beebeeb is already syncing"));
        assert!(message.contains("4242"));
        let by = |agent: &str| {
            refusal_message(
                &Refusal::HeldBy(ProfileHolder {
                    agent: agent.into(),
                    pid: 7,
                }),
                REAL,
            )
        };
        assert!(by("cli").starts_with("The bb command line"));
        assert!(by("x").starts_with("Another Beebeeb program"));
    }

    #[test]
    fn a_forwarded_link_becomes_an_intent_or_only_shows_the_window() {
        assert_eq!(
            forwarded(&deeplink::link("open/photos")),
            Forwarded::Show(Intent::Go(Route::section(Section::Photos)))
        );
        assert_eq!(
            forwarded(&deeplink::link("settings/security")),
            Forwarded::Show(Intent::Settings(SettingsPane::Security))
        );
        assert_eq!(
            forwarded(&deeplink::link("quit")),
            Forwarded::ShowOnly(DeepLinkError::UnknownTarget)
        );
        assert_eq!(
            forwarded("https://example.com/"),
            Forwarded::ShowOnly(DeepLinkError::NotOurScheme)
        );
        assert_eq!(
            forwarded(&"x".repeat(5_000)),
            Forwarded::ShowOnly(DeepLinkError::TooLong)
        );
    }

    // Slice B6: File Explorer's verbs. The running instance's checks are tested in `control.rs`; the Windows half (which
    // paths are read, the registry, the window) in `platform/windows_verbs_tests.rs`.

    const ID: &str = "0b6f3c1e-9a52-4d0e-8f3a-2c1d5e7a9b10";

    fn ask(args: &[&str]) -> ExplorerAsk {
        parse(args, false).explorer.expect("an explorer launch")
    }

    /// A verb launch is the verb and the path after it; nothing else on the command line counts, in any build. A
    /// link's command line that appends the verb flag stays a link launch (the link is read first). Mutant: read the
    /// verb flag before `--open-link` → the link launch carries a verb.
    #[test]
    fn an_explorer_verb_launch_honours_no_other_flag_and_a_link_still_wins() {
        let path = "C:\\Users\\Someone\\Beebeeb\\a.txt";
        for dev in [false, true] {
            let launch = parse(
                &[
                    "--snap",
                    "x.png",
                    "--explorer-verb=share",
                    path,
                    "--autostart",
                    "--quit-for-update",
                    "--db",
                    "y",
                ],
                dev,
            );
            assert_eq!(
                launch,
                Launch {
                    explorer: Some(ExplorerAsk {
                        verb: Some(ExplorerVerb::Share),
                        path: PathBuf::from(path),
                    }),
                    ..Launch::default()
                },
                "dev={dev}"
            );
            let link = parse(
                &["--open-link", "beebeeb://open/photos\"", "--explorer-verb=share", path],
                dev,
            );
            assert_eq!(link.explorer, None, "dev={dev}");
            assert_eq!(link.link.as_deref(), Some("beebeeb://open/photos\""));
        }
        let named = parse_as(
            &["--api-base", "http://127.0.0.1:9", "--explorer-verb=show", path],
            false,
            true,
        );
        assert_eq!(named.api_base, None, "no server is chosen beside a verb");
        assert_eq!(named.explorer.map(|a| a.verb), Some(Some(ExplorerVerb::Show)));
        // Glued only: `--explorer-verb share` is not the flag (and a shipped build ignores it).
        assert_eq!(parse(&["--explorer-verb", "share", path], false), Launch::default());
        // Not one of the four: still a verb launch, of no verb.
        assert_eq!(ask(&["--explorer-verb=delete", path]).verb, None);
    }

    /// Spec rule: the launch Explorer started hands on the verb and the item's id, and nothing of the path: no drive,
    /// no folder, no name. The path is read once, by the platform's reader; another path of the same item sends the
    /// same bytes. Mutant: `explorer_plan` hands on `ask.path` (lossy) as the item → the bytes hold the path.
    #[test]
    fn the_request_carries_no_path() {
        let path = "C:\\Users\\Someone\\Beebeeb\\Contracts 2026\\Offer for J\u{e9}r\u{f4}me.pdf";
        let mut read = Vec::new();
        let planned = explorer_plan(&ask(&["--explorer-verb=share", path]), Claim::Running, |asked| {
            read.push(asked.to_path_buf());
            Some(ID.to_string())
        });
        assert_eq!(read, [PathBuf::from(path)], "read once, by the platform");
        let Plan::Hand(request) = planned.clone() else {
            panic!("handed to the running instance: {planned:?}");
        };
        let wire = request.encode();
        assert_eq!(wire, format!("BBCTL1 explorer share {ID}\n").into_bytes());
        let text = String::from_utf8(wire).expect("ASCII");
        for piece in [
            "C:",
            "\\",
            "Users",
            "Someone",
            "Beebeeb",
            "Contracts",
            "Offer",
            "me.pdf",
            ".pdf",
            "\u{e9}",
        ] {
            assert!(!text.contains(piece), "{piece:?} is not on the wire");
        }
        let elsewhere = explorer_plan(
            &ask(&["--explorer-verb=share", "C:\\Users\\Someone\\Beebeeb\\x.pdf"]),
            Claim::Running,
            |_| Some(ID.to_string()),
        );
        assert_eq!(elsewhere, Plan::Hand(request));
    }

    /// A verb launch that names no item: nothing is handed and nothing starts, whoever serves the channel. A verb that
    /// is not one of the four, or no path, is not even read. With an item: handed to the running instance; with none
    /// running, a plain start (the verb is not carried into it); with a channel that cannot be used, refused as any.
    #[test]
    fn an_explorer_verb_that_names_no_item_starts_and_hands_nothing() {
        let show = ask(&["--explorer-verb=show", "C:\\elsewhere\\a.txt"]);
        for claim in [Claim::Running, Claim::First, Claim::Unavailable] {
            assert_eq!(explorer_plan(&show, claim, |_| None), Plan::ExitQuietly, "{claim:?}");
            for not_an_id in ["", "a b", "C:\\x", "../x"] {
                assert_eq!(
                    explorer_plan(&show, claim, |_| Some(not_an_id.to_string())),
                    Plan::ExitQuietly,
                    "{claim:?} {not_an_id:?}"
                );
            }
        }
        for args in [
            &["--explorer-verb=delete", "C:\\x"][..],
            &["--explorer-verb=", "C:\\x"],
            &["--explorer-verb=Share", "C:\\x"],
            &["--explorer-verb=share"],
        ] {
            let mut read = 0;
            let planned = explorer_plan(&ask(args), Claim::Running, |_| {
                read += 1;
                Some(ID.to_string())
            });
            assert_eq!(planned, Plan::ExitQuietly, "{args:?}");
            assert_eq!(read, 0, "not read: {args:?}");
        }
        assert_eq!(
            explorer_plan(&show, Claim::Running, |_| Some(ID.to_string())),
            Plan::Hand(Request::Explorer {
                verb: ExplorerVerb::Show,
                item: ID.to_string()
            })
        );
        assert_eq!(
            explorer_plan(&show, Claim::First, |_| Some(ID.to_string())),
            Plan::BeTheApp
        );
        assert_eq!(
            explorer_plan(&show, Claim::Unavailable, |_| Some(ID.to_string())),
            Plan::Refuse(Refusal::ChannelUnavailable)
        );
        // `plan` takes the same road; off Windows there is no reader, so it names no item.
        if !cfg!(windows) {
            let launch = parse(&["--explorer-verb=show", "C:\\x"], false);
            assert_eq!(plan(&launch, Claim::Running, REAL), Plan::ExitQuietly);
        }
    }
}
