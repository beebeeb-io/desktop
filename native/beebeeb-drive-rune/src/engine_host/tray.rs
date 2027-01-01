//! The flyout of the running app on the real engine (`frames::tray::on_engine` puts it in place of the
//! board's fixture).
//!
//! [`EngineTraySource`] gathers what the flyout is drawn from ([`Facts`]): the session gate and the two
//! switches from the handle; the engine's last report of itself from the host's fold (`LiveEngine::drain`,
//! taken first on every read, so the flyout is current also while the main window is closed); the counts
//! and the history from the signed-in account's local state, through the engine's account-bound handle
//! (`Engine::local_state`, task 2488: read-only, only while the account's keys are in memory, and nothing of a
//! state that is not this account's); the
//! account's storage from Beebeeb, through #322's `EngineDriveSource::storage` on a thread of its own, at
//! most once a minute. The words are `frames::tray::live`'s.
//!
//! Must not: read the board's fixture; wait for the network on the window's thread; log a name, a path
//! or anything a report carries.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use beebeeb_engine::app::{CredentialStores, Engine, LocalStateRefused};
use beebeeb_engine::backup_protect::BackupsTree;
use beebeeb_engine::engine_status::{EngineStatusView, REASON_AUTH, REASON_ENGINE_ERROR};
use beebeeb_engine::signin::gate::GateState as EngineGate;
use beebeeb_engine::state_db::{FileStatus, LocalActivityKind, ParkExit, StateDb};
use beebeeb_engine::sync_view::Start;

use super::{EngineDriveSource, EngineFilesSource, LiveEngine, log};
use crate::frames::files::source::FilesSource;
use crate::frames::tray::live::{self, Facts, Gate, Local, Progress, Report, Row, RowKind};
use crate::frames::tray::source::{Action, MAX_ROWS, Snapshot, TraySource};
use crate::shell::identity::AppIdentity;
use crate::shell::tray::{EngineState, SharePrompt, TrayInputs, share_prompt};
use crate::source::{DriveItem, DriveSource};

#[cfg(test)]
mod log_privacy_tests;
#[cfg(test)]
mod tests;

/// The account's storage is read again from Beebeeb at most this often.
const STORAGE_EVERY: Duration = Duration::from_secs(60);

/// How many rows past [`MAX_ROWS`] a history read takes, so the rows LD-0113 leaves out (a device's
/// manifest in Backups, rewritten by every backup pass) do not shorten the list. The engine's own tray
/// list reads the same way (`status_views`).
const HIDDEN_SLACK: usize = 16;

/// The flyout's [`TraySource`] on the real engine.
pub struct EngineTraySource<C: CredentialStores> {
    live: Arc<LiveEngine<C>>,
    /// Beebeeb is in File Explorer, as the shell's tray state says ([`TraySource::follow`]).
    explorer_ready: bool,
    /// Files not shared yet, from the same tray state.
    not_shared: Option<SharePrompt>,
    /// The update on offer, as the shell's tray state says.
    update: Option<crate::shell::update_notice::UpdateNotice>,
    storage: Arc<Mutex<StorageRead>>,
}

/// The account's storage as last read, and whose it is.
#[derive(Default)]
struct StorageRead {
    /// The account it was read for (`account_of`): another account never shows it.
    account: Option<String>,
    used_and_quota: Option<(u64, u64)>,
    /// When the last read began; `None` before the first.
    began: Option<Instant>,
    reading: bool,
}

impl<C: CredentialStores> EngineTraySource<C> {
    pub fn new(live: Arc<LiveEngine<C>>) -> Self {
        Self {
            live,
            explorer_ready: false,
            not_shared: None,
            update: None,
            storage: Arc::default(),
        }
    }

    /// Asks Beebeeb for the account's storage, so the flyout knows it when it first opens. Nothing of this PC is read.
    pub fn ask_storage(&self) {
        if gate_of(self.live.engine.view().gate) == Gate::Ready {
            let _ = self.storage();
        }
    }

