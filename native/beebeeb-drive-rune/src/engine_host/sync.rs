//! Sync on the native side of the engine handle (contract
//! `docs/superpowers/specs/2026-11-12-native-sync-start-and-sign-out.md`, §4.3, S1): the start worker, one at a
//! time; the words the status line says for the handle's view; the refusal the modal shows; and the two banner
//! fields S1 feeds (offline, the session ended).
//!
//! The UI thread reads only `Engine::view()` here, which never waits: no `gate()`, no `is_syncing()`, no
//! `is_paused()` (each of those takes a lock a start holds while it registers the folder).
//!
//! Never logged or shown: a path. The folder appears by its name only, in the modal (the person's own screen).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use beebeeb_engine::app::{CredentialStores, Engine, LostFolderWord, SyncStartRefused, UnreadableFiles};
use beebeeb_engine::engine_status::{EngineStatusView, State as Reported};
use beebeeb_engine::power::PausedFor;
use beebeeb_engine::signin::gate::GateState as EngineGate;
use beebeeb_engine::sync_view::{Explorer, Start, SyncView};
use beebeeb_engine::transfer_progress::FirstList;

use crate::frames::global::samples::OFFLINE;
use crate::frames::global::source::{GlobalSource, GlobalStatus, ListedAt, Loading, Step};
use crate::frames::global::sync_off::{Refused, SyncOff};
use crate::frames::tray::live::Report;
use crate::shell::tray::{EngineState, TrayInputs};
use crate::ui::status_line as words;

/// At most one `start-sync` worker at a time (contract §4.3). A start asked while one runs is answered by that one:
/// the view says where it got to. The folder's name is kept for the refusal modal.
#[derive(Default)]
pub struct StartWorker {
    busy: Arc<AtomicBool>,
    /// The name of the folder the last start asked for, never its path.
    folder: Arc<Mutex<Option<String>>>,
    /// Run when a worker is done, after its flag is clear: the window looks again.
    ended: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// The start was asked for and waits for the folders picked for Backups: the engine was not asked yet, and nobody turned
/// sync off.
static OPENING: AtomicBool = AtomicBool::new(false);

/// Clears [`OPENING`] however the wait ends.
struct Opening;

impl Drop for Opening {
    fn drop(&mut self) {
        OPENING.store(false, Ordering::SeqCst);
    }
}

/// Clears the worker's flag however the worker ends (a panic included), then says that it is done.
struct Done {
    busy: Arc<AtomicBool>,
    ended: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Drop for Done {
    fn drop(&mut self) {
        self.busy.store(false, Ordering::SeqCst);
        if let Some(ended) = &self.ended {
            ended();
        }
    }
}

impl StartWorker {
    /// A worker that runs `ended` each time it is done.
    pub fn telling(ended: impl Fn() + Send + Sync + 'static) -> Self {
        Self { ended: Some(Arc::new(ended)), ..Self::default() }
    }

    /// Runs `start` on a `start-sync` thread, unless a start runs: `Ok(true)` when this call started one,
    /// `Ok(false)` when the running one answers it.
    pub fn ask(&self, start: impl FnOnce() + Send + 'static) -> Result<bool, std::io::Error> {
        if self.busy.swap(true, Ordering::SeqCst) {
            return Ok(false);
        }
        let done = Done { busy: self.busy.clone(), ended: self.ended.clone() };
        // Only a Mac waits before the engine is asked. The flag is the process's, so a test never sets it.
        let opening = cfg!(all(target_os = "macos", not(test))).then(|| {
            OPENING.store(true, Ordering::SeqCst);
            Opening
        });
        std::thread::Builder::new()
            .name("start-sync".into())
            .spawn(move || {
                // `_opening` goes first: the look `Done` asks for reads its flag cleared.
                let _done = done;
                let _opening = opening;
                // The folders picked for Backups, opened beside the app's start: sync reads one only once they are.
                #[cfg(target_os = "macos")]
                crate::shell::platform::macos_panels::backup_folders_are_open();
                start();
            })
            .map(|_| true)
    }

