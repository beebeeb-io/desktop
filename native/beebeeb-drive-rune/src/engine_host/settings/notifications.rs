//! Settings › Notifications (DW-0750) and Recent notifications (DW-0791) on the real engine: the part of
//! [`super::EngineSettingsSource`] that answers the five notification methods of `SettingsSource`.
//!
//! What each value is, and where it comes from:
//! - "Your account" (Shared with you, File updates, Storage warnings): the account's own alert switches on Beebeeb
//!   ([`Engine::notification_preferences`]; `share_received`, `file_updated`, `storage_warning`). A change is sent
//!   once ([`Engine::set_notification_preferences_for`], only the one switch, only under the session the switches
//!   it was pressed on were read in) and shown only after Beebeeb took it. The group and its three rows are always
//!   there, in their places (so no row moves under the pointer when an answer lands); until the switches are read
//!   (or when the read failed) a row's `Alert::on` is `None`, [`NotificationsPart::alerts_state`] says which of the
//!   two, and the pane draws the row without a switch: never a value that was not read, and nothing to press. A
//!   press finds its row by its fixed place in the group table, never by what is drawn at that position now.
//!   `new_device_login` is never sent from here: the pane says security alerts cannot be turned off.
//! - "Allow notifications", "Sync on this PC" and "Backups on this PC": this PC's settings file (`DesktopConfig`'s
//!   `notify_*` switches), read when the window starts and written merge-only by one writer, the switch alone. A
//!   write that fails puts back what the file holds, and the toast says so.
//! - Recent notifications and the "N new" on the Notifications row: the account's notifications from Beebeeb
//!   ([`Engine::notifications`]), newest first, grouped by day on this computer's clock. A type the pane has no
//!   place for (a welcome, a storage-location notice, a backup pass's notices) is left out, so the count is the
//!   count of the "New" alerts the page shows. Leaving the page marks those seen
//!   ([`Engine::mark_notifications_read_for`], only the ones shown as new, one call each); a refusal says so and reads
//!   again, so "New" comes back on exactly the ones Beebeeb still holds unread (the engine stops at the first that
//!   fails; the ones before it are marked).
//! - A read that fails. One rule, judged for the read as a whole and the same in whatever order the answers land:
//!   - Beebeeb ended the session (401) on either half: nothing of the account stays drawn.
//!   - A write of this session (a mark, a switch's change) was told the session ended: what fails after that is
//!     never kept as possibly out of date, whichever answer landed first (a read that was already out and fails
//!     drops what was held; the read after it is judged as any). The part's `ended_told`.
//!   - It follows a write that failed and said so (a mark that was refused, a switch whose result is unknown; no
//!     connection is the usual reason for both): what was held stays drawn, the write's toast is the only one,
//!     [`NotificationsPart::unconfirmed`] says it may be out of date and both panes draw that with "Try again".
//!     It is not stamped fresh, so the next opening reads again.
//!   - Another answer is still on its way (a write of this session, or a read asked after this one began): it is
//!     not judged and drops nothing; the read after that answer is judged, and if it fails too what was kept stays,
//!     said to be possibly out of date.
//!   - Any other: nothing of the account stays drawn, the toast says so, and
//!     [`NotificationsPart::recent_state`] / [`NotificationsPart::alerts_state`] say failed (both panes offer "Try
//!     again"): the page never says "No notifications" for a list that was not read.
//! - What Windows allows for this app (`ToastNotifier.Setting`, [`allowed_in_os`]) is read when a pane of this part
//!   opens, and again while it shows at most every [`OS_FRESH_FOR`] (the person comes back from Windows Settings).
//!   Not known reads as allowed.
//!
//! When it reads: when Notifications or Recent notifications opens and what it holds is missing or older than
//! [`FRESH_FOR`]. Never from a draw call: every accessor only reads what is here.
//!
//! Session rule: every answer carries the session ([`Engine::session_turn`]) and the account it was made for; one
//! that is not the current session's and account's is dropped, every accessor checks before it hands anything out,
//! a write is bound to the session of the very value it was pressed on (the switches', the list's: checked and
//! handed over in one step on the window's thread, never read a second time), and the engine sends nothing when
//! the session has moved on since (the token is copied under that check, never apart from it),
//! and the window's poll ([`NotificationsPart::pump`]) drops what it holds the moment the session moves on (a lock,
//! a sign-out, another sign-in).
//!
//! Thread rule: each call runs on a worker of its own and sends its answer down one channel, taken in by `pump`
//! (the window's poll); the worker wakes the window ([`Engine::wake_host`]).
//!
//! Must not: log a title, a body (an email, an address), an id or a server's words; only a call's kind.

use std::collections::HashSet;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use beebeeb_engine::account::SessionGeneration;
use beebeeb_engine::account_dto::{
    Notification, NotificationList, NotificationPreferenceValues, NotificationPreferencesUpdate,
};
use beebeeb_engine::app::settings_api::AccountCallError;
use beebeeb_engine::app::{CredentialStores, Engine};
use beebeeb_engine::config::DesktopConfig;
use beebeeb_engine::identity::EngineIdentity;
use chrono::{DateTime, Datelike, Local, TimeZone};

use super::super::log;
use super::super::trash::seconds_of;
use crate::frames::settings::Pane;
use crate::frames::settings::source::{Alert, AlertKind, AlertTarget, Notifications, ReadState, RecentAlert};

#[cfg(test)]
mod tests;

/// What this part holds is not read again, when its pane opens, for this long.
pub const FRESH_FOR: Duration = Duration::from_secs(30);

/// How old Windows' answer about this app's notifications may be while a pane shows.
const OS_FRESH_FOR: Duration = Duration::from_secs(2);

