//! S1's native tests of the sync start (contract `docs/superpowers/specs/2026-11-12-native-sync-start-and-sign-out.md`,
//! §8 S1): the words for the view, one start worker at a time, a refusal on the b and the status line, and the reads
//! on the UI thread. No engine is started here: the view is written by hand, the way the handle writes it.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use beebeeb_engine::app::SyncStartRefused;
use beebeeb_engine::engine_status::{EngineStatusView, State as Reported};
use beebeeb_engine::signin::gate::GateState as EngineGate;
use beebeeb_engine::sync_view::{Explorer, Start, SyncView};

use super::*;
use crate::shell::tray::{EngineState, tray_model};
use crate::ui::status_line as words;

const KINDS: [SyncStartRefused; 13] = [
    SyncStartRefused::FolderOfAnotherProvider,
    SyncStartRefused::FolderUnreadable,
    SyncStartRefused::FolderMissing,
    SyncStartRefused::RegistrationFailed { code: Some(5) },
    SyncStartRefused::OtherAccountsData,
    SyncStartRefused::UnsentFileOfAnotherAccount,
    SyncStartRefused::LeftoverFilesOfAnotherAccount,
    SyncStartRefused::FilesFoundInFolder,
    SyncStartRefused::IdentityUnknown,
    SyncStartRefused::StopUnconfirmed,
    SyncStartRefused::StopFinishing,
    SyncStartRefused::StateInUse,
    SyncStartRefused::Other,
];

fn ready(start: Start) -> SyncView {
    SyncView {
        plan_pending: false,
        gate: EngineGate::Ready,
        start,
        attempt: 1,
        ..SyncView::default()
    }
}

/// Every view in which no engine runs: never started, starting, and each refusal; each paused or not, and each with
/// a finished check and the engine's "idle" still in the view (what tempts an "Up to date").
fn without_an_engine() -> Vec<SyncView> {
    let mut starts = vec![Start::NotAsked, Start::Starting];
    starts.extend(KINDS.map(Start::Refused));
    let mut views = Vec::new();
    for start in starts {
        for paused in [false, true] {
            views.push(SyncView {
                paused,
                reported: Some(Reported::Idle),
                last_check_at: Some(1_794_000_000),
                explorer: Explorer::Added,
                ..ready(start)
            });
        }
    }
    views
}

/// A start that waits for the folders picked for Backups says "Starting" while the engine was not asked. A refusal says
/// "Sync is off" with or without the wait, and a closed gate says nothing.
#[test]
fn a_start_that_waits_for_the_folders_says_starting() {
    assert_eq!(word_of(&ready(Start::NotAsked), true), Some(words::STARTING));
    assert_eq!(word_of(&ready(Start::NotAsked), false), Some(words::SYNC_IS_OFF));
    for is_opening in [false, true] {
        for kind in KINDS {
            assert_eq!(
                word_of(&ready(Start::Refused(kind)), is_opening),
                Some(words::SYNC_IS_OFF)
            );
        }
        for gate in [
            EngineGate::SignedOut,
            EngineGate::NeedsRecoveryPhrase,
            EngineGate::Locked,
        ] {
            let closed = SyncView {
                gate,
                ..ready(Start::NotAsked)
            };
            assert_eq!(word_of(&closed, is_opening), None);
        }
    }
}

