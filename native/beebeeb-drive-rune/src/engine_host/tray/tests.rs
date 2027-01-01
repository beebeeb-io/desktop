//! The flyout on the real engine (`EngineTraySource`): the host's fold of the engine's reports, what the
//! state database says, and real engine handles from signed out to locked, on credential stores in memory
//! and the engine's fake API on loopback. An engine handle is on the process's state folder (the engine
//! refuses another), which `engine_host::tests` writes: nothing here writes in it. The database tests use
//! a database of their own. Every name is invented.

use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use beebeeb_engine::app::{Engine, EngineConfig};
use beebeeb_engine::engine_status::{Activity, Reason, plain_status};
use beebeeb_engine::host::{ChannelHost, EngineEvent, EngineStatus, HostMessage, PauseChanged, PauseState};
use beebeeb_engine::identity::TEST;
use beebeeb_engine::runner::EngineRunner;
use beebeeb_engine::signin::memory_store::MemoryCredentials;
use beebeeb_engine::state_db::{FileEntry, ItemKind, LocalActivityEventInput, TransferActivityInput};
use beebeeb_engine::test_api::fake_account::{FakeAccount, TEST_PHRASE, start_fake};
use beebeeb_engine::unknown_check::StartupGuardProgress;
use zeroize::Zeroizing;

use super::*;
use crate::engine_host::open::{self, Opened};
use crate::frames::tray::source::{Action, BoardFixture, Changes, FRAMES, Hidden, Status, What};
use crate::shell::actions::EngineActions;
use crate::shell::tray::tray_model;

const EMAIL: &str = "tray-lane@example.eu";
const PASSWORD: &str = "an invented password for the tray";

/// An engine handle of its own, signed out: credential stores of its own in memory, the API at `api_base`.
fn engine_at(api_base: &str) -> Arc<Engine<MemoryCredentials>> {
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: "tray-test-slot".into(),
        state_dir: crate::engine_host::tests::process_state_dir(),
        api_base: api_base.to_string(),
    };
    let engine = Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the engine opens");
    engine.restore();
    Arc::new(engine)
}

/// A signed-out engine whose API is the test build's closed loopback port: it reaches nothing.
fn offline_engine() -> Arc<Engine<MemoryCredentials>> {
    engine_at(open::ApiBase::engine_default().origin())
}

/// The host's side of `engine` (`LiveEngine`), with a queue the test sends the engine's reports into.
fn live_on(engine: &Arc<Engine<MemoryCredentials>>) -> (Arc<LiveEngine<MemoryCredentials>>, mpsc::Sender<HostMessage>) {
    let (reports, messages) = mpsc::channel();
    let opened = Opened {
        engine: engine.clone(),
        identity: &TEST,
        gate: engine.gate(),
    };
    (Arc::new(LiveEngine::new(&opened, messages)), reports)
}

fn report(status: beebeeb_engine::engine_status::StatusPayload) -> HostMessage {
    HostMessage::Event(EngineEvent::Status(EngineStatus {
        status,
        startup_guard: StartupGuardProgress::default(),
    }))
}

fn plain(state: &str) -> HostMessage {
    report(plain_status(state, None, None))
}

fn syncing(files: u32, total: u64, done: u64) -> HostMessage {
    let mut status = plain_status("syncing", None, None);
    status.activity = Some(Activity {
        files_remaining: files,
        bytes_total: total,
        bytes_done: done,
    });
    report(status)
}

fn error(code: &'static str) -> HostMessage {
    let mut status = plain_status("error", None, None);
    status.reason = Some(Reason { code, detail: None });
    report(status)
}

/// The engine's `paused` while it holds sync itself (`power::PausedFor`).
fn held(hold: beebeeb_engine::power::PausedFor) -> HostMessage {
    let mut status = plain_status("paused", None, None);
    status.reason = Some(Reason {
        code: hold.code(),
        detail: None,
    });
    report(status)
}

fn metered() -> HostMessage {
    held(beebeeb_engine::power::PausedFor::Metered)
}

fn pause(state: PauseState) -> HostMessage {
    HostMessage::Event(EngineEvent::PauseChanged(PauseChanged { state }))
}

/// `idle` at the end of a check that reached Beebeeb: the report carries the check's time
/// (`StatusTracker::finish_tick`). A plain `idle` carries none, as the engine's own `idle` does when the
/// files of its first check are done before the check is.
fn idle_after_check() -> HostMessage {
    let mut status = plain_status("idle", None, None);
    status.last_tick_ok_at = Some(1_794_000_000);
    report(status)
}

/// A task that never ends in the account's engine slot: `Engine::is_syncing` says true, as it does while the
/// engine runs, and the handle's view says it runs, as a start leaves it (S1: the b reads the view). Nothing syncs,
/// so nothing is written in the process's state folder. The task never runs; the runtime that holds it is returned
/// to outlive the reads. Nothing that holds it may stop the engine (a stop waits for the task).
fn hold_running(engine: &Engine<MemoryCredentials>) -> tokio::runtime::Runtime {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a runtime for the slot's task");
    let task = runtime.spawn(std::future::pending::<()>());
    let account = engine.accounts().active_account().expect("the account");
    *account.engine.try_lock().expect("the engine slot is free") = Some(EngineRunner::for_test_with_task(task));
    engine.set_view_for_test(|view| view.start = Start::Running);
    runtime
}

