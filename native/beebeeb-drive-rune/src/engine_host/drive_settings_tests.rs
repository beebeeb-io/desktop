//! Drive's settings panes on the real engine (`EngineDriveSettings`), against the engine's own state database in a
//! folder of each test's own and the shell's fake platform: Storage insights (ready, empty, Beebeeb unreachable, the
//! file list unreadable, locked), the Sync pane's reads and changes, Free up space, Keep on this PC's tree and Apply,
//! and every pane left unwired drawing the shell's frame, never a sample value. Every name is invented.

use beebeeb_engine::app::LocalStateRefused;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use beebeeb_engine::account_binding::Identity;
use beebeeb_engine::state_db::{FileEntry, FileStatus, ItemKind, StateDb};
use beebeeb_engine::sync_view::{Explorer, Start, SyncView};
use rune::{Env, Runtime};

use super::*;
use crate::State;
use crate::frames::global::start_off::WORDS as START_OFF;
use crate::frames::settings::drive::BoardDrive;
use crate::frames::settings::drive::Control;
use crate::shell::platform::fake::FakePlatform;

const GB: i64 = 1_000_000_000;

/// Repair, turn off, the speed test, the support bundle and the reads that wait for their pane.
#[path = "drive_settings_tools_tests.rs"]
mod tools_tests;

/// The transfer limits and the Bandwidth read.
#[path = "drive_settings_limits_tests.rs"]
mod limits;

/// Thumbnails and previews drawn on the engine source.
#[path = "drive_settings_previews_tests.rs"]
mod previews_view;

/// Holds the worker inside one call of the fake (the `at`-th, counted from 1) until the test lets it go: an
/// answer in flight, with no clock deciding the order.
#[derive(Default)]
struct Hold {
    at: AtomicUsize,
    passes: AtomicUsize,
    /// (the worker is inside, the test let it go)
    state: Mutex<(bool, bool)>,
    moved: Condvar,
}

const HOLD_FOR: Duration = Duration::from_secs(30);

impl Hold {
    fn arm_at(&self, at: usize) {
        self.at.store(at, Ordering::SeqCst);
    }

    /// The fake's side: the armed pass waits here.
    fn pass(&self) {
        if self.passes.fetch_add(1, Ordering::SeqCst) + 1 != self.at.load(Ordering::SeqCst) {
            return;
        }
        let mut state = self.state.lock().unwrap();
        state.0 = true;
        self.moved.notify_all();
        let (state, timed_out) = self.moved.wait_timeout_while(state, HOLD_FOR, |s| !s.1).unwrap();
        drop(state);
        assert!(!timed_out.timed_out(), "the test never let the held call go");
    }

    /// The test's side: wait until the worker is inside the armed pass.
    fn reached(&self) {
        let state = self.state.lock().unwrap();
        let (_state, timed_out) = self.moved.wait_timeout_while(state, HOLD_FOR, |s| !s.0).unwrap();
        assert!(!timed_out.timed_out(), "the worker never reached the held call");
    }

    fn release(&self) {
        self.state.lock().unwrap().1 = true;
        self.moved.notify_all();
    }
}

struct Fake {
    /// After a read of the local state, before its answer leaves the engine.
    after_read: Hold,
    /// Inside the call that asks Beebeeb for the use.
    in_usage: Hold,
    pause_fails: AtomicBool,
    _dir: tempfile::TempDir,
    path: PathBuf,
    view: Mutex<SyncView>,
    usage: Mutex<Result<(i64, i64), String>>,
    trash: Mutex<Result<u64, String>>,
    /// How often the Trash was listed, the moves the engine made, and the size a listing gives (`None`: not said).
    trash_lists: AtomicUsize,
    trash_moves: AtomicU64,
    trash_size: Mutex<Option<u64>>,
    broken: AtomicBool,
    /// The transfer board's (upload, download) bytes done; `None`: no board.
    board: Mutex<Option<(u64, u64)>>,
    syncing: AtomicBool,
    paused: Mutex<Vec<bool>>,
    kept_calls: Mutex<Vec<(String, bool)>>,
    freed: Mutex<u32>,
    account: Mutex<Option<String>>,
    /// A Mac: whether the Finder location is ready (`DriveEngine::finder_ready`).
    finder_ready: AtomicBool,
    /// The engine's session: a test moves it on as a lock or a sign-in does.
    session: std::sync::atomic::AtomicU64,
    /// The settings file's limits, and every change the engine took.
    limits: Mutex<TransferLimits>,
    limit_changes: Mutex<Vec<TransferLimitsChange>>,
    /// Reads of the limits (the Bandwidth pane's).
    limit_reads: AtomicUsize,
    /// What the engine answers a repair and a turn-off, and how often each was asked (with the session).
    explorer_answer: Mutex<Result<(), ExplorerChangeRefused>>,
    explorer_calls: Mutex<Vec<(&'static str, SessionGeneration)>>,
    /// What each speed step answers (`None`: the step fails offline), and the steps asked.
    speed_answers: Mutex<Vec<Option<SpeedFigure>>>,
    speed_asked: Mutex<Vec<SpeedStep>>,
    /// What an export answers, and what the window handed it to put in the file.
    bundle_answer: Mutex<Result<SavedBundle, BundleRefused>>,
    bundle_hosts: Mutex<Vec<HostFacts>>,
    /// The settings file's mark that nothing is to be said about open at login.
    start_told: AtomicBool,
}

impl Fake {
    fn new() -> Arc<Fake> {
        Self::with_account("invented@beebeeb.io")
    }

    fn with_account(email: &str) -> Arc<Fake> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let db = StateDb::open(&path).unwrap();
        db.set_owner(&Identity::new(None, Some(email))).unwrap();
        Arc::new(Fake {
            after_read: Hold::default(),
            in_usage: Hold::default(),
            pause_fails: AtomicBool::new(false),
            _dir: dir,
            path,
            view: Mutex::new(SyncView {
                gate: GateState::Ready,
                start: Start::Running,
                explorer: Explorer::Added,
                ..SyncView::default()
            }),
            usage: Mutex::new(Ok((240 * GB, 1_000 * GB))),
            trash: Mutex::new(Ok(3)),
            trash_lists: AtomicUsize::new(0),
            trash_moves: AtomicU64::new(0),
            trash_size: Mutex::new(None),
            broken: AtomicBool::new(false),
            board: Mutex::new(None),
            syncing: AtomicBool::new(true),
            paused: Mutex::new(Vec::new()),
            kept_calls: Mutex::new(Vec::new()),
            freed: Mutex::new(0),
            account: Mutex::new(Some(email.to_string())),
            finder_ready: AtomicBool::new(false),
            session: std::sync::atomic::AtomicU64::new(1),
            limits: Mutex::new(TransferLimits::default()),
            limit_changes: Mutex::new(Vec::new()),
            limit_reads: AtomicUsize::new(0),
            explorer_answer: Mutex::new(Ok(())),
            explorer_calls: Mutex::new(Vec::new()),
            speed_answers: Mutex::new(Vec::new()),
            speed_asked: Mutex::new(Vec::new()),
            bundle_answer: Mutex::new(Err(BundleRefused::NoQueue)),
            bundle_hosts: Mutex::new(Vec::new()),
            start_told: AtomicBool::new(true),
        })
    }

    fn db(&self) -> StateDb {
        StateDb::open(&self.path).unwrap()
    }

    fn gate(&self, gate: GateState) {
        self.view.lock().unwrap().gate = gate;
    }
}