/// Invariant I12: without a running engine the status line never says "Up to date", "Syncing" or "Paused" (nor any
/// other word of a running one): "Sync is off", or "Starting…" while a start runs. Signed out, it says nothing.
#[test]
fn the_status_is_never_up_to_date_without_an_engine() {
    let running_words = [
        words::UP_TO_DATE,
        words::SYNCING,
        words::PAUSED,
        words::CHECKING,
        words::SYNC_STOPPED,
        words::SOME_NOT_SYNCED,
        OFFLINE,
        beebeeb_engine::power::PausedFor::Metered.words(),
        beebeeb_engine::power::PausedFor::BatterySaver.words(),
    ];
    let views = without_an_engine();
    assert_eq!(views.len(), 2 * (2 + KINDS.len()));
    for view in &views {
        let word = sync_word(view).expect("signed in and unlocked: the line says something");
        assert!(!running_words.contains(&word), "{:?} says {word}", view.start);
        let expected = if view.start == Start::Starting {
            words::STARTING
        } else {
            words::SYNC_IS_OFF
        };
        assert_eq!(word, expected, "{:?}", view.start);
    }
    for gate in [
        EngineGate::SignedOut,
        EngineGate::NeedsRecoveryPhrase,
        EngineGate::Locked,
    ] {
        assert_eq!(
            sync_word(&SyncView {
                gate,
                ..ready(Start::Running)
            }),
            None
        );
    }
    // A running engine says what it last reported, and "Up to date" only after a finished check.
    let running = |reported: Option<Reported>, reason: Option<&'static str>, checked: bool| SyncView {
        reported,
        reported_reason: reason,
        last_check_at: checked.then_some(1_794_000_000),
        ..ready(Start::Running)
    };
    assert_eq!(sync_word(&running(Some(Reported::Idle), None, true)), Some(words::UP_TO_DATE));
    assert_eq!(sync_word(&running(Some(Reported::Idle), None, false)), Some(words::CHECKING));
    assert_eq!(sync_word(&running(None, None, false)), Some(words::CHECKING));
    assert_eq!(
        sync_word(&running(Some(Reported::Running), None, false)),
        Some(words::CHECKING)
    );
    assert_eq!(sync_word(&running(Some(Reported::Syncing), None, true)), Some(words::SYNCING));
    assert_eq!(sync_word(&running(Some(Reported::Offline), None, true)), Some(OFFLINE));
    assert_eq!(
        sync_word(&running(
            Some(Reported::Error),
            Some(beebeeb_engine::engine_status::REASON_ENGINE_ERROR),
            true
        )),
        Some(words::SYNC_STOPPED)
    );
    assert_eq!(
        sync_word(&running(
            Some(Reported::Error),
            Some(beebeeb_engine::engine_status::REASON_AUTH),
            true
        )),
        Some(words::CHECKING)
    );
    // A server that answers 502 (and any other error that is not a stopped engine) is a missing connection.
    assert_eq!(
        sync_word(&running(Some(Reported::Error), Some("http_5xx"), true)),
        Some(OFFLINE)
    );
    assert_eq!(
        sync_word(&running(Some(Reported::Error), None, true)),
        Some(OFFLINE)
    );
    // The engine's own holds, in its words: no Resume beside them.
    assert_eq!(
        sync_word(&running(
            Some(Reported::Paused),
            Some(beebeeb_engine::power::PausedFor::Metered.code()),
            true
        )),
        Some(beebeeb_engine::power::PausedFor::Metered.words())
    );
    assert_eq!(
        sync_word(&running(
            Some(Reported::Paused),
            Some(beebeeb_engine::power::PausedFor::BatterySaver.code()),
            true
        )),
        Some(beebeeb_engine::power::PausedFor::BatterySaver.words())
    );
    assert_eq!(
        sync_word(&running(Some(Reported::Paused), None, true)),
        Some(words::CHECKING)
    );
    assert_eq!(
        sync_word(&running(Some(Reported::Stopped), None, true)),
        Some(words::CHECKING)
    );
    let one_left = SyncView {
        not_synced: 1,
        ..running(Some(Reported::Idle), None, true)
    };
    assert_eq!(sync_word(&one_left), Some(words::SOME_NOT_SYNCED));
    let paused = SyncView {
        paused: true,
        ..running(Some(Reported::Idle), None, true)
    };
    assert_eq!(sync_word(&paused), Some(words::PAUSED));
    let ended = SyncView {
        session_ended: true,
        ..running(Some(Reported::Idle), None, true)
    };
    assert_eq!(sync_word(&ended), Some(words::SIGN_IN_AGAIN));
}