/// Every report the engine sends moves the one view the flyout and the b read; the resume switch is no
/// report (never "idle"), and every other message leaves the view as it was.
#[test]
fn each_report_of_the_engine_moves_the_view_the_flyout_and_the_b_read() {
    let engine = offline_engine();
    let (live, reports) = live_on(&engine);
    assert_eq!(
        report_of(&live.status_view()),
        Report::Unknown,
        "before the first report"
    );
    let steps = [
        (plain("running"), "running", Report::Starting, EngineState::Checking),
        (
            syncing(3, 4_000, 1_000),
            "syncing",
            Report::Syncing,
            EngineState::Syncing,
        ),
        // The files that moved during the first check are done; the check goes on.
        (plain("idle"), "idle", Report::Starting, EngineState::Checking),
        (idle_after_check(), "idle", Report::Idle, EngineState::Idle),
        (
            pause(PauseState::Paused),
            "paused",
            Report::Quiet,
            EngineState::Checking,
        ),
        // 090b: the engine's own hold on a metered connection (the flyout offers Sync anyway); the icon waits.
        (metered(), "paused", Report::Metered, EngineState::Waiting),
        // And while the system saves its battery.
        (
            held(beebeeb_engine::power::PausedFor::BatterySaver),
            "paused",
            Report::Saver,
            EngineState::Waiting,
        ),
        (pause(PauseState::Idle), "", Report::Unknown, EngineState::Checking),
        (plain("offline"), "offline", Report::Offline, EngineState::Offline),
        (error("timeout"), "error", Report::ServerError, EngineState::Offline),
        (
            error(beebeeb_engine::engine_status::REASON_ENGINE_ERROR),
            "error",
            Report::Failed,
            EngineState::Error,
        ),
        (
            error(beebeeb_engine::engine_status::REASON_AUTH),
            "error",
            Report::Unknown,
            EngineState::Checking,
        ),
    ];
    for (message, state, expected, b) in steps {
        reports.send(message).unwrap();
        assert_eq!(live.drain(), 1, "one message taken");
        let view = live.status_view();
        assert_eq!(
            (view.state.as_str(), report_of(&view), engine_state(&view)),
            (state, expected, b),
            "after {state:?}"
        );
    }
    // A sync's numbers, and none of them after the next report.
    reports.send(syncing(3, 4_000, 1_000)).unwrap();
    live.drain();
    assert_eq!(
        progress_of(&live.status_view()),
        Progress {
            files_remaining: Some(3),
            bytes_total: Some(4_000),
            bytes_done: Some(1_000),
        }
    );
    reports.send(plain("idle")).unwrap();
    live.drain();
    assert_eq!(progress_of(&live.status_view()), Progress::default());
    // Any other message is dropped.
    reports
        .send(HostMessage::Event(EngineEvent::KeptFolderChanged))
        .unwrap();
    assert_eq!(live.drain(), 1);
    assert_eq!(live.status_view().state, "idle");
    assert_eq!(live.drain(), 0, "the queue is empty");
}

/// The lead's rule for the fold: a drain from the flyout moves what the main window reads, and the main
/// window's drain (its session, read every frame) moves what the flyout reads.
#[test]
fn a_drain_from_the_flyout_moves_what_the_main_window_reads_and_back() {
    let engine = offline_engine();
    let (live, reports) = live_on(&engine);
    let tray = EngineTraySource::new(live.clone());

    reports.send(plain("offline")).unwrap();
    assert_eq!(tray.facts().report, Report::Offline, "the flyout read it");
    assert_eq!(live.drain(), 0, "the flyout's read took it from the queue");
    assert_eq!(
        live.status_view().state,
        "offline",
        "the main window reads the same report"
    );

    reports.send(idle_after_check()).unwrap();
    let _ = live.session();
    assert_eq!(live.drain(), 0, "the main window's read took it");
    assert_eq!(
        tray.facts().report,
        Report::Idle,
        "the flyout reads what the main window took"
    );
}

/// What a facts read reports, with the flyout's words: every text a person sees.
fn texts(snapshot: &Snapshot) -> Vec<String> {
    let name = AppIdentity::CURRENT.product_name();
    let mut out = vec![snapshot.status.title(name)];
    out.extend(snapshot.status.line(name));
    out.extend(snapshot.status.code().map(str::to_string));
    out.extend(snapshot.button.map(|(action, _)| action.label().to_string()));
    match &snapshot.changes {
        Changes::Hidden(why) => out.extend([why.title().to_string(), why.sentence(name)]),
        Changes::Empty { text } => out.push(text.clone()),
        Changes::Loading | Changes::Failed => {}
        Changes::Rows { rows, .. } => {
            for row in rows {
                out.push(row.name.clone());
                out.push(match &row.what {
                    What::Done { text, .. } | What::Moving { text, .. } | What::Failed { text } => text.clone(),
                });
            }
        }
    }
    out
}

