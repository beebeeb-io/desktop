//! A Mac's About updates: the one press downloads, verifies, stops sync and hands the file to the install service
//! (a recording double: no test talks to one), then the app quits. Every refusal says why, leaves sync running and
//! installs nothing; after the next start the row says what became of it. A real `Engine` with a task held in its
//! slot for a running sync, the testkit's release server in memory, a key made inside each test.

use std::cell::Cell;
use std::collections::HashSet;
use std::io::Read as _;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use beebeeb_engine::account::SessionGeneration;
use beebeeb_engine::app::EngineConfig;
use beebeeb_engine::app::uploads_api::{UploadRow, UploadStands, UploadsRead};
use beebeeb_engine::finder_setup::launch_location::LaunchLocation;
use beebeeb_engine::host::ChannelHost;
use beebeeb_engine::identity::TEST;
use beebeeb_engine::runner::EngineRunner;
use beebeeb_engine::signin::memory_store::MemoryCredentials;
use beebeeb_engine::state_db::{OperationKind, UnsentChange, WaitingRow, WriteOrigin};
use beebeeb_engine::sync_view::Start;
use beebeeb_updater::testkit::{self, FakeClock, FakeHttp, MemStore, Publish, TestKey};
use beebeeb_updater::{Channel as Line, Config, State};

use super::updates_mac::*;
use super::*;
use crate::engine_host::settings::build_about;
use crate::shell::instance::parse_args;

/// What the service was handed: the signature, the version, the archive's length, and whether sync ran then.
type Handed = Arc<Mutex<Vec<(String, String, usize, bool)>>>;

fn engine() -> (Arc<Engine<MemoryCredentials>>, tokio::runtime::Runtime) {
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: "updates-mac-slot".into(),
        state_dir: crate::engine_host::tests::process_state_dir(),
        api_base: "http://127.0.0.1:9".to_string(),
    };
    let engine = Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the engine opens");
    engine.restore();
    let engine = Arc::new(engine);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("a runtime for the slot's task");
    let task = runtime.spawn(std::future::pending::<()>());
    let account = engine.accounts().active_account().expect("the account");
    *account.engine.try_lock().expect("the engine slot is free") = Some(EngineRunner::for_test_with_task(task));
    engine.set_view_for_test(|view| view.start = Start::Running);
    (engine, runtime)
}

/// The person's side: the lock, and the session-ending steps asked.
#[derive(Clone)]
struct Person {
    open: Arc<AtomicBool>,
    steps: Arc<AtomicU64>,
}

struct Rig {
    part: UpdatesPart,
    engine: Arc<Engine<MemoryCredentials>>,
    handed: Handed,
    opened: Arc<Mutex<Vec<String>>>,
    /// What the question before the stop answers, and how often it was asked.
    held_back: Arc<Mutex<Option<&'static str>>>,
    asked: Arc<AtomicUsize>,
    person: Person,
    staging: std::path::PathBuf,
    _runtime: tokio::runtime::Runtime,
    _dir: tempfile::TempDir,
}

type AtQuestion = Box<dyn Fn(usize, &Person, &Mutex<Option<&'static str>>) + Send + Sync>;

struct Options {
    /// What the service answers.
    answer: Result<(), &'static str>,
    started: Option<AfterUpdate>,
    /// Runs at each question before the stop (the number of the question, from 1).
    at_question: AtQuestion,
    installed: &'static str,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            answer: Ok(()),
            started: None,
            at_question: Box::new(|_, _, _| {}),
            installed: "0.9.0",
        }
    }
}