impl DriveEngine for Fake {
    fn view(&self) -> SyncView {
        *self.view.lock().unwrap()
    }
    fn finder_ready(&self) -> bool {
        self.finder_ready.load(Ordering::SeqCst)
    }
    fn account(&self) -> Option<String> {
        self.account.lock().unwrap().clone()
    }
    fn local_state<T>(&self, read: impl FnOnce(&StateDb) -> T) -> Result<T, LocalStateRefused> {
        if self.broken.load(Ordering::SeqCst) {
            return Err(LocalStateRefused::Unreadable);
        }
        let db = StateDb::open(&self.path).map_err(|_| LocalStateRefused::Unreadable)?;
        let session = Identity::new(None, self.account.lock().unwrap().as_deref());
        if !beebeeb_engine::app::state_owner::owned_by(&db, &session) {
            return Err(LocalStateRefused::OtherAccount);
        }
        let answer = read(&db);
        self.after_read.pass();
        Ok(answer)
    }
    fn transfer_totals(&self) -> Option<(u64, u64)> {
        *self.board.lock().unwrap()
    }
    fn trash_count(&self, _session: SessionGeneration) -> Result<u64, String> {
        self.trash.lock().unwrap().clone()
    }
    fn trash_bytes(&self, _session: SessionGeneration) -> Option<u64> {
        self.trash_lists.fetch_add(1, Ordering::SeqCst);
        *self.trash_size.lock().unwrap()
    }
    fn trash_moves(&self) -> u64 {
        self.trash_moves.load(Ordering::SeqCst)
    }
    fn storage_info(&self) -> Result<(i64, i64), String> {
        self.in_usage.pass();
        self.usage.lock().unwrap().clone()
    }
    fn set_paused(&self, paused: bool) -> Result<(), String> {
        if self.pause_fails.load(Ordering::SeqCst) {
            return Err("refused".into());
        }
        self.paused.lock().unwrap().push(paused);
        self.view.lock().unwrap().paused = paused;
        Ok(())
    }
    fn syncing(&self) -> bool {
        self.syncing.load(Ordering::SeqCst)
    }
    fn start_off_told(&self) -> bool {
        self.start_told.load(Ordering::SeqCst)
    }
    fn tell_start_off(&self) {
        self.start_told.store(true, Ordering::SeqCst);
    }
    fn set_kept(&self, file_id: &str, kept: bool) -> Result<(), String> {
        self.kept_calls.lock().unwrap().push((file_id.to_string(), kept));
        let now = chrono::Utc::now().timestamp();
        self.db()
            .set_recursive_pin(file_id, kept, now)
            .map(|_| ())
            .map_err(|_| "refused".into())
    }
    fn free_up_space(&self) -> Result<u64, String> {
        *self.freed.lock().unwrap() += 1;
        Ok(0)
    }
    fn local_settings(&self) -> Result<(i64, bool), String> {
        Ok((50 * GB, true))
    }
    fn session(&self) -> SessionGeneration {
        SessionGeneration::for_test(self.session.load(Ordering::SeqCst))
    }
    fn limits(&self) -> Result<TransferLimits, String> {
        self.limit_reads.fetch_add(1, Ordering::SeqCst);
        Ok(*self.limits.lock().unwrap())
    }
    /// As the engine: only under the session in memory.
    fn set_limits(&self, session: SessionGeneration, change: TransferLimitsChange) -> Result<TransferLimits, String> {
        if session != DriveEngine::session(self) {
            return Err("the session changed".into());
        }
        self.limit_changes.lock().unwrap().push(change);
        let mut limits = self.limits.lock().unwrap();
        if let Some(limit) = change.upload_kib_per_s {
            limits.upload_kib_per_s = limit;
        }
        if let Some(limit) = change.download_kib_per_s {
            limits.download_kib_per_s = limit;
        }
        if let Some(limit) = change.downloaded_copies_bytes {
            limits.downloaded_copies_bytes = limit;
        }
        Ok(*limits)
    }
    fn repair_explorer(&self, session: SessionGeneration) -> Result<(), ExplorerChangeRefused> {
        self.explorer_calls.lock().unwrap().push(("repair", session));
        *self.explorer_answer.lock().unwrap()
    }
    fn turn_off_explorer(&self, session: SessionGeneration) -> Result<(), ExplorerChangeRefused> {
        self.explorer_calls.lock().unwrap().push(("turn off", session));
        *self.explorer_answer.lock().unwrap()
    }
    fn speed_step(
        &self,
        _session: SessionGeneration,
        step: SpeedStep,
        progress: &(dyn Fn(u32, u32) + Sync),
    ) -> Result<SpeedFigure, AccountCallError> {
        self.speed_asked.lock().unwrap().push(step);
        progress(1, 3);
        let mut answers = self.speed_answers.lock().unwrap();
        if answers.is_empty() {
            return Err(AccountCallError::Offline);
        }
        answers.remove(0).ok_or(AccountCallError::Offline)
    }
    fn export_bundle(&self, _session: SessionGeneration, host: &HostFacts) -> Result<SavedBundle, BundleRefused> {
        self.bundle_hosts.lock().unwrap().push(host.clone());
        self.bundle_answer.lock().unwrap().clone()
    }
}

fn file(db: &StateDb, id: &str, path: &str, size: i64, folder: bool) {
    let parent = path.rsplit_once('/').map(|(p, _)| format!("d-{}", p.to_lowercase()));
    let entry = FileEntry {
        file_id: id.to_string(),
        path: path.to_string(),
        status: FileStatus::CloudOnly,
        size_bytes: size,
        modified_at: 1_794_000_000,
        content_hash: None,
        remote_updated_at: 1_794_000_000,
        parent_id: parent,
        item_kind: if folder { ItemKind::Folder } else { ItemKind::File },
    };
    db.upsert_file_with_contract(&entry, |contract| {
        contract.parent_id = entry.parent_id.clone();
        contract.item_kind = entry.item_kind.clone();
    })
    .unwrap();
}

/// An account with media, documents and other files in two folders (one inside the other), and ten more videos
/// so the largest list has more than it shows.
fn account() -> Arc<Fake> {
    let fake = Fake::new();
    let db = fake.db();
    file(&db, "d-shoot", "Shoot", 0, true);
    file(&db, "d-shoot/raw", "Shoot/Raw", 0, true);
    file(&db, "f-clip", "Shoot/Raw/Clip one.mov", 4 * GB, false);
    file(&db, "f-photo", "Shoot/Frame.heic", 3_000_000, false);
    file(&db, "d-papers", "Papers", 0, true);
    file(&db, "f-tax", "Papers/Taxes 2025.pdf", 212_000_000, false);
    file(&db, "f-zip", "Archive.zip", 2_600_000_000, false);
    for n in 0..10 {
        file(
            &db,
            &format!("f-v{n}"),
            &format!("Shoot/Take {n}.mp4"),
            100_000_000 + n,
            false,
        );
    }
    db.set_recursive_pin("d-papers", true, 1_794_000_000).unwrap();
    fake
}

/// A source whose `pane` was just opened, with its reads still out (nothing is read before a pane opens, so a test that
/// holds a read in flight opens the pane itself). One pane: the insights and the sizes are read beside each other.
fn opened_source(fake: &Arc<Fake>, platform: Arc<FakePlatform>, pane: Pane) -> EngineDriveSettings<Fake> {
    let mut source = EngineDriveSettings::new(fake.clone(), platform);
    source.opened(pane);
    source
}

/// A source whose Storage insights and Sync panes were opened, and Keep on this PC over Sync (nothing is read before a
/// pane, or that dialog, opens).
fn source(fake: &Arc<Fake>, platform: Arc<FakePlatform>) -> EngineDriveSettings<Fake> {
    let mut source = EngineDriveSettings::new(fake.clone(), platform);
    source.opened(Pane::Insights);
    source.opened(Pane::Sync);
    source.keep_opened();
    settle(&mut source);
    source
}