/// The board's sample data: every row of every flyout frame, and every status line that carries a
/// number (counts, sizes, a version, a code). The copy around them is the running app's too.
fn sample_data() -> Vec<String> {
    let name = AppIdentity::CURRENT.product_name();
    let mut data = Vec::new();
    for frame in FRAMES {
        let snapshot = BoardFixture::frame(frame).expect("a flyout frame").snapshot();
        let code = snapshot.status.code().map(str::to_string);
        let speed = match &snapshot.status {
            Status::Syncing { speed, .. } => speed.clone(),
            _ => None,
        };
        for text in [
            Some(snapshot.status.title(name)),
            snapshot.status.line(name),
            code,
            speed,
        ]
        .into_iter()
        .flatten()
        .filter(|text| text.chars().any(|c| c.is_ascii_digit()))
        {
            data.push(text);
        }
        if let Changes::Rows { rows, .. } = &snapshot.changes {
            for row in rows {
                data.push(row.name.clone());
                if let What::Done { text, .. } | What::Moving { text, .. } | What::Failed { text } = &row.what
                    && text != "Moved to Trash on this PC"
                {
                    data.push(text.clone());
                }
            }
        }
    }
    data.sort();
    data.dedup();
    data
}

fn assert_no_sample_data(snapshot: &Snapshot, state: &str) {
    let data = sample_data();
    assert!(
        data.len() >= 30 && data.iter().any(|sample| sample == "Moodboard v3.pdf"),
        "the instrument reads the board ({} strings)",
        data.len()
    );
    for text in texts(snapshot) {
        for sample in &data {
            assert!(
                !text.contains(sample.as_str()),
                "{state}: the board's {sample:?} reached the running app's flyout ({text:?})"
            );
        }
    }
}

/// Signed out on a real engine: the board's sign-in state, no file names, nothing read from the board.
#[test]
fn a_signed_out_engine_shows_signed_out_and_no_file_names() {
    let engine = offline_engine();
    assert_eq!(engine.gate(), EngineGate::SignedOut);
    let (live, _reports) = live_on(&engine);
    let snapshot = EngineTraySource::new(live.clone()).snapshot();
    assert_eq!(snapshot.status, Status::SignedOut);
    assert_eq!(snapshot.changes, Changes::Hidden(Hidden::SignedOut));
    assert_eq!(snapshot.button, Some((Action::SignIn, true)));
    assert!(
        !snapshot.explorer_ready,
        "Cloud Files is not wired: never in File Explorer"
    );
    assert_no_sample_data(&snapshot, "signed out");
    let b = live.tray_inputs();
    assert!(!b.signed_in && !b.session_expired && b.engine == EngineState::NotRunning);
    assert_eq!(tray_model(&b).label, "Signed out");
}

fn entry(id: &str, path: &str, status: FileStatus, kind: ItemKind, at: i64) -> FileEntry {
    FileEntry {
        file_id: id.to_string(),
        path: path.to_string(),
        status,
        size_bytes: if kind == ItemKind::Folder { 0 } else { 2_400_000 },
        modified_at: at,
        content_hash: None,
        remote_updated_at: at,
        parent_id: None,
        item_kind: kind,
    }
}

fn put(db: &StateDb, entry: FileEntry) {
    db.upsert_file_with_contract(&entry, |contract| contract.item_kind = entry.item_kind.clone())
        .unwrap();
}

fn transfer(db: &StateDb, direction: &'static str, id: &str, path: &str, at: i64) {
    db.record_transfer_activity(TransferActivityInput {
        direction,
        file_id: Some(id.to_string()),
        file_name: path.rsplit('/').next().unwrap_or(path).to_string(),
        rel_path: Some(path.to_string()),
        bytes: 2_400_000,
        occurred_at: at,
    })
    .unwrap();
}

/// A queue row for the file `id` at `path`: `attempts` of 5, paused for `reason` when there is one.
fn queued(db_path: &std::path::Path, id: &str, path: &str, attempts: i64, reason: Option<&str>, at: i64) {
    let sql = rusqlite::Connection::open(db_path).unwrap();
    sql.execute(
        "INSERT INTO files (file_id, path) VALUES (?1, ?2)",
        rusqlite::params![id, path],
    )
    .unwrap();
    sql.execute(
        "INSERT INTO operation_queue (op_id, kind, file_id, target_path, attempts, max_attempts, next_retry_at,
                                      paused_reason, created_at)
         VALUES (?1, 'upload_file', ?2, ?3, ?4, 5, 0, ?5, ?6)",
        rusqlite::params![format!("op-{id}"), id, path, attempts, reason, at],
    )
    .unwrap();
}

