//! The flyout of the running app: what the engine knows, in the flyout's words.
//!
//! `engine_host::EngineTraySource` gathers [`Facts`] from the engine handle, the state database and
//! the engine's last report of itself (the host's fold of the engine's events, `LiveEngine::drain`);
//! [`snapshot`] turns them into what the flyout draws. Nothing here reads the board's fixture: each
//! sentence is the board's copy for its state, or, for the states the board draws no frame for,
//! this lane's (`FRAMES.md`, "States the board does not draw").
//!
//! The order of the states is DW-1201's ("update required, locked, checking, no plan, signed out
//! after 90 days, couldn't add / adding to File Explorer, paused, storage full, offline, stopped;
//! then needs a decision and update available; then storage almost full, syncing, up to date"),
//! less what the engine cannot say yet (`FRAMES.md`, "Not wired"), with "sync isn't running" right
//! after paused (none of the quieter states holds while nothing runs), and with checking after
//! those three: the session and the two switches are known at once, and checking waits only for
//! what the engine checks.
//!
//! Must not: say "Up to date" before the engine reported a finished check (DW-1212: "never a guess
//! such as Up to date"); show a file name while the account's keys are not in memory; offer a
//! button that would do nothing.

use chrono::{DateTime, Datelike, Local as LocalTime, TimeZone, Weekday};

use super::source::{Action, Change, Changes, Hidden, MAX_ROWS, Origin, Snapshot, Status, Tile, What};
use crate::frames::global::source::size_words;
use crate::shell::tray::SharePrompt;
use crate::shell::update_notice::UpdateNotice;

/// The session gate, as the engine says it (`signin::gate::GateState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    SignedOut,
    Locked,
    NeedsRecoveryPhrase,
    NoPlan,
    KeyStoreUnavailable,
    Ready,
}

/// The engine's last report of itself (`engine-status`), as the host folded it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Report {
    /// No report since this app started, or since sync was resumed: not known.
    #[default]
    Unknown,
    /// It started, and its first check is not finished.
    Starting,
    /// Its last check reached Beebeeb, and nothing was left to do.
    Idle,
    /// Files are moving.
    Syncing,
    /// Its last check did not reach Beebeeb.
    Offline,
    /// Beebeeb did not answer its last check.
    ServerError,
    /// Its last check failed on this PC, not on the way to Beebeeb (`engine_error`).
    Failed,
    /// Paused or stopped: what it says when it is not working.
    Quiet,
    /// Paused by the engine itself: this PC is on a metered connection and syncing on those is off (the
    /// `paused` report with reason `metered`). Sync anyway lifts it until the connection changes.
    Metered,
    /// Paused by the engine itself while the system saves its battery (reason `battery_saver`: Low Power Mode on a
    /// Mac, battery saver on a PC). Sync anyway lifts it until that goes off.
    Saver,
}

/// The numbers of the engine's last report while it syncs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub files_remaining: Option<u32>,
    pub bytes_total: Option<u64>,
    pub bytes_done: Option<u64>,
}

/// What the state database on this PC says. Read only while the account's keys are in memory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Local {
    /// The files Beebeeb keeps on this PC, online-only ones included (DW-1202); `None` when they
    /// were not counted.
    pub files: Option<u32>,
    /// Files changed in two places.
    pub conflicts: u32,
    /// Changes Beebeeb stopped retrying (out of attempts), and those the account or a refusal holds back.
    pub gave_up: u32,
    /// Saves refused because someone else saved first, waiting for the person's choice in Sync history. Not in
    /// `gave_up`.
    pub undecided: u32,
    /// Changes on this PC that are not sent yet.
    pub unsent: u32,
    /// Changes held back because the account is full.
    pub held_for_quota: u32,
    /// Files moving now.
    pub moving: u32,
    /// The history: what is moving, then what failed, then what happened, newest first.
    pub rows: Vec<Row>,
}

