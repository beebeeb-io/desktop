//! `TraySource`: what the b's flyout asks of the engine, and the board's fixture.
//!
//! The flyout draws three things: the status block (which state, its two sentences, its one
//! button), Recent changes (up to 50 rows) and the three buttons at the bottom. The words of the
//! status block are the flyout's own ([`Status::title`]); the numbers in them, the rows and what
//! a button does come from here.
//!
//! [`BoardFixture`] holds exactly what the board draws for each frame (DW-1202 to DW-1222) and
//! answers each action with the frame the board sends it to: the frame gate's scenes and the
//! runs without an engine draw it. The running app's flyout reads the engine instead
//! (`engine_host::EngineTraySource`, the words in `live.rs`); `FRAMES.md` lists what is wired.

use crate::shell::tray::{SharePrompt, share_prompt};
use crate::shell::update_notice::UpdateNotice;

/// The states of the status block, in the board's order of frames, then the states of the
/// running app that the board draws no frame for (`FRAMES.md`, "States the board does not
/// draw").
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// DW-1212: the first moment, before the state is known. A skeleton, no words.
    Checking,
    /// DW-1202. `files`: how many files Beebeeb keeps on this PC, `None` when not counted;
    /// `last_change`: the words after "last change" ("2 min ago"), `None` before any change.
    UpToDate {
        files: Option<u32>,
        last_change: Option<String>,
    },
    /// DW-1203. `files`: files left, 0 when not known ("Syncing"). `left`: what is still to
    /// go, `about`: how long that takes, `fraction`: bytes done of the whole batch, `speed`:
    /// the upload speed; each `None` when not known, and then not drawn.
    Syncing {
        files: u32,
        left: Option<String>,
        about: Option<String>,
        fraction: Option<f32>,
        speed: Option<String>,
    },
    /// DW-1204.
    Paused { waiting: u32 },
    /// DW-1222: this PC is on a metered connection and syncing on those is off.
    WaitingMetered,
    /// The system saves its battery, and sync waits until it does not.
    WaitingPower,
    /// DW-1205.
    NeedsDecision { files: u32 },
    /// As `NeedsDecision`, for refused saves: their choices are in Sync history, so the button goes there.
    NeedsChoice { files: u32 },
    /// DW-1206.
    Offline,
    /// DW-1207. No files: sync itself stopped. With files: those did not sync and the rest goes on.
    Stopped { files: u32 },
    /// DW-1208.
    StorageAlmostFull { used: String, plan: String },
    /// DW-1209.
    StorageFull { waiting: u32 },
    /// DW-1210.
    UpdateAvailable(UpdateNotice),
    /// DW-1214: this version is too old to connect.
    UpdateRequired,
    /// DW-1211.
    Locked,
    /// DW-1213. `waiting`: the plans page was opened, so the line reads "Waiting for your plan."
    NoPlan { waiting: bool },
    /// DW-1215.
    AddingToExplorer,
    /// DW-1216: `code` is the error Windows returned, for support.
    ExplorerFailed { code: String },
    /// DW-1219: signed out after 90 days without use.
    SignedOut,
    /// Locked while nothing syncs: DW-1211's title, with the sentence that is true for an app
    /// whose sync stops while its keys are not in memory (DW-1211 says "Sync keeps running").
    LockedSyncOff,
    /// Signed in, and this PC holds no key of the account: the master key restores it
    /// (the window's DW-A23). Nothing syncs until then.
    NeedsRecoveryPhrase,
    /// Signed in, and Windows did not say whether the key is on this PC.
    KeysUnreadable,
    /// Signed in and unlocked, and sync is not running on this PC.
    NotSyncing,
    /// DW-0532: up to date, and files only the person can open yet wait in folders they share.
    NotShared(SharePrompt),
}

/// Why Recent changes shows no rows while there may be some (DW-1211: no file names while
/// locked).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hidden {
    /// DW-1211.
    Locked,
    SignedOut,
    /// The account's keys are not in memory on this PC (the master key, an unreadable
    /// credential store).
    NoKeys,
}

impl Hidden {
    pub fn title(self) -> &'static str {
        "Recent changes are hidden"
    }

    /// `name` is the app's (the build's identity).
    pub fn sentence(self, name: &str) -> String {
        match self {
            Hidden::Locked => format!("Unlock {name} to see file names. Nothing shows while it's locked."),
            Hidden::SignedOut => "Sign in to see file names.".into(),
            Hidden::NoKeys => concat!("File names show once your keys are on ", beebeeb_engine::device_word!(), ".").into(),
        }
    }
}