/// The state database a synced PC holds, written with the engine's own writers (and, for the queue and
/// the Backups flag the server sets, the columns themselves): a file on its way up, one given up, one held
/// for the quota, one waiting, a conflict, three things that happened, and a device's manifest in Backups.
fn synced_database(db_path: &std::path::Path, now: i64) -> StateDb {
    let db = StateDb::open(db_path).unwrap();
    put(
        &db,
        entry("d-plans", "Plans", FileStatus::Local, ItemKind::Folder, now - 9_000),
    );
    put(
        &db,
        entry("d-backups", "Backups", FileStatus::Local, ItemKind::Folder, now - 9_000),
    );
    put(
        &db,
        entry(
            "f-draft",
            "Plans/draft-a3.odt",
            FileStatus::Uploading,
            ItemKind::File,
            now - 30,
        ),
    );
    put(
        &db,
        entry(
            "f-both",
            "Plans/both-a3.ods",
            FileStatus::Conflict,
            ItemKind::File,
            now - 600,
        ),
    );
    transfer(&db, "up", "f-ledger", "Plans/ledger-a3.ods", now - 120);
    transfer(&db, "down", "f-song", "Plans/song-a3.m4a", now - 3 * 3_600);
    transfer(&db, "up", "f-manifest", "Backups/A3-PC/.device.json", now - 60);
    db.record_local_activity(LocalActivityEventInput {
        event_type: LocalActivityKind::MovedToTrash,
        file_id: Some("f-old".into()),
        file_name: "old-a3.md".into(),
        rel_path: Some("Plans/old-a3.md".into()),
        occurred_at: now - 26 * 3_600,
    })
    .unwrap();
    queued(db_path, "f-stuck", "Plans/stuck-a3.mov", 5, None, now - 900);
    queued(db_path, "f-held", "Plans/held-a3.mov", 0, Some("quota"), now - 800);
    queued(db_path, "f-wait", "Plans/wait-a3.txt", 0, None, now - 700);
    let sql = rusqlite::Connection::open(db_path).unwrap();
    sql.execute(
        "UPDATE files SET system_role = 'backups_root' WHERE file_id = 'd-backups'",
        [],
    )
    .unwrap();
    db
}

fn names(local: &Local) -> Vec<(&str, RowKind)> {
    local.rows.iter().map(|row| (row.path.as_str(), row.kind)).collect()
}

/// What the database says, read for the flyout: the counts the status takes, the moving files only
/// while sync runs, what was given up, what happened newest first, and never a device's manifest
/// (LD-0113).
#[test]
fn the_database_on_this_pc_gives_the_flyout_its_counts_and_its_history() {
    let dir = tempfile::tempdir().unwrap();
    let now = 1_794_000_000;
    let db = synced_database(&dir.path().join("state.db"), now);

    let local = local_of(&db, now, true);
    assert_eq!(
        (local.conflicts, local.gave_up, local.unsent, local.held_for_quota),
        (1, 1, 1, 1),
        "one conflict, one given up, one waiting, one held for the quota"
    );
    assert!(local.moving >= 1, "the upload counts as moving");
    assert_eq!(local.files, None, "the file count is not wired");
    assert_eq!(
        names(&local),
        [
            ("Plans/draft-a3.odt", RowKind::Uploading { bytes: 2_400_000 }),
            ("Plans/stuck-a3.mov", RowKind::Failed),
            ("Plans/ledger-a3.ods", RowKind::Uploaded),
            ("Plans/song-a3.m4a", RowKind::Downloaded),
            ("Plans/old-a3.md", RowKind::MovedToTrash),
        ]
    );
    assert_eq!(local.rows[0].at, now, "on its way now");
    assert_eq!(
        local.rows[2].id.as_deref(),
        Some("f-ledger"),
        "a click shows the engine's file"
    );

    // Sync does not run: an upload in the database is not on its way.
    let still = local_of(&db, now, false);
    assert!(
        still
            .rows
            .iter()
            .all(|row| !matches!(row.kind, RowKind::Uploading { .. })),
        "{:?}",
        names(&still)
    );

    // The flyout's handle on the database is read-only (`EngineTraySource::database`): it reads the same.
    let read_only = StateDb::open_read_only(dir.path().join("state.db")).expect("a read-only handle");
    assert_eq!(local_of(&read_only, now, true), local);
}

/// A file that came back out of the Trash is a row of its own, above its delete, and a click shows the file.
#[test]
fn a_file_put_back_from_trash_is_a_row_of_the_flyout() {
    let dir = tempfile::tempdir().unwrap();
    let now = 1_794_000_000;
    let db = synced_database(&dir.path().join("state.db"), now);
    assert!(db.record_put_back("f-old", now - 25 * 3_600).unwrap());

    let local = local_of(&db, now, true);
    let of_it: Vec<_> = local
        .rows
        .iter()
        .filter(|row| row.path == "Plans/old-a3.md")
        .map(|row| (row.id.as_deref(), row.kind))
        .collect();
    assert_eq!(
        of_it,
        [
            (Some("f-old"), RowKind::PutBack),
            (Some("f-old"), RowKind::MovedToTrash)
        ]
    );
}

