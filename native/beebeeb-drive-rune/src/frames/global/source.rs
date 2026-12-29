//! `GlobalSource`: what the global elements ask of the engine, and the board's fixture.
//!
//! The whole window's state in one value ([`GlobalStatus`]): the connection, the session, the
//! account's space, what could not sync or back up, the first list still loading, an update that
//! is ready, the app lock. The shell asks for it; the window draws at most one banner from it
//! (`super::banner_for`), in the board's order.

use crate::shell::update_notice::UpdateNotice;

/// When the list on this PC was last brought up to date: "today at 09:12".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedAt {
    /// "today", "yesterday", or a date ("12 Oct").
    pub day: String,
    /// A 24-hour clock time ("09:12").
    pub time: String,
}

/// The account's space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Storage {
    pub used_bytes: u64,
    pub quota_bytes: u64,
}

/// How full the account is, as the banners know it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum StorageLevel {
    Roomy,
    /// 90 %, 95 % or 99 % (the banner comes back at each).
    AlmostFull(u8),
    Full,
}

impl Storage {
    pub fn level(self) -> StorageLevel {
        if self.quota_bytes == 0 {
            return StorageLevel::Roomy;
        }
        if self.used_bytes >= self.quota_bytes {
            return StorageLevel::Full;
        }
        let percent = self.used_bytes.saturating_mul(100) / self.quota_bytes;
        match percent {
            99.. => StorageLevel::AlmostFull(99),
            95.. => StorageLevel::AlmostFull(95),
            90.. => StorageLevel::AlmostFull(90),
            _ => StorageLevel::Roomy,
        }
    }
}

/// A storage figure, the one way it is written on every page (the Account card, Storage, Insights, the sidebar, the
/// tray): core's decimal form with one decimal, rounded, and no ".0" ("239.9 GB", "240 GB", "1 TB", "0 B").
pub fn size_words(bytes: u64) -> String {
    beebeeb_engine::format_compact(i64::try_from(bytes).unwrap_or(i64::MAX), 1).replacen(".0 ", " ", 1)
}

/// A step of the first load (DW-0118: "File list: In progress · Thumbnails: Waiting for the file list").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    InProgress,
    WaitingForFileList,
    /// The engine's to report; the board draws the two states above.
    #[cfg_attr(not(test), allow(dead_code))]
    Done,
}

impl Loading {
    /// "18,240 of 40,112"; `None` while the list's size is not known yet (w31).
    pub fn figure(&self, grouped: impl Fn(u64) -> String) -> Option<String> {
        (self.total > 0).then(|| format!("{} of {}", grouped(self.listed), grouped(self.total)))
    }
}

/// What stands in for the count while the list's size is not known yet (w31).
pub const LIST_ON_ITS_WAY: &str = "Loading your file list";

impl Step {
    pub fn words(self) -> &'static str {
        match self {
            Step::InProgress => "In progress",
            Step::WaitingForFileList => "Waiting for the file list",
            Step::Done => "Done",
        }
    }
}

/// The first list still loading in the background.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loading {
    pub listed: u64,
    /// 0: the list is on its way and its size is not known yet (w31: no "0 of 0" is drawn).
    pub total: u64,
    /// "about 1 min"; `None` while there is no estimate yet.
    pub left: Option<String>,
    pub file_list: Step,
    pub thumbnails: Step,
}

/// The state of the whole window. `Default` is a quiet one: nothing to say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GlobalStatus {
    /// The session ended (90 days without use); the key and the list are still on this PC.
    pub signed_out: bool,
    pub storage: Option<Storage>,
    /// Items that can't sync.
    pub sync_problems: u32,
    /// Backup items that failed.
    pub backup_problems: u32,
    /// Folders that were moved and are not backed up until the person says which one to back up.
    pub backup_unanswered: u32,
    /// `Some`: there is no connection, and this is how old the list is.
    pub offline: Option<ListedAt>,
    pub loading: Option<Loading>,
    /// Sync is paused (the engine runs, nothing is on its way): an empty Files says so, with Resume.
    pub paused: bool,
    /// w31: the account's file list has never arrived on this PC and the last try to get it failed. The rows shown
    /// are not the account's files: a banner says so, with Try again.
    pub list_failed: bool,
    /// macOS: Finder setup says Beebeeb is turned off in System Settings, and the window shows Files (signed in and
    /// unlocked). Not on the board: the window prompts for it, with what it means, the steps and a button for System
    /// Settings (`finder_off`). Never while Finder is still being set up or not known, never on another system
    /// (`engine_host::finder_prompt::turned_off`).
    pub finder_off: bool,
    /// Files wait in a folder the person shares until they answer who may open them (DW-0533): the banner's sentence.
    /// The window fills it in (`State::banner`); a source leaves it out.
    pub not_shared: Option<String>,
    /// Beebeeb doesn't open at login here and nobody was told yet: the banner's sentence. The window fills it in
    /// (`State::banner`); a source leaves it out.
    pub start_off: Option<&'static str>,
    /// The update on offer (`shell::update_notice`). No source of the engine knows it: [`super::Ui`] puts it here
    /// for its own banner.
    pub update: Option<UpdateNotice>,
    /// The app lock is on. The lock screen is the sign-in group's (DW-0009); a banner never
    /// shows over it.
    pub locked: bool,
}