/// The status block's one button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Pause,
    Resume,
    SyncAnyway,
    Review,
    /// The question about files not shared yet.
    ReviewShares,
    TryAgain,
    ShowProblems,
    AddStorage,
    RestartToUpdate,
    /// The update's press after a step of it failed.
    RetryUpdate,
    /// The update cannot install here: its button opens the download page.
    DownloadPage,
    Unlock,
    ChoosePlan,
    RetryExplorer,
    SignIn,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Pause => "Pause",
            Action::Resume => "Resume",
            Action::SyncAnyway => "Sync anyway",
            Action::Review | Action::ReviewShares => "Review\u{2026}",
            Action::TryAgain | Action::RetryExplorer => "Try again",
            Action::ShowProblems => "Show",
            Action::AddStorage => "Add storage",
            Action::RestartToUpdate => "Restart to update",
            Action::RetryUpdate => "Try again",
            Action::DownloadPage => "Open download page",
            Action::Unlock => concat!("Unlock with ", beebeeb_engine::unlock_name!()),
            Action::ChoosePlan => "Choose a plan on beebeeb.io",
            Action::SignIn => "Sign in",
        }
    }
}

/// The colour of the status block's icon tile (`.mk-pst-ic.tone-*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Green,
    /// Orange: needs a decision, signed out.
    Warn,
    Red,
}

impl Status {
    pub fn title(&self, name: &str) -> String {
        match self {
            Status::Checking => "Checking".into(),
            Status::UpToDate { .. } => "Up to date".into(),
            Status::Syncing { files: 0, .. } => "Syncing".into(),
            Status::Syncing { files, .. } => format!("Syncing {} {}", count(*files), plural(*files, "file", "files")),
            Status::Paused { .. } => "Sync is paused".into(),
            Status::WaitingMetered | Status::WaitingPower => "Sync is waiting".into(),
            Status::NeedsDecision { files } | Status::NeedsChoice { files } => format!(
                "{} {} a decision",
                count(*files),
                plural(*files, "file needs", "files need")
            ),
            Status::Offline => format!("Can't reach {name}"),
            Status::Stopped { files: 0 } => "Sync stopped".into(),
            Status::Stopped { files } => format!("{} {} didn't sync", count(*files), plural(*files, "file", "files")),
            Status::StorageAlmostFull { .. } => "Storage almost full".into(),
            Status::StorageFull { .. } => "Your storage is full".into(),
            Status::UpdateAvailable(update) => update.title(),
            Status::UpdateRequired => format!("Update {name}"),
            Status::Locked | Status::LockedSyncOff => format!("{name} is locked"),
            Status::NoPlan { .. } => "Choose a plan".into(),
            Status::AddingToExplorer => format!("Adding {name} to File Explorer\u{2026}"),
            Status::ExplorerFailed { .. } => format!("Couldn't add {name} to File Explorer"),
            Status::SignedOut => "Signed out".into(),
            Status::NeedsRecoveryPhrase => "Master key needed".into(),
            Status::KeysUnreadable => "Can't read your keys".into(),
            Status::NotSyncing => "Sync isn't running".into(),
            Status::NotShared(prompt) => prompt.title.clone(),
        }
    }