    /// What the flyout is drawn from, read now. The engine's queued reports are taken first.
    pub fn facts(&self) -> Facts {
        self.live.drain();
        // The handle's view, which never waits: a start holds the engine slot while it registers the folder.
        let sync = self.live.engine.view();
        let gate = gate_of(sync.gate);
        let running = sync.start == Start::Running;
        let paused = sync.paused;
        let view = self.live.status_view();
        let report = report_of(&view);
        let ready = gate == Gate::Ready;
        // A file's "uploading" or "downloading" is a file on its way only while sync runs and reaches Beebeeb.
        let moving = running && !paused && matches!(report, Report::Syncing | Report::Idle);
        let (local, unreadable) = if ready { self.local(moving) } else { (None, false) };
        Facts {
            gate,
            session_ended: sync.session_ended,
            running,
            paused,
            report,
            progress: progress_of(&view),
            explorer_ready: live::finder_ready(self.explorer_ready, super::finder_setup::is_ready()),
            local,
            storage: if ready { self.storage() } else { None },
            unreadable,
            not_shared: self.not_shared.clone().filter(|_| ready),
            update: self.update.clone(),
        }
    }

    /// What the signed-in account's local state says, through the engine's account-bound handle: read-only (no
    /// schema check under a write lock, which the flyout, read up to once a second while it shows during a sync,
    /// would make the engine's writers wait for). `None` before the first sync, for a state that is not this
    /// account's, and when the session changed while it was read.
    fn local(&self, moving: bool) -> (Option<Local>, bool) {
        let state = match self.live.engine.local_state() {
            Ok(state) => state,
            Err(refused) => return (None, refused == LocalStateRefused::Unreadable),
        };
        let session = state.session();
        match state.with(|db| local_of(db, now(), moving)) {
            Ok(mut local) => {
                // Dm-68: how far each download is, from the engine's transfer board (never from the database).
                if local
                    .rows
                    .iter()
                    .any(|row| matches!(row.kind, RowKind::Downloading { .. }))
                {
                    let board = self.live.engine.downloads_for(session).unwrap_or_default();
                    let so_far: Vec<(String, u64, u64)> =
                        board.into_iter().map(|d| (d.file_id, d.done, d.total)).collect();
                    say_how_far(&mut local, &so_far);
                }
                (Some(local), false)
            }
            Err(refused) => (None, refused == LocalStateRefused::Unreadable),
        }
    }

    /// The account's storage as last read, while it is the account signed in now. Starts a read on a thread
    /// of its own when the last one began [`STORAGE_EVERY`] ago or longer and none is under way; a read that
    /// fails keeps the last value.
    fn storage(&self) -> Option<(u64, u64)> {
        let account = account_of(&self.live.engine);
        let mut read = self.storage.lock().unwrap_or_else(PoisonError::into_inner);
        if !read.reading && read.began.is_none_or(|began| began.elapsed() >= STORAGE_EVERY) {
            read.reading = true;
            read.began = Some(Instant::now());
            let (engine, shared, whose) = (self.live.engine.clone(), self.storage.clone(), account.clone());
            let started = std::thread::Builder::new().name("tray-storage".into()).spawn(move || {
                let summary = EngineDriveSource::new(engine).storage();
                let mut read = shared.lock().unwrap_or_else(PoisonError::into_inner);
                read.reading = false;
                if let Some(summary) = summary {
                    read.account = whose;
                    read.used_and_quota = Some((
                        u64::try_from(summary.used_bytes).unwrap_or(0),
                        u64::try_from(summary.quota_bytes).unwrap_or(0),
                    ));
                }
            });
            if started.is_err() {
                read.reading = false;
            }
        }
        read.used_and_quota
            .filter(|_| account.is_some() && read.account == account)
    }
}

impl<C: CredentialStores> TraySource for EngineTraySource<C> {
    fn snapshot(&self) -> Snapshot {
        live::snapshot(&self.facts(), AppIdentity::CURRENT.product_name(), chrono::Local::now())
    }

    /// Pause and Resume reach the engine through the shell, Review…, Show, Sign in, Unlock and Restart to update
    /// move the window (`frames::tray::Intent`). What is left for the source: Add storage and Choose a plan open
    /// the plans page in the browser, and Try again makes the next read start from nothing (the storage is read
    /// again at once; the history is read afresh on every snapshot) and asks the engine for its pull now, as the
    /// Files window's Try again does (fix-all 2, 04-first-sync: under "Can't reach Beebeeb" it only read again, and a
    /// first list that failed was not asked for).
    fn act(&mut self, action: Action) {
        match action {
            Action::AddStorage | Action::ChoosePlan => {
                if let Some(address) = crate::shell::web_pages::url("plan")
                    && super::signin::open_web_page(address).is_err()
                {
                    log("the flyout could not open the plans page");
                }
            }
            // Lift the metered hold until the connection changes; the engine ticks now.
            Action::SyncAnyway if crate::shell::actions::EngineActions::sync_anyway(&*self.live).is_err() => {
                log("the flyout could not ask the engine to sync anyway");
            }
            Action::TryAgain => {
                self.storage.lock().unwrap_or_else(PoisonError::into_inner).began = None;
                // Never waits: the engine's loop answers it (`first_list_retry::on_tick_wake`).
                self.live.engine.retry_first_list();
            }
            _ => {}
        }
    }