    /// Whether a `start-sync` worker runs now.
    pub fn busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    /// The folder's name for the start worker to keep.
    pub fn folder(&self) -> Arc<Mutex<Option<String>>> {
        self.folder.clone()
    }

    /// The name of the folder the last start asked for.
    pub fn folder_name(&self) -> Option<String> {
        self.folder.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// May sync be asked to start under this gate? Sync is the app's work, not a person's action: it starts behind a
/// locked screen too (core's lock contract, section 1: "the stored key is loaded, sync starts, the app window
/// opens screen-locked"). A closed vault, a session without its key and no session have no key: nothing starts.
pub fn may_start(gate: EngineGate) -> bool {
    matches!(gate, EngineGate::Ready | EngineGate::ScreenLocked)
}

/// Start sync and keep the folder's name for the modal: [`super::setup::start_now`] on the real engine (the
/// folder the settings name, else the one the first run chose, else the identity's suggestion; none while a
/// first run still has to ask). Blocks: a `start-sync` worker's.
pub fn start_sync_now<C: CredentialStores>(
    engine: &Engine<C>,
    folder: &Mutex<Option<String>>,
    first_run: &super::setup::FirstRun,
) {
    super::setup::start_now(engine, folder, first_run);
}

/// The status line's word for the view (DW-0401's `.mk-foot`); `None` while the window shows no Files (signed out,
/// locked, the phrase). Never "Up to date", "Syncing" or "Paused" without a running engine (invariant I12), and "Up
/// to date" only after the running engine finished a check that reached Beebeeb (DW-1212: never a guess).
pub fn sync_word(view: &SyncView) -> Option<&'static str> {
    word_of(view, OPENING.load(Ordering::SeqCst))
}

/// [`sync_word`], with whether a start waits for the folders picked for Backups ([`OPENING`]).
fn word_of(view: &SyncView, is_opening: bool) -> Option<&'static str> {
    if view.gate != EngineGate::Ready {
        return None;
    }
    if view.session_ended {
        return Some(words::SIGN_IN_AGAIN);
    }
    Some(match view.start {
        Start::NotAsked if is_opening => words::STARTING,
        Start::NotAsked | Start::Refused(_) => words::SYNC_IS_OFF,
        Start::Starting => words::STARTING,
        Start::Running if view.paused => words::PAUSED,
        Start::Running => {
            // One rule with the flyout and the b (`tray::report_of_parts`): the same report gives the same answer.
            let report = super::tray::report_of_parts(
                view.reported.map_or("", Reported::as_str),
                view.reported_reason,
                view.last_check_at,
            );
            match report {
                Report::Syncing => words::SYNCING,
                // As This PC's line says it while its list of what did not sync has one.
                Report::Idle if view.not_synced > 0 => words::SOME_NOT_SYNCED,
                Report::Idle => words::UP_TO_DATE,
                Report::Offline | Report::ServerError => OFFLINE,
                Report::Failed => words::SYNC_STOPPED,
                // The engine's own hold while the system saves its battery or the connection is metered, in its
                // words: no Resume beside them.
                Report::Metered => PausedFor::Metered.words(),
                Report::Saver => PausedFor::BatterySaver.words(),
                Report::Unknown | Report::Starting | Report::Quiet => words::CHECKING,
            }
        }
    })
}

/// The Sync page's words for the view: [`sync_word`], and under "Up to date" the newest change ("Up to date · last
/// change 2 min ago", as the tray words it: `frames::tray::live::last_change`). The page splits it at " · ". No change
/// yet (`last_change` is `None`): the bare word, and the card centres its title.
pub fn sync_line(view: &SyncView, last_change: Option<i64>, now: chrono::DateTime<chrono::Local>) -> String {
    let word = sync_word(view).unwrap_or("");
    match last_change {
        Some(at) if word == words::UP_TO_DATE => format!(
            "{word} \u{b7} last change {}",
            crate::frames::tray::live::last_change(at, now)
        ),
        _ => word.to_string(),
    }
}

/// The b's inputs for the handle's view and the engine's last report (`LiveEngine::status_view`, the flyout reads the
/// same): not running is the b's "not syncing" (a refused start included); running, before a finished check, its
/// "checking"; "up to date" only after the engine reported a finished check.
pub fn tray_inputs_of(sync: &SyncView, status: &EngineStatusView) -> TrayInputs {
    let gate = sync.gate;
    let session_expired = gate != EngineGate::SignedOut && sync.session_ended;
    let running = sync.start == Start::Running;
    let engine = match super::tray::engine_state(status) {
        _ if !running => EngineState::NotRunning,
        // Something of this PC is not in the account and not on its way; the rest syncs.
        EngineState::Idle if sync.not_synced > 0 => EngineState::SomeNotSynced,
        engine => engine,
    };
    TrayInputs {
        signed_in: gate != EngineGate::SignedOut && !session_expired,
        session_expired,
        locked: matches!(gate, EngineGate::Locked | EngineGate::ScreenLocked),
        paused: sync.paused,
        explorer_ready: running && sync.explorer == Explorer::Added,
        engine,
        files_remaining: status
            .files_remaining
            .filter(|_| running && !sync.paused && status.is_syncing()),
        last_check: status.last_tick_ok_at.filter(|_| running),
        changes: status.changes.filter(|_| running),
        server_answers: sync.server_answers,
        ..TrayInputs::default()
    }
}

/// The refused attempt the modal shows (Q3), with the folder's name: while the view says the last start refused.
pub fn sync_refusal(view: &SyncView, folder: Option<String>) -> Option<SyncOff> {
    let Start::Refused(kind) = view.start else {
        return None;
    };
    Some(SyncOff {
        attempt: view.attempt,
        kind: refused_of(kind),
        folder,
        in_place: None,
        unreadable: UnreadableFiles::default(),
    })
}

/// The attempt number of the card that says what was kept from a lost folder: no start's.
const KEPT_NOTICE: u64 = u64::MAX;

/// M11: what `word` adds to the modal: the card that says what was kept (whatever the view says: the start that
/// follows has its own turn), or, while the folder is still gone, that its changes could not be kept. On a Mac also, when
/// the question about another account's changes opens again, that they could not be kept, or which files can't be read.
pub fn with_lost_folder_word(refusal: Option<SyncOff>, word: Option<LostFolderWord>) -> Option<SyncOff> {
    match word {
        Some(LostFolderWord::Kept(kept)) => Some(SyncOff {
            attempt: KEPT_NOTICE,
            kind: Refused::LostFolderKept {
                files: kept.files,
                others: kept.others,
                sealed: kept.sealed,
                damaged: kept.damaged,
                in_place: kept.in_place,
                of_another_account: kept.of_another_account,
            },
            // The dated folder is in a folder whose name a person can look for.
            folder: kept
                .folder
                .as_deref()
                .and_then(std::path::Path::parent)
                .and_then(std::path::Path::file_name)
                .map(|name| name.to_string_lossy().into_owned()),
            in_place: kept
                .in_place_folder
                .as_deref()
                .and_then(std::path::Path::file_name)
                .map(|name| name.to_string_lossy().into_owned()),
            unreadable: UnreadableFiles::default(),
        }),
        Some(LostFolderWord::NotKept) => refusal.map(|off| match off.kind {
            Refused::FolderMissing => SyncOff {
                kind: Refused::LostFolderNotKept,
                ..off
            },
            Refused::LeftoverFilesOfAnotherAccount if cfg!(target_os = "macos") => SyncOff {
                kind: Refused::OtherAccountsChangesNotKept,
                ..off
            },
            _ => off,
        }),
        Some(LostFolderWord::Unreadable(files)) => refusal.map(|off| match off.kind {
            Refused::LeftoverFilesOfAnotherAccount if cfg!(target_os = "macos") => SyncOff {
                kind: Refused::OtherAccountsFilesUnreadable,
                unreadable: files,
                ..off
            },
            _ => off,
        }),
        None => refusal,
    }
}

/// The attempt number of the card about files macOS kept: no start's.
const FINDER_KEPT_NOTICE: u64 = u64::MAX - 1;

/// What `folder`, where macOS kept files when the Finder location went, adds to the modal: its card, unless a lost
/// folder's or another account's changes are told first.
pub fn with_finders_folder(off: Option<SyncOff>, folder: Option<String>) -> Option<SyncOff> {
    let Some(folder) = folder.filter(|_| !off.as_ref().is_some_and(|off| off.kind.is_a_word())) else {
        return off;
    };
    Some(SyncOff {
        attempt: FINDER_KEPT_NOTICE,
        kind: Refused::KeptByFinder,
        folder: std::path::Path::new(&folder)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
        in_place: None,
        unreadable: UnreadableFiles::default(),
    })
}

/// The engine's refusal in the modal's terms, one for one.
pub fn refused_of(kind: SyncStartRefused) -> Refused {
    match kind {
        SyncStartRefused::FolderOfAnotherProvider => Refused::FolderOfAnotherProvider,
        SyncStartRefused::FolderUnreadable => Refused::FolderUnreadable,
        SyncStartRefused::FolderMissing => Refused::FolderMissing,
        SyncStartRefused::RegistrationFailed { code } => Refused::RegistrationFailed { code },
        SyncStartRefused::OtherAccountsData => Refused::OtherAccountsData,
        SyncStartRefused::UnsentFileOfAnotherAccount => Refused::UnsentFileOfAnotherAccount,
        SyncStartRefused::LeftoverFilesOfAnotherAccount => Refused::LeftoverFilesOfAnotherAccount,
        SyncStartRefused::FilesFoundInFolder => Refused::FilesFoundInFolder,
        SyncStartRefused::IdentityUnknown => Refused::IdentityUnknown,
        SyncStartRefused::StopUnconfirmed => Refused::StopUnconfirmed,
        SyncStartRefused::StopFinishing => Refused::StopFinishing,
        SyncStartRefused::StateInUse => Refused::StateInUse,
        SyncStartRefused::Other => Refused::Other,
    }
}

/// The global banner's source on the real engine (S1 feeds two fields: the session ended, DW-0105; offline,
/// DW-0101). Reads the view only.
pub struct EngineGlobalSource<C: CredentialStores> {
    engine: Arc<Engine<C>>,
    /// The Finder prompt's last look (`finder_prompt`): a change of it is written once.
    finder: super::finder_prompt::Watch,
}

impl<C: CredentialStores> EngineGlobalSource<C> {
    pub fn new(engine: Arc<Engine<C>>) -> Self {
        Self {
            engine,
            finder: super::finder_prompt::Watch::default(),
        }
    }
}

impl<C: CredentialStores> GlobalSource for EngineGlobalSource<C> {
    fn status(&self) -> GlobalStatus {
        let view = self.engine.view();
        // w31: the view, and the two in-memory reads of the first file list (the board's); none of them waits.
        let mut status = global_status_with(
            &view,
            self.engine.first_list(),
            self.engine.first_listing(),
            chrono::Local::now(),
        );
        if view.gate == EngineGate::Ready && view.start == Start::Running && !view.session_ended {
            status.backup_unanswered = beebeeb_engine::backup::unanswered_folders();
        }
        // macOS: Beebeeb turned off in Finder, from the reconciler's own published view (read without waiting). The
        // window shows Files only while the gate is Ready; the prompt follows it, and the engine's rings of the
        // reconciler's publishes make the window read this again (`shell::redraw`).
        status.finder_off = self.finder.read(view.gate == EngineGate::Ready);
        status
    }