    /// The line under the title. `None` while checking, and where nothing in it is known.
    pub fn line(&self, name: &str) -> Option<String> {
        Some(match self {
            Status::Checking => return None,
            Status::UpToDate { files, last_change } => {
                let files = files.map(|n| format!("{} {}", count(n), plural(n, "file", "files")));
                match (files, last_change) {
                    (Some(files), Some(change)) => format!("{files} \u{00B7} last change {change}"),
                    (Some(files), None) => files,
                    (None, Some(change)) => format!("Last change {change}"),
                    (None, None) => return None,
                }
            }
            Status::Syncing { left, about, .. } => match (left, about) {
                (Some(left), Some(about)) => format!("{left} left \u{00B7} {about}"),
                (Some(left), None) => format!("{left} left"),
                (None, _) => return None,
            },
            Status::Paused { waiting } => format!(
                "{} {} on {os}",
                count(*waiting),
                plural(*waiting, "change waits", "changes wait"),
                os = beebeeb_engine::device_word!()
            ),
            Status::WaitingMetered => concat!(beebeeb_engine::device_word_cap!(), " is on a metered connection").into(),
            Status::WaitingPower => beebeeb_engine::power::PausedFor::BatterySaver.words().into(),
            Status::NeedsDecision { .. } | Status::NeedsChoice { .. } => "Changed in two places".into(),
            Status::Offline => concat!("Files on ", beebeeb_engine::device_word!(), " are unchanged").into(),
            // Stopped by an error on this PC with no file given up: nothing to count.
            Status::Stopped { files: 0 } => return None,
            Status::Stopped { .. } => "Nothing was lost. The rest keeps syncing.".into(),
            Status::StorageAlmostFull { used, plan } => format!("{used} of {plan}"),
            Status::StorageFull { waiting } => format!(
                "{} {} can't upload. They stay on {os}.",
                count(*waiting),
                plural(*waiting, "change", "changes"),
                os = beebeeb_engine::device_word!()
            ),
            Status::UpdateAvailable(update) => update.line(),
            Status::UpdateRequired => format!("This version of {name} is too old to connect. Update to continue."),
            Status::Locked => "Sync keeps running while it's locked.".into(),
            Status::LockedSyncOff => "Nothing syncs while it's locked.".into(),
            Status::NeedsRecoveryPhrase => format!("Enter it in {name} to sync {os}.", os = beebeeb_engine::device_word!()),
            Status::KeysUnreadable => crate::frames::signin::before_files::keystore::NO_ANSWER.into(),
            Status::NotSyncing => concat!("Files on ", beebeeb_engine::device_word!(), " are unchanged.").into(),
            Status::NoPlan { waiting: false } => {
                format!(
                    "Your account is ready. Choose a plan on beebeeb.io, including the free trial. {name} continues here by itself."
                )
            }
            Status::NoPlan { waiting: true } => "Waiting for your plan.".into(),
            Status::NotShared(prompt) => prompt.line.clone(),
            Status::AddingToExplorer => format!("{name} adds itself to File Explorer after sign-in."),
            Status::ExplorerFailed { .. } => format!("Windows didn't finish adding {name} to File Explorer."),
            Status::SignedOut => "Enter your password to keep syncing. Nothing has been lost.".into(),
        })
    }

    /// The reason in mono under the line (DW-1216), for support.
    pub fn code(&self) -> Option<&str> {
        match self {
            Status::ExplorerFailed { code } => Some(code),
            _ => None,
        }
    }

    pub fn tone(&self) -> Tone {
        match self {
            Status::UpToDate { .. } => Tone::Green,
            Status::NeedsDecision { .. }
            | Status::NeedsChoice { .. }
            | Status::SignedOut
            | Status::NeedsRecoveryPhrase
            | Status::Stopped { files: 1.. } => Tone::Warn,
            Status::Stopped { files: 0 }
            | Status::StorageFull { .. }
            | Status::UpdateRequired
            | Status::ExplorerFailed { .. }
            | Status::KeysUnreadable => Tone::Red,
            _ => Tone::Neutral,
        }
    }

    /// The board's one button for this state, and whether it is the state's main action (amber:
    /// "the only amber in the flyout when it is the state's main action", DW-1201). What the
    /// flyout draws is [`Snapshot::button`]: a source offers only what it can carry out.
    pub fn action(&self) -> Option<(Action, bool)> {
        Some(match self {
            Status::Checking
            | Status::UpToDate { .. }
            | Status::AddingToExplorer
            | Status::NeedsRecoveryPhrase
            | Status::KeysUnreadable
            | Status::NotSyncing => return None,
            Status::Syncing { .. } => (Action::Pause, false),
            Status::Paused { .. } => (Action::Resume, true),
            Status::WaitingMetered | Status::WaitingPower => (Action::SyncAnyway, false),
            Status::NeedsDecision { .. } => (Action::Review, true),
            Status::NotShared(_) => (Action::ReviewShares, true),
            Status::Offline => (Action::TryAgain, false),
            Status::NeedsChoice { .. } | Status::Stopped { .. } => (Action::ShowProblems, true),
            Status::StorageAlmostFull { .. } => (Action::AddStorage, false),
            Status::StorageFull { .. } => (Action::AddStorage, true),
            Status::UpdateAvailable(update) => match update.button()? {
                "Try again" => (Action::RetryUpdate, false),
                "Open download page" => (Action::DownloadPage, false),
                _ => (Action::RestartToUpdate, false),
            },
            Status::UpdateRequired => (Action::RestartToUpdate, true),
            Status::Locked | Status::LockedSyncOff => (Action::Unlock, true),
            Status::NoPlan { .. } => (Action::ChoosePlan, true),
            Status::ExplorerFailed { .. } => (Action::RetryExplorer, true),
            Status::SignedOut => (Action::SignIn, true),
        })
    }