fn settle(source: &mut EngineDriveSettings<Fake>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        // `more` stays true while App activity samples, so only the workers' idleness ends the wait.
        source.pump(0.0);
        if source.idle() {
            source.pump(0.0);
            return;
        }
        assert!(Instant::now() < deadline, "the worker did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn ready(source: &EngineDriveSettings<Fake>) -> InsightsData {
    match source.insights() {
        Insights::Ready(data) => (**data).clone(),
        other => panic!("insights are ready, not {other:?}"),
    }
}

/// Storage insights: the account's use from Beebeeb, the kinds largest first, the largest files with the rest
/// counted, every figure in the board's words.
#[test]
fn insights_work_out_the_kinds_and_the_largest_files() {
    let fake = account();
    let source = source(&fake, Arc::default());
    assert!(source.wired(Pane::Insights));
    let data = ready(&source);
    assert_eq!((data.used.as_str(), data.total.as_str()), ("240 GB", "1 TB"));
    assert_eq!(data.used_says, "24% used");
    assert_eq!(data.free_says, "760 GB free");
    assert_eq!(data.plan, "1 TB plan");
    assert_eq!(data.totals, "14 files · 7.8 GB");
    let kinds: Vec<(&str, &str)> = data.kinds.iter().map(|k| (k.name.as_str(), k.says.as_str())).collect();
    assert_eq!(
        kinds,
        [
            ("Media", "5 GB · 12 files"),
            ("Other", "2.6 GB · 1 file"),
            ("Documents", "212 MB · 1 file")
        ]
    );
    assert_eq!(data.kinds[0].share, 1.0);
    assert_eq!(data.largest[0].path, "Shoot/Raw/Clip one.mov");
    assert_eq!(data.largest[0].size, "4 GB");
    assert_eq!(data.largest[1].kind, "Other");
    assert_eq!(data.largest.len(), 7);
    assert_eq!(data.largest_says, "top 14");
    assert_eq!(data.more, Some(("And 7 more, down to ".into(), "3 MB".into())));
}

/// No files and nothing used: the empty state, never a page of zeros.
#[test]
fn insights_of_an_empty_account_are_empty() {
    let fake = Fake::new();
    *fake.usage.lock().unwrap() = Ok((0, 1_000 * GB));
    let source = source(&fake, Arc::default());
    assert_eq!(source.insights(), &Insights::Empty);
}

/// Beebeeb unreachable, another refusal, the file list unreadable: each its own fixed sentence; Try again loads
/// (DW-0783b) and then answers.
#[test]
fn insights_that_cannot_load_say_why_and_try_again_reloads() {
    let fake = account();
    *fake.usage.lock().unwrap() = Err("offline".into());
    let mut source = source(&fake, Arc::default());
    assert_eq!(source.insights(), &Insights::Failed(INSIGHTS_OFFLINE.into()));

    *fake.usage.lock().unwrap() = Err("could not read storage".into());
    source.reload_insights();
    assert_eq!(source.insights(), &Insights::Loading);
    settle(&mut source);
    assert_eq!(source.insights(), &Insights::Failed(INSIGHTS_FAILED.into()));

    *fake.usage.lock().unwrap() = Ok((240 * GB, 1_000 * GB));
    fake.broken.store(true, Ordering::SeqCst);
    source.reload_insights();
    settle(&mut source);
    assert_eq!(source.insights(), &Insights::Failed(INSIGHTS_FAILED.into()));

    fake.broken.store(false, Ordering::SeqCst);
    source.reload_insights();
    settle(&mut source);
    assert_eq!(ready(&source).used, "240 GB");
}

/// Locked or signed out: no file name, at once and after; an unlock reads again.
#[test]
fn a_locked_vault_shows_no_insights_and_no_folders() {
    let fake = account();
    let mut source = source(&fake, Arc::default());
    assert!(matches!(source.keep(), Keep::Ready { .. }));
    fake.gate(GateState::Locked);
    assert_eq!(source.keep(), Keep::Failed, "at once");
    settle(&mut source);
    assert_eq!(source.insights(), &Insights::Failed(INSIGHTS_LOCKED.into()));
    assert_eq!(source.keep, Keep::Failed, "gone from memory");
    assert_eq!(source.sync().downloaded, "");

    // Unlocked again: only the panes the person opens read for the new session.
    fake.gate(GateState::Ready);
    source.pump(0.0);
    source.opened(Pane::Insights);
    source.opened(Pane::Sync);
    source.keep_opened();
    settle(&mut source);
    assert_eq!(ready(&source).used, "240 GB");
    assert!(matches!(source.keep(), Keep::Ready { .. }));
}

/// SYN-01: a Mac's view never says `Added` (only Windows' connect does), so the Sync pane read "Off" while Beebeeb was
/// in Finder. The Finder location's own readiness is what a Mac reads.
#[test]
fn a_macs_finder_location_is_read_from_the_finder_setup_not_the_windows_view() {
    let fake = account();
    fake.view.lock().unwrap().explorer = Explorer::Unknown;
    let platform = Arc::new(FakePlatform::default());
    let source = source(&fake, platform);
    assert!(!source.sync().in_explorer && !source.sync().finder_ready, "nothing ready: off");
    fake.finder_ready.store(true, Ordering::SeqCst);
    let sync = source.sync();
    assert!(sync.finder_ready, "the Finder location is ready");
    assert!(!sync.in_explorer, "and that is not Windows' navigation pane");
}

/// SYN-07 and BWD-04: the controls nothing honours on a Mac are not offered there.
#[cfg(target_os = "macos")]
#[test]
fn a_mac_does_not_offer_a_limit_or_a_metered_switch_nothing_applies() {
    let fake = account();
    let source = source(&fake, Arc::new(FakePlatform::default()));
    assert!(!source.shows(Control::DownloadLimit));
    assert!(!source.shows(Control::SyncOnMetered));
    assert!(!source.metered_control());
}

/// The Sync pane's reads: where sync stands from the handle's view, Open at login from the platform, the sizes on
/// this PC; Pause, Resume and Open at login go to the engine and the platform.
#[test]
fn the_sync_pane_reads_the_view_and_changes_go_to_the_engine_and_the_platform() {
    let fake = account();
    let platform = Arc::new(FakePlatform::default());
    let mut source = source(&fake, platform.clone());
    let sync = source.sync();
    assert!(sync.in_explorer);
    assert!(!sync.open_at_login);
    assert_eq!(sync.limit_gb, 50);
    assert_eq!(sync.offline, "1 item · 212 MB");
    assert_eq!(sync.downloaded, "0 B");
    assert_eq!(
        sync.status,
        SyncStatus::Running(crate::ui::status_line::CHECKING.to_string())
    );

    source.set_paused(true);
    settle(&mut source);
    assert_eq!(*fake.paused.lock().unwrap(), [true]);
    assert_eq!(source.sync().status, SyncStatus::Paused);
    source.set_paused(false);
    settle(&mut source);
    assert_ne!(source.sync().status, SyncStatus::Paused);

    source.set_open_at_login(true);
    settle(&mut source);
    assert!(platform.autostart_enabled().unwrap());
    assert!(source.sync().open_at_login);
}

/// Fix-all 2 (04-first-sync): the Sync pane, and the Finder page that shows the same words, never say "Up to date"
/// for a first list that did not come or a pull that failed: a server that answered 500 is a missing connection
/// ("Offline", as the flyout says), and "Up to date" only after the pull that came back.
#[test]
fn the_sync_pane_never_says_up_to_date_for_a_first_list_that_failed() {
    let fake = account();
    let source = source(&fake, Arc::default());
    let (before, good) = crate::engine_host::sync::tests::first_list_reports();
    let states = |status: &beebeeb_engine::engine_status::StatusPayload| {
        let mut view = fake.view.lock().unwrap();
        view.reported = Some(status.state);
        view.reported_reason = status.reason.as_ref().map(|r| r.code);
        view.last_check_at = status.last_tick_ok_at;
    };
    for (what, status) in &before {
        states(status);
        assert_eq!(
            source.sync().status,
            SyncStatus::Running(crate::frames::global::samples::OFFLINE.to_string()),
            "after {what}"
        );
    }
    states(&good);
    assert_eq!(
        source.sync().status,
        SyncStatus::Running(crate::ui::status_line::UP_TO_DATE.to_string()),
        "after the pull came back"
    );
}

/// Free up space reaches the engine for downloaded copies only; previews have no engine call.
#[test]
fn free_up_space_reaches_the_engine_for_downloaded_copies_only() {
    let fake = account();
    let mut source = source(&fake, Arc::default());
    source.clear(Kept::Previews);
    settle(&mut source);
    assert_eq!(*fake.freed.lock().unwrap(), 0);
    source.clear(Kept::Downloaded);
    settle(&mut source);
    assert_eq!(*fake.freed.lock().unwrap(), 1);
}

/// Keep on this PC: the tree by path, each folder with what it holds, its size and whether it is kept.
#[test]
fn keep_lists_the_folder_tree_with_sizes_and_the_kept_set() {
    let fake = account();
    let source = source(&fake, Arc::default());
    let Keep::Ready { folders, total_mb } = source.keep() else {
        panic!("the tree loaded");
    };
    assert_eq!(total_mb.round(), 7815.0);
    let names: Vec<&str> = folders.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["Papers", "Shoot"]);
    assert!(folders[0].kept && !folders[1].kept);
    assert_eq!(folders[0].count, "1 item");
    assert_eq!(folders[1].count, "12 items");
    assert!(folders[1].expandable);
    assert_eq!(folders[1].children[0].name, "Raw");
    assert_eq!(folders[1].children[0].mb, 4_000.0);
}