/// One row of the history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// What the engine knows the file by (a click shows it); `None` when it is not known.
    pub id: Option<String>,
    /// Its path in Beebeeb.
    pub path: String,
    /// Unix seconds: when it happened; for a file that moves or failed, its last change.
    pub at: i64,
    pub kind: RowKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// Moving now; `bytes` is the file's size (0 when not known).
    Uploading {
        bytes: u64,
    },
    Downloading {
        bytes: u64,
    },
    /// Dm-68: coming down now, and how far the engine's transfer board says it is (`total` > 0).
    DownloadingSoFar {
        done: u64,
        total: u64,
    },
    Failed,
    Uploaded,
    Downloaded,
    MovedToTrash,
    /// It came back out of the Trash: here, on the web or on another device.
    PutBack,
}

/// Everything the flyout of the running app is drawn from.
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    pub gate: Gate,
    /// Beebeeb refused this session again and again: it ended (DW-1219).
    pub session_ended: bool,
    /// The engine's task runs on this PC.
    pub running: bool,
    /// The pause switch.
    pub paused: bool,
    pub report: Report,
    pub progress: Progress,
    /// Beebeeb is in File Explorer (the shell's tray state).
    pub explorer_ready: bool,
    /// `None`: no state database on this PC yet, or the keys are not in memory.
    pub local: Option<Local>,
    /// The account's used and total bytes as last read from Beebeeb; `None` until read.
    pub storage: Option<(u64, u64)>,
    /// The state database exists and could not be read (not "nothing has synced yet"): the list says so
    /// and offers Try again, never an empty list.
    pub unreadable: bool,
    /// Files only the person can open yet wait in folders they share (`shell::tray::share_prompt` of the shell's tray
    /// state).
    pub not_shared: Option<SharePrompt>,
    /// The update on offer (`shell::update_notice`).
    pub update: Option<UpdateNotice>,
}

/// "Open in Finder" is on when the shell says Beebeeb is in the file manager or the macOS Finder setup is `Ready`
/// (RC6: the shell flag was never set on the Mac). The gate does not matter: a locked app still opens Finder.
pub fn finder_ready(shell: bool, macos_setup_ready: bool) -> bool {
    shell || macos_setup_ready
}

/// What the flyout draws for `facts`. `name` is the app's (the build's identity), `now` the clock.
pub fn snapshot(facts: &Facts, name: &str, now: DateTime<LocalTime>) -> Snapshot {
    let (status, changes) = match facts.gate {
        Gate::SignedOut => (Status::SignedOut, Changes::Hidden(Hidden::SignedOut)),
        // The board's app lock keeps sync running (DW-1211); this engine stops it while the keys
        // are not in memory, and the flyout says which one holds.
        Gate::Locked if facts.running => (Status::Locked, Changes::Hidden(Hidden::Locked)),
        Gate::Locked => (Status::LockedSyncOff, Changes::Hidden(Hidden::Locked)),
        Gate::NeedsRecoveryPhrase => (Status::NeedsRecoveryPhrase, Changes::Hidden(Hidden::NoKeys)),
        Gate::KeyStoreUnavailable => (Status::KeysUnreadable, Changes::Hidden(Hidden::NoKeys)),
        Gate::NoPlan => (Status::NoPlan { waiting: false }, nothing_yet(name)),
        Gate::Ready => {
            let status = ready(facts, now);
            let changes = if facts.unreadable {
                Changes::Failed
            } else {
                match recent(facts.local.as_ref(), name, now) {
                    // The first answer is still out: not a finished-looking empty list.
                    // ...but once the state database has been read, an empty list is the answer, not a placeholder.
                    Changes::Empty { .. } if status == Status::Checking && facts.local.is_none() => Changes::Loading,
                    changes => changes,
                }
            };
            (status, changes)
        }
    };
    let button = status.action().filter(|&(action, _)| offered(action, facts.gate));
    Snapshot {
        status,
        changes,
        explorer_ready: facts.explorer_ready,
        button,
    }
}