    /// The name of the state for the b's accessibility label ("Beebeeb: syncing").
    pub fn spoken(&self) -> &'static str {
        match self {
            Status::Checking => "checking",
            Status::UpToDate { .. } => "up to date",
            Status::Syncing { .. } => "syncing",
            Status::Paused { .. } => "paused",
            Status::WaitingMetered | Status::WaitingPower => "waiting",
            Status::NeedsDecision { .. } | Status::NeedsChoice { .. } => "needs a decision",
            Status::Offline => "offline",
            Status::Stopped { files: 0 } => "stopped",
            Status::Stopped { .. } => "some items didn't sync",
            Status::StorageAlmostFull { .. } => "storage almost full",
            Status::StorageFull { .. } => "storage full",
            Status::UpdateAvailable(..) => "update available",
            Status::UpdateRequired => "update required",
            Status::Locked | Status::LockedSyncOff => "locked",
            Status::NoPlan { .. } => "no plan yet",
            Status::AddingToExplorer => "adding to File Explorer",
            Status::ExplorerFailed { .. } => "not in File Explorer",
            Status::SignedOut => "signed out",
            Status::NeedsRecoveryPhrase => "needs the master key",
            Status::KeysUnreadable => "can't read the keys",
            Status::NotSyncing => "not syncing",
            Status::NotShared(_) => "files not shared yet",
        }
    }
}

fn plural(n: u32, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 { one } else { many }
}

/// A count as the board writes it: "1,284".
pub fn count(n: u32) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// What a row's tile shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tile {
    Document,
    Sheet,
    Deck,
    Video,
    Audio,
    Archive,
    Folder,
    /// A file that was moved to Trash.
    Trashed,
    /// The board's sample photo of that number (`.mk-ph1` to `.mk-ph6`): the fixture's
    /// thumbnails. Never a real file's: that is [`Tile::Image`].
    Photo(u8),
    /// A photo or another image of the account, drawn as a glyph: the flyout has no thumbnail
    /// pixels from the engine yet.
    Image,
}

/// Where a change came from: the small icon before the row's second line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    ThisPc,
    Phone,
    Tablet,
    People,
}

/// A row's second line.
#[derive(Clone, Debug, PartialEq)]
pub enum What {
    /// It happened: "Uploaded from this PC · Documents".
    Done { origin: Origin, text: String },
    /// It is moving: "Uploading · 3.4 of 8.1 MB" and its bar (amber for an upload, the
    /// encryption step; grey for a download). `fraction` `None`: how far it is is not known,
    /// and no bar is drawn (never a guessed one).
    Moving {
        text: String,
        fraction: Option<f32>,
        upload: bool,
    },
    /// It could not be synced: the reason, in red, on up to two lines.
    Failed { text: String },
}

/// One row of Recent changes.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    /// What the engine knows the file by; a click hands it back ([`TraySource::reveal`]).
    pub id: String,
    pub name: String,
    pub tile: Tile,
    pub what: What,
    /// A relative time: now, 2 min, 44 min, 2 h, Yesterday, a weekday within 7 days, then 26 Oct.
    pub when: String,
    /// The file is in Trash: a click opens Trash in the window instead of File Explorer.
    pub in_trash: bool,
}

/// The Recent changes list.
#[derive(Clone, Debug, PartialEq)]
pub enum Changes {
    /// No file names, and why (DW-1211: locked).
    Hidden(Hidden),
    /// Nothing yet, and the sentence that says when there will be (DW-1213, DW-1215).
    Empty { text: String },
    /// The first answer is out: not an empty list yet.
    Loading,
    /// The history on this PC could not be read: Try again.
    Failed,
    /// Newest first. `complete`: these are the last 50, so the list ends with "That's the last
    /// 50 changes." (DW-1220).
    Rows { rows: Vec<Change>, complete: bool },
}