/// What the toasts say: the frame's words (it draws each as what it is).
pub use crate::frames::settings::notifications::{
    NOT_LOADED, NOT_MARKED, NOT_SAVED as ALERT_NOT_SAVED, PC_NOT_SAVED as SWITCH_NOT_SAVED, SAVED as ALERT_SAVED,
    STILL_SAVING, UNKNOWN as ALERT_UNKNOWN,
};

/// One of the account's switches on Beebeeb.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AccountSwitch {
    Shared,
    FileUpdates,
    StorageWarnings,
}

impl AccountSwitch {
    fn of(self, values: &NotificationPreferenceValues) -> bool {
        match self {
            Self::Shared => values.share_received,
            Self::FileUpdates => values.file_updated,
            Self::StorageWarnings => values.storage_warning,
        }
    }

    /// The update that changes this switch alone.
    fn update(self, on: bool) -> NotificationPreferencesUpdate {
        let mut update = NotificationPreferencesUpdate::default();
        match self {
            Self::Shared => update.share_received = Some(on),
            Self::FileUpdates => update.file_updated = Some(on),
            Self::StorageWarnings => update.storage_warning = Some(on),
        }
        update
    }
}

/// One of this PC's switches in its settings file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PcSwitch {
    Allow,
    SyncStopped,
    NeedsDecision,
    SyncFinished,
    LocalSpace,
    BackupFinished,
    BackupAttention,
}

impl PcSwitch {
    const ALL: [PcSwitch; 7] = [
        Self::Allow,
        Self::SyncStopped,
        Self::NeedsDecision,
        Self::SyncFinished,
        Self::LocalSpace,
        Self::BackupFinished,
        Self::BackupAttention,
    ];

    fn slot(self) -> usize {
        self as usize
    }

    fn of(self, config: &DesktopConfig) -> bool {
        match self {
            Self::Allow => config.notify_allow,
            Self::SyncStopped => config.notify_sync_stopped,
            Self::NeedsDecision => config.notify_needs_decision,
            Self::SyncFinished => config.notify_sync_complete,
            Self::LocalSpace => config.notify_local_space,
            Self::BackupFinished => config.notify_backup_finished,
            Self::BackupAttention => config.notify_backup_attention,
        }
    }

    fn set(self, config: &mut DesktopConfig, on: bool) {
        let field = match self {
            Self::Allow => &mut config.notify_allow,
            Self::SyncStopped => &mut config.notify_sync_stopped,
            Self::NeedsDecision => &mut config.notify_needs_decision,
            Self::SyncFinished => &mut config.notify_sync_complete,
            Self::LocalSpace => &mut config.notify_local_space,
            Self::BackupFinished => &mut config.notify_backup_finished,
            Self::BackupAttention => &mut config.notify_backup_attention,
        };
        *field = on;
    }
}

/// Where a row's switch is stored.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stored {
    Account(AccountSwitch),
    Pc(PcSwitch),
}

/// The groups of DW-0750: a title, and each row's words and store. Only rows something sends: the board also draws
/// "Sync stopped", "Backup finished" and "Backup needs attention", and no notice of the engine raises any of the
/// three, so they are not drawn. Their values stay in the settings file as they are.
const GROUPS: [Group; 2] = [
    (
        "Your account",
        &[
            (
                "Share links",
                "When you share a file by link",
                Stored::Account(AccountSwitch::Shared),
            ),
            (
                "File updates",
                "When a file changes on another device",
                Stored::Account(AccountSwitch::FileUpdates),
            ),
            (
                "Storage warnings",
                "When you're close to your limit",
                Stored::Account(AccountSwitch::StorageWarnings),
            ),
        ],
    ),
    (
        concat!("Sync on ", beebeeb_engine::device_word!()),
        &[
            (
                "Files need a decision",
                crate::engine_host::notifications::SETTING_WORDS,
                Stored::Pc(PcSwitch::NeedsDecision),
            ),
            (
                "Sync finished",
                concat!("When everything on ", beebeeb_engine::device_word!(), " has synced. Off by default"),
                Stored::Pc(PcSwitch::SyncFinished),
            ),
            (
                concat!("Space on ", beebeeb_engine::device_word!()),
                "When downloaded files near their limit",
                Stored::Pc(PcSwitch::LocalSpace),
            ),
        ],
    ),
];

/// Where a notification of this type leads, and its icon. `None`: the pane has no place for it, so it is left out.
fn place_of(kind: &str) -> Option<(AlertKind, AlertTarget)> {
    match kind {
        "new_device_login" => Some((AlertKind::SignIn, AlertTarget::DevicesAndSessions)),
        "security" => Some((AlertKind::Security, AlertTarget::SecurityLog)),
        "share_received" | "share_approved" => Some((AlertKind::Share, AlertTarget::Shared)),
        "share_claimed" => Some((AlertKind::Request, AlertTarget::SharedRequests)),
        _ => None,
    }
}

/// One notification the pane can show.
#[derive(Clone, Debug, PartialEq)]
struct Listed {
    id: String,
    kind: AlertKind,
    target: AlertTarget,
    title: String,
    says: String,
    /// Unix seconds.
    at: i64,
    /// Not read on Beebeeb.
    unread: bool,
}

fn listed(list: NotificationList) -> Vec<Listed> {
    list.notifications.into_iter().filter_map(listed_one).collect()
}

fn listed_one(n: Notification) -> Option<Listed> {
    let (kind, target) = place_of(&n.notification_type)?;
    // A time that does not read cannot be placed under a day.
    let at = seconds_of(&n.created_at)?;
    Some(Listed {
        id: n.id,
        kind,
        target,
        title: n.title,
        says: n.body.unwrap_or_default(),
        at,
        unread: !n.read,
    })
}