/// The status of a signed-in, unlocked account. What the switches and the session say is known at
/// once (session ended, paused, not running); what the engine checks waits for its first report.
fn ready(facts: &Facts, now: DateTime<LocalTime>) -> Status {
    let none = Local::default();
    let local = facts.local.as_ref().unwrap_or(&none);
    if facts.session_ended {
        return Status::SignedOut;
    }
    if facts.paused {
        return Status::Paused { waiting: local.unsent };
    }
    if !facts.running {
        return Status::NotSyncing;
    }
    if matches!(facts.report, Report::Unknown | Report::Starting) {
        return Status::Checking;
    }
    // DW-1222: the engine holds sync on a metered connection; the button is Sync anyway.
    if facts.report == Report::Metered {
        return Status::WaitingMetered;
    }
    if facts.report == Report::Saver {
        return Status::WaitingPower;
    }
    if local.held_for_quota > 0 {
        return Status::StorageFull {
            waiting: local.held_for_quota,
        };
    }
    if matches!(facts.report, Report::Offline | Report::ServerError) {
        return Status::Offline;
    }
    // A real stop counts no file: its words never say that the rest goes on.
    if facts.report == Report::Failed {
        return Status::Stopped { files: 0 };
    }
    if local.gave_up > 0 {
        return Status::Stopped { files: local.gave_up };
    }
    if local.undecided > 0 {
        return Status::NeedsChoice { files: local.undecided };
    }
    if local.conflicts > 0 {
        return Status::NeedsDecision { files: local.conflicts };
    }
    // DW-1201: "needs a decision and update available over any of the quieter states".
    if let Some(update) = &facts.update {
        return Status::UpdateAvailable(update.clone());
    }
    // DW-1208: "At 90% of the plan, warn once, plainly".
    if let Some((used, quota)) = facts.storage
        && quota > 0
        && used.saturating_mul(10) >= quota.saturating_mul(9)
    {
        return Status::StorageAlmostFull {
            used: size_words(used),
            plan: size_words(quota),
        };
    }
    // A file moving now is syncing, even when the last report (up to a second old) said idle.
    let reported = if facts.report == Report::Syncing {
        facts.progress
    } else {
        Progress::default()
    };
    if facts.report == Report::Syncing || local.moving > 0 || reported.files_remaining.unwrap_or(0) > 0 {
        let known = reported.bytes_total.filter(|total| *total > 0).zip(reported.bytes_done);
        return Status::Syncing {
            files: reported.files_remaining.filter(|n| *n > 0).unwrap_or(local.moving),
            left: known.map(|(total, done)| size_words(total.saturating_sub(done))),
            // Not wired: the engine reports no transfer rate.
            about: None,
            fraction: known.map(|(total, done)| (done.min(total) as f64 / total as f64) as f32),
            speed: None,
        };
    }
    if facts.report == Report::Idle {
        // DW-0532: after everything about sync itself, before "Up to date".
        if let Some(prompt) = &facts.not_shared {
            return Status::NotShared(prompt.clone());
        }
        return Status::UpToDate {
            files: local.files,
            last_change: newest(Some(local)).map(|at| last_change(at, now)),
        };
    }
    // A report that does not fit the switches (stopped or paused while running and not paused):
    // not known.
    Status::Checking
}

/// The buttons the running app carries out: Pause and Resume (the engine's pause switch, through
/// the shell), Review… and Show (they move the window), Sign in while signed out and Unlock while locked
/// (the window shows what the session needs), Try again (the engine checks again), Restart to update
/// (Settings, where the updater is), and Add storage and Choose a plan (the plans page in the browser).
/// Sync anyway lifts the engine's metered hold until the connection changes (`EngineActions::sync_anyway`); Try
/// again for File Explorer waits for a shell call that adds Beebeeb to it.
fn offered(action: Action, gate: Gate) -> bool {
    match action {
        Action::Pause
        | Action::Resume
        | Action::Review
        | Action::ReviewShares
        | Action::ShowProblems
        | Action::TryAgain
        | Action::AddStorage
        | Action::ChoosePlan
        | Action::RestartToUpdate
        | Action::RetryUpdate
        | Action::DownloadPage
        | Action::SyncAnyway => true,
        Action::SignIn => gate == Gate::SignedOut,
        Action::Unlock => gate == Gate::Locked,
        Action::RetryExplorer => false,
    }
}