    /// Shows the file in File Explorer, selected in its folder: #322's `show_in_file_explorer`, with its
    /// guard (refused while sync does not run on this PC). A row without an id does nothing.
    fn reveal(&mut self, id: &str) {
        if id.is_empty() {
            return;
        }
        let mut files = EngineFilesSource::new(self.live.engine.clone());
        if files.show_in_file_explorer(&[row_item(id)]).is_err() {
            // No reason is logged: a file's place, its name, or an OS message could ride along (win-24).
            log("the flyout could not show a file in File Explorer");
        }
    }

    fn follow(&mut self, shell: &TrayInputs) {
        self.explorer_ready = shell.explorer_ready;
        self.not_shared = share_prompt(shell);
        self.update = shell.update.clone();
    }
}

/// The row as #322's file actions take it: they read the id alone.
fn row_item(id: &str) -> DriveItem {
    DriveItem {
        id: id.to_string(),
        parent_id: None,
        name: String::new(),
        is_folder: false,
        size: None,
        child_count: None,
        modified_at: String::new(),
        mime: None,
        has_thumbnail: false,
        shared_type: None,
        shared_badges: Vec::new(),
        pc_status: None,
        is_protected: false,
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Whose storage a read is: the user id the server named, else the stored email.
fn account_of<C: CredentialStores>(engine: &Engine<C>) -> Option<String> {
    engine.user_id().or_else(|| engine.account_email())
}

fn gate_of(gate: EngineGate) -> Gate {
    match gate {
        EngineGate::SignedOut => Gate::SignedOut,
        // Either lock level hides every name; the flyout says "sync keeps running" only while it runs.
        EngineGate::Locked | EngineGate::ScreenLocked => Gate::Locked,
        EngineGate::NeedsRecoveryPhrase => Gate::NeedsRecoveryPhrase,
        EngineGate::NoPlan => Gate::NoPlan,
        EngineGate::KeyStoreUnavailable => Gate::KeyStoreUnavailable,
        EngineGate::Ready => Gate::Ready,
    }
}

/// The engine's last report, in the flyout's terms. An `error` with the `auth` reason is Beebeeb
/// answering 401, not a way to Beebeeb that failed: the session decides (the view's `session_ended`), and until
/// it does the state is not known. Before the first report, and after a resume, nothing is known.
/// `idle` is a finished check only with the time of one (`last_tick_ok_at`, which the engine empties when
/// it starts): the engine also says `idle` when the files that moved during its first check are done
/// (`StatusTracker::pulse`), and that check goes on.
pub(super) fn report_of(view: &EngineStatusView) -> Report {
    report_of_parts(view.state.as_str(), view.reason_code.as_deref(), view.last_tick_ok_at)
}

/// The one rule the flyout, the b and the status line share: what a report of the engine means. The line reads it
/// from the view's last report (`reported`, `reported_reason`, `last_check_at`), so the two cannot say two things.
pub(super) fn report_of_parts(state: &str, reason: Option<&str>, last_tick_ok_at: Option<i64>) -> Report {
    match (state, reason) {
        ("running", _) => Report::Starting,
        ("idle", _) if last_tick_ok_at.is_some() => Report::Idle,
        ("idle", _) => Report::Starting,
        ("syncing", _) => Report::Syncing,
        ("offline", _) => Report::Offline,
        ("error", Some(REASON_AUTH)) => Report::Unknown,
        ("error", Some(REASON_ENGINE_ERROR)) => Report::Failed,
        ("error", _) => Report::ServerError,
        ("paused", Some(code)) if code == beebeeb_engine::power::PausedFor::Metered.code() => Report::Metered,
        ("paused", Some(code)) if code == beebeeb_engine::power::PausedFor::BatterySaver.code() => Report::Saver,
        ("paused" | "stopped", _) => Report::Quiet,
        _ => Report::Unknown,
    }
}

/// The b's engine state from the same report, while the engine runs: the flyout's "Can't reach" is the b's
/// offline, an error on this PC its stopped, and what the flyout draws as Checking is the b's checking.
/// Only a finished check that left nothing to do is the b's idle ("up to date"). A hold for the battery or a
/// metered connection waits on the b too.
pub(super) fn engine_state(view: &EngineStatusView) -> EngineState {
    match report_of(view) {
        Report::Syncing => EngineState::Syncing,
        Report::Offline | Report::ServerError => EngineState::Offline,
        Report::Failed => EngineState::Error,
        Report::Idle => EngineState::Idle,
        Report::Unknown | Report::Starting | Report::Quiet => EngineState::Checking,
        Report::Saver | Report::Metered => EngineState::Waiting,
    }
}

fn progress_of(view: &EngineStatusView) -> Progress {
    Progress {
        files_remaining: view.files_remaining,
        bytes_total: view.bytes_total,
        bytes_done: view.bytes_done,
    }
}

/// Dm-68: a row the database has as downloading says how far it is when the transfer board holds its copy
/// (`(file id, done, total)`, a total above 0). A row the board does not hold keeps its plain line.
pub(super) fn say_how_far(local: &mut Local, so_far: &[(String, u64, u64)]) {
    for row in &mut local.rows {
        if !matches!(row.kind, RowKind::Downloading { .. }) {
            continue;
        }
        let held = so_far
            .iter()
            .find(|(id, _, total)| *total > 0 && row.id.as_deref() == Some(id.as_str()));
        if let Some((_, done, total)) = held {
            row.kind = RowKind::DownloadingSoFar {
                done: (*done).min(*total),
                total: *total,
            };
        }
    }
}

/// What the state database on this PC says, for the flyout, at `now` (unix seconds). `moving`: sync runs,
/// so a file the database has as uploading or downloading is listed as on its way. Every read is bounded:
/// counts, and at most `MAX_ROWS + HIDDEN_SLACK` rows of each kind. A read that fails counts as nothing.
pub(super) fn local_of(db: &StateDb, now: i64, moving: bool) -> Local {
    // Not `sync_counts`: it also counts what is on this PC and what is online only, which is every item there is.
    let with_status = |status| db.count_by_status(status).unwrap_or(0);
    // Nothing of these is on its way, whatever their row says.
    let resting = db.resting_uploads().unwrap_or_default();
    let hold = db.queue_hold_summary().ok();
    let count = |n: i64| u32::try_from(n.max(0)).unwrap_or(u32::MAX);
    let mut gave_up = hold.as_ref().map_or(0, |hold| count(hold.gave_up));
    let backups = BackupsTree::read(db);
    let listed = |path: &str| !backups.is_hidden(path);
    let read = MAX_ROWS + HIDDEN_SLACK;
    // 0.9.4: what Sync history lists as not synced beside the queue's own (`this_pc::read`): held edits, files that are
    // not sent, changes that wait for the key of their item, items not renamed or moved here yet. The files not checked
    // yet are left out: they say "Nothing to do".
    let places = db.waiting_place_counts().unwrap_or_default().iter().map(|(_, n)| *n).sum::<u64>();
    let not_synced = count(db.held_edit_count().unwrap_or(0))
        .saturating_add(u32::try_from(places).unwrap_or(u32::MAX))
        .saturating_add(db.count_waiting_for_key().unwrap_or(0))
        .saturating_add(beebeeb_engine::engine_bridge::files_not_sent(500).len() as u32)
        .saturating_add(db.refused_delete_count().unwrap_or(0));

    // On its way now: the newest files the database has as moving.
    let mut rows: Vec<Row> = Vec::new();
    if moving {
        let newest = db.newest_file_rows(read).unwrap_or_default();
        rows.extend(newest.into_iter().filter_map(|(entry, _)| {
            let bytes = u64::try_from(entry.size_bytes).unwrap_or(0);
            let kind = match entry.status {
                FileStatus::Uploading if !resting.contains(&entry.file_id) => RowKind::Uploading { bytes },
                FileStatus::Downloading => RowKind::Downloading { bytes },
                _ => return None,
            };
            listed(&entry.path).then_some(Row {
                id: Some(entry.file_id),
                path: entry.path,
                at: now,
                kind,
            })
        }));
    }
    // Given up: what Beebeeb stopped retrying, newest first. A backup's file is on this PC outside the
    // sync folder (LD-0113): the status counts it, the list leaves it out.
    let mut undecided = 0;
    if gave_up > 0 {
        let mut unsent = db
            .unsent_changes(0, u32::try_from(read).unwrap_or(u32::MAX), now)
            .map(|page| page.items)
            .unwrap_or_default();
        // Someone else saved first: a choice, not a failure. What the page does not hold stays counted as given up.
        let read_rows = unsent.len();
        unsent.retain(|change| {
            !(change.group == "gave_up" && change.parked && change.exits.contains(&ParkExit::KeepThisPcs))
        });
        undecided = u32::try_from(read_rows - unsent.len()).unwrap_or(u32::MAX);
        gave_up = gave_up.saturating_sub(undecided);
        let mut failed: Vec<Row> = unsent
            .into_iter()
            .filter(|change| change.group == "gave_up" && !change.backup && listed(&change.path))
            .map(|change| Row {
                id: change.file_id,
                path: change.path,
                at: change.queued_at,
                kind: RowKind::Failed,
            })
            .collect();
        failed.sort_by_key(|row| std::cmp::Reverse(row.at));
        rows.extend(failed);
    }
    // 0.9.4: what waits because the account is unpaid or lapsed, or because it was refused, is not synced either, and
    // Sync history lists it. After the rows above, which are the given-up ones alone.
    if let Some(hold) = &hold {
        for group in &hold.held {
            if matches!(group.reason.as_str(), "account_refused" | "permission" | "locked" | "folder_in_trash" | "renamed_elsewhere" | "found_while_paused") {
                gave_up = gave_up.saturating_add(count(group.count));
            }
        }
    }
    // A refused new file in the Trash here (a Mac) that was never sent is no work: it is neither given up nor waiting for
    // space.
    let (no_room, refused) = db.refused_in_trash_counts().unwrap_or((0, 0));
    gave_up = gave_up.saturating_sub(refused);
    // What happened: the finished transfers, the moves to Trash and what was put back from it, newest first.
    let mut happened: Vec<Row> = Vec::new();
    let transfers = db.list_recent_transfer_activity(read).unwrap_or_default();
    happened.extend(transfers.into_iter().filter_map(|done| {
        let kind = match done.direction.as_str() {
            "up" => RowKind::Uploaded,
            "down" => RowKind::Downloaded,
            _ => return None,
        };
        let path = done.rel_path.filter(|path| !path.is_empty()).unwrap_or(done.file_name);
        listed(&path).then_some(Row {
            id: done.file_id,
            path,
            at: done.occurred_at,
            kind,
        })
    }));
    let events = db.list_recent_local_activity(read).unwrap_or_default();
    happened.extend(events.into_iter().filter_map(|event| {
        let kind = match event.event_type {
            LocalActivityKind::MovedToTrash => RowKind::MovedToTrash,
            LocalActivityKind::Restored => RowKind::PutBack,
            // Its upload has a row here.
            LocalActivityKind::KeptLocalCopy | LocalActivityKind::TakenHome => return None,
        };
        let path = event
            .rel_path
            .filter(|path| !path.is_empty())
            .unwrap_or(event.file_name);
        listed(&path).then_some(Row {
            id: event.file_id,
            path,
            at: event.occurred_at,
            kind,
        })
    }));
    happened.sort_by_key(|row| std::cmp::Reverse(row.at));
    rows.extend(happened);
    rows.truncate(MAX_ROWS);

    Local {
        // Not wired: the engine counts files and folders together (`count_by_status`); counting the files alone
        // reads every row, too slow for each refresh of the flyout.
        files: None,
        conflicts: with_status(FileStatus::Conflict),
        gave_up: gave_up.saturating_add(not_synced),
        undecided,
        unsent: hold.as_ref().map_or(0, |hold| count(hold.waiting)),
        held_for_quota: hold
            .as_ref()
            .map_or(0_u32, |hold| {
                hold.held
                    .iter()
                    .filter(|group| group.reason == "quota")
                    .fold(0_u32, |held, group| held.saturating_add(count(group.count)))
            })
            .saturating_sub(no_room),
        moving: with_status(FileStatus::Downloading)
            + with_status(FileStatus::Uploading).saturating_sub(resting.len() as u32),
        rows,
    }
}