/// A day's heading on this computer's clock: "Today", "Yesterday", "3 Nov", or "3 Nov 2025" in another year.
pub(crate) fn day_of(at: DateTime<Local>, now: DateTime<Local>) -> String {
    let (day, today) = (at.date_naive(), now.date_naive());
    if day == today {
        "Today".into()
    } else if today.pred_opt() == Some(day) {
        "Yesterday".into()
    } else if day.year() == today.year() {
        at.format("%-d %b").to_string()
    } else {
        at.format("%-d %b %Y").to_string()
    }
}

/// What was read, for one session of one account.
struct Held<T> {
    session: SessionGeneration,
    account: Option<String>,
    value: T,
}

enum Answer {
    /// The read with this number: the switches and the list, each with the session and account it was made for
    /// (`None`: the session moved on during the call).
    Read {
        number: u64,
        /// The count of account switch changes Beebeeb had taken when the read began.
        changes: u64,
        /// The count of write answers (a switch change, a mark) that had been taken in when the read began: a
        /// read with fewer than there are now began before a write was answered, and cannot speak for after it.
        writes: u64,
        made_for: Option<Stamp>,
        switches: Result<NotificationPreferenceValues, AccountCallError>,
        list: Result<Vec<Listed>, AccountCallError>,
    },
    /// A change of one account switch, for this session, and what Beebeeb holds after it, or why not.
    Switched {
        made_for: Option<Stamp>,
        result: Result<NotificationPreferenceValues, AccountCallError>,
    },
    /// These notifications were marked seen for this session, or why not.
    Marked {
        made_for: Option<Stamp>,
        ids: Vec<String>,
        result: Result<(), AccountCallError>,
    },
    /// A write of this PC's switch: the value it wrote, and whether the file took it.
    Pc { switch: PcSwitch, on: bool, saved: bool },
}

/// Whose account a call is for: the stored email, else the user id (as `super::account_of`).
fn account_of<C: CredentialStores>(engine: &Engine<C>) -> Option<String> {
    engine.account_email().or_else(|| engine.user_id())
}

/// The session and the account something was made for.
type Stamp = (SessionGeneration, Option<String>);

/// The session and account a read on `engine` is made for, taken before it.
fn stamp<C: CredentialStores>(engine: &Engine<C>) -> Stamp {
    (engine.session_turn(), account_of(engine))
}

fn ended(kind: AccountCallError) -> bool {
    matches!(kind, AccountCallError::NotSignedIn | AccountCallError::SessionEnded)
}

/// The stamp, when it is still the engine's after the call: else `None` (the answer is dropped).
fn still<C: CredentialStores>(engine: &Engine<C>, before: Stamp) -> Option<Stamp> {
    (stamp(engine) == before).then_some(before)
}

/// Run `work` on a worker named `name`; its answer (or `fallback` if it panicked) goes down `answers` and wakes the
/// window. `false`: no worker could start.
fn spawn<C: CredentialStores + 'static>(
    name: &str,
    engine: &Arc<Engine<C>>,
    answers: &mpsc::Sender<Answer>,
    work: impl FnOnce(&Engine<C>) -> Answer + Send + 'static,
    fallback: impl FnOnce() -> Answer + Send + 'static,
) -> bool {
    let (engine, answers) = (engine.clone(), answers.clone());
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let answer =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&engine))).unwrap_or_else(|_| fallback());
            let _ = answers.send(answer);
            engine.wake_host();
        })
        .is_ok()
}

/// The notification methods of the settings source. See the module's doc.
pub(super) struct NotificationsPart<C: CredentialStores> {
    engine: Arc<Engine<C>>,
    identity: &'static EngineIdentity,
    /// This PC's switches as the pane shows them, and as the file holds them (by `PcSwitch::slot`).
    pc: [bool; 7],
    pc_saved: [bool; 7],
    /// Writes of each switch on their way.
    pc_saving: [usize; 7],
    /// The one writer of this PC's switches (started on the first change).
    pc_writer: Option<mpsc::Sender<(PcSwitch, bool)>>,
    /// How the OS is asked whether this app may notify, what it last answered (Windows), and when.
    os_reads: fn() -> bool,
    os_allowed: bool,
    os_read_at: Option<Instant>,
    switches: Option<Held<NotificationPreferenceValues>>,
    recent: Option<Held<Vec<Listed>>>,
    /// Notifications shown as new that the page has been left on, for the current session (a read that began
    /// before Beebeeb marked them may still say unread).
    seen: HashSet<String>,
    read_at: Option<Instant>,
    /// The pane opened last is Notifications or Recent notifications.
    showing: bool,
    /// The session the last read was asked for: a new session while the pane is showing is read once.
    asked_for: Option<SessionGeneration>,
    /// A read was asked for while one was on its way: start it when that one lands.
    again: bool,
    /// The read on its way, by number.
    reading: Option<u64>,
    reads: u64,
    /// An account switch change is on its way: no second one starts until it is answered.
    switching: bool,
    /// Counts the account switch changes Beebeeb took: switches read before one of them are stale when they land.
    changes: u64,
    /// Marks on their way.
    marking: usize,
    /// A write under this session failed and its toast said so (a refused mark, a switch whose result is unknown),
    /// and what Beebeeb holds is being read again: a read under it that fails for want of an answer keeps what is
    /// held. Until a read under it lands whole.
    unconfirmed: Option<SessionGeneration>,
    /// Counts the answers of writes (switch changes and marks) taken in, whatever they said. A read is stamped
    /// with it when it begins, so "did this read begin before or after that write was answered" is a comparison
    /// of two numbers, the same in whatever order the answers land.
    write_answers: u64,
    /// The count of write answers when [`Self::unconfirmed`] was last set: only a read that began at or after it
    /// has seen everything since, and only such a read, landing whole, takes "unconfirmed" back.
    unsure_since: u64,
    /// Such a read failed: what is held is drawn as possibly out of date ([`Self::unconfirmed`]).
    stale: bool,
    /// The change on its way: which switch, and to what.
    asked: Option<(AccountSwitch, bool)>,
    /// [`ALERT_UNKNOWN`] said "checking" for this change: the read that confirms says how it ended (the switch
    /// is as asked: updated; as it was: not changed), so that toast does not stand for ever.
    checking: Option<(AccountSwitch, bool)>,
    /// The read on its way was asked for by the person (a pane opened, "Try again"): when it fails and what is
    /// held stays, the toast says so all the same. A write's failure takes it back: that toast stands alone.
    loud: bool,
    /// The read on its way was asked for because Beebeeb was reached (`ask_again`): when it fails, the pane's own state
    /// says so and no toast does.
    quiet: bool,
    /// A read failed while a write was on its way and was not judged: read again when no write is out.
    recheck: bool,
    /// The last judged read found no way to Beebeeb: asked again once it was reached (`ask_again`).
    unreached: bool,
    /// The session the writes on their way were sent under (`marking`, `switching` count answers still to come,
    /// whichever session asked): only a write of the read's own session defers that read's verdict.
    writes_of: Option<SessionGeneration>,
    /// A write under this session (a mark, a switch's change) was told by Beebeeb that the session ended. From
    /// then on nothing of it is kept as possibly out of date: [`Self::read_unjudged`] drops what is held instead
    /// of saying "unconfirmed", and a read that fails is never judged as one after a failed write. Cleared when
    /// the session moves on ([`Self::pump`]).
    ended_told: Option<SessionGeneration>,
    /// Test builds: the next write's worker waits for a word down this before it calls the engine.
    #[cfg(test)]
    hold_next_write: Option<mpsc::Receiver<()>>,
    /// Test builds: the same for the next read.
    #[cfg(test)]
    hold_next_read: Option<mpsc::Receiver<()>>,
    toast_next: Option<&'static str>,
    dirty: bool,
    answers: mpsc::Sender<Answer>,
    inbox: mpsc::Receiver<Answer>,
}