/// DW-1213's empty list: nothing has synced on this PC yet.
fn nothing_yet(name: &str) -> Changes {
    Changes::Empty {
        text: format!("Changes show here once {name} syncs {os}.", os = beebeeb_engine::device_word!()),
    }
}

fn recent(local: Option<&Local>, name: &str, now: DateTime<LocalTime>) -> Changes {
    let Some(local) = local.filter(|local| !local.rows.is_empty()) else {
        return nothing_yet(name);
    };
    let rows: Vec<Change> = local.rows.iter().take(MAX_ROWS).map(|row| change(row, now)).collect();
    // "That's the last 50 changes." only when the list holds 50 (DW-1220).
    Changes::Rows {
        complete: rows.len() == MAX_ROWS,
        rows,
    }
}

/// The newest row's time: DW-1202's "last change".
fn newest(local: Option<&Local>) -> Option<i64> {
    local?.rows.iter().map(|row| row.at).max()
}

/// Dm-68: a download's line while it runs: "Downloading · 45% · 5.1 of 11.3 MB" (both figures in the whole's unit).
pub fn downloading_so_far(done: u64, total: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * KB;
    const GB: f64 = MB * KB;
    let (unit, size, decimals) = match total as f64 {
        t if t >= GB => ("GB", GB, 1),
        t if t >= MB => ("MB", MB, 1),
        _ => ("KB", KB, 0),
    };
    let part = |n: u64| format!("{:.*}", decimals, n as f64 / size);
    let percent = (done.min(total) as f64 / total.max(1) as f64 * 100.0) as u8;
    format!(
        "Downloading \u{00B7} {percent}% \u{00B7} {} of {} {unit}",
        part(done.min(total)),
        part(total)
    )
}

fn change(row: &Row, now: DateTime<LocalTime>) -> Change {
    let name = leaf(&row.path);
    let dot = "\u{00B7}";
    let moving = |verb: &str, bytes: u64| {
        if bytes > 0 {
            format!("{verb} {dot} {}", size_words(bytes))
        } else {
            verb.to_string()
        }
    };
    let (what, tile) = match row.kind {
        // Not wired: the flyout has no per-file progress, so a moving row has no bar.
        RowKind::Uploading { bytes } => (
            What::Moving {
                text: moving("Uploading", bytes),
                fraction: None,
                upload: true,
            },
            tile_for(&name),
        ),
        RowKind::Downloading { bytes } => (
            What::Moving {
                text: moving("Downloading", bytes),
                fraction: None,
                upload: false,
            },
            tile_for(&name),
        ),
        RowKind::DownloadingSoFar { done, total } => (
            What::Moving {
                text: downloading_so_far(done, total),
                fraction: Some((done.min(total) as f64 / total.max(1) as f64) as f32),
                upload: false,
            },
            tile_for(&name),
        ),
        RowKind::Failed => (
            What::Failed {
                text: "Couldn't sync this file".into(),
            },
            tile_for(&name),
        ),
        RowKind::Uploaded => (
            What::Done {
                origin: Origin::ThisPc,
                text: format!("Uploaded from {os} {dot} {}", folder_of(&row.path), os = beebeeb_engine::device_word!()),
            },
            tile_for(&name),
        ),
        RowKind::Downloaded => (
            What::Done {
                origin: Origin::ThisPc,
                text: format!("Downloaded to {os} {dot} {}", folder_of(&row.path), os = beebeeb_engine::device_word!()),
            },
            tile_for(&name),
        ),
        RowKind::MovedToTrash => (
            What::Done {
                origin: Origin::ThisPc,
                text: concat!("Moved to Trash on ", beebeeb_engine::device_word!()).into(),
            },
            Tile::Trashed,
        ),
        RowKind::PutBack => (
            What::Done {
                origin: Origin::ThisPc,
                text: "Put back from Trash".into(),
            },
            tile_for(&name),
        ),
    };
    Change {
        id: row.id.clone().unwrap_or_default(),
        name,
        tile,
        what,
        when: when(row.at, now),
        in_trash: row.kind == RowKind::MovedToTrash,
    }
}