    /// What the engine says now: a check happens on its own ticks, never from the window's thread.
    fn check_connection(&mut self) -> bool {
        !self.engine.view().offline
    }

    /// w31: Try again on a file list that could not be loaded: the running engine pulls now. Never waits.
    /// Fix-all 2 (04-first-sync): the wait a failed first list left is lifted first, so the pull is a request to
    /// Beebeeb (the Files window's banner, the Files list's error and Photos' empty state all come here).
    fn retry_list(&mut self) {
        self.engine.retry_first_list();
    }

    /// The plan question of this session (the No plan gate), on a worker.
    fn ask_again(&mut self) -> bool {
        if !self.engine.plan_unreached() {
            return false;
        }
        let engine = self.engine.clone();
        std::thread::Builder::new()
            .name("plan-again".into())
            .spawn(move || {
                engine.ask_plan_again();
            })
            .is_ok()
    }
}

/// The banner's two fields for `view`. Offline only while an engine runs and said so, with the time of its last
/// finished check ("This list is from today at 09:12"); before its first one the status line says it alone.
#[cfg(any(test, windows))]
#[cfg_attr(not(test), allow(dead_code))] // no caller outside the tests yet
pub fn global_status(view: &SyncView, now: chrono::DateTime<chrono::Local>) -> GlobalStatus {
    global_status_with(view, FirstList::Here, None, now)
}

/// [`global_status`], and what the engine says of the account's first file list on this PC (w31; the Windows test machine,
/// 2026-11-20: the first sign-in showed the sync folder's own folders and no file for minutes, as a finished list).
/// While an engine runs and the list never arrived:
/// - awaited: `loading` (the Files list's card and strip, Photos' "Getting your photos ready"), with the count once
///   the engine ingests the list (`listing`: listed, total), and a total of 0 before that;
/// - the last try failed: `list_failed` (the banner with Try again), and no `loading`.
///
/// Not while sync is paused (nothing is on its way), and never without a running engine.
pub fn global_status_with(
    view: &SyncView,
    first_list: FirstList,
    listing: Option<(u64, u64)>,
    now: chrono::DateTime<chrono::Local>,
) -> GlobalStatus {
    let ready = view.gate == EngineGate::Ready;
    let running = ready && view.start == Start::Running;
    let getting = running && !view.paused && !view.session_ended;
    let (listed, total) = listing.unwrap_or((0, 0));
    GlobalStatus {
        signed_out: ready && view.session_ended,
        offline: (running && view.offline)
            .then_some(view.last_check_at)
            .flatten()
            .and_then(|at| listed_at(at, now)),
        loading: (getting && first_list == FirstList::Awaited).then_some(Loading {
            listed,
            total,
            left: None,
            file_list: Step::InProgress,
            thumbnails: Step::WaitingForFileList,
        }),
        paused: running && view.paused && !view.session_ended,
        list_failed: getting && first_list == FirstList::Failed,
        ..GlobalStatus::default()
    }
}

/// "today" / "yesterday" / "12 Oct", and the 24-hour time, in this PC's time zone.
fn listed_at(at: i64, now: chrono::DateTime<chrono::Local>) -> Option<ListedAt> {
    use chrono::TimeZone;
    let then = chrono::Local.timestamp_opt(at, 0).single()?;
    let day = match (now.date_naive() - then.date_naive()).num_days() {
        0 => "today".to_string(),
        1 => "yesterday".to_string(),
        _ => then.format("%-d %b").to_string(),
    };
    Some(ListedAt {
        day,
        time: then.format("%H:%M").to_string(),
    })
}

#[cfg(test)]
#[path = "sync_tests.rs"]
pub(crate) mod tests;