/// A real account on the fake API, from signed out to locked: each state the engine is in, the storage
/// read from Beebeeb (once, on a thread of its own), the database not even read while locked, and none of
/// the board's sample data in any of them. (What the database says is the test above's, on a database of
/// its own: this handle's is the process's.)
#[test]
fn a_real_account_from_signed_out_to_locked_shows_what_the_engine_knows() {
    let (mut account, phrase) = FakeAccount::register(EMAIL, PASSWORD, TEST_PHRASE);
    account.used_bytes = 960_000_000_000;
    account.quota_bytes = 1_000_000_000_000;
    let account = Arc::new(account);
    let fake = start_fake(account.clone());
    let engine = engine_at(&fake.base);
    let (live, _reports) = live_on(&engine);
    let mut tray = EngineTraySource::new(live.clone());

    let signed_out = tray.snapshot();
    assert_eq!(signed_out.status, Status::SignedOut);
    assert_no_sample_data(&signed_out, "signed out");

    // Signed in, no key of the account on this PC.
    engine
        .sign_in_password(EMAIL, Zeroizing::new(PASSWORD.into()))
        .expect("the fake accepts the password");
    assert_eq!(engine.gate(), EngineGate::NeedsRecoveryPhrase);
    let phrase_needed = tray.snapshot();
    assert_eq!(
        (&phrase_needed.status, &phrase_needed.changes, phrase_needed.button),
        (&Status::NeedsRecoveryPhrase, &Changes::Hidden(Hidden::NoKeys), None)
    );
    assert_no_sample_data(&phrase_needed, "needs the master key");
    // Without the keys nothing syncs: the b says so, never "up to date".
    let b = live.tray_inputs();
    assert!(b.signed_in && !b.locked && b.engine == EngineState::NotRunning);
    assert_eq!(tray_model(&b).label, "Not syncing");

    // Unlocked, sync not running: the window's state, never "up to date"; names may show.
    engine
        .unlock_with_phrase(Zeroizing::new(phrase))
        .expect("the phrase unlocks");
    assert_eq!(engine.gate(), EngineGate::Ready);
    tray.follow(&TrayInputs::default());
    let ready = tray.snapshot();
    assert_eq!((&ready.status, ready.button), (&Status::NotSyncing, None));
    assert!(!matches!(ready.changes, Changes::Hidden(_)), "{:?}", ready.changes);
    assert_no_sample_data(&ready, "ready, sync not running");
    let b = live.tray_inputs();
    assert!(b.signed_in && !b.locked && !b.paused && b.engine == EngineState::NotRunning);
    assert_eq!(tray_model(&b).label, "Not syncing");

    // The storage, read once from Beebeeb on its own thread; the next reads within a minute ask nothing.
    let waited = Instant::now();
    let storage = loop {
        if let Some(storage) = tray.facts().storage {
            break storage;
        }
        assert!(
            waited.elapsed() < Duration::from_secs(20),
            "the storage read did not come back"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(storage, (960_000_000_000, 1_000_000_000_000));
    let reads = |fake: &beebeeb_engine::test_api::FakeApi| {
        fake.routes()
            .iter()
            .filter(|route| route.as_str() == "GET /api/v1/billing/usage")
            .count()
    };
    let _ = tray.snapshot();
    let settled = Instant::now();
    while tray.storage.lock().unwrap().reading {
        assert!(
            settled.elapsed() < Duration::from_secs(20),
            "a storage read did not come back"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(reads(&fake), 1, "one read of the storage, none again within the minute");

    // Locked: the keys leave memory, and nothing names a file.
    let _ = engine.lock();
    assert_eq!(engine.gate(), EngineGate::Locked);
    let locked = tray.snapshot();
    assert_eq!(
        (&locked.status, &locked.changes, locked.button),
        (
            &Status::LockedSyncOff,
            &Changes::Hidden(Hidden::Locked),
            Some((Action::Unlock, true))
        )
    );
    let facts = tray.facts();
    assert!(
        facts.local.is_none() && facts.storage.is_none(),
        "while locked the database is not read, nor the storage"
    );
    assert_no_sample_data(&locked, "locked");
    assert!(live.tray_inputs().locked);
    assert_eq!(
        live.start_sync(),
        Err(crate::shell::actions::ActionError::NotAvailable(
            "not signed in and unlocked"
        )),
        "a closed vault starts no sync"
    );

    // The password opens it; then the SCREEN locks: the keys stay, the b says locked, and still nothing names a
    // file or is read for the flyout.
    assert_eq!(
        engine.unlock_vault_with_password(Zeroizing::new(PASSWORD.into())),
        Ok(beebeeb_engine::signin::gate::NextAfterSignIn::Drive)
    );
    assert!(!live.tray_inputs().locked);
    assert_eq!(engine.lock_screen(), Ok(()));
    assert_eq!(engine.gate(), EngineGate::ScreenLocked);
    assert!(live.tray_inputs().locked, "a locked screen is the b's locked too");
    let screen_locked = tray.snapshot();
    assert_eq!(
        (&screen_locked.status, &screen_locked.changes),
        (&Status::LockedSyncOff, &Changes::Hidden(Hidden::Locked)),
        "sync does not run in this test: never \"sync keeps running\" without a running engine"
    );
    let facts = tray.facts();
    assert!(
        facts.local.is_none(),
        "behind a locked screen the database is not read for the flyout"
    );
    assert_no_sample_data(&screen_locked, "screen locked");
}

/// The b and the flyout on a running engine, signed in and unlocked on the fake API (review of #334, P2-1):
/// before a finished check the b says checking, never up to date; then what each report says, with the
/// files left while it syncs; "up to date" only after an `idle` that carries a finished check; paused and
/// resumed, checking again; once sync stops, not syncing. The flyout lists a file the database has as
/// uploading only while the engine reaches Beebeeb. The engine's slot holds a task that never runs
/// ([`hold_running`]): nothing syncs, and the database is one of the test's own.
#[test]
fn a_running_engine_gives_the_b_its_reports_and_up_to_date_only_after_a_finished_check() {
    let (registered, phrase) = FakeAccount::register(EMAIL, PASSWORD, TEST_PHRASE);
    let fake = start_fake(Arc::new(registered));
    let engine = engine_at(&fake.base);
    engine
        .sign_in_password(EMAIL, Zeroizing::new(PASSWORD.into()))
        .expect("the fake accepts the password");
    engine
        .unlock_with_phrase(Zeroizing::new(phrase))
        .expect("the phrase unlocks");
    assert_eq!(engine.gate(), EngineGate::Ready);
    let (live, reports) = live_on(&engine);
    let b = |live: &LiveEngine<MemoryCredentials>| {
        let inputs = live.tray_inputs();
        (inputs.engine, inputs.files_remaining, tray_model(&inputs).label)
    };
    assert_eq!(
        b(&live),
        (EngineState::NotRunning, None, "Not syncing"),
        "signed in and unlocked, sync not running"
    );

    let _slot = hold_running(&engine);
    assert!(engine.is_syncing(), "the slot's task is a running engine to the handle");
    assert_eq!(
        b(&live),
        (EngineState::Checking, None, "Checking"),
        "running, before the first report"
    );
    let steps = [
        (plain("running"), (EngineState::Checking, None, "Checking")),
        (syncing(3, 4_000, 1_000), (EngineState::Syncing, Some(3), "Syncing")),
        // The files of the first check are done before the check is.
        (plain("idle"), (EngineState::Checking, None, "Checking")),
        (idle_after_check(), (EngineState::Idle, None, "Up to date")),
        (plain("offline"), (EngineState::Offline, None, "Offline")),
        (error(REASON_AUTH), (EngineState::Checking, None, "Checking")),
        (error(REASON_ENGINE_ERROR), (EngineState::Error, None, "Stopped")),
        (idle_after_check(), (EngineState::Idle, None, "Up to date")),
    ];
    for (message, expected) in steps {
        reports.send(message).unwrap();
        assert_eq!(b(&live), expected);
    }

    // The pause switch itself (the settings file is not written), then a resume: no finished check since.
    let account = engine.accounts().active_account().unwrap();
    account.sync_paused.store(true, Ordering::SeqCst);
    reports.send(pause(PauseState::Paused)).unwrap();
    assert_eq!(b(&live).2, "Paused");
    account.sync_paused.store(false, Ordering::SeqCst);
    reports.send(pause(PauseState::Idle)).unwrap();
    assert_eq!(b(&live), (EngineState::Checking, None, "Checking"), "resumed");
    reports.send(idle_after_check()).unwrap();
    assert_eq!(b(&live).2, "Up to date");

    // The flyout: a file the database has as uploading is on its way while the engine syncs or is up to
    // date, and not while it cannot reach Beebeeb or has not finished a check.
    let dir = tempfile::tempdir().unwrap();
    let database = synced_database(&dir.path().join("state.db"), now());
    // The flyout reads through the engine's account-bound handle: the database is the signed-in account's.
    database
        .set_owner(&beebeeb_engine::account_binding::Identity::new(
            engine.user_id().as_deref(),
            Some(EMAIL),
        ))
        .unwrap();
    drop(database);
    engine.use_local_state_for_test(dir.path().join("state.db"));
    let tray = EngineTraySource::new(live.clone());
    let uploading = |tray: &EngineTraySource<MemoryCredentials>| {
        let local = tray
            .facts()
            .local
            .expect("signed in and unlocked: the database is read");
        local
            .rows
            .iter()
            .filter(|row| matches!(row.kind, RowKind::Uploading { .. }))
            .count()
    };
    for (message, rows) in [
        (syncing(1, 2_400_000, 0), 1),
        (idle_after_check(), 1),
        (plain("offline"), 0),
        (plain("running"), 0),
    ] {
        reports.send(message).unwrap();
        let listed = uploading(&tray);
        assert_eq!(listed, rows, "after {:?}", live.status_view().state);
    }

    // Sync stops: not syncing, whatever the last report said (the slot is empty and the view says so, as a stop
    // leaves them).
    reports.send(idle_after_check()).unwrap();
    *account.engine.try_lock().unwrap() = None;
    engine.set_view_for_test(|view| view.start = Start::NotAsked);
    assert!(!engine.is_syncing());
    assert_eq!(b(&live), (EngineState::NotRunning, None, "Not syncing"));
}

/// Dm-68: the flyout's downloading row takes its figures from the transfer board; a row the board does not hold, and
/// a row of another kind, stay as they are.
#[test]
fn a_downloading_row_says_how_far_the_board_has_it() {
    let row = |id: &str, kind: RowKind| Row {
        id: Some(id.into()),
        path: format!("/{id}.bin"),
        at: 1,
        kind,
    };
    let mut local = Local {
        rows: vec![
            row("held", RowKind::Downloading { bytes: 100 }),
            row("not-held", RowKind::Downloading { bytes: 100 }),
            row("up", RowKind::Uploading { bytes: 100 }),
            row("no-total", RowKind::Downloading { bytes: 100 }),
        ],
        ..Local::default()
    };
    say_how_far(
        &mut local,
        &[
            ("held".into(), 150, 100),
            ("up".into(), 5, 10),
            ("no-total".into(), 0, 0),
        ],
    );
    let kinds: Vec<RowKind> = local.rows.iter().map(|r| r.kind).collect();
    assert_eq!(
        kinds,
        [
            RowKind::DownloadingSoFar { done: 100, total: 100 },
            RowKind::Downloading { bytes: 100 },
            RowKind::Uploading { bytes: 100 },
            RowKind::Downloading { bytes: 100 },
        ]
    );
}

/// A signed-in, unlocked engine on the fake API, its transfer board kept by the test, and sync "running" (the slot
/// holds a task that never runs: nothing syncs).
fn running_engine_with_board() -> (
    Arc<Engine<MemoryCredentials>>,
    Arc<beebeeb_engine::transfer_progress::TransferBoard>,
    beebeeb_engine::test_api::FakeApi,
    tokio::runtime::Runtime,
) {
    let (registered, phrase) = FakeAccount::register(EMAIL, PASSWORD, TEST_PHRASE);
    let fake = start_fake(Arc::new(registered));
    let (host, _messages) = ChannelHost::new(|| {});
    let board = host.transfers();
    let config = EngineConfig {
        account_id: "tray-first-list-slot".into(),
        state_dir: crate::engine_host::tests::process_state_dir(),
        api_base: fake.base.clone(),
    };
    let engine = Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the engine opens");
    engine.restore();
    let engine = Arc::new(engine);
    engine
        .sign_in_password(EMAIL, Zeroizing::new(PASSWORD.into()))
        .expect("the fake accepts the password");
    engine
        .unlock_with_phrase(Zeroizing::new(phrase))
        .expect("the phrase unlocks");
    assert_eq!(engine.gate(), EngineGate::Ready);
    let slot = hold_running(&engine);
    (engine, board, fake, slot)
}

/// What the engine's own tracker reports, as the engine's host folds it into the one view the surfaces read: the
/// flyout's and the b's (`LiveEngine`, through the reports) and the window's (`SyncView`, which the engine's own host
/// keeps from the same report: `state` and `last_tick_ok_at`).
fn report_to_surfaces(
    engine: &Arc<Engine<MemoryCredentials>>,
    reports: &mpsc::Sender<HostMessage>,
    status: beebeeb_engine::engine_status::StatusPayload,
) {
    let (state, checked_at) = (status.state, status.last_tick_ok_at);
    let reason = status.reason.as_ref().map(|r| r.code);
    engine.set_view_for_test(|view| {
        view.offline = state == beebeeb_engine::engine_status::State::Offline;
        view.reported = Some(state);
        view.reported_reason = reason;
        view.last_check_at = checked_at;
    });
    reports.send(report(status)).unwrap();
}

/// Fix-all 2 (04-first-sync): the b, the flyout and the window's status word never say "Up to date" for a first list
/// that did not come: the engine's tracker's reports for the tick whose list failed (the server answered 500), the
/// ticks a wait held and a pull that failed are each read by all three, and each says what is true (the flyout's
/// "Can't reach", the b's and the window's "Offline"), with a Try again that asks the engine. "Up to date" only after
/// the pull that came back.
#[test]
fn a_first_list_that_failed_is_never_up_to_date_on_any_surface_until_a_pull_came_back() {
    let (engine, board, _fake, _slot) = running_engine_with_board();
    let (live, reports) = live_on(&engine);
    let tray = EngineTraySource::new(live.clone());
    let (before, good) = crate::engine_host::sync::tests::first_list_reports();
    let name = AppIdentity::CURRENT.product_name();
    let surfaces = |live: &LiveEngine<MemoryCredentials>, tray: &EngineTraySource<MemoryCredentials>| {
        let snapshot = tray.snapshot();
        (
            crate::engine_host::sync::sync_word(&engine.view()).map(str::to_string),
            tray_model(&live.tray_inputs()).label.to_string(),
            snapshot.status.title(name),
            snapshot.button,
        )
    };
    for (what, status) in before {
        report_to_surfaces(&engine, &reports, status);
        let (window, b, flyout, button) = surfaces(&live, &tray);
        assert_eq!(
            window.as_deref(),
            Some("Offline"),
            "the window's word after {what}"
        );
        assert_eq!(b, "Offline", "the b after {what}");
        assert_eq!(flyout, format!("Can't reach {name}"), "the flyout after {what}");
        assert_eq!(
            button,
            Some((Action::TryAgain, false)),
            "the flyout offers Try again after {what}"
        );
    }

    // The flyout's Try again is a person's retry-now for the engine's loop.
    assert!(!board.take_retry_asked());
    let mut flyout = crate::frames::tray::Ui::new(Box::new(EngineTraySource::new(live.clone())));
    flyout.press_action();
    assert!(
        board.take_retry_asked(),
        "Try again asked the engine, not only the next read"
    );

    report_to_surfaces(&engine, &reports, good);
    let (window, b, flyout, _) = surfaces(&live, &tray);
    assert_eq!(window.as_deref(), Some("Up to date"));
    assert_eq!(b, "Up to date");
    assert_eq!(flyout, "Up to date");
}

/// The status line and the flyout say the same for a server that answers 502, a missing connection, an engine
/// that stopped, a metered connection and battery saver. On the line a hold shows its own words, with no Resume.
#[test]
fn the_status_line_and_the_flyout_say_the_same_for_an_offline_server_a_stop_and_a_hold() {
    use beebeeb_engine::engine_status::plain_status;
    use beebeeb_engine::power::PausedFor;

    let (engine, _board, _fake, _slot) = running_engine_with_board();
    let (live, reports) = live_on(&engine);
    let tray = EngineTraySource::new(live.clone());

    let server_502 = || {
        let mut status = plain_status("error", None, None);
        status.reason = Some(Reason {
            code: "http_5xx",
            detail: Some("HTTP 502".into()),
        });
        status
    };
    let stopped = || plain_status("error", None, None);
    let no_connection = || plain_status("offline", None, None);
    let metered_hold = || {
        let mut status = plain_status("paused", None, None);
        status.reason = Some(Reason {
            code: PausedFor::Metered.code(),
            detail: None,
        });
        status
    };
    let battery_hold = || {
        let mut status = plain_status("paused", None, None);
        status.reason = Some(Reason {
            code: PausedFor::BatterySaver.code(),
            detail: None,
        });
        status
    };

    let cases: [(beebeeb_engine::engine_status::StatusPayload, &str, &str, Status); 5] = [
        (
            server_502(),
            "Offline",
            "Offline",
            Status::Offline,
        ),
        (
            no_connection(),
            "Offline",
            "Offline",
            Status::Offline,
        ),
        (
            stopped(),
            "Sync stopped",
            "Stopped",
            Status::Stopped { files: 0 },
        ),
        (
            metered_hold(),
            PausedFor::Metered.words(),
            "Waiting",
            Status::WaitingMetered,
        ),
        (
            battery_hold(),
            PausedFor::BatterySaver.words(),
            "Waiting",
            Status::WaitingPower,
        ),
    ];
    for (status, line_word, b_label, flyout_status) in cases {
        report_to_surfaces(&engine, &reports, status);
        assert_eq!(
            crate::engine_host::sync::sync_word(&engine.view()),
            Some(line_word),
            "the status line's word for {flyout_status:?}"
        );
        assert_eq!(
            tray_model(&live.tray_inputs()).label,
            b_label,
            "the b for {flyout_status:?}"
        );
        let snapshot = tray.snapshot();
        assert_eq!(snapshot.status, flyout_status, "the flyout for {flyout_status:?}");
        let expected_button = match flyout_status {
            Status::Offline => Some((Action::TryAgain, false)),
            Status::Stopped { .. } => Some((Action::ShowProblems, true)),
            _ => Some((Action::SyncAnyway, false)),
        };
        assert_eq!(snapshot.button, expected_button, "the flyout's button for {flyout_status:?}");
    }
    // The engine's own stop says "Sync stopped" in the line and in the flyout; the auth reason says "Checking".
    let mut auth = plain_status("error", None, None);
    auth.reason = Some(Reason {
        code: beebeeb_engine::engine_status::REASON_AUTH,
        detail: None,
    });
    report_to_surfaces(&engine, &reports, auth);
    assert_eq!(
        crate::engine_host::sync::sync_word(&engine.view()),
        Some(crate::ui::status_line::CHECKING)
    );
    assert_eq!(tray.snapshot().status, Status::Checking);
}