/// Apply: only the folders named, through the pin change, only while sync runs; the tree from before it goes, and is read
/// again when the dialog opens.
#[test]
fn apply_keep_changes_only_the_folders_named_while_sync_runs() {
    let fake = account();
    let mut source = source(&fake, Arc::default());
    fake.syncing.store(false, Ordering::SeqCst);
    source.apply_keep(&["d-shoot".into()], &[]);
    settle(&mut source);
    assert!(fake.kept_calls.lock().unwrap().is_empty());

    fake.syncing.store(true, Ordering::SeqCst);
    source.apply_keep(&["d-shoot".into()], &["d-papers".into()]);
    settle(&mut source);
    assert_eq!(
        *fake.kept_calls.lock().unwrap(),
        [("d-shoot".to_string(), true), ("d-papers".to_string(), false)]
    );
    assert_eq!(source.keep(), Keep::Failed, "nothing of the choice from before");
    source.keep_opened();
    assert_eq!(source.keep(), Keep::Loading);
    settle(&mut source);
    let Keep::Ready { folders, .. } = source.keep() else {
        panic!("the tree loaded");
    };
    assert!(!folders[0].kept && folders[1].kept);
}

/// The folder tree has a worker of its own: a switch pressed while it is read is stored before the tree is there.
#[test]
fn a_switch_pressed_while_the_tree_is_read_is_stored_first() {
    let fake = account();
    let platform = Arc::new(FakePlatform::default());
    let mut source = EngineDriveSettings::new(fake.clone(), platform.clone());
    // No pane is open: the tree is the one read of the local state.
    fake.after_read.arm_at(1);
    source.keep_opened();
    fake.after_read.reached();
    source.set_open_at_login(true);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !platform.autostart_enabled().unwrap() {
        assert!(Instant::now() < deadline, "the switch waited for the tree");
        std::thread::sleep(Duration::from_millis(2));
    }
    source.pump(0.0);
    assert_eq!(source.keep(), Keep::Loading, "the tree is still being read");
    fake.after_read.release();
    settle(&mut source);
    assert!(matches!(source.keep(), Keep::Ready { .. }));
}

/// Choose folders opened again right after an Apply: it says Loading until the Apply is through, and then shows what was
/// stored, never the choice from before.
#[test]
fn the_dialog_opened_right_after_an_apply_shows_what_was_applied() {
    let fake = account();
    let mut source = source(&fake, Arc::default());
    // The worker of the changes is held in a read, so the Apply waits behind it.
    fake.after_read.arm_at(fake.after_read.passes.load(Ordering::SeqCst) + 1);
    source.read_sizes_again();
    fake.after_read.reached();
    source.apply_keep(&["d-shoot".into()], &["d-papers".into()]);
    source.keep_opened();
    source.pump(0.0);
    assert_eq!(source.keep(), Keep::Loading);
    assert!(source.tree_out.is_none(), "the tree is not read beside the Apply");
    fake.after_read.release();
    // Twice: the tree is asked for while the Apply's answer is taken in.
    settle(&mut source);
    settle(&mut source);
    let Keep::Ready { folders, .. } = source.keep() else {
        panic!("the tree loaded");
    };
    assert!(!folders[0].kept && folders[1].kept, "what was applied");
}

/// Storage asks Beebeeb for the use once at its opening, for the bar and the insights both, and once more at Try again.
#[test]
fn storage_asks_the_use_once_and_again_at_try_again() {
    let fake = account();
    let mut source = EngineDriveSettings::new(fake.clone(), Arc::new(FakePlatform::default()));
    source.opened(Pane::Storage);
    settle(&mut source);
    assert_eq!(fake.in_usage.passes.load(Ordering::SeqCst), 1);
    assert_eq!(source.storage().used, "240 GB");
    assert!(matches!(source.insights(), Insights::Ready(_)));

    *fake.usage.lock().unwrap() = Ok((250 * GB, 1_000 * GB));
    source.reload_insights();
    settle(&mut source);
    assert_eq!(fake.in_usage.passes.load(Ordering::SeqCst), 2);
    assert_eq!(source.storage().used, "250 GB", "asked anew");
}

/// The Trash is listed for its size once, and again only after a move, after another count and for another account.
#[test]
fn the_trash_is_listed_again_only_when_it_may_have_changed() {
    let fake = account();
    *fake.trash_size.lock().unwrap() = Some(5 * GB as u64);
    let lists = || fake.trash_lists.load(Ordering::SeqCst);
    let mut source = EngineDriveSettings::new(fake.clone(), Arc::new(FakePlatform::default()));
    for _ in 0..2 {
        source.opened(Pane::Storage);
        settle(&mut source);
        assert_eq!((lists(), source.storage().trash.as_str()), (1, "5 GB"));
    }

    fake.trash_moves.fetch_add(1, Ordering::SeqCst);
    *fake.trash_size.lock().unwrap() = Some(6 * GB as u64);
    source.opened(Pane::Storage);
    settle(&mut source);
    assert_eq!((lists(), source.storage().trash.as_str()), (2, "6 GB"), "after a move");

    *fake.trash.lock().unwrap() = Ok(4);
    *fake.trash_size.lock().unwrap() = Some(7 * GB as u64);
    source.opened(Pane::Storage);
    settle(&mut source);
    assert_eq!((lists(), source.storage().trash.as_str()), (3, "7 GB"), "after another count");

    // Another account with as many items: the open pane is read again for it.
    *fake.account.lock().unwrap() = Some("other@beebeeb.io".into());
    *fake.trash_size.lock().unwrap() = Some(GB as u64);
    settle(&mut source);
    assert_eq!((lists(), source.storage().trash.as_str()), (4, "1 GB"), "after another account");
}

/// What the figures' worker holds of the first account is not said to the second, also when Beebeeb gives the second no
/// figure of its own.
#[test]
fn no_figure_of_the_first_account_is_said_to_the_second() {
    let fake = account();
    *fake.trash_size.lock().unwrap() = Some(5 * GB as u64);
    let mut source = EngineDriveSettings::new(fake.clone(), Arc::new(FakePlatform::default()));
    source.opened(Pane::Storage);
    settle(&mut source);
    // A use that no insights took yet.
    assert!(source.send(Ask::Usage));
    settle(&mut source);
    assert_eq!((source.storage().used.as_str(), source.storage().trash.as_str()), ("240 GB", "5 GB"));

    *fake.account.lock().unwrap() = Some("other@beebeeb.io".into());
    *fake.usage.lock().unwrap() = Err(AccountCallError::Offline.words().to_string());
    *fake.trash_size.lock().unwrap() = None;
    settle(&mut source);
    assert_eq!(source.storage().used, "");
    assert_eq!(source.storage().trash, "3 items", "the count of the second, no size of the first");
    assert_eq!(source.insights(), &Insights::Failed(INSIGHTS_OFFLINE.into()));
}