/// The status line says what is so, as the flyout does, for a server that answers 502, a missing connection,
/// an engine that stopped, a metered connection and battery saver. A hold shows its own words and no Resume.
#[test]
fn the_status_line_says_the_flyouts_words_for_an_offline_server_a_stop_and_a_hold() {
    use beebeeb_engine::power::PausedFor;
    let reported = |state: Reported, reason: Option<&'static str>| SyncView {
        reported: Some(state),
        reported_reason: reason,
        last_check_at: Some(1_794_000_000),
        ..ready(Start::Running)
    };
    let cases: [(SyncView, &str, Option<&str>); 5] = [
        // A 502 the server answered.
        (
            reported(Reported::Error, Some("http_5xx")),
            OFFLINE,
            None,
        ),
        // No connection at all.
        (reported(Reported::Offline, None), OFFLINE, None),
        // The engine itself stopped.
        (
            reported(Reported::Error, Some(beebeeb_engine::engine_status::REASON_ENGINE_ERROR)),
            words::SYNC_STOPPED,
            None,
        ),
        // The engine holds sync on a metered connection: its own words, no Resume.
        (
            reported(Reported::Paused, Some(PausedFor::Metered.code())),
            PausedFor::Metered.words(),
            None,
        ),
        // The engine holds sync while the system saves its battery: its own words, no Resume.
        (
            reported(Reported::Paused, Some(PausedFor::BatterySaver.code())),
            PausedFor::BatterySaver.words(),
            None,
        ),
    ];
    for (view, word, resume) in cases {
        assert_eq!(sync_word(&view), Some(word));
        assert_ne!(word, words::PAUSED, "a hold is not the person's pause");
        assert_eq!(resume, None, "no Resume beside {word}");
    }
}

/// Ten asks in a row while a start runs make one start; once it is done, the next ask makes the next.
#[test]
fn one_start_worker_at_a_time() {
    let worker = StartWorker::default();
    let starts = Arc::new(AtomicU32::new(0));
    let (release, released) = mpsc::channel::<()>();
    let released = Arc::new(std::sync::Mutex::new(released));
    let (finished, done) = mpsc::channel::<()>();
    let mut began = 0;
    for _ in 0..10 {
        let (starts, released, finished) = (starts.clone(), released.clone(), finished.clone());
        let asked = worker
            .ask(move || {
                starts.fetch_add(1, Ordering::SeqCst);
                let _ = released.lock().unwrap().recv_timeout(Duration::from_secs(5));
                let _ = finished.send(());
            })
            .expect("a thread");
        began += u32::from(asked);
    }
    assert_eq!(began, 1, "one ask of ten started a worker");
    release.send(()).unwrap();
    done.recv_timeout(Duration::from_secs(5)).expect("the worker ends");
    // The flag clears when the worker's thread ends, a moment after its last line.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let next = loop {
        let starts = starts.clone();
        let start = move || {
            starts.fetch_add(1, Ordering::SeqCst);
        };
        if worker.ask(start).unwrap() {
            break true;
        }
        if std::time::Instant::now() > deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(next, "a start after the first one ended makes a worker");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while starts.load(Ordering::SeqCst) < 2 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(starts.load(Ordering::SeqCst), 2, "1 start per worker, 2 workers");
}

/// A refused start reaches the b (not syncing, never "Up to date", no File Explorer entry to open) and the status
/// line ("Sync is off"), for every kind; the modal gets the kind, the attempt and the folder's name.
#[test]
fn a_refusal_reaches_the_tray_and_the_status_line() {
    let reported = EngineStatusView::default();
    for kind in KINDS {
        let view = SyncView {
            explorer: Explorer::Added,
            ..ready(Start::Refused(kind))
        };
        let inputs = tray_inputs_of(&view, &reported);
        assert_eq!(inputs.engine, EngineState::NotRunning, "{kind:?}");
        assert!(
            !inputs.explorer_ready,
            "{kind:?}: no engine, nothing to open in File Explorer"
        );
        assert!(inputs.signed_in && !inputs.paused);
        let label = tray_model(&inputs).label;
        assert!(!label.contains("Up to date"), "{kind:?}: {label}");
        assert_eq!(sync_word(&view), Some(words::SYNC_IS_OFF));
        let refusal = sync_refusal(&view, Some("Beebeeb Test".into())).expect("the modal's refusal");
        assert_eq!((refusal.attempt, refusal.kind), (1, refused_of(kind)));
        assert_eq!(refusal.folder.as_deref(), Some("Beebeeb Test"));
    }
    assert_eq!(
        sync_refusal(&ready(Start::Running), None),
        None,
        "no refusal while sync runs"
    );
    // Running, with the Explorer entry: the b may open File Explorer.
    let running = SyncView {
        explorer: Explorer::Added,
        ..ready(Start::Running)
    };
    assert!(tray_inputs_of(&running, &reported).explorer_ready);
}