impl<C: CredentialStores + 'static> NotificationsPart<C> {
    /// `config`: this PC's settings file as read when the window started (`None`: it could not be read; the
    /// switches are then the file's defaults, what a file without them reads as). Nothing is asked of Beebeeb
    /// until the pane opens.
    pub(super) fn new(
        engine: Arc<Engine<C>>,
        identity: &'static EngineIdentity,
        config: Option<&DesktopConfig>,
    ) -> Self {
        let defaults = DesktopConfig::default();
        let config = config.unwrap_or(&defaults);
        let pc = PcSwitch::ALL.map(|switch| switch.of(config));
        let (answers, inbox) = mpsc::channel();
        Self {
            engine,
            identity,
            pc,
            pc_saved: pc,
            pc_saving: [0; 7],
            pc_writer: None,
            os_reads: allowed_in_os,
            os_allowed: true,
            os_read_at: None,
            switches: None,
            recent: None,
            seen: HashSet::new(),
            read_at: None,
            showing: false,
            again: false,
            asked_for: None,
            reading: None,
            reads: 0,
            switching: false,
            changes: 0,
            marking: 0,
            unconfirmed: None,
            write_answers: 0,
            unsure_since: 0,
            stale: false,
            asked: None,
            checking: None,
            loud: false,
            quiet: false,
            unreached: false,
            recheck: false,
            writes_of: None,
            ended_told: None,
            #[cfg(test)]
            hold_next_write: None,
            #[cfg(test)]
            hold_next_read: None,
            toast_next: None,
            dirty: false,
            answers,
            inbox,
        }
    }

    /// Whether a stamp is the engine's session and account now.
    fn is_now(&self, session: SessionGeneration, account: &Option<String>) -> bool {
        self.engine.has_session() && session == self.engine.session_turn() && *account == account_of(&self.engine)
    }

    /// What is held, while it is the current session's and account's: the value WITH the session it was read in.
    fn held_now<'a, T>(&self, held: &'a Option<Held<T>>) -> Option<&'a Held<T>> {
        held.as_ref().filter(|held| self.is_now(held.session, &held.account))
    }

    fn current<'a, T>(&self, held: &'a Option<Held<T>>) -> Option<&'a T> {
        self.held_now(held).map(|held| &held.value)
    }

    /// The account's notifications the pane can show, while they are the current session's, with "new" as the
    /// page shows it.
    fn shown(&self) -> Vec<(Listed, bool)> {
        self.current(&self.recent)
            .map(|list| {
                list.iter()
                    .map(|listed| (listed.clone(), listed.unread && !self.seen.contains(&listed.id)))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A row's switch now. `None`: an account switch that is not read (or not the current session's).
    fn value_of(&self, stored: Stored) -> Option<bool> {
        match stored {
            Stored::Account(switch) => self.current(&self.switches).map(|values| switch.of(values)),
            Stored::Pc(switch) => Some(self.pc[switch.slot()]),
        }
    }

    /// The groups the pane draws now: every group of [`GROUPS`] with every one of its rows, always in its place, so
    /// a row never moves under the pointer when an answer lands. An account row whose switch is not read is there
    /// with no value (`on: None`): there is nothing a pane could draw as its switch, and [`Self::alerts_state`]
    /// says whether it is on its way or failed.
    fn rows(&self) -> Vec<(&'static str, Vec<Alert>)> {
        GROUPS
            .iter()
            .map(|(title, rows)| {
                let rows = rows
                    .iter()
                    .map(|&(name, says, stored)| Alert {
                        title: name.into(),
                        says: says.into(),
                        on: self.value_of(stored),
                    })
                    .collect();
                (*title, rows)
            })
            .collect()
    }

    /// What stands in for something of the account that is not held for the current session: loading while an
    /// answer is on its way (or about to be asked for), failed otherwise. Asked live, as every accessor.
    fn unread_state(&self) -> ReadState {
        let about_to_ask =
            self.showing && self.engine.has_session() && self.asked_for != Some(self.engine.session_turn());
        if self.reading.is_some() || self.again || self.recheck || about_to_ask {
            ReadState::Loading
        } else {
            ReadState::Failed
        }
    }

    /// Whether the switches of group `group` are read: always for this PC's groups; for the account's, only while
    /// its switches are held for the current session.
    pub(super) fn alerts_state(&self, group: usize) -> ReadState {
        let of_account = GROUPS
            .get(group)
            .is_some_and(|(_, rows)| rows.iter().any(|(_, _, stored)| matches!(stored, Stored::Account(_))));
        if !of_account || self.current(&self.switches).is_some() {
            ReadState::Ready
        } else {
            self.unread_state()
        }
    }

    /// Whether the list of recent notifications is held for the current session.
    pub(super) fn recent_state(&self) -> ReadState {
        if self.current(&self.recent).is_some() {
            ReadState::Ready
        } else {
            self.unread_state()
        }
    }

    /// What is held of the account is drawn but could not be confirmed (a write failed, and so did the read after
    /// it): it may be out of date. Asked live, as every accessor: only for the session it was said under.
    pub(super) fn unconfirmed(&self) -> bool {
        self.stale
            && self.engine.has_session()
            && self.unconfirmed == Some(self.engine.session_turn())
            && (self.current(&self.switches).is_some() || self.current(&self.recent).is_some())
    }

    /// "Try again": read now.
    pub(super) fn reload(&mut self) {
        self.read_loud();
        self.dirty = true;
    }

    /// A read the person asked for (a pane opened, "Try again").
    fn read_loud(&mut self) {
        // A Mac: what macOS says of this app's notifications (the person may have changed it in System Settings).
        #[cfg(target_os = "macos")]
        crate::shell::platform::macos_notify::refresh();
        self.loud = true;
        self.read();
    }

    /// Ask Beebeeb for the switches and the list on a worker, unless a read is on its way.
    fn read(&mut self) {
        if !self.engine.has_session() {
            return;
        }
        // Any read asked for from here on is the one an unjudged failure waits for.
        self.recheck = false;
        if self.reading.is_some() {
            // What is on its way may have been answered before what asks now: read again when it lands.
            self.again = true;
            return;
        }
        // The read that starts now is the one anything that asked meanwhile waits for.
        self.again = false;
        self.unreached = false;
        self.quiet = false;
        self.reads += 1;
        self.asked_for = Some(self.engine.session_turn());
        let (number, changes, writes) = (self.reads, self.changes, self.write_answers);
        #[cfg(test)]
        let hold = self.hold_next_read.take();
        let started = spawn(
            "settings-notifications",
            &self.engine,
            &self.answers,
            move |engine| {
                #[cfg(test)]
                if let Some(hold) = hold {
                    let _ = hold.recv();
                }
                let before = stamp(engine);
                let switches = engine.notification_preferences().map(|answer| answer.preferences);
                let list = engine.notifications().map(listed);
                Answer::Read {
                    number,
                    changes,
                    writes,
                    made_for: still(engine, before),
                    switches,
                    list,
                }
            },
            move || Answer::Read {
                number,
                changes,
                writes,
                made_for: None,
                switches: Err(AccountCallError::Offline),
                list: Err(AccountCallError::Offline),
            },
        );
        if started {
            self.reading = Some(number);
        } else {
            log("settings: could not start a thread for the notifications");
            self.toast_next = Some(NOT_LOADED);
        }
    }

    /// The one writer of this PC's switches: each change in the order made, merge-only (the switch alone).
    fn pc_writer(&mut self) -> Option<&mpsc::Sender<(PcSwitch, bool)>> {
        if self.pc_writer.is_none() {
            let (wants, wanted) = mpsc::channel::<(PcSwitch, bool)>();
            let (identity, answers, engine) = (self.identity, self.answers.clone(), self.engine.clone());
            let started = std::thread::Builder::new()
                .name("settings-notify-switches".into())
                .spawn(move || {
                    // Ends when the part is dropped (its sender with it).
                    for (switch, on) in wanted {
                        let saved = DesktopConfig::update_for(identity, |config| {
                            let changed = switch.of(config) != on;
                            switch.set(config, on);
                            (changed, ())
                        })
                        .is_ok();
                        let _ = answers.send(Answer::Pc { switch, on, saved });
                        engine.wake_host();
                    }
                });
            if started.is_ok() {
                self.pc_writer = Some(wants);
            }
        }
        self.pc_writer.as_ref()
    }

    fn set_pc(&mut self, switch: PcSwitch, on: bool) {
        let slot = switch.slot();
        if self.pc[slot] == on {
            return;
        }
        let sent = self.pc_writer().is_some_and(|writer| writer.send((switch, on)).is_ok());
        if sent {
            self.pc[slot] = on;
            self.pc_saving[slot] += 1;
        } else {
            log("settings: a notification switch could not be saved (no writer)");
            self.toast_next = Some(SWITCH_NOT_SAVED);
        }
        self.dirty = true;
    }

    /// Send a change of one account switch, on a worker. One at a time: a change while one is on its way waits, and
    /// the toast says so.
    /// `before`: the session and account of the switches the press was made on (the held value's own, as
    /// [`Self::set_alert`] checked it): the engine sends nothing under another.
    fn set_account(&mut self, switch: AccountSwitch, on: bool, before: Stamp) {
        if self.switching {
            self.toast_next = Some(STILL_SAVING);
            return;
        }
        let update = switch.update(on);
        let session = before.0;
        #[cfg(test)]
        let hold = self.hold_next_write.take();
        let started = spawn(
            "settings-notifications-set",
            &self.engine,
            &self.answers,
            move |engine| {
                #[cfg(test)]
                if let Some(hold) = hold {
                    let _ = hold.recv();
                }
                let result = engine
                    .set_notification_preferences_for(before.0, &update)
                    .map(|answer| answer.preferences);
                Answer::Switched {
                    made_for: still(engine, before),
                    result,
                }
            },
            || Answer::Switched {
                made_for: None,
                result: Err(AccountCallError::Offline),
            },
        );
        self.switching = started;
        if started {
            self.writes_of = Some(session);
            self.asked = Some((switch, on));
        }
        if !started {
            log("settings: could not start a thread for a notification setting");
            self.toast_next = Some(ALERT_NOT_SAVED);
        }
    }

    /// Drop everything of the account: its switches, its notifications, what was seen.
    fn forget(&mut self) {
        self.again = false;
        self.unconfirmed = None;
        self.stale = false;
        self.checking = None;
        self.loud = false;
        self.recheck = false;
        self.switches = None;
        self.recent = None;
        self.seen.clear();
        self.read_at = None;
        self.dirty = true;
    }

    fn take_in(&mut self, answer: Answer, toast: &mut Option<&'static str>) {
        match answer {
            Answer::Read {
                number,
                changes,
                writes,
                made_for,
                switches,
                list,
            } => {
                if self.reading == Some(number) {
                    self.reading = None;
                }
                // Made for a session or an account that is not the current one: never drawn.
                let Some((session, account)) = made_for.filter(|(s, a)| self.is_now(*s, a)) else {
                    return;
                };
                let kinds = [switches.as_ref().err().copied(), list.as_ref().err().copied()];
                // Judged for the read as a whole. Beebeeb ended the session on either half: nothing of it stays
                // drawn, whatever the other half says and whatever came before.
                if kinds.iter().flatten().any(|kind| ended(*kind)) {
                    self.forget();
                    return;
                }
                let failed = kinds.iter().flatten().next().copied();
                // Another answer is on its way (a write, or a read asked after this one began), or a write was
                // answered after this read began: a failure here is not judged, so the outcome does not depend on
                // which answer lands first. The read made after the write is the one that is judged.
                let write_out = (self.marking > 0 || self.switching) && self.writes_of == Some(session);
                let older = writes != self.write_answers;
                let later = self.again || write_out || older;
                // After a write that failed and said so, under the session of that write; never once a write of
                // that session was told the session ended (nothing of it is kept as possibly out of date).
                let unconfirmed = self.unconfirmed == Some(session) && self.ended_told != Some(session);
                let keeps = later || unconfirmed;
                let mut reread = false;
                match switches {
                    // A change Beebeeb took after this read began is newer than what the read says: with none
                    // held (that change was another session's), nothing is known, so it is read again.
                    Ok(_) if changes != self.changes => reread = self.current(&self.switches).is_none(),
                    Ok(value) => {
                        self.switches = Some(Held {
                            session,
                            account: account.clone(),
                            value,
                        })
                    }
                    Err(_) if keeps => {}
                    Err(_) => self.switches = None,
                }
                match list {
                    Ok(value) => {
                        // A notification Beebeeb now says is read needs no "seen" of its own any more.
                        self.seen
                            .retain(|id| value.iter().any(|listed| &listed.id == id && listed.unread));
                        self.recent = Some(Held {
                            session,
                            account,
                            value,
                        });
                    }
                    Err(_) if keeps => {}
                    Err(_) => self.recent = None,
                }
                match failed {
                    None => {
                        self.read_at = Some(Instant::now());
                        // Only a read that began after the write that failed has seen what Beebeeb holds since:
                        // one that began before it leaves what was said standing, for the read after the write.
                        if writes >= self.unsure_since {
                            self.unconfirmed = None;
                            self.stale = false;
                            // The check after an unknown result: how the change ended, by what Beebeeb holds.
                            if let (Some((switch, on)), false) = (self.checking, reread) {
                                self.checking = None;
                                if let Some(values) = self.current(&self.switches) {
                                    let landed = switch.of(values) == on;
                                    *toast = Some(if landed { ALERT_SAVED } else { ALERT_NOT_SAVED });
                                }
                            }
                        }
                        if !self.again {
                            self.loud = false;
                        }
                    }
                    // Never stamped fresh: the next opening reads again (what was kept may be stale).
                    Some(kind) => {
                        self.read_at = None;
                        log(format!("settings: the notifications did not load ({kind})"));
                        if later {
                            // The write's answer reads again, or this does below when it has been taken already
                            // (a read asked for meanwhile does so by itself).
                            self.recheck = write_out || older;
                        } else {
                            // Kept after a failed write: that write's words stand, and the panes say "may be out
                            // of date"; only a read the person asked for says it failed too.
                            self.stale = unconfirmed;
                            self.checking = None;
                            self.unreached = kind.asks_again();
                            if self.loud || !(unconfirmed || self.quiet) {
                                *toast = Some(NOT_LOADED);
                            }
                            self.loud = false;
                        }
                    }
                }
                if reread {
                    self.read();
                }
                self.read_unjudged();
            }
            Answer::Switched { made_for, result } => {
                self.switching = false;
                self.write_answers += 1;
                let asked = self.asked.take();
                let mine = made_for.filter(|(s, a)| self.is_now(*s, a));
                match result {
                    Ok(value) => {
                        self.changes += 1;
                        if let Some((session, account)) = mine {
                            self.switches = Some(Held {
                                session,
                                account,
                                value,
                            });
                            *toast = Some(ALERT_SAVED);
                            // The switches are Beebeeb's own again; what else was unsure is asked for now.
                            if self.stale {
                                self.read();
                            }
                        }
                    }
                    Err(kind) => {
                        log(format!("settings: a notification setting was not changed ({kind})"));
                        // Told the session ended: recorded for it, so nothing of it is kept, whichever answer
                        // lands first (`read_unjudged`).
                        if ended(kind)
                            && let Some((session, _)) = &mine
                        {
                            self.ended_told = Some(*session);
                        }
                        if mine.is_some() {
                            match kind {
                                AccountCallError::ServerError => *toast = Some(ALERT_NOT_SAVED),
                                // Beebeeb no longer accepts the session: the change was not made, and what
                                // is drawn of the account is asked for again. That read is judged as any other
                                // (told the same, nothing of the account stays drawn).
                                AccountCallError::SessionEnded => {
                                    *toast = Some(ALERT_NOT_SAVED);
                                    self.read();
                                }
                                AccountCallError::NotSignedIn => {}
                                _ => {
                                    // It may have landed: say the result is unknown and read what Beebeeb has.
                                    // If that read fails too, what is held stays, said to be unconfirmed.
                                    *toast = Some(ALERT_UNKNOWN);
                                    self.checking = asked;
                                    self.unconfirmed = mine.map(|(session, _)| session);
                                    self.unsure_since = self.write_answers;
                                    self.loud = false;
                                    self.read();
                                }
                            }
                        }
                    }
                }
                self.read_unjudged();
            }
            Answer::Marked { made_for, ids, result } => {
                self.marking = self.marking.saturating_sub(1);
                self.write_answers += 1;
                let mine = made_for.as_ref().is_some_and(|(s, a)| self.is_now(*s, a));
                if let (true, Err(kind)) = (mine, result) {
                    log(format!("settings: notifications were not marked seen ({kind})"));
                    // The engine stops at the first that fails, so the ones before it ARE marked on Beebeeb. "New"
                    // comes back on all of them until a read (asked now) says which ones Beebeeb still holds unread.
                    for id in &ids {
                        self.seen.remove(id);
                    }
                    // Said: if the read fails too, what is held stays, said to be unconfirmed. A session Beebeeb
                    // ended says nothing here and keeps nothing: the read's own failure is then drawn. It is
                    // recorded, so a read already out that fails after this answer keeps nothing either.
                    if ended(kind) {
                        if let Some((session, _)) = &made_for {
                            self.ended_told = Some(*session);
                        }
                    } else {
                        *toast = Some(NOT_MARKED);
                        self.unconfirmed = made_for.map(|(session, _)| session);
                        self.unsure_since = self.write_answers;
                        self.loud = false;
                    }
                    self.read();
                }
                self.read_unjudged();
            }
            Answer::Pc { switch, on, saved } => {
                let slot = switch.slot();
                self.pc_saving[slot] = self.pc_saving[slot].saturating_sub(1);
                if saved {
                    self.pc_saved[slot] = on;
                } else if self.pc_saving[slot] == 0 {
                    // The last write of this switch failed: back to what the file holds.
                    self.pc[slot] = self.pc_saved[slot];
                    *toast = Some(SWITCH_NOT_SAVED);
                }
            }
        }
    }

    /// A read failed while a write was on its way and was not judged: with no write out any more, read again (the
    /// read whose failure is judged).
    fn read_unjudged(&mut self) {
        if self.recheck && self.marking == 0 && !self.switching && self.engine.has_session() {
            let turn = self.engine.session_turn();
            if self.ended_told == Some(turn) {
                // A write of this session was told the session ended: nothing of it is kept, never "possibly out
                // of date", whichever answer landed first. The read asked for now is judged as any.
                self.forget();
            } else {
                // What was kept while the write was out stays if this read fails too, said to be possibly out of
                // date: a failure that was not judged then is not a reason to drop what a write has just confirmed.
                self.unconfirmed = Some(turn);
                self.unsure_since = self.write_answers;
            }
            self.read();
        }
    }

    /// Whether the panes this part answers for draw only what it has read (they do).
    pub(super) fn answers_for(pane: Pane) -> bool {
        matches!(pane, Pane::Notifications | Pane::Recent)
    }

    /// The window shows `pane` now (any pane: another one means this part's panes are not showing).
    pub(super) fn opened(&mut self, pane: Pane) {
        self.showing = Self::answers_for(pane);
        if !self.showing {
            return;
        }
        self.dirty |= self.read_os();
        let held = self.current(&self.switches).is_some() && self.current(&self.recent).is_some();
        let fresh = held && self.read_at.is_some_and(|at| at.elapsed() < FRESH_FOR);
        if !fresh {
            self.read_loud();
        }
    }

    /// Beebeeb was reached: the panes that show are read again when their last read found no way to it.
    pub(super) fn ask_again(&mut self) -> bool {
        let due = self.unreached && self.showing && self.reading.is_none();
        if due {
            self.read();
            self.quiet = true;
        }
        due
    }

    /// The window's poll: drop what belongs to a session that ended, take in what the workers answered.
    /// `(changed, toast, busy)`.
    pub(super) fn pump(&mut self) -> (bool, Option<&'static str>, bool) {
        let mut changed = std::mem::take(&mut self.dirty);
        #[cfg(target_os = "macos")]
        {
            changed |= crate::shell::platform::macos_notify::take_changed();
        }
        if self.showing && self.os_read_at.is_none_or(|at| at.elapsed() >= OS_FRESH_FOR) {
            changed |= self.read_os();
        }
        let mut toast = self.toast_next.take();
        let stale = |held: Option<(SessionGeneration, &Option<String>)>| {
            held.is_some_and(|(session, account)| !self.is_now(session, account))
        };
        if stale(self.switches.as_ref().map(|h| (h.session, &h.account)))
            || stale(self.recent.as_ref().map(|h| (h.session, &h.account)))
        {
            self.forget();
            changed = true;
        }
        // Beebeeb's word that a session ended holds for that session only.
        let turn = self.engine.session_turn();
        if self.ended_told.is_some_and(|session| session != turn) {
            self.ended_told = None;
        }
        while let Ok(answer) = self.inbox.try_recv() {
            self.take_in(answer, &mut toast);
            changed = true;
        }
        if self.again && self.reading.is_none() {
            self.again = false;
            self.read();
        }
        // Another sign-in while the pane shows: its own values are read once, without a reopening.
        if self.showing
            && self.reading.is_none()
            && self.engine.has_session()
            && self.asked_for != Some(self.engine.session_turn())
        {
            self.read();
        }
        changed |= toast.is_some();
        let busy =
            self.reading.is_some() || self.switching || self.marking > 0 || self.pc_saving.iter().any(|&n| n > 0);
        (changed, toast, busy)
    }

    /// Ask the OS whether this app may notify. `true`: the answer moved.
    fn read_os(&mut self) -> bool {
        let allowed = (self.os_reads)();
        self.os_read_at = Some(Instant::now());
        std::mem::replace(&mut self.os_allowed, allowed) != allowed
    }

    pub(super) fn recent_alerts(&self) -> Vec<(String, Vec<RecentAlert>)> {
        let now = Local::now();
        let mut days: Vec<(String, Vec<RecentAlert>)> = Vec::new();
        for (listed, new) in self.shown() {
            let Some(at) = Local.timestamp_opt(listed.at, 0).single() else {
                continue;
            };
            let day = day_of(at, now);
            let alert = RecentAlert {
                kind: listed.kind,
                title: listed.title,
                says: listed.says,
                time: at.format("%H:%M").to_string(),
                new,
                leads_to: listed.target,
            };
            match days.last_mut() {
                Some((last, alerts)) if *last == day => alerts.push(alert),
                _ => days.push((day, vec![alert])),
            }
        }
        days
    }

    pub(super) fn notifications(&self) -> Notifications {
        Notifications {
            // Windows: as last read, see the module's doc. A Mac: what macOS says of this app's notifications now.
            allowed_in_windows: if cfg!(target_os = "macos") { allowed_in_os() } else { self.os_allowed },
            allow: self.pc[PcSwitch::Allow.slot()],
            new_recent: self.shown().iter().filter(|(_, new)| *new).count(),
            groups: self
                .rows()
                .into_iter()
                .map(|(title, rows)| (title.to_string(), rows))
                .collect(),
        }
    }

    pub(super) fn set_allow_notifications(&mut self, on: bool) {
        // A Mac asks the person (once) the moment they turn it on; the answer moves the pane when it comes.
        #[cfg(target_os = "macos")]
        if on {
            crate::shell::platform::macos_notify::ask_permission();
            self.engine.wake_host();
        }
        self.set_pc(PcSwitch::Allow, on);
    }

    /// `group`, `index` as in `notifications().groups`. The row is found by its fixed place in [`GROUPS`] (every
    /// group and every row is always in its place), never by what sits at that position now: a press can only
    /// change the switch that was drawn there. An account switch that is not read is not changed.
    pub(super) fn set_alert(&mut self, group: usize, index: usize, on: bool) {
        let Some(&(_, _, stored)) = GROUPS.get(group).and_then(|(_, rows)| rows.get(index)) else {
            return;
        };
        match stored {
            Stored::Account(switch) => {
                // The value and the session it was read in, in one step: the change is bound to that session,
                // never to one read again after the check.
                let Some(held) = self.held_now(&self.switches) else {
                    return;
                };
                if switch.of(&held.value) != on {
                    let before = (held.session, held.account.clone());
                    self.set_account(switch, on, before);
                }
            }
            Stored::Pc(switch) => self.set_pc(switch, on),
        }
    }

    /// The page was left: what it showed as new is seen. Sent once, on a worker; the page stops saying "New" at
    /// once; a refusal is a toast and a read, after which only what Beebeeb still holds unread says "New" again.
    pub(super) fn mark_recent_seen(&mut self) {
        // The list and the session it was read in, in one step: the mark is bound to the session whose page
        // showed these, never to one read again after the check.
        let Some(held) = self.held_now(&self.recent) else {
            return;
        };
        let before = (held.session, held.account.clone());
        let ids: Vec<String> = held
            .value
            .iter()
            .filter(|listed| listed.unread && !self.seen.contains(&listed.id))
            .map(|listed| listed.id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        let sent = ids.clone();
        let session = before.0;
        #[cfg(test)]
        let hold = self.hold_next_write.take();
        let started = spawn(
            "settings-notifications-seen",
            &self.engine,
            &self.answers,
            move |engine| {
                #[cfg(test)]
                if let Some(hold) = hold {
                    let _ = hold.recv();
                }
                let result = engine.mark_notifications_read_for(before.0, &sent);
                Answer::Marked {
                    made_for: still(engine, before),
                    ids: sent,
                    result,
                }
            },
            || Answer::Marked {
                made_for: None,
                ids: Vec::new(),
                result: Err(AccountCallError::Offline),
            },
        );
        if started {
            self.writes_of = Some(session);
            self.marking += 1;
            self.seen.extend(ids);
            self.dirty = true;
        } else {
            log("settings: could not start a thread to mark notifications seen");
            self.toast_next = Some(NOT_MARKED);
        }
    }
}

/// A group's name and its rows `(key, label, stored)`.
type Group = (&'static str, &'static [(&'static str, &'static str, Stored)]);

/// Whether the OS lets this app notify (the person may have turned it off there).
fn allowed_in_os() -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::shell::platform::macos_notify::allowed()
    }
    #[cfg(windows)]
    {
        crate::shell::platform::windows_toast::allowed()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        true
    }
}