/// Every pane this source leaves unwired draws the shell's "not built yet" frame and no pane of values; the same
/// panes on the board's fixture draw values (the check can fail). Storage insights draws its own page.
#[test]
fn every_unwired_pane_draws_no_sample_value() {
    for (frame, pane) in [("DW-0744", Pane::Previews)] {
        let engine = drawn(
            frame,
            Box::new(EngineDriveSettings::new(account(), Arc::new(FakePlatform::default()))),
        );
        assert!(!engine.state.settings.wired(pane), "{frame}");
        assert!(has(&engine, "not-built"), "{frame}: the shell's frame");
        let texts = texts(&engine);
        for sample in ["240 GB", "18.4 GB", "1 TB", "50 GB", "Anna", "3 items"] {
            assert!(!texts.iter().any(|t| t.contains(sample)), "{frame} draws {sample}");
        }
        let board = drawn(frame, Box::new(BoardDrive::new()));
        assert!(!has(&board, "not-built"), "{frame}: the fixture draws its pane");
    }
    for (frame, pane) in [
        ("DW-0712", Pane::Storage),
        ("DW-0783", Pane::Insights),
        ("DW-0746", Pane::Sync),
        ("DW-0785", Pane::Bandwidth),
        ("DW-0790", Pane::Diagnostics),
    ] {
        let engine = drawn(
            frame,
            Box::new(EngineDriveSettings::new(account(), Arc::new(FakePlatform::default()))),
        );
        assert!(engine.state.settings.wired(pane), "{frame}");
        assert!(!has(&engine, "not-built"), "{frame} draws its own pane");
        let texts = texts(&engine);
        for sample in ["18.4 GB", "Anna", "3 items", "35.2", "94.0"] {
            // Storage's Trash row says what Beebeeb counted, and the fake counts three.
            if pane == Pane::Storage && sample == "3 items" {
                continue;
            }
            assert!(!texts.iter().any(|t| t.contains(sample)), "{frame} draws {sample}");
        }
    }
}

/// Storage (DW-0712, w14 bug 2): wired on the real source, and it draws what was read: the use, the rows by type
/// (largest first, from the insights), the Trash's count from Beebeeb. A Trash count that did not come draws nothing,
/// never a zero.
#[test]
fn storage_is_wired_and_draws_what_was_read() {
    let fake = account();
    let mut source = EngineDriveSettings::new(fake.clone(), Arc::new(FakePlatform::default()));
    assert!(source.wired(Pane::Storage));
    source.opened(Pane::Storage);
    settle(&mut source);
    let st = source.storage();
    assert_eq!((st.used.as_str(), st.total.as_str()), ("240 GB", "1 TB"));
    assert_eq!(st.trash, "3 items");
    assert!(!st.kinds.is_empty(), "the rows by type come from the insights' read");
    assert_eq!(st.kinds[0].1, "Photos and media", "largest first");
    assert!(st.kinds.iter().all(|(_, _, size)| !size.is_empty() && !size.contains('\u{b7}')));

    *fake.trash.lock().unwrap() = Err("down".into());
    let mut source = EngineDriveSettings::new(fake.clone(), Arc::new(FakePlatform::default()));
    source.opened(Pane::Storage);
    settle(&mut source);
    assert_eq!(source.storage().trash, "", "no count said, none drawn");
}

/// The Storage pane drawn on the real source shows the rows, not the shell's frame.
#[test]
fn storage_frame_draws_rows_not_the_placeholder() {
    let fake = account();
    let mut source = EngineDriveSettings::new(fake.clone(), Arc::new(FakePlatform::default()));
    source.opened(Pane::Storage);
    settle(&mut source);
    let rt = drawn("DW-0712", Box::new(source));
    assert!(!has(&rt, "not-built"));
    let texts = texts(&rt);
    assert!(texts.iter().any(|t| t.contains("3 items")), "{texts:?}");
}

/// Every Settings sidebar pane on the real engine's sources (the app's own `init_on_engine`): none draws the "not
/// built yet" frame while its source is bound.
#[path = "drive_settings_walk_tests.rs"]
mod walk;

fn drawn(frame: &'static str, drive: Box<dyn DriveSettings>) -> Runtime<State> {
    let mut state = crate::init();
    state.settings.drive = drive;
    // The sidebar's account head names a sample person: these tests look for sample values in the panes.
    state.account.source = None;
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, crate::view, (958.0, 1100.0), env);
    rt.on_key = Some(crate::shell::host::on_key);
    rt.poll = Some(crate::shell::host::poll);
    rt.frame(0.0);
    crate::frames::settings::go(&mut rt.state, frame);
    for _ in 0..3 {
        rt.frame(0.016);
        rt.settle_all();
    }
    rt
}