/// The most rows the flyout shows (DW-1201: "up to 50 rows, newest first").
pub const MAX_ROWS: usize = 50;

/// What the flyout shows right now.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub status: Status,
    pub changes: Changes,
    /// Beebeeb is in File Explorer: "Open in File Explorer" works (DW-1213, DW-1215, DW-1216
    /// draw it disabled).
    pub explorer_ready: bool,
    /// The status block's button as drawn: the state's own ([`Status::action`]) when this
    /// source can carry it out, else none (a button that would do nothing is not drawn).
    pub button: Option<(Action, bool)>,
}

/// What the flyout asks of the engine. Every call returns at once; the engine reports a change
/// by making the flyout read [`TraySource::snapshot`] again (`frames::tray::refresh`).
pub trait TraySource {
    fn snapshot(&self) -> Snapshot;
    /// The status block's button was pressed.
    fn act(&mut self, action: Action);
    /// A row was chosen: show the file in File Explorer, selected in its folder.
    fn reveal(&mut self, id: &str);
    /// The shell's tray state changed. A source on the engine knows already and ignores it;
    /// the fixture shows the frame of that state.
    fn follow(&mut self, _shell: &crate::shell::tray::TrayInputs) {}
}

/// The board's frames, each with exactly what the board draws in it.
pub struct BoardFixture {
    frame: &'static str,
    /// The plans page was opened from DW-1213: the line reads "Waiting for your plan."
    plan_opened: bool,
    /// Files not shared yet, as the shell's tray state says: in place of "Up to date" (DW-0532).
    not_shared: Option<SharePrompt>,
    /// What was asked of it, for tests: the engine calls a real source would make.
    pub asked: Vec<String>,
}

/// The flyout frames of the board, in its order.
pub const FRAMES: [&str; 19] = [
    "DW-1202", "DW-1203", "DW-1204", "DW-1205", "DW-1206", "DW-1207", "DW-1208", "DW-1209", "DW-1210", "DW-1211",
    "DW-1212", "DW-1213", "DW-1214", "DW-1215", "DW-1216", "DW-1219", "DW-1220", "DW-1221", "DW-1222",
];

impl BoardFixture {
    /// `None` for an id that is not a flyout frame.
    pub fn frame(id: &str) -> Option<BoardFixture> {
        let frame = FRAMES.iter().find(|f| **f == id)?;
        Some(BoardFixture {
            frame,
            plan_opened: false,
            not_shared: None,
            asked: Vec::new(),
        })
    }

    /// Shows another frame's content (the shell's tray state changed: `frames::tray::follow`).
    pub fn show(&mut self, id: &str) {
        if let Some(frame) = FRAMES.iter().find(|f| **f == id) {
            self.frame = frame;
        }
    }
}

impl TraySource for BoardFixture {
    fn snapshot(&self) -> Snapshot {
        let (mut status, changes) = frame_content(self.frame);
        if let Status::NoPlan { waiting } = &mut status {
            *waiting = self.plan_opened;
        }
        if let (Status::UpToDate { .. }, Some(prompt)) = (&status, &self.not_shared) {
            status = Status::NotShared(prompt.clone());
        }
        Snapshot {
            button: status.action(),
            status,
            changes,
            explorer_ready: !matches!(self.frame, "DW-1213" | "DW-1215" | "DW-1216" | "DW-1221"),
        }
    }

    /// Each action leads to the frame the board's Actions send it to.
    fn act(&mut self, action: Action) {
        self.asked.push(format!("{action:?}"));
        self.plan_opened |= action == Action::ChoosePlan;
        self.frame = match (self.frame, action) {
            (_, Action::Pause) => "DW-1204",
            (_, Action::Resume | Action::SyncAnyway) => "DW-1203",
            ("DW-1206", Action::TryAgain) => "DW-1202",
            (_, Action::RetryExplorer) => "DW-1215",
            // Review, Show, Sign in and Unlock continue in the window; Add storage, Choose a
            // plan and Restart to update leave the app. The flyout stays as it is until the
            // engine says otherwise.
            (frame, _) => frame,
        };
    }

    fn reveal(&mut self, id: &str) {
        self.asked.push(format!("reveal {id}"));
    }

    fn follow(&mut self, shell: &crate::shell::tray::TrayInputs) {
        self.show(super::frame_for(shell));
        self.not_shared = share_prompt(shell);
    }
}