fn rig(options: Options) -> Rig {
    let (engine, runtime) = engine();
    let key = TestKey::generate();
    let mut http = FakeHttp::default();
    Publish::for_darwin(Line::Stable, "0.9.1", testkit::artifact_bytes(4096)).serve(&mut http, &key);
    let dir = tempfile::tempdir().expect("a temp dir");
    let staging = dir.path().join("updates");
    let config = Config {
        trust: testkit::darwin_trust(&key),
        base_url: testkit::BASE.to_string(),
        installed: testkit::version(options.installed),
        staging_dir: staging.clone(),
    };
    let person = Person {
        open: Arc::new(AtomicBool::new(true)),
        steps: Arc::new(AtomicU64::new(0)),
    };
    let (open, steps) = (person.open.clone(), person.steps.clone());
    let presence = Presence::from_fns(
        move || (Some(SessionGeneration::for_test(1)), open.load(Ordering::SeqCst)),
        move || steps.load(Ordering::SeqCst),
        || false,
    );
    let held_back = Arc::new(Mutex::new(None));
    let asked = Arc::new(AtomicUsize::new(0));
    let (says, count, who) = (held_back.clone(), asked.clone(), person.clone());
    let at_question = options.at_question;
    presence.guard(move || {
        at_question(count.fetch_add(1, Ordering::SeqCst) + 1, &who, &says);
        *says.lock().unwrap()
    });

    let handed = Handed::default();
    let opened = Arc::new(Mutex::new(Vec::new()));
    let (record, page, held, asks, watched) = (
        handed.clone(),
        opened.clone(),
        engine.clone(),
        presence.clone(),
        engine.clone(),
    );
    let answer = options.answer;
    let make: MakeDrive = Box::new(move |sync_back| {
        let install: Install = Box::new(move |mut archive, signature, version| {
            let mut bytes = Vec::new();
            archive.read_to_end(&mut bytes).expect("the archive is readable");
            record
                .lock()
                .unwrap()
                .push((signature, version, bytes.len(), watched.is_syncing()));
            answer
        });
        let page = MacApply::opening_with(Box::new(move |address| {
            page.lock().unwrap().push(address.to_string());
            true
        }));
        let hand = hand_over(asks.clone(), install);
        let apply = EngineApply::handing_over(held, &TEST, sync_back, asks, hand, page);
        Box::new(Watching::new(
            config,
            http,
            FakeClock(Cell::new(testkit::NOW)),
            MemStore::default(),
            apply,
        )) as Box<dyn Drive>
    });
    let part = UpdatesPart::live_tuned(
        make,
        &TEST,
        Channel::Stable,
        Channel::Stable,
        options.installed.to_string(),
        Tuning {
            look_every: Duration::from_secs(60),
            wake: Box::new(|| {}),
            pauses: &[],
        },
        presence,
    )
    .for_mac()
    .after(options.started);
    Rig {
        part,
        engine,
        handed,
        opened,
        held_back,
        asked,
        person,
        staging,
        _runtime: runtime,
        _dir: dir,
    }
}