fn has(rt: &Runtime<State>, key: &str) -> bool {
    rt.elements()
        .into_iter()
        .any(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn texts(rt: &Runtime<State>) -> Vec<String> {
    rt.elements().into_iter().filter_map(|e| e.text).collect()
}

/// A change of account clears what was held (P2-5: nothing of account A shows under account B).
#[test]
fn a_change_of_account_clears_the_held_answer() {
    let fake = account();
    let mut source = source(&fake, Arc::default());
    assert!(matches!(source.keep(), Keep::Ready { .. }));
    assert!(source.usage.is_some());

    // B's use is held inside its call, and B's insights wait behind it (one worker, the use asked first): neither can
    // answer inside the pump below, which asks B's reads and drains the answers in one call. Unheld, a worker quicker
    // than that drain under load filled B's use before the checks of A's (win-30, 1 in 200 under load).
    fake.in_usage.arm_at(fake.in_usage.passes.load(Ordering::SeqCst) + 1);

    // Switch to account B.
    *fake.account.lock().unwrap() = Some("other@beebeeb.io".into());
    assert_eq!(
        source.insights(),
        &Insights::Loading,
        "at once, before a pump: nothing of A"
    );
    assert_eq!(source.keep(), Keep::Failed, "at once, before a pump");
    assert_eq!(source.storage().used, "", "at once, before a pump");
    source.pump(0.0);
    assert_eq!(source.keep(), Keep::Failed, "A's tree is gone, and none is read for B before the dialog opens");
    assert!(source.usage.is_none(), "A's usage is gone");
    assert!(source.on_pc.is_none(), "A's local sizes are gone");
    assert_eq!(source.insights, Insights::Loading, "A's insights are gone from memory");

    // The source asked a new read; B's state DB is A's, so nothing shows (task 2488).
    fake.in_usage.reached();
    fake.in_usage.release();
    settle(&mut source);
    assert!(source.on_pc.is_none(), "B owns no local state");
}

/// Task 2488: a local state database owned by another account reads as nothing for insights and the folder tree.
#[test]
fn another_accounts_local_state_reads_as_nothing() {
    // Account B's fake.
    let fake = Fake::with_account("other@beebeeb.io");
    let db = fake.db();
    file(&db, "d-papers", "Papers", 0, true);
    file(&db, "f-tax", "Papers/Taxes 2025.pdf", 212_000_000, false);
    db.set_recursive_pin("d-papers", true, 1_794_000_000).unwrap();

    // Sign in as account A.
    *fake.account.lock().unwrap() = Some("invented@beebeeb.io".into());
    let source = source(&fake, Arc::default());
    assert_eq!(source.keep(), Keep::Failed, "A never sees B's folders");
    assert!(source.on_pc.is_none(), "A never sees B's local sizes");
    // L186: the insights show the use from Beebeeb and no breakdown of B's files.
    match source.insights() {
        Insights::Ready(data) => {
            assert!(
                data.kinds.is_empty() && data.largest.is_empty() && data.more.is_none(),
                "A never sees B's kinds or largest files"
            );
            assert_eq!(data.totals, "0 files · 0 B");
        }
        other => panic!("the use is still shown, not {other:?}"),
    }
}

/// L185/L384: the Storage insights need each file's size and name alone, and count every file once.
#[test]
fn insights_count_every_file_of_the_account_once() {
    let fake = account();
    let (insights, usage) = reads::insights(&*fake, "invented@beebeeb.io", None);
    assert_eq!(usage, Some((240 * GB, 1_000 * GB)));
    match insights {
        Insights::Ready(data) => assert_eq!(data.totals, "14 files · 7.8 GB", "the same page as before"),
        other => panic!("insights are ready, not {other:?}"),
    }
}

/// A refused Apply (sync not running) sends a refusal the window can draw (P2-6).
#[test]
fn a_refused_apply_sends_a_toast() {
    let fake = account();
    let mut source = source(&fake, Arc::default());
    fake.syncing.store(false, Ordering::SeqCst);
    source.apply_keep(&["d-shoot".into()], &[]);
    settle(&mut source);
    assert_eq!(source.take_toast(), Some(KEEP_NOT_SYNCING));
    // Taken once.
    assert_eq!(source.take_toast(), None);
}

/// `opened(Insights)` reads again when what is held is older than `INSIGHTS_FRESH_FOR` (P2-3).
#[test]
fn opened_insights_reads_again_when_stale() {
    let fake = account();
    let mut source = source(&fake, Arc::default());
    assert!(matches!(source.insights(), Insights::Ready(_)));

    // Fresh: opened does not ask again.
    source.opened(Pane::Insights);
    assert!(!source.insights_reading, "fresh: no new read");

    // Make stale.
    source.insights_at = Some(Instant::now() - INSIGHTS_FRESH_FOR - Duration::from_secs(1));
    source.opened(Pane::Insights);
    assert!(source.insights_reading, "stale: a new read is asked");
}

/// The words a page shows for sizes, counts and long paths.
#[test]
fn sizes_counts_and_paths_read_as_the_board_writes_them() {
    assert_eq!(size_words(240 * GB), "240 GB");
    assert_eq!(size_words(221_600_000_000), "221.6 GB");
    assert_eq!(size_words(940_000_000), "940 MB");
    assert_eq!(size_words(1_000 * GB), "1 TB");
    assert_eq!(size_words(512), "512 B");
    assert_eq!(count_words(3_140, "file", "files"), "3,140 files");
    assert_eq!(count_words(1, "item", "items"), "1 item");
    let long = "Backups/Invented-Laptop/Desktop/Screen recording 14 Oct.mov";
    let shown = cut_middle(long);
    assert!(
        shown.ends_with("Screen recording 14 Oct.mov") && shown.contains('\u{2026}'),
        "{shown}"
    );
    assert_eq!(shown.chars().count(), 49);
    assert_eq!(cut_middle("Short/path.txt"), "Short/path.txt");
}

/// Wait until the worker has nothing left (at most 30 s), without pumping: the test decides when the window looks.
fn worker_done(pending: &AtomicUsize) {
    let deadline = Instant::now() + HOLD_FOR;
    while pending.load(Ordering::SeqCst) > 0 {
        assert!(Instant::now() < deadline, "the worker did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn frames(rt: &mut Runtime<State>) {
    for _ in 0..3 {
        rt.frame(0.016);
        rt.settle_all();
    }
}

/// Names and figures of the first account (`account()`), as Storage insights draws them.
const OF_THE_FIRST: [&str; 5] = ["Archive.zip", "Clip one.mov", "Taxes 2025.pdf", "240 GB", "Take 9.mp4"];

/// Insights worked out for one account and landing after a lock: dropped, in the window and in memory.
#[test]
fn insights_landing_after_a_lock_are_dropped() {
    let fake = account();
    // The insights read the local state once.
    fake.after_read.arm_at(1);
    let mut source = opened_source(&fake, Arc::new(FakePlatform::default()), Pane::Insights);
    fake.after_read.reached();
    fake.gate(GateState::Locked);
    source.pump(0.0);
    fake.after_read.release();
    settle(&mut source);
    assert_eq!(source.insights(), &Insights::Failed(INSIGHTS_LOCKED.into()));
    assert_eq!(
        source.insights,
        Insights::Failed(INSIGHTS_LOCKED.into()),
        "no name of it in memory"
    );
    assert!(source.usage.is_none() && source.on_pc.is_none());
    assert_eq!(source.keep, Keep::Failed);
}

/// Insights worked out for one account and landing after another account opened the vault: never drawn. Asserted
/// on the element tree, while the second account's own answer is still held back (so nothing has replaced it).
#[test]
fn insights_of_one_account_landing_under_another_are_never_drawn() {
    let fake = account();
    fake.after_read.arm_at(1);
    // The second ask for the use is the second account's.
    fake.in_usage.arm_at(2);
    let source = opened_source(&fake, Arc::new(FakePlatform::default()), Pane::Insights);
    let pending = source.pending.clone();
    fake.after_read.reached();
    let mut rt = drawn("DW-0783", Box::new(source));

    // The first account locks; another one signs in and unlocks. The window sees each.
    fake.gate(GateState::Locked);
    frames(&mut rt);
    assert!(texts(&rt).iter().any(|t| t == INSIGHTS_LOCKED), "the locked sentence");
    *fake.account.lock().unwrap() = Some("other@beebeeb.io".into());
    *fake.usage.lock().unwrap() = Ok((5 * GB, 100 * GB));
    fake.gate(GateState::Ready);
    frames(&mut rt);

    // The first account's answer lands now; the second account's is held inside its ask for the use.
    fake.after_read.release();
    fake.in_usage.reached();
    frames(&mut rt);
    let drawn_now = texts(&rt);
    for theirs in OF_THE_FIRST {
        assert!(
            !drawn_now.iter().any(|t| t.contains(theirs)),
            "{theirs} of the first account is drawn"
        );
    }
    assert_eq!(rt.state.settings.drive.insights(), &Insights::Loading);
    assert_eq!(rt.state.settings.drive.keep(), Keep::Failed);
    assert_eq!(rt.state.settings.drive.storage().used, "");

    // The second account's own answer: its use, and no file of the first (the local state is not its own).
    fake.in_usage.release();
    worker_done(&pending);
    frames(&mut rt);
    let drawn_now = texts(&rt);
    assert!(drawn_now.iter().any(|t| t.contains("5 GB")), "the second account's use");
    for theirs in OF_THE_FIRST {
        assert!(
            !drawn_now.iter().any(|t| t.contains(theirs)),
            "{theirs} of the first account is drawn"
        );
    }
}

/// Changes one account asked for that the worker reaches after another account signed in: none is made, for
/// anyone.
#[test]
fn a_change_asked_by_one_account_is_not_made_for_the_next() {
    let fake = account();
    let platform = Arc::new(FakePlatform::default());
    // The worker is held in its first read while the changes queue up behind it.
    fake.after_read.arm_at(1);
    let mut source = opened_source(&fake, platform.clone(), Pane::Sync);
    fake.after_read.reached();
    source.set_paused(true);
    source.set_open_at_login(true);
    source.clear(Kept::Downloaded);
    source.apply_keep(&["d-shoot".into()], &["d-papers".into()]);

    *fake.account.lock().unwrap() = Some("other@beebeeb.io".into());
    source.pump(0.0);
    fake.after_read.release();
    settle(&mut source);
    assert!(
        fake.paused.lock().unwrap().is_empty(),
        "sync was paused for another account"
    );
    assert!(!platform.autostart_enabled().unwrap(), "open at login was changed");
    assert_eq!(*fake.freed.lock().unwrap(), 0, "space was freed for another account");
    assert!(
        fake.kept_calls.lock().unwrap().is_empty(),
        "folders were changed for another account"
    );
    assert_eq!(
        source.take_toast(),
        None,
        "the refusal belongs to the account that left"
    );
}

/// The same, landing after a lock: no change is made in a locked vault.
#[test]
fn a_change_the_worker_reaches_after_a_lock_is_not_made() {
    let fake = account();
    let platform = Arc::new(FakePlatform::default());
    fake.after_read.arm_at(1);
    let mut source = opened_source(&fake, platform.clone(), Pane::Sync);
    fake.after_read.reached();
    source.set_paused(true);
    source.set_open_at_login(true);
    fake.gate(GateState::Locked);
    fake.after_read.release();
    // The window has not looked yet: the refusal is of its generation, and is said.
    worker_done(&source.pending);
    assert!(fake.paused.lock().unwrap().is_empty());
    assert!(!platform.autostart_enabled().unwrap());
    settle(&mut source);
    assert!(fake.paused.lock().unwrap().is_empty());
}

/// A change that cannot be asked, or that the engine refuses, is said in the window's toast, never a log line only.
#[test]
fn a_change_that_does_not_happen_is_said() {
    let fake = account();
    let mut source = source(&fake, Arc::default());
    fake.pause_fails.store(true, Ordering::SeqCst);
    source.set_paused(true);
    settle(&mut source);
    assert_eq!(source.take_toast(), Some(PAUSE_FAILED));
    assert_eq!(source.take_toast(), None, "taken once");

    fake.gate(GateState::Locked);
    source.set_paused(true);
    assert_eq!(source.take_toast(), Some(CHANGE_LOCKED), "at once, before a pump");
    settle(&mut source);
    source.clear(Kept::Downloaded);
    assert_eq!(source.take_toast(), Some(CHANGE_LOCKED));
    settle(&mut source);
    assert_eq!(*fake.freed.lock().unwrap(), 0);
    assert!(fake.paused.lock().unwrap().is_empty());
}

/// The app's own glue (`impl DriveEngine for Engine`), against a real engine handle with no one signed in: no
/// account, no local state handed out (and why), no use asked of Beebeeb, no folder kept.
#[test]
fn the_engines_own_glue_hands_out_nothing_with_no_one_signed_in() {
    use beebeeb_engine::app::{Engine, EngineConfig};
    let (host, _messages) = beebeeb_engine::host::ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: "drive-settings-test-slot".into(),
        state_dir: crate::engine_host::tests::process_state_dir(),
        api_base: crate::engine_host::open::ApiBase::engine_default().origin().to_string(),
    };
    let engine = Engine::open(
        &beebeeb_engine::identity::TEST,
        config,
        host,
        beebeeb_engine::signin::memory_store::MemoryCredentials::default(),
    )
    .expect("the engine opens");
    engine.restore();
    assert_eq!(DriveEngine::account(&engine), None);
    assert_ne!(DriveEngine::view(&engine).gate, GateState::Ready);
    assert_eq!(
        DriveEngine::local_state(&engine, |_| ()),
        Err(LocalStateRefused::SignedOut)
    );
    assert!(DriveEngine::storage_info(&engine).is_err());
    assert!(DriveEngine::set_kept(&engine, "an-invented-id", true).is_err());
    assert!(!DriveEngine::syncing(&engine));
    // The limits are this PC's: read without a session, and never changed without the session of a press.
    assert_eq!(DriveEngine::session(&engine), engine.session_turn());
    let found = DriveEngine::limits(&engine).expect("the settings file reads");
    let change = TransferLimitsChange {
        upload_kib_per_s: Some(found.upload_kib_per_s + 1),
        ..TransferLimitsChange::default()
    };
    assert!(DriveEngine::set_limits(&engine, engine.session_turn(), change).is_err());
    assert_eq!(DriveEngine::limits(&engine), Ok(found), "nothing was written");
}

/// L184: the app's own glue on a real handle, signed in on the fake API: the local read and the insights answer
/// from that account's state (a kept folder, its files), and the use comes from the account's server.
#[test]
fn the_engines_glue_reads_the_signed_in_accounts_state() {
    use beebeeb_engine::app::{Engine, EngineConfig};
    use beebeeb_engine::host::ChannelHost;
    use beebeeb_engine::identity::TEST;
    use beebeeb_engine::signin::memory_store::MemoryCredentials;
    use beebeeb_engine::test_api::FakeApi;
    use beebeeb_engine::test_api::fake_account::{FakeAccount, TEST_PHRASE, account_handler};

    const PASSWORD: &str = "an invented password for the settings glue";
    let (account, phrase) = FakeAccount::register("glue-settings@example.eu", PASSWORD, TEST_PHRASE);
    let account = Arc::new(account);
    let api = FakeApi::start(account_handler(account.clone()));
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: "drive-settings-glue-slot".into(),
        state_dir: crate::engine_host::tests::process_state_dir(),
        api_base: api.base.clone(),
    };
    let engine = Arc::new(Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("opens"));
    engine.restore();
    engine
        .sign_in_password(&account.email, zeroize::Zeroizing::new(PASSWORD.into()))
        .expect("the fake accepts the password");
    engine
        .unlock_with_phrase(zeroize::Zeroizing::new(phrase))
        .expect("the phrase unlocks");
    assert_eq!(engine.gate(), GateState::Ready);

    // This account's local state: a kept folder with a document and a clip in it.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let db = StateDb::open(&path).unwrap();
    file(&db, "d-papers", "Papers", 0, true);
    file(&db, "f-tax", "Papers/Taxes 2025.pdf", 212_000_000, false);
    file(&db, "f-clip", "Papers/Clip one.mov", 4 * GB, false);
    db.set_recursive_pin("d-papers", true, 1_794_000_000).unwrap();
    db.set_owner(&Identity::new(Some(&account.user_id), Some(&account.email)))
        .unwrap();
    drop(db);
    engine.use_local_state_for_test(path);

    let who = DriveEngine::account(&*engine).expect("the signed-in account");
    assert!(still_for(&*engine, &who));
    // The local reads: the folder tree and the kept sizes of this account's state.
    let sent = Mutex::new(Vec::new());
    let send = |answer| sent.lock().unwrap().push(answer);
    reads::read_sizes(&*engine, &who, &send);
    reads::read_tree(&*engine, &who, &send);
    let sent = sent.into_inner().unwrap();
    let keep = sent.iter().find_map(|a| match a {
        Answer::Keep(keep) => Some(keep.clone()),
        _ => None,
    });
    match keep {
        Some(Keep::Ready { folders, .. }) => {
            assert_eq!(folders.len(), 1);
            assert_eq!(folders[0].name, "Papers");
            assert!(folders[0].kept, "the pinned folder reads as kept");
        }
        other => panic!("the tree is this account's, not {other:?}"),
    }
    assert!(
        sent.iter().any(|a| matches!(a, Answer::OnThisPc(Some(_)))),
        "the on-this-PC sizes are read"
    );
    // The insights: this account's files, and the use the server names.
    let (insights, usage) = reads::insights(&*engine, &who, None);
    assert_eq!(usage, DriveEngine::storage_info(&*engine).ok());
    assert!(usage.is_some(), "the fake answers the use");
    match insights {
        Insights::Ready(data) => assert_eq!(data.totals, "2 files · 4.2 GB"),
        other => panic!("insights are ready, not {other:?}"),
    }
}

/// App activity (DW-0790): with Diagnostics open every pump past the interval adds a sample; on any other pane the
/// sampler is stopped and the page has no rows.
#[test]
fn app_activity_samples_only_while_diagnostics_is_open() {
    struct Steady;
    impl app_activity::Probe for Steady {
        fn read(&mut self) -> app_activity::Reading {
            app_activity::Reading {
                cpu_percent: 2.0,
                memory_bytes: 100_000_000,
                ..Default::default()
            }
        }
    }
    let fake = account();
    let mut source = EngineDriveSettings::new(fake, Arc::new(FakePlatform::default()));
    source.activity = app_activity::AppActivity::with_probe(Box::new(Steady), Duration::ZERO);
    settle(&mut source);
    source.opened(Pane::Storage);
    source.pump(0.0);
    assert!(source.diagnostics().activity.is_empty(), "closed: no sampling");
    source.opened(Pane::Diagnostics);
    let mut last = 0;
    for _ in 0..3 {
        let (changed, more) = source.pump(0.0);
        assert!(changed && more);
        let now = source.diagnostics().activity[0].samples.len();
        assert_eq!(now, last + 1);
        last = now;
    }
    source.opened(Pane::Storage);
    source.pump(0.0);
    assert!(source.diagnostics().activity.is_empty(), "left: the sampler stopped");
}

/// The window leaving Settings while Diagnostics is open stops the sampler, as leaving the pane does.
#[test]
fn closing_settings_on_diagnostics_stops_the_sampler() {
    struct Idle;
    impl app_activity::Probe for Idle {
        fn read(&mut self) -> app_activity::Reading {
            app_activity::Reading::default()
        }
    }
    let fake = account();
    let mut source = EngineDriveSettings::new(fake, Arc::new(FakePlatform::default()));
    source.activity = app_activity::AppActivity::with_probe(Box::new(Idle), Duration::ZERO);
    settle(&mut source);
    source.opened(Pane::Diagnostics);
    source.pump(0.0);
    assert!(source.activity.running());
    let drive: &mut dyn DriveSettings = &mut source;
    drive.closed();
    assert!(!source.activity.running(), "the window closed: nothing samples");
    let (_, more) = source.pump(0.0);
    assert!(!more, "and nothing asks for a frame");
    assert!(source.diagnostics().activity.is_empty());
}

/// dm-65 (a Mac): Downloaded files is the sum of the materialised copies that are not kept; Clear… evicts each.
#[test]
fn a_macs_downloaded_size_is_the_materialised_copies_and_clear_evicts_each() {
    use crate::engine_host::macos_downloaded::fake::Fake as Materialised;
    let fake = account();
    let system = Materialised::new(&[("mov", 367_000_000), ("doc", 2_000_000)]);
    let sent = Mutex::new(Vec::new());
    reads::read_sizes_with(&*fake, "invented@beebeeb.io", &|a| sent.lock().unwrap().push(a), Some(&system));
    let downloaded = sent.into_inner().unwrap().into_iter().find_map(|a| match a {
        Answer::OnThisPc(Some(on)) => Some(on.downloaded),
        _ => None,
    });
    assert_eq!(downloaded, Some(369_000_000));
    assert!(!free_up(&*fake, Some(&system)));
    assert_eq!(*system.evicted.lock().unwrap(), ["mov", "doc"]);
    assert_eq!(*fake.freed.lock().unwrap(), 0, "the engine's own free up is not used on a Mac");
}

/// The use and the Trash that got no answer are asked again once Beebeeb was reached, and not a second time when the
/// end of a sync asked for them in the same poll.
#[test]
fn figures_that_got_no_answer_are_asked_again_once() {
    let fake = Fake::new();
    let away = |kind: AccountCallError| kind.words().to_string();
    *fake.usage.lock().unwrap() = Err(away(AccountCallError::Unavailable));
    *fake.trash.lock().unwrap() = Err(away(AccountCallError::Offline));
    let mut source = EngineDriveSettings::new(fake.clone(), Arc::new(FakePlatform::default()));
    source.opened(Pane::Storage);
    settle(&mut source);
    assert!(source.usage_unreached && source.trash_unreached);

    source.opened(Pane::Storage);
    assert!(!source.usage_unreached && !source.trash_unreached, "asked already");
    settle(&mut source);

    *fake.usage.lock().unwrap() = Ok((1, 2));
    *fake.trash.lock().unwrap() = Err(away(AccountCallError::ServerError));
    assert!(source.ask_again());
    settle(&mut source);
    assert_eq!(source.usage, Some((1, 2)));
    assert!(!source.usage_unreached && !source.trash_unreached, "a refusal is an answer");
}

/// A person who was not told yet, and the source once it asked.
fn untold(platform: &Arc<FakePlatform>) -> (Arc<Fake>, EngineDriveSettings<Fake>) {
    let fake = Fake::new();
    fake.start_told.store(false, Ordering::SeqCst);
    let mut source = EngineDriveSettings::new(fake.clone(), platform.clone());
    settle(&mut source);
    (fake, source)
}

#[test]
fn beebeeb_says_once_that_it_does_not_open_at_login() {
    let platform = Arc::new(FakePlatform::default());
    let (fake, mut source) = untold(&platform);
    assert_eq!(source.start_note(), Some(START_OFF));
    assert!(source.start_note_unseen());
    assert!(!fake.start_told.load(Ordering::SeqCst), "not before it was on screen");

    source.start_note_shown();
    source.start_note_shown();
    settle(&mut source);
    assert!(fake.start_told.load(Ordering::SeqCst));
    assert_eq!(source.start_note(), Some(START_OFF), "it stands for the rest of this run");
    assert!(!source.start_note_unseen());

    let mut next = EngineDriveSettings::new(fake, platform.clone());
    settle(&mut next);
    assert_eq!(next.start_note(), None);
    assert!(platform.autostart_writes().is_empty());
}

#[test]
fn nothing_is_said_where_it_opens_or_was_told() {
    let platform = Arc::new(FakePlatform::default());
    platform.set_autostart(true).unwrap();
    let (_, source) = untold(&platform);
    assert_eq!(source.start_note(), None, "it opens at login");

    let mut source = EngineDriveSettings::new(Fake::new(), Arc::new(FakePlatform::default()));
    settle(&mut source);
    assert_eq!(source.start_note(), None, "it was told");
}

#[test]
fn turn_on_turns_it_on_and_the_line_goes() {
    let platform = Arc::new(FakePlatform::default());
    let (fake, mut source) = untold(&platform);
    assert!(platform.autostart_writes().is_empty(), "never without the press");
    source.turn_start_on();
    assert_eq!(source.start_note(), None, "at the press");
    settle(&mut source);
    assert_eq!(platform.autostart_writes(), [true]);
    assert_eq!(source.start_note(), None);
    assert!(fake.start_told.load(Ordering::SeqCst));
    assert!(source.sync().open_at_login);
}

#[test]
fn a_turn_on_that_did_not_work_says_so_in_the_line() {
    let platform = Arc::new(FakePlatform::default());
    let (_, mut source) = untold(&platform);
    platform.autostart_fails.store(true, Ordering::SeqCst);
    source.turn_start_on();
    settle(&mut source);
    assert_eq!(source.start_note(), Some(OPEN_AT_LOGIN_FAILED));
    assert_eq!(source.take_toast(), None, "the line says it");
    assert!(!source.sync().open_at_login);

    platform.autostart_fails.store(false, Ordering::SeqCst);
    source.turn_start_on();
    settle(&mut source);
    assert_eq!(source.start_note(), None);
    assert!(source.sync().open_at_login);
}

#[test]
fn off_in_settings_is_an_answer() {
    let platform = Arc::new(FakePlatform::default());
    let (fake, mut source) = untold(&platform);
    source.set_open_at_login(false);
    settle(&mut source);
    assert!(fake.start_told.load(Ordering::SeqCst));
    assert_eq!(source.start_note(), None);
}

#[test]
fn over_a_lock_the_line_is_hidden_and_comes_back() {
    let (fake, mut source) = untold(&Arc::default());
    fake.gate(GateState::Locked);
    source.pump(0.0);
    assert_eq!(source.start_note(), None);
    fake.gate(GateState::Ready);
    settle(&mut source);
    assert_eq!(source.start_note(), Some(START_OFF));
}