/// The reads the UI thread makes on every frame go to the view only: no `engine.gate()` (it can read the credential
/// store), no `is_syncing()` or `is_paused()` (the first waits for the engine slot, which a start holds while it
/// registers the folder).
#[test]
fn the_ui_thread_reads_the_view_only() {
    let read = |file: &str| {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(file);
        std::fs::read_to_string(path).unwrap().replace("\r\n", "\n")
    };
    let body = |source: &str, from: &str| -> String {
        let start = source.find(from).unwrap_or_else(|| panic!("no {from}"));
        let end = source[start..]
            .find("\n    }\n")
            .unwrap_or_else(|| panic!("{from} does not close"));
        source[start..start + end].to_string()
    };
    let host = read("engine_host/mod.rs");
    let tray = read("engine_host/tray.rs");
    let reads = [
        body(&host, "    fn session(&self) -> Session {"),
        body(&host, "    fn tray_inputs(&self) -> TrayInputs {"),
        body(&host, "    fn start_sync(&self) -> Result<(), actions::ActionError> {"),
        body(&read("engine_host/signin.rs"), "    fn gate(&self) -> GateState {"),
        body(&host, "    fn sync_state(&self) -> Option<String> {"),
        body(&host, "    fn can_add(&self, folder: Option<&str>) -> bool {"),
        body(&tray, "    pub fn facts(&self) -> Facts {"),
    ];
    for read in &reads {
        for waits in ["engine.gate()", ".is_syncing()", ".is_paused()"] {
            assert!(!read.contains(waits), "a UI-thread read calls {waits}:\n{read}");
        }
        assert!(read.contains(".view()"), "it reads the view:\n{read}");
    }
}

fn source(file: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(file);
    std::fs::read_to_string(path).unwrap().replace("\r\n", "\n")
}

/// Invariant I1: no launch argument can carry a secret. Every flag the launch parser (and the app's own autostart
/// entry) knows is listed in its source; none names a phrase, a password, a code, a key or a token, so none of those
/// is ever read from argv (where any program of the same user can see it).
#[test]
fn no_launch_argument_can_carry_a_secret() {
    let mut flags = Vec::new();
    for file in ["shell/instance.rs", "shell/autostart.rs"] {
        let text = source(file);
        for literal in text.split('"').skip(1).step_by(2) {
            if literal.starts_with("--") && literal.len() > 2 {
                flags.push(literal.to_string());
            }
        }
    }
    assert!(
        flags.len() >= 25,
        "the parser's flags were found ({} of them): {flags:?}",
        flags.len()
    );
    assert!(flags.iter().any(|flag| flag == "--api-base") && flags.iter().any(|flag| flag == "--autostart"));
    for flag in &flags {
        for secret in [
            "phrase",
            "password",
            "passphrase",
            "words",
            "code",
            "key",
            "token",
            "secret",
            "otp",
        ] {
            assert!(!flag.contains(secret), "the launch flag {flag} would carry a {secret}");
        }
    }
}