fn done(name: &str, tile: Tile, origin: Origin, text: &str, when: &str) -> Change {
    Change {
        id: name.to_string(),
        name: name.to_string(),
        tile,
        what: What::Done {
            origin,
            text: text.to_string(),
        },
        when: when.to_string(),
        in_trash: false,
    }
}

/// The ten rows the board draws in most frames ("the first rows of 50").
fn recent() -> Vec<Change> {
    use Origin::{People, Phone, Tablet, ThisPc};
    let dot = "\u{00B7}";
    vec![
        done(
            "Moodboard v3.pdf",
            Tile::Document,
            ThisPc,
            &format!("Uploaded from {os} {dot} Documents", os = beebeeb_engine::device_word!()),
            "2 min",
        ),
        done(
            "Budget 2026.xlsx",
            Tile::Sheet,
            ThisPc,
            &format!("Uploaded from {os} {dot} Files", os = beebeeb_engine::device_word!()),
            "29 min",
        ),
        done(
            "IMG_4821.heic",
            Tile::Photo(2),
            Phone,
            &format!("From Anna's iPhone {dot} Photos"),
            "44 min",
        ),
        done(
            "IMG_4820.heic",
            Tile::Photo(3),
            Phone,
            &format!("From Anna's iPhone {dot} Photos"),
            "44 min",
        ),
        done(
            "Invoice 0142.pdf",
            Tile::Document,
            Tablet,
            &format!("From Anna's iPad {dot} Invoices 2026"),
            "2 h",
        ),
        done(
            "Contract draft.pdf",
            Tile::Document,
            Phone,
            &format!("From Anna's iPhone {dot} Files"),
            "Yesterday",
        ),
        Change {
            in_trash: true,
            ..done(
                "Notes old.md",
                Tile::Trashed,
                ThisPc,
                concat!("Moved to Trash on ", beebeeb_engine::device_word!()),
                "Yesterday",
            )
        },
        done(
            "Shoot selects",
            Tile::Folder,
            People,
            "Lotte de Wit added 6 files",
            "Yesterday",
        ),
        done(
            "Harbour.heic",
            Tile::Photo(5),
            Phone,
            &format!("From Anna's iPhone {dot} Files"),
            "Sunday",
        ),
        done(
            "IMG_4790.heic",
            Tile::Photo(1),
            Phone,
            &format!("From Anna's iPhone {dot} Photos"),
            "Sat",
        ),
    ]
}

fn moving(name: &str, tile: Tile, text: &str, fraction: f32, upload: bool) -> Change {
    Change {
        id: name.to_string(),
        name: name.to_string(),
        tile,
        what: What::Moving {
            text: text.to_string(),
            fraction: Some(fraction),
            upload,
        },
        when: "now".to_string(),
        in_trash: false,
    }
}