/// Pumps until nothing is out: how often a quit and a start of sync were asked.
fn settle(part: &mut UpdatesPart) -> (usize, usize) {
    let began = Instant::now();
    let (mut quits, mut starts) = (0, 0);
    loop {
        let pumped = part.pump();
        quits += usize::from(pumped.restart);
        starts += usize::from(pumped.start_sync);
        if !pumped.busy {
            return (quits, starts);
        }
        assert!(began.elapsed() < Duration::from_secs(10), "the order did not end");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn card(part: &UpdatesPart) -> (Press, Option<String>) {
    match part.update() {
        Update::Available { press, says, .. } => (press, says),
        Update::Current => panic!("an update is on offer"),
    }
}

fn staged_files(rig: &Rig) -> usize {
    std::fs::read_dir(&rig.staging).map_or(0, Iterator::count)
}

#[test]
fn one_press_stops_sync_hands_the_verified_file_over_and_quits() {
    let mut rig = rig(Options::default());
    settle(&mut rig.part);
    assert_eq!(card(&rig.part), (Press::Restart, None), "the board's caption");

    rig.part.restart_to_update();
    assert_eq!(settle(&mut rig.part), (1, 0), "one quit, nothing asked back");

    let handed = rig.handed.lock().unwrap().clone();
    let [(signature, version, length, syncing)] = handed.as_slice() else {
        panic!("handed over once: {handed:?}")
    };
    assert!(!signature.is_empty());
    assert_eq!((version.as_str(), *length), ("0.9.1", 4096));
    assert!(!syncing, "sync had stopped");
    assert!(rig.opened.lock().unwrap().is_empty(), "no download page");
}

/// The person did not answer the unsaved-changes question in time: no press is offered while the service still waits,
/// and after it the kept file installs with one press.
#[test]
fn an_update_the_app_did_not_quit_for_is_offered_again_once_the_service_gave_up() {
    for unsaved in [true, false] {
        let mut rig = rig(Options::default());
        settle(&mut rig.part);
        let pressed = Instant::now();
        rig.part.restart_to_update();
        let began = Instant::now();
        let by = loop {
            let pumped = rig.part.pump();
            if pumped.restart {
                break pumped.restart_by.expect("a Mac's service waits only so long");
            }
            assert!(began.elapsed() < Duration::from_secs(10), "no quit was asked");
            std::thread::sleep(Duration::from_millis(2));
        };
        assert!(by >= pressed + QUIT_WITHIN && by <= Instant::now() + QUIT_WITHIN);
        rig.part.held_back(unsaved);
        until_done(&mut rig.part);
        assert!(rig.part.pump().busy, "the window looks again until the service gave up");
        let says = if unsaved { HELD_BACK_MAC } else { RESTARTING };
        assert_eq!(card(&rig.part), (Press::Wait, Some(says.to_string())));

        rig.part.service_gave_up_for_test();
        assert_eq!(settle(&mut rig.part), (0, 0));
        let says = if unsaved { HELD_TOO_LONG } else { INSTALLER_DID_NOT_START };
        assert_eq!(card(&rig.part), (Press::Retry, Some(says.to_string())));

        rig.part.restart_to_update();
        assert_eq!(settle(&mut rig.part), (1, 0), "pressed again: it quits");
        assert_eq!(rig.handed.lock().unwrap().len(), 2);
    }
}

/// Pumps until the press's order has ended.
fn until_done(part: &mut UpdatesPart) {
    let began = Instant::now();
    while part.updating().is_some() {
        part.pump();
        assert!(began.elapsed() < Duration::from_secs(10), "the order did not end");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Mutant: the question is asked only after the stop, or not at all.
#[test]
fn a_reason_known_before_the_press_downloads_nothing_stops_nothing_and_says_why() {
    for words in [
        NOT_WRITABLE,
        TRANSLOCATED,
        DISK_IMAGE,
        STUCK,
        UPLOADING,
        FINDER_SAVE,
        UNSAVED,
        UNCHECKED,
    ] {
        let mut rig = rig(Options::default());
        settle(&mut rig.part);
        *rig.held_back.lock().unwrap() = Some(words);
        rig.part.restart_to_update();
        assert_eq!(settle(&mut rig.part), (0, 0), "{words}");
        assert!(rig.engine.is_syncing(), "{words}: sync runs on");
        assert!(rig.handed.lock().unwrap().is_empty(), "{words}: no install");
        assert_eq!(staged_files(&rig), 0, "{words}: nothing downloaded");
        let page = only_the_page_helps(words);
        let press = if page { Press::DownloadPage } else { Press::Retry };
        assert_eq!(card(&rig.part), (press, Some(words.to_string())));

        // It waits, and the same press installs once the reason is gone; where only the page helps, after Check now.
        *rig.held_back.lock().unwrap() = None;
        if page {
            rig.part.restart_to_update();
            assert_eq!(settle(&mut rig.part), (0, 0), "{words}: the button is the page's");
            assert!(rig.handed.lock().unwrap().is_empty(), "{words}");
            rig.part.check_now();
            settle(&mut rig.part);
        }
        rig.part.restart_to_update();
        assert_eq!(settle(&mut rig.part), (1, 0), "{words}: pressed again");
        assert_eq!(rig.handed.lock().unwrap().len(), 1);
    }
}

#[test]
fn an_upload_that_starts_during_the_download_still_holds_the_update_back() {
    let mut rig = rig(Options {
        at_question: Box::new(|question, _, says| {
            if question == 2 {
                *says.lock().unwrap() = Some(UPLOADING);
            }
        }),
        ..Options::default()
    });
    settle(&mut rig.part);
    rig.part.restart_to_update();
    assert_eq!(settle(&mut rig.part), (0, 0));
    assert_eq!(rig.asked.load(Ordering::SeqCst), 2);
    assert!(rig.engine.is_syncing());
    assert!(rig.handed.lock().unwrap().is_empty());
    assert!(matches!(rig.part.state_for_test(), Some(State::ReadyToRestart { .. })));
    assert_eq!(card(&rig.part), (Press::Retry, Some(UPLOADING.to_string())));
}

#[test]
fn a_lock_or_a_sign_out_after_the_press_starts_no_install() {
    for sign_out in [false, true] {
        let mut rig = rig(Options {
            at_question: Box::new(move |question, person, _| {
                if question == 1 && sign_out {
                    person.steps.fetch_add(1, Ordering::SeqCst);
                } else if question == 1 {
                    person.open.store(false, Ordering::SeqCst);
                }
            }),
            ..Options::default()
        });
        settle(&mut rig.part);
        rig.part.restart_to_update();
        assert_eq!(settle(&mut rig.part), (0, 0), "sign out: {sign_out}");
        assert!(rig.engine.is_syncing(), "sign out: {sign_out}");
        assert!(rig.handed.lock().unwrap().is_empty(), "sign out: {sign_out}");
        assert!(rig.person.open.load(Ordering::SeqCst) || !sign_out);
    }
}

#[test]
fn each_refusal_of_the_service_says_why_and_asks_sync_back() {
    for refusal in beebeeb_updater::mac_bundle::MacRefusal::ALL {
        let code = refusal.code();
        let mut rig = rig(Options {
            answer: Err(code),
            ..Options::default()
        });
        settle(&mut rig.part);
        rig.part.restart_to_update();
        assert_eq!(settle(&mut rig.part), (0, 1), "{code}: no quit, sync asked back");
        let words = refusal_words(code);
        let press = if only_the_page_helps(words) { Press::DownloadPage } else { Press::Retry };
        assert_eq!(card(&rig.part), (press, Some(words.to_string())), "{code}");
    }
}

#[test]
fn the_page_is_offered_only_where_another_press_cannot_help() {
    for code in ["not_writable", "wrong_team", "bad_signature", "stuck"] {
        assert!(only_the_page_helps(refusal_words(code)), "{code}");
    }
    for code in ["no_space", "translocated", "disk_image", "swap_failed", "service_unavailable", "not_newer"] {
        assert!(!only_the_page_helps(refusal_words(code)), "{code}");
    }
    for words in [UPLOADING, FINDER_SAVE, UNSAVED, UNCHECKED] {
        assert!(!only_the_page_helps(words), "{words}");
    }
    assert_eq!(refusal_words("no_space"), NO_SPACE);
    assert_eq!(refusal_words("stuck"), STUCK);
}

#[test]
fn an_app_left_in_the_update_folder_is_known_by_its_place() {
    let at = |path: &str| left_aside(std::path::Path::new(path));
    assert!(at("/Applications/.beebeeb-update-17/new/Beebeeb.app"));
    for path in [
        "/Applications/Beebeeb.app",
        "/Applications/.beebeeb-update-/new/Beebeeb.app",
        "/Applications/.beebeeb-update-notes/Beebeeb.app",
    ] {
        assert!(!at(path), "{path}");
    }
}

#[test]
fn the_download_page_is_the_way_out_after_a_refusal_only() {
    let mut rig = rig(Options {
        answer: Err("swap_failed"),
        ..Options::default()
    });
    settle(&mut rig.part);
    rig.part.download_update();
    settle(&mut rig.part);
    assert!(rig.opened.lock().unwrap().is_empty(), "nothing was refused yet");

    rig.part.restart_to_update();
    settle(&mut rig.part);
    rig.part.download_update();
    settle(&mut rig.part);
    assert_eq!(*rig.opened.lock().unwrap(), [testkit::darwin_artifact_url("0.9.1")]);
}

#[test]
fn a_refused_update_shows_the_failed_card_with_its_reason_after_the_restart() {
    let mut rig = rig(Options {
        started: after_update_of(None, Some("swap_failed")),
        ..Options::default()
    });
    settle(&mut rig.part);
    assert_eq!(card(&rig.part), (Press::Retry, Some(NOT_INSTALLED.to_string())));
    rig.part.check_now();
    settle(&mut rig.part);
    assert_eq!(card(&rig.part), (Press::Restart, None), "a new check starts afresh");
}

/// Before the launch check has answered there is no version and no card: the reason itself is what the check says.
#[test]
fn a_refused_update_is_said_before_any_check_has_answered() {
    let rig = rig(Options {
        started: after_update_of(None, Some("stuck")),
        ..Options::default()
    });
    let mut about = build_about();
    rig.part.fill(&mut about);
    assert_eq!(about.check, UpdateCheck::Said(STUCK.into()));
    assert_eq!(rig.part.update(), Update::Current);
}

#[test]
fn an_installed_update_shows_the_new_version() {
    let mut rig = rig(Options {
        started: after_update_of(Some("0.9.0"), None),
        installed: "0.9.1",
        ..Options::default()
    });
    settle(&mut rig.part);
    let mut about = build_about();
    rig.part.fill(&mut about);
    let says = about.check.says();
    assert!(says.starts_with("Updated to 0.9.1 · checked "), "{says}");
}

#[test]
fn the_launch_arguments_are_read_as_a_version_and_a_code_only() {
    let parse = |args: &[&str]| parse_args(args.iter().map(|a| a.to_string()), false, false);
    assert_eq!(
        parse(&["--updated-from", "0.99.1"]).updated_from.as_deref(),
        Some("0.99.1")
    );
    assert_eq!(
        parse(&["--update-refused", "not_writable"]).update_refused.as_deref(),
        Some("not_writable")
    );
    for bad in ["", "Your files were deleted", "../x", "--autostart"] {
        assert_eq!(parse(&["--updated-from", bad]).updated_from, None, "{bad}");
        assert_eq!(parse(&["--update-refused", bad]).update_refused, None, "{bad}");
    }
    assert_eq!(
        after_update_of(None, Some("something_new")),
        Some(AfterUpdate::Refused(NOT_INSTALLED))
    );
}

fn upload(stands: UploadStands) -> UploadRow {
    UploadRow {
        file_id: "f".into(),
        change_id: "c".into(),
        name: "Invented.txt".into(),
        folder: String::new(),
        size: 1,
        new_file: true,
        stands,
    }
}

#[test]
fn moving_and_waiting_uploads_hold_the_update_back_and_stopped_ones_do_not() {
    let read = |rows, paused| UploadsRead {
        session: SessionGeneration::for_test(1),
        rows,
        paused,
    };
    let stopped = UploadStands::Stopped {
        words: "Stopped.".into(),
        retryable: true,
    };
    let none = HashSet::new();
    assert_eq!(uploads_refusal(&read(vec![], false), true, &none), None);
    assert_eq!(uploads_refusal(&read(vec![upload(stopped)], false), true, &none), None);
    let moving = UploadStands::Moving { sent: 1, total: 2 };
    for sends in [true, false] {
        let read = read(vec![upload(moving.clone())], !sends);
        assert_eq!(uploads_refusal(&read, sends, &none), Some(UPLOADING), "sync sends: {sends}");
    }
    let waiting = read(vec![upload(UploadStands::Waiting)], false);
    assert_eq!(uploads_refusal(&waiting, true, &none), Some(UPLOADING));
    assert_eq!(uploads_refusal(&waiting, false, &none), None, "sync is paused: it stays queued");
    let resting = HashSet::from(["c".to_string()]);
    assert_eq!(uploads_refusal(&waiting, true, &resting), None, "it waits for its next try");
}

fn change(id: &str, file: &str, group: &str, retry_at: Option<i64>) -> UnsentChange {
    UnsentChange {
        id: id.into(),
        file_id: Some(file.into()),
        kind: "edit",
        path: "Invented.txt".into(),
        backup: false,
        group: group.into(),
        queued_at: 1,
        retry_at,
        parked: false,
        retryable: false,
        blocked: None,
        park: None,
        exits: Vec::new(),
        shared: false,
        new_in_share: false,
        in_trash: false,
        version: None,
    }
}

/// A save the server refused (the storage is full, the plan has ended) waits for its next try, for as long as the
/// person does nothing about it: it and the later saves of that file do not hold the update back.
#[test]
fn a_change_nothing_sends_now_is_at_rest() {
    let mut parked = change("parked", "f4", "gave_up", None);
    parked.parked = true;
    let mut rename = change("rename", "f5", "auth", None);
    rename.kind = "rename";
    let changes = [
        change("refused", "f1", "waiting", Some(60)),
        change("behind", "f1", "waiting", None),
        change("due", "f2", "waiting", None),
        change("held", "f3", "quota", None),
        change("elsewhere", "f6", "other_upload", Some(60)),
        change("elsewhere-due", "f7", "other_upload", None),
        parked,
        change("after-parked", "f4", "waiting", None),
        rename,
        change("save", "f5", "waiting", None),
    ];
    let expected = ["refused", "behind", "held", "elsewhere", "parked", "rename"].map(String::from);
    assert_eq!(at_rest(&changes), HashSet::from(expected));
}

#[test]
fn a_finder_save_on_its_way_holds_the_update_back() {
    let save = WaitingRow {
        op_id: "s".into(),
        kind: OperationKind::UploadVersion,
        file_id: Some("f".into()),
        file_path: None,
        payload_path: None,
        origin: Some(WriteOrigin::Minted),
        queue_order: 1,
        attempts: 0,
        max_attempts: 25,
        paused: false,
        completed: false,
        waits_for_folder: false,
    };
    let none = HashSet::new();
    assert!(finder_save_waits(std::slice::from_ref(&save), &none));
    for (what, row) in [
        (
            "landed",
            WaitingRow {
                completed: true,
                ..save.clone()
            },
        ),
        (
            "held",
            WaitingRow {
                paused: true,
                ..save.clone()
            },
        ),
        (
            "given up",
            WaitingRow {
                attempts: 25,
                ..save.clone()
            },
        ),
        (
            "not Finder's",
            WaitingRow {
                origin: None,
                ..save.clone()
            },
        ),
        (
            "not an upload",
            WaitingRow {
                kind: OperationKind::RenameFile,
                ..save.clone()
            },
        ),
    ] {
        assert!(!finder_save_waits(&[row], &none), "{what}");
    }
    assert!(!finder_save_waits(&[save], &HashSet::from(["s".to_string()])), "parked, or the app's own");
}

#[test]
fn the_place_comes_first_then_open_documents() {
    let (engine, _runtime) = engine();
    assert_eq!(
        refusal_now(&engine, || None, || 0),
        None,
        "nobody signed in: nothing waits"
    );
    assert_eq!(refusal_now(&engine, || None, || 1), Some(UNSAVED));
    assert_eq!(refusal_now(&engine, || Some(DISK_IMAGE), || 1), Some(DISK_IMAGE));
    assert_eq!(location_refusal(LaunchLocation::Translocated), Some(TRANSLOCATED));
    assert_eq!(location_refusal(LaunchLocation::DiskImage), Some(DISK_IMAGE));
    assert_eq!(location_refusal(LaunchLocation::Applications), None);
    assert_eq!(location_refusal(LaunchLocation::Elsewhere), None);
}

#[test]
fn a_folder_is_writable_by_its_owner_bits() {
    // /Applications: root, admin (80), 0775.
    assert!(folder_writable(0o40775, 0, 80, 501, &[20, 80]), "an administrator");
    assert!(!folder_writable(0o40775, 0, 80, 502, &[20]), "a standard user");
    assert!(folder_writable(0o40755, 501, 20, 501, &[20]), "the person's own folder");
    assert!(!folder_writable(0o40555, 501, 20, 501, &[20]), "read only");
    assert!(folder_writable(0o40555, 501, 20, 0, &[]), "root");
}