/// Invariant I13: in `open()`, the test build's server binding (PR #335) runs before the engine handle exists, and
/// nothing before it opens `state.db` or reads a credential entry's value (the binding counts the entries only).
#[test]
fn nothing_reads_local_state_before_the_server_binding() {
    let open = source("engine_host/open.rs");
    let from = open.find("pub fn open<C: CredentialStores>(").expect("open()");
    let body = &open[from..from + open[from..].find("\n}\n").expect("open() closes")];
    let bind = body
        .find("bind_to_server(&state_dir, entries, api_base)?;")
        .expect("the binding");
    let engine = body.find("Engine::open(").expect("the handle");
    let restore = body.find(".restore()").expect("the stored session read");
    assert!(
        bind < engine && engine < restore,
        "binding, then the handle, then the stored session"
    );
    let before = &body[..bind];
    for reads in [
        "StateDb",
        "state_db",
        "load_session_token",
        "load_wrapped_master_key",
        "load_account_email",
        "session_token(",
        "restore(",
    ] {
        assert!(!before.contains(reads), "open() reads {reads} before the binding");
    }
    let from = open.find("pub fn stored_account_entries<").expect("the entries' count");
    let entries = &open[from..from + open[from..].find("\n}\n").unwrap()];
    assert!(entries.contains("holds_session_token()"), "{entries}");
    assert!(!entries.contains("load_"), "the count reads a value:\n{entries}");
}

/// Sync starts with the keys in memory, a locked screen included, and under no other gate.
#[test]
fn sync_may_start_behind_a_locked_screen_and_never_without_the_keys() {
    let may: Vec<EngineGate> = [
        EngineGate::Ready,
        EngineGate::ScreenLocked,
        EngineGate::Locked,
        EngineGate::SignedOut,
        EngineGate::NeedsRecoveryPhrase,
        EngineGate::NoPlan,
        EngineGate::KeyStoreUnavailable,
    ]
    .into_iter()
    .filter(|gate| may_start(*gate))
    .collect();
    assert_eq!(may, [EngineGate::Ready, EngineGate::ScreenLocked]);
}

/// B-R6: the session watcher starts once, where the real app opens its engine, and no test helper starts it:
/// the tests open engines through `engine_host::open::open` and some end a session on purpose.
#[test]
fn the_session_watcher_starts_once_where_the_real_app_opens_its_engine() {
    let shell = source("shell/mod.rs");
    assert_eq!(shell.matches("watch_session()").count(), 1, "shell/mod.rs");
    let at = shell.find("fn open_engine(").expect("open_engine");
    let end = shell[at..].find("\n}\n").expect("end of open_engine") + at;
    assert!(shell[at..end].contains("watch_session()"), "inside open_engine's body");
    assert_eq!(
        source("engine_host/open.rs").matches("watch_session").count(),
        0,
        "open.rs"
    );
}

/// w31 (the Windows test machine, 2026-11-20): the first sign-in on a PC. Until the account's file list arrived the local state
/// holds the sync folder's own folders and no file; the window showed that as a finished list for minutes. While an
/// engine runs and the list is awaited the status says loading (no count before the size is known, then the count);
/// a try that failed is said as failed; and nothing of it without a running engine, while paused, or once it is here.
#[test]
fn w31_before_the_first_file_list_the_status_says_loading_or_failed_never_nothing() {
    use beebeeb_engine::transfer_progress::FirstList;
    let now = chrono::Local::now();
    let running = ready(Start::Running);

    let awaited = global_status_with(&running, FirstList::Awaited, None, now);
    let loading = awaited.loading.expect("the first list is on its way: loading");
    assert_eq!((loading.listed, loading.total), (0, 0));
    assert!(!awaited.list_failed);

    let ingesting = global_status_with(&running, FirstList::Awaited, Some((18_240, 40_112)), now);
    let loading = ingesting.loading.expect("still loading while it is ingested");
    assert_eq!((loading.listed, loading.total), (18_240, 40_112));

    let failed = global_status_with(&running, FirstList::Failed, None, now);
    assert!(failed.list_failed, "a failed first list is said");
    assert_eq!(failed.loading, None);

    // The list is here: a later snapshot's ingest is no first load.
    let here = global_status_with(&running, FirstList::Here, Some((1, 2)), now);
    assert_eq!((here.loading, here.list_failed), (None, false));
    assert_eq!(global_status(&running, now), global_status_with(&running, FirstList::Here, None, now));

    // Nothing is on its way while sync is paused, and never without a running engine.
    let paused = SyncView { paused: true, ..running };
    for first in [FirstList::Awaited, FirstList::Failed] {
        let status = global_status_with(&paused, first, None, now);
        assert_eq!((status.loading, status.list_failed), (None, false), "paused, {first:?}");
        for view in without_an_engine() {
            let status = global_status_with(&view, first, None, now);
            assert_eq!((status.loading, status.list_failed), (None, false), "{view:?}, {first:?}");
        }
    }
}