fn frame_content(frame: &str) -> (Status, Changes) {
    use Origin::{People, Phone, Tablet, ThisPc};
    let dot = "\u{00B7}";
    let rows = |rows: Vec<Change>| Changes::Rows { rows, complete: false };
    let up_to_date = Status::UpToDate {
        files: Some(1284),
        last_change: Some("2 min ago".into()),
    };
    let explorer_failed = Status::ExplorerFailed {
        code: "0x8007017C".into(),
    };
    match frame {
        "DW-1203" => {
            let mut list = vec![
                moving(
                    "Lisbon trip 041.heic",
                    Tile::Photo(1),
                    &format!("Uploading {dot} 3.4 of 8.1 MB"),
                    0.42,
                    true,
                ),
                moving(
                    "Q4 plan.key",
                    Tile::Deck,
                    &format!("Downloading {dot} 9 of 22.6 MB"),
                    0.40,
                    false,
                ),
            ];
            list.extend(recent().into_iter().take(8));
            (
                Status::Syncing {
                    files: 12,
                    left: Some("48 MB".into()),
                    about: Some("about a minute".into()),
                    fraction: Some(0.38),
                    speed: Some("3.2 MB/s".into()),
                },
                rows(list),
            )
        }
        "DW-1204" => (Status::Paused { waiting: 7 }, rows(recent())),
        "DW-1205" => (Status::NeedsDecision { files: 2 }, rows(recent())),
        "DW-1206" => (Status::Offline, rows(recent())),
        "DW-1207" => {
            let mut list = vec![Change {
                id: "Studio walkthrough.mov".into(),
                name: "Studio walkthrough.mov".into(),
                tile: Tile::Video,
                what: What::Failed {
                    text: "Couldn't upload: the file was open in another app".into(),
                },
                when: "1 min".into(),
                in_trash: false,
            }];
            list.extend(recent().into_iter().take(9));
            (Status::Stopped { files: 3 }, rows(list))
        }
        "DW-1208" => (
            Status::StorageAlmostFull {
                used: "912 GB".into(),
                plan: "1 TB".into(),
            },
            rows(recent()),
        ),
        "DW-1209" => (Status::StorageFull { waiting: 9 }, rows(recent())),
        "DW-1210" => (
            Status::UpdateAvailable(UpdateNotice::sample()),
            rows(recent()),
        ),
        "DW-1211" => (Status::Locked, Changes::Hidden(Hidden::Locked)),
        "DW-1212" => (Status::Checking, rows(recent())),
        "DW-1213" => (
            Status::NoPlan { waiting: false },
            Changes::Empty {
                text: concat!("Changes show here once Beebeeb syncs ", beebeeb_engine::device_word!(), ".").into(),
            },
        ),
        "DW-1214" => (Status::UpdateRequired, rows(recent())),
        "DW-1215" => (
            Status::AddingToExplorer,
            Changes::Empty {
                text: "Changes show here once Beebeeb is in File Explorer.".into(),
            },
        ),
        "DW-1216" => (explorer_failed, rows(recent())),
        "DW-1219" => (Status::SignedOut, rows(recent())),
        // The end of the list: the board draws the last seven of the 50.
        "DW-1220" => (
            up_to_date,
            Changes::Rows {
                rows: vec![
                    done(
                        "Proposal draft 8.pdf",
                        Tile::Document,
                        ThisPc,
                        &format!("Uploaded from {os} {dot} Documents", os = beebeeb_engine::device_word!()),
                        "23 Oct",
                    ),
                    done(
                        "IMG_4755.heic",
                        Tile::Photo(6),
                        Phone,
                        &format!("From Anna's iPhone {dot} Photos"),
                        "23 Oct",
                    ),
                    done(
                        "Invoice 0134.pdf",
                        Tile::Document,
                        Tablet,
                        &format!("From Anna's iPad {dot} Invoices 2026"),
                        "22 Oct",
                    ),
                    done(
                        "Rates 2026 v9.xlsx",
                        Tile::Sheet,
                        ThisPc,
                        &format!("Uploaded from {os} {dot} Documents", os = beebeeb_engine::device_word!()),
                        "22 Oct",
                    ),
                    done(
                        "Client call 9.m4a",
                        Tile::Audio,
                        ThisPc,
                        &format!("Downloaded to {os} {dot} Documents", os = beebeeb_engine::device_word!()),
                        "22 Oct",
                    ),
                    done(
                        "Proposal draft 9.pdf",
                        Tile::Document,
                        ThisPc,
                        &format!("Uploaded from {os} {dot} Documents", os = beebeeb_engine::device_word!()),
                        "22 Oct",
                    ),
                    done(
                        "IMG_4750.heic",
                        Tile::Photo(5),
                        Phone,
                        &format!("From Anna's iPhone {dot} Photos"),
                        "21 Oct",
                    ),
                ],
                complete: true,
            },
        ),
        // The longest copy and names.
        "DW-1221" => {
            let mut list = vec![
                done(
                    "Northwind Studio \u{2014} brand guidelines, final approved version for print and web (v14).pdf",
                    Tile::Document,
                    ThisPc,
                    &format!(
                        "Uploaded from {os} {dot} Clients \u{203A} Northwind Studio \u{203A} Brand \u{203A} 2026 \u{203A} Final",
                        os = beebeeb_engine::device_word!()
                    ),
                    "2 min",
                ),
                done(
                    "Harbourlight shoot \u{2014} selects for the autumn campaign, colour graded, full resolution.zip",
                    Tile::Archive,
                    People,
                    "Lotte de Wit added 6 files to Harbourlight shoot",
                    "44 min",
                ),
            ];
            list.extend(recent().into_iter().skip(1).take(8));
            (explorer_failed, rows(list))
        }
        "DW-1222" => (Status::WaitingMetered, rows(recent())),
        _ => (up_to_date, rows(recent())),
    }
}