pub trait GlobalSource: Send + 'static {
    /// Beebeeb was reached (`shell::ask_again`): what failed to load for want of a connection is asked again, once.
    /// `true`: something was asked.
    fn ask_again(&mut self) -> bool {
        false
    }
    fn status(&self) -> GlobalStatus;
    /// Ask again whether there is a connection (Try again on a preview that needs one).
    /// `true`: there is one now.
    fn check_connection(&mut self) -> bool;
    /// w31: Try again on a file list that could not be loaded: the engine gets it now. Never waits.
    fn retry_list(&mut self) {}
}

/// Nothing is connected that knows: a quiet window, and never a connection.
pub struct Quiet;

impl GlobalSource for Quiet {
    fn status(&self) -> GlobalStatus {
        GlobalStatus::default()
    }
    fn check_connection(&mut self) -> bool {
        false
    }
}

/// The board's samples, answered in memory.
#[derive(Default)]
pub struct GlobalFixture {
    pub status: GlobalStatus,
    /// How often the file list was asked for again (`retry_list`).
    pub list_retries: std::sync::Arc<std::sync::atomic::AtomicU32>,
    /// What `check_connection` answers; a `true` also ends the offline state.
    pub back_online: bool,
    /// How often the connection was checked.
    pub checks: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

impl GlobalFixture {
    pub fn of(status: GlobalStatus) -> Self {
        GlobalFixture {
            status,
            ..GlobalFixture::default()
        }
    }
}

impl GlobalSource for GlobalFixture {
    fn status(&self) -> GlobalStatus {
        self.status.clone()
    }
    fn check_connection(&mut self) -> bool {
        self.checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.back_online {
            self.status.offline = None;
        }
        self.back_online
    }
    fn retry_list(&mut self) {
        self.list_retries.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The board's sample states, one per frame.
pub mod board {
    use super::{GlobalStatus, ListedAt, Loading, Step, Storage};

    const TB: u64 = 1_000_000_000_000;

    /// DW-0101: "This list is from today at 09:12."
    pub fn offline() -> GlobalStatus {
        GlobalStatus {
            offline: Some(ListedAt {
                day: "today".into(),
                time: "09:12".into(),
            }),
            ..GlobalStatus::default()
        }
    }
    /// DW-0102: "3 items can't sync."
    pub fn sync_problem() -> GlobalStatus {
        GlobalStatus {
            sync_problems: 3,
            ..GlobalStatus::default()
        }
    }
    /// DW-0103: "950 GB of 1 TB used."
    pub fn storage_almost_full() -> GlobalStatus {
        GlobalStatus {
            storage: Some(Storage {
                used_bytes: 950_000_000_000,
                quota_bytes: TB,
            }),
            ..GlobalStatus::default()
        }
    }
    /// DW-0104.
    pub fn storage_full() -> GlobalStatus {
        GlobalStatus {
            storage: Some(Storage {
                used_bytes: TB,
                quota_bytes: TB,
            }),
            ..GlobalStatus::default()
        }
    }
    /// DW-0105.
    pub fn signed_out() -> GlobalStatus {
        GlobalStatus {
            signed_out: true,
            ..GlobalStatus::default()
        }
    }
    /// DW-0106: "3 items couldn't back up."
    pub fn backup_problem() -> GlobalStatus {
        GlobalStatus {
            backup_problems: 3,
            ..GlobalStatus::default()
        }
    }
    /// DW-0118: "18,240 of 40,112 · about 1 min left".
    pub fn loading() -> GlobalStatus {
        GlobalStatus {
            loading: Some(Loading {
                listed: 18_240,
                total: 40_112,
                left: Some("about 1 min".into()),
                file_list: Step::InProgress,
                thumbnails: Step::WaitingForFileList,
            }),
            ..GlobalStatus::default()
        }
    }
}