/// What the engine's own tracker says for a first list that did not come: the failed tick (the server answered 500),
/// the ticks a wait held (they made no request; one more inside the same wait). Each as the engine's report the window
/// reads (`ViewHost` keeps its `state`, its reason code and `last_tick_ok_at` in the view). Then the pull that came
/// back. (A pull that went out and failed without the link monitor seeing it: `engine_status` tests.)
pub(crate) fn first_list_reports() -> (
    Vec<(&'static str, beebeeb_engine::engine_status::StatusPayload)>,
    beebeeb_engine::engine_status::StatusPayload,
) {
    use beebeeb_engine::engine_status::{Activity, Down, Outcome, Pull, Reason, StatusTracker, pulled_outcome};
    use beebeeb_engine::link_health::LinkSnapshot;
    let tracker = StatusTracker::new(None);
    let link = LinkSnapshot::default();
    let nothing = Activity::default();
    // What a tick that returned `Err` for a 500 becomes (`tick_outcome`): the server did not answer, "HTTP 500".
    let failed = Outcome::Down {
        down: Down::NoAnswer(Reason {
            code: "http_5xx",
            detail: Some("HTTP 500".into()),
        }),
        error: Some("HTTP 500 Internal Server Error".into()),
    };
    let held = pulled_outcome(&link, 0, Pull::Held);
    let before = vec![
        ("the tick whose list failed", tracker.finish_tick(&failed, 100, nothing)),
        ("a tick inside the wait", tracker.finish_tick(&held, 130, nothing)),
        ("another tick inside the wait", tracker.finish_tick(&held, 160, nothing)),
    ];
    let good = tracker.finish_tick(&pulled_outcome(&link, 0, Pull::Reached), 220, nothing);
    (before, good)
}

/// Fix-all 2 (04-first-sync): the window's status line (and Shared, Trash, Photos, the Sync pane and the Finder page,
/// which all read this word) never says "Up to date" while the first list has not come or the last pull failed: a
/// server that answered 500 is a missing connection ("Offline", as the flyout says), and "Up to date" only after a
/// pull that came back. Before, a tick that made no request counted as a good check and put "Up to date" under the
/// banner that said the files could not be loaded.
#[test]
fn a_first_list_that_failed_is_never_up_to_date_on_the_status_line_until_a_pull_came_back() {
    let (before, good) = first_list_reports();
    let view_after = |status: &beebeeb_engine::engine_status::StatusPayload| SyncView {
        reported: Some(status.state),
        reported_reason: status.reason.as_ref().map(|r| r.code),
        last_check_at: status.last_tick_ok_at,
        ..ready(Start::Running)
    };
    for (what, status) in &before {
        let word = sync_word(&view_after(status)).expect("running: the line says something");
        assert_eq!(word, OFFLINE, "after {what}");
    }
    assert_eq!(
        sync_word(&view_after(&good)),
        Some(words::UP_TO_DATE),
        "after the pull came back"
    );
}

/// Fix-all 2: the banner's Try again, through the engine's own source, is a person's retry-now for the engine's loop:
/// the board it reads says a person asked (the loop then lifts the wait of the failed list before it pulls, so the pull is
/// a request to Beebeeb and not a tick that is held). Before, the ask only woke a tick that the wait still held.
#[test]
fn the_banners_try_again_asks_the_engine_to_retry_now() {
    use beebeeb_engine::app::{Engine, EngineConfig};
    use beebeeb_engine::host::ChannelHost;
    use beebeeb_engine::identity::TEST;
    use beebeeb_engine::signin::memory_store::MemoryCredentials;

    let (host, _messages) = ChannelHost::new(|| {});
    let board = host.transfers();
    let config = EngineConfig {
        account_id: "retry-now-slot".into(),
        state_dir: crate::engine_host::tests::process_state_dir(),
        api_base: "http://127.0.0.1:9".into(),
    };
    let engine = Arc::new(Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the engine opens"));
    // A running engine whose first list failed: what the engine's loop leaves in the view and on the board.
    engine.set_view_for_test(|view| {
        view.gate = EngineGate::Ready;
        view.start = Start::Running;
    });
    board.set_first_list(FirstList::Failed);

    let mut state = crate::init();
    state.global = crate::frames::global::Ui::new(Box::new(EngineGlobalSource::new(engine.clone())));
    let banner = state.global.banner().map(|(kind, _)| kind);
    assert_eq!(
        banner,
        Some(crate::frames::global::BannerKind::ListFailed),
        "the failed list is said"
    );

    assert!(!board.take_retry_asked(), "nobody asked yet");
    assert!(state.banner_action(), "the banner's button is a Try again");
    assert!(
        board.take_retry_asked(),
        "a person's retry-now reached the engine's board"
    );
    assert!(!board.take_retry_asked(), "once");

    // Photos' empty state and the Files list's error ask through the same source.
    state.global.source.retry_list();
    assert!(board.take_retry_asked());
}

/// Fix-all 2: the two lines the VM run reads reach the log file in the file's own words (an unknown word would be
/// masked as `<…>`): each wait, in seconds, and a person's Try again. Nothing else of the failure.
#[test]
fn the_first_lists_waits_and_try_again_reach_the_log_file_in_its_own_words() {
    use crate::log_file::{AppLog, FILE_NAME, MAX_FILE_BYTES};
    use beebeeb_engine::state_db::StateDb;
    use beebeeb_engine::transfer_progress::TransferBoard;

    let dir = tempfile::tempdir().unwrap();
    let log = AppLog::open(dir.path(), MAX_FILE_BYTES).expect("the log opens");
    let state = tempfile::tempdir().unwrap();
    let db = StateDb::open(state.path().join("state.db")).unwrap();
    let board = TransferBoard::new();
    tracing::subscriber::with_default(log, || {
        beebeeb_engine::first_list_retry::wait_said(2);
        board.ask_retry_now();
        beebeeb_engine::first_list_retry::on_tick_wake(&board, &db, true);
    });
    let text = std::fs::read_to_string(dir.path().join(FILE_NAME)).unwrap_or_default();
    assert!(text.contains("first list: the next try waits wait_secs=2"), "{text:?}");
    assert!(text.contains("first list: retry now asked by the person"), "{text:?}");
    assert!(
        !text.contains('\u{2026}'),
        "no word of the file's own was masked: {text:?}"
    );
}

/// The window is told that a worker is done when its flag is already clear, so the look that follows shows the card.
#[test]
fn a_worker_that_is_done_tells_it_after_its_flag_is_clear() {
    let (tell, told) = mpsc::channel::<()>();
    let tell = std::sync::Mutex::new(tell);
    let worker = StartWorker::telling(move || {
        let _ = tell.lock().unwrap().send(());
    });
    let (release, released) = mpsc::channel::<()>();
    worker
        .ask(move || {
            let _ = released.recv_timeout(Duration::from_secs(5));
        })
        .expect("a thread");
    assert!(worker.busy() && told.try_recv().is_err(), "not told while it runs");
    release.send(()).unwrap();
    told.recv_timeout(Duration::from_secs(5)).expect("it is told");
    assert!(!worker.busy());
}

/// A Mac's question that opens again after files could not be read is the card that names them.
#[cfg(target_os = "macos")]
#[test]
fn files_that_cannot_be_read_turn_the_question_into_their_card() {
    use beebeeb_engine::app::{LostFolderWord, SyncStartRefused, UnreadableFiles};
    let view = SyncView {
        start: Start::Refused(SyncStartRefused::LeftoverFilesOfAnotherAccount),
        ..SyncView::default()
    };
    let mut files = UnreadableFiles::default();
    files.names.push("Invented.txt".into());
    let off = with_lost_folder_word(sync_refusal(&view, None), Some(LostFolderWord::Unreadable(files))).unwrap();
    assert_eq!(off.kind, crate::frames::global::sync_off::Refused::OtherAccountsFilesUnreadable);
    assert_eq!(off.unreadable.names, ["Invented.txt"]);
}