/// The last part of a path.
fn leaf(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(path)
        .to_string()
}

/// The folder a path is in, by its own name; "Files" at the top (the window's name for it).
fn folder_of(path: &str) -> String {
    let path = path.trim_matches(['/', '\\']);
    match path.rfind(['/', '\\']) {
        Some(at) => leaf(&path[..at]),
        None => "Files".into(),
    }
}

/// The tile a file's name asks for. A photo is a glyph: the flyout has no thumbnail pixels.
/// Photo or video is the engine's one definition (`is_photo_or_video` over `mime_for_name`), so camera RAW
/// counts here exactly as it does in Photos.
pub fn tile_for(name: &str) -> Tile {
    use beebeeb_engine::drive_v2::model::{is_photo_or_video, mime_for_name};
    if is_photo_or_video(name) {
        return match mime_for_name(name) {
            Some(mime) if mime.starts_with("video/") => Tile::Video,
            _ => Tile::Image,
        };
    }
    let extension = name
        .rsplit_once('.')
        .filter(|(stem, ext)| !stem.is_empty() && !ext.is_empty())
        .map(|(_, ext)| ext.to_ascii_lowercase());
    match extension.as_deref() {
        Some("mp3" | "m4a" | "wav" | "flac" | "aac" | "ogg" | "opus") => Tile::Audio,
        Some("xlsx" | "xls" | "ods" | "csv" | "numbers") => Tile::Sheet,
        Some("pptx" | "ppt" | "odp" | "key") => Tile::Deck,
        Some("zip" | "7z" | "rar" | "tar" | "gz" | "tgz") => Tile::Archive,
        _ => Tile::Document,
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn weekday(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "Monday",
        Weekday::Tue => "Tuesday",
        Weekday::Wed => "Wednesday",
        Weekday::Thu => "Thursday",
        Weekday::Fri => "Friday",
        Weekday::Sat => "Saturday",
        Weekday::Sun => "Sunday",
    }
}

/// A row's time as the board writes it (DW-1201): now, 2 min, 44 min, 2 h, Yesterday, a weekday
/// within 7 days, then 26 Oct (and the year, when it is another year's). Days are this PC's.
pub fn when(at: i64, now: DateTime<LocalTime>) -> String {
    if !beebeeb_engine::state_db::date_is_known(at) {
        return String::new();
    }
    let Some(then) = LocalTime.timestamp_opt(at, 0).single() else {
        return String::new();
    };
    let ago = now.signed_duration_since(then);
    let days = (now.date_naive() - then.date_naive()).num_days();
    if ago.num_seconds() < 60 {
        "now".into()
    } else if ago.num_minutes() < 60 {
        format!("{} min", ago.num_minutes())
    } else if days == 0 {
        format!("{} h", ago.num_hours())
    } else if days == 1 {
        "Yesterday".into()
    } else if days < 7 {
        weekday(then.weekday()).into()
    } else {
        let month = MONTHS[then.month0() as usize];
        if then.year() == now.year() {
            format!("{} {month}", then.day())
        } else {
            format!("{} {month} {}", then.day(), then.year())
        }
    }
}

/// The words after "last change" in DW-1202's line ("2 min ago").
pub fn last_change(at: i64, now: DateTime<LocalTime>) -> String {
    let word = when(at, now);
    if word == "now" {
        "just now".into()
    } else if word.ends_with(" min") || word.ends_with(" h") {
        format!("{word} ago")
    } else if word == "Yesterday" {
        "yesterday".into()
    } else {
        format!("on {word}")
    }
}
