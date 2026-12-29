//! What the account panes show and ask for: `AccountSource`, and the fixture that holds exactly
//! the board's sample content (DW-A51 to DW-A84a).
//!
//! The engine lane implements the trait over core; each method names the call it stands for.
//!
//! **The password never leaves the device.** Changing the email, the password and two-factor,
//! and deleting the account, go through core's OPAQUE step-up. The trait's shape is the guard:
//! [`AccountSource::step_up`] takes a [`Password`] and hands back a [`StepUp`]: an opaque
//! confirmation with no text in it. Every guarded action takes that confirmation BY VALUE (used
//! once), never the password, so there is no call a pane can make that puts the current password
//! next to something that is posted. The two other methods that take a `Password` take the NEW
//! one: [`AccountSource::password_strength`] (computed on this device) and
//! [`AccountSource::change_password`] (core's OPAQUE registration and the re-wrap of the vault
//! key, both on this device). `Password` cannot be printed, copied or compared; it gives its
//! bytes up only to `Password::for_opaque`, the one place an implementation reads them (to feed
//! core's OPAQUE client, which sends a blinded message).
//!
//! **Secrets on screen** (the two-factor key, the backup codes) travel as [`Secret`]: no `Debug`,
//! no `Display`, no `Clone`; a pane reads one only to hand it to a secure text node or to the
//! secret clipboard.

use std::fmt;

use super::approve::{Approval, Denial, Lookup, SignInRequest};

/// Who is signed in (DW-A51).
#[derive(Clone, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub initials: String,
    pub email: String,
}

// By hand: the name and the email must not reach a log or a failed assertion's output through `{:?}`.
impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProductKind {
    Drive,
    Pass,
    Vpn,
    Chat,
    Mail,
}

impl ProductKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Drive => "Drive",
            Self::Pass => "Pass",
            Self::Vpn => "VPN",
            Self::Chat => "Chat",
            Self::Mail => "Mail",
        }
    }
}

/// A product's state on this PC. "Not signed in" is not an error (the list is the account's
/// products, not subscriptions).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProductState {
    ThisApp,
    SignedIn,
    NotSignedIn,
}

impl ProductState {
    pub fn label(self) -> &'static str {
        match self {
            Self::ThisApp => "This app",
            Self::SignedIn => "Signed in",
            Self::NotSignedIn => "Not signed in",
        }
    }
}

/// Drive's own part of the Account page (the board's `accountExtra` slot): the plan, read only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// "Beebeeb plan · 1 TB".
    pub title: String,
    /// "240 GB": a machine's value, in mono.
    pub used: String,
    /// "used · renews 14 Mar 2027".
    pub rest: String,
}

/// The plan, read only (DW-0708): what the dialog over Account shows.
#[derive(Clone, PartialEq, Debug)]
pub struct PlanDetails {
    /// "1 TB".
    pub size: String,
    /// "240 GB": a machine's value, in mono.
    pub used: String,
    /// The meter: what is used, as a share of the plan (0 to 1).
    pub share: f32,
    /// What the day is, as the dialog's row names it: "Renews", "Cancels on", "Trial ends". Never "Renews"
    /// for a plan that does not.
    pub day_label: &'static str,
    /// The day itself: "14 Mar 2027".
    pub renews: String,
    /// "Yearly".
    pub billing: String,
}

/// The rows of Sign-in and security (DW-A52).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Security {
    /// App lock (Drive's `securityExtra` slot, DW-0716): on, and how soon it locks again.
    pub app_lock: bool,
    pub lock_after: String,
    /// "3 weeks ago".
    pub password_changed: String,
    pub two_factor: bool,
    pub passkeys: usize,
    pub sign_in_activity: bool,
    pub sessions: usize,
}

/// What the Security page says, each part on its own: `None` is "not known", never "off", never 0. A source
/// that cannot say a thing leaves it `None` and the page says so; it never draws a check or a count from a
/// value nobody read. No `Debug`: the events name devices.
#[derive(Clone, PartialEq, Eq)]
pub struct SecurityFacts {
    /// App lock on this PC: on, and how soon it locks again. `None`: this build cannot set it yet.
    pub app_lock: Option<(bool, String)>,
    /// "Use your password" on App lock's row (no board frame: D-2). `None`: not offered.
    pub app_lock_password: Option<super::app_lock_password::PasswordOffer>,
    /// When the password was last changed, in the words that follow "Changed": "3 weeks ago" on the board, "today",
    /// "yesterday" or "on 14 Dec 2026" from Beebeeb's own day. `None`: no day is known (the row says so).
    pub password_changed: Option<String>,
    pub two_factor: Option<bool>,
    /// Backup codes left, of how many.
    pub backup_codes: Option<(usize, usize)>,
    pub passkeys: Option<usize>,
    /// How many are signed in: devices or sessions, as the source lists them (the page says "N signed in").
    pub sessions: Count,
    /// Sign-ins and security changes, newest first (the page shows the first `RECENT_EVENTS`). `Some(None)`:
    /// security logging is off.
    pub activity: Option<Option<Vec<Event>>>,
    /// The checkup's factors. `None` or empty: there is no score, and the page says so.
    pub factors: Option<Vec<Factor>>,
    /// The source is reading the score, the password's last change and the passkeys from Beebeeb right now: a part
    /// of those that is not known yet says "Loading", never "Not known". Everything the page already knows is drawn
    /// whatever this says.
    pub reading: bool,
    /// This source can sign this app out (`sign_out_this_app`).
    pub can_sign_out: bool,
    /// This source can also sign every Beebeeb app on this PC out (`sign_out_all_apps`). A source whose app is
    /// the only Beebeeb app on this PC has nothing to mean by it: the row is not drawn.
    pub can_sign_out_all: bool,
}

/// A count the page shows: read, being read, or not known. A list that is older than a change the source
/// knows of is never `Known`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    Known(usize),
    /// Asked, not answered yet: the row says so (the rest of the page does not wait for it).
    Reading,
    NotKnown,
}

/// How saving the name ended, or stands ([`AccountSource::save_name`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameAnswer {
    /// Beebeeb has the new name.
    Saved,
    /// Not saved, and nothing changed.
    NotSaved(NameWhy),
    /// Sent, not answered yet: the answer comes through [`AccountSource::name_result`].
    Pending,
}

/// Why a name was not saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameWhy {
    /// Beebeeb could not be reached.
    Offline,
    /// Beebeeb (or the session) did not take it.
    Refused,
}

/// How a sign-out of this app ended, or stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignOutAnswer {
    /// Signed out: only now does the window leave for the sign-in screen.
    Done,
    /// Not signed out, and why, in words for the person. Nothing changed.
    Refused(&'static str),
    /// Sent, not answered yet: the answer comes through [`AccountSource::sign_out_result`].
    Pending,
    /// Not signed out: an open editor holds changes no save has landed. The confirm asks Save, Discard and sign out
    /// or Cancel; nothing was changed.
    Unsaved,
}

impl SecurityFacts {
    /// Nothing is known and nothing can be done: what a source starts from before it fills in what it read.
    pub fn unknown() -> Self {
        SecurityFacts {
            app_lock: None,
            app_lock_password: None,
            password_changed: None,
            two_factor: None,
            backup_codes: None,
            passkeys: None,
            sessions: Count::NotKnown,
            activity: None,
            factors: None,
            reading: false,
            can_sign_out: false,
            can_sign_out_all: false,
        }
    }
}

/// How many events the Security page shows before "All sign-in activity".
#[allow(dead_code)] // the Security page shows one row for the last sign-in now (set-02)
pub const RECENT_EVENTS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FactorKind {
    EmailVerified,
    TwoFactor,
    StrongPassword,
    RecoveryPhraseSaved,
    Passkeys,
    PasswordNotInBreach,
    Sessions,
}

impl FactorKind {
    pub fn title(self) -> &'static str {
        match self {
            Self::EmailVerified => "Email verified",
            Self::TwoFactor => "Two-factor authentication",
            Self::StrongPassword => "Strong password",
            Self::RecoveryPhraseSaved => "Master key saved",
            Self::Passkeys => "Passkeys",
            Self::PasswordNotInBreach => "Password not in a breach",
            Self::Sessions => "Devices and sessions",
        }
    }
    /// The frame that changes it when it is done (DW-A84).
    pub fn frame(self) -> &'static str {
        match self {
            Self::EmailVerified | Self::RecoveryPhraseSaved => "DW-A51",
            Self::TwoFactor => "DW-A71",
            Self::StrongPassword | Self::PasswordNotInBreach => "DW-A67",
            Self::Passkeys => "DW-A73",
            Self::Sessions => "DW-A55",
        }
    }
    /// The frame that fixes it when it is left to do (DW-A84a).
    pub fn fix_frame(self) -> &'static str {
        match self {
            Self::Passkeys => "DW-A74",
            Self::TwoFactor => "DW-A69",
            other => other.frame(),
        }
    }
    /// The button of a to-do row.
    pub fn fix_label(self) -> &'static str {
        match self {
            Self::Passkeys | Self::TwoFactor => "Add",
            Self::EmailVerified => "Verify",
            Self::Sessions => "Review",
            _ => "Change",
        }
    }
}

/// One step of the security score: the board's own seven, or what Beebeeb said (`GET /api/v1/account/security-score`
/// and `GET /api/v1/account/security`): the steps it can say yes or no to, and nothing it cannot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Factor {
    pub kind: FactorKind,
    pub done: bool,
    /// The state when done ("2 passkeys"), the to-do in the desktop's words when not ("Add a passkey").
    pub says: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Laptop,
    Phone,
    CommandLine,
    Browser,
}

/// One device's sessions, grouped (DW-A55).
#[derive(Clone, PartialEq, Eq)]
pub struct Session {
    /// The server's id of the device: what a sign-out names. Never shown.
    pub id: String,
    pub kind: DeviceKind,
    pub name: String,
    /// Which Beebeeb apps are signed in there, as the list says it ("Drive, Pass").
    pub apps: String,
    /// The same apps inside the confirm's sentence ("Drive and Pass").
    pub apps_sentence: String,
    /// "now", "12 min ago".
    pub last_active: String,
    /// Two letters: a country, never a city.
    pub country: String,
    pub this_device: bool,
}

// By hand: a device's name and the server's id of it must not reach a log through `{:?}`.
impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("kind", &self.kind)
            .field("this_device", &self.this_device)
            .finish_non_exhaustive()
    }
}

/// A password on its way into a step-up: borrowed from the secure field for one call.
/// It has no `Debug`, `Display`, `Clone`, `PartialEq` or `AsRef<str>`: a pane cannot log it,
/// keep it, or put it in a request.
pub struct Password<'a>(&'a str);

impl<'a> Password<'a> {
    /// From the secure field's text, at the moment of the press.
    pub fn from_field(typed: &'a str) -> Self {
        Password(typed)
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// The bytes, for core's OPAQUE client and nothing else (it sends a blinded message; the
    /// password is in no request body). Called by an `AccountSource` implementation only.
    pub fn for_opaque(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

/// What a step-up is for: the server's confirmation is bound to one purpose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    ChangeEmail,
    ChangePassword,
    TwoFactor,
    AddPasskey,
    DeleteAccount,
}

/// An opaque confirmation that the person proved the password just now, for one purpose.
/// Nothing in it is text; it cannot be copied, and a guarded action consumes it.
pub struct StepUp {
    purpose: Purpose,
    /// Which confirmation of the source this is (the engine's handle to the server's token).
    handle: u64,
}

impl StepUp {
    /// Made by an `AccountSource` implementation after core's OPAQUE step-up succeeded.
    pub fn granted(purpose: Purpose, handle: u64) -> Self {
        StepUp { purpose, handle }
    }
    pub fn purpose(&self) -> Purpose {
        self.purpose
    }
    pub fn handle(&self) -> u64 {
        self.handle
    }
}

impl fmt::Debug for StepUp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "StepUp({:?})", self.purpose)
    }
}

/// Why a step-up or a guarded action did not happen. Nothing changed in any of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The password was wrong (it counts toward the sign-in lockout).
    WrongPassword,
    /// The confirmation was for something else, or was used already.
    NotConfirmed,
    /// The vault is locked: "Unlock first, then change your password."
    Locked,
    /// Beebeeb could not be reached.
    Offline,
    /// The new password is not accepted: below the minimum, the same as the current one, or in a known breach.
    Weak,
    /// The change was sent and how it ended is not known: the password may have changed. Never told as "nothing
    /// changed" (review of desktop#423, P2 #9).
    Unconfirmed,
}

/// A secret a pane shows once (the two-factor key, a backup code). It cannot be printed, copied
/// or compared; its bytes are overwritten when it is dropped (best effort: the allocator may
/// have moved them before).
pub struct Secret(String);

impl Secret {
    pub fn new(text: impl Into<String>) -> Self {
        Secret(text.into())
    }
    /// The characters, for a secure text node or the secret clipboard and nothing else.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        let mut bytes = std::mem::take(&mut self.0).into_bytes();
        bytes.fill(0);
    }
}

/// Two-factor as it stands (DW-A71).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TwoFactor {
    pub on: bool,
    /// "28 Oct".
    pub added: String,
    /// "Today, 09:12".
    pub last_used: String,
    pub codes_left: usize,
    pub codes_total: usize,
}

/// What setting two-factor up shows (DW-A69): the QR code's modules and the same key in words.
pub struct Setup {
    pub modules: Vec<Vec<bool>>,
    /// "JBSW Y3DP EHPK 3PXP", as the server made it.
    pub key: Secret,
}

/// One passkey of the account (DW-A73).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Passkey {
    /// The server's id: what a rename or a removal names. Never shown.
    pub id: String,
    /// Where it is saved ("iCloud Keychain"); Beebeeb's own name for it.
    pub name: String,
    /// "28 Oct".
    pub added: String,
    /// Whether it can unlock the data on a new device (PRF), or only sign in.
    pub can_unlock: bool,
    /// Whether the server said which of the two it is. `false`: not known, and the row says only what is true of
    /// every passkey ("Signs you in"), never "Sign-in only".
    pub unlock_known: bool,
}

impl Passkey {
    pub fn does(&self) -> &'static str {
        if self.can_unlock {
            "Can unlock data"
        } else if self.unlock_known {
            "Sign-in only"
        } else {
            "Signs you in"
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    SignIn,
    PasskeyAdded,
    DeviceApproved,
    WrongPassword,
    PasswordChanged,
    AccountCreated,
}

/// One sign-in or security change (DW-A77). Never which files or items were opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub kind: EventKind,
    /// "New sign-in on Anna-Laptop".
    pub what: String,
    /// "09:12 · Netherlands · 203.0.113.24": when, the country (never a city), the address as
    /// the server saw it. A machine's line, in mono.
    pub when_where: String,
}

/// How strong a new password is, from core (the leak check runs on Beebeeb's own servers
/// against a hashed prefix; the password is in no request).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Strength {
    TooShort,
    Weak,
    Fair,
    Good,
    Strong,
}

impl Strength {
    /// How many of the four bars are filled.
    pub fn bars(self) -> usize {
        match self {
            Self::TooShort => 0,
            Self::Weak => 1,
            Self::Fair => 2,
            Self::Good => 3,
            Self::Strong => 4,
        }
    }
    pub fn says(self) -> &'static str {
        match self {
            Self::TooShort => "Too short. At least 12 characters, checked against known leaks.",
            Self::Weak => "Weak. At least 12 characters, checked against known leaks.",
            Self::Fair => "Fair. At least 12 characters, checked against known leaks.",
            Self::Good => "Good. At least 12 characters, checked against known leaks.",
            Self::Strong => "Strong. At least 12 characters, checked against known leaks.",
        }
    }
    /// Whether the server takes it.
    pub fn accepted(self) -> bool {
        matches!(self, Self::Good | Self::Strong)
    }
}

/// Where deleting the account stands (DW-A58 to DW-A83).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Deletion {
    /// Nothing asked, or cancelled.
    None,
    /// The confirmation link was sent; nothing is deleted until it is used.
    LinkSent,
    /// Scheduled: "8 November at 19:42", 72 hours after the link was used. `store_renews`: a store still renews the
    /// plan, and only the person can stop it there.
    Scheduled { on: String, store_renews: bool },
}

/// Why a code was not taken. Nothing changed in any of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeRefused {
    Wrong,
    Expired,
    /// The confirmation that should come with it was missing, used or for something else.
    NotConfirmed,
    Offline,
    /// Only for the deletion: a store renews the plan, which only the person can stop, and the request did not say
    /// they know. The code was not used.
    StoreRenews,
}

/// A deletion that was not asked for: why, and the step-up's confirmation when it was not used up.
#[derive(Debug)]
pub struct DeletionRefused {
    pub why: CodeRefused,
    pub confirmation: Option<StepUp>,
}

/// A call of the pages that delete the account ([`AccountSource::deletion_call`]): the method of the same meaning, as a
/// value.
pub enum DeletionCall<'a> {
    /// `step_up` for [`Purpose::DeleteAccount`]: step 1, and the password asked over a cancel or an undo.
    Password(Password<'a>),
    /// `request_deletion`.
    Link {
        confirmation: StepUp,
        code: &'a str,
        store_renewal_known: bool,
    },
    /// `deletion_link_used`.
    LinkUsed,
    /// `cancel_deletion_request`.
    Cancel(StepUp),
    /// `undo_deletion`.
    Undo(StepUp),
}

/// How a [`DeletionCall`] ended.
pub enum DeletionAnswered {
    Password(Result<StepUp, Refused>),
    Link(Result<(), DeletionRefused>),
    LinkUsed(bool),
    /// A cancel or an undo: how the deletion stands after it.
    Ended(Result<Deletion, Refused>),
}

/// What a press that made a [`DeletionCall`] got.
pub enum DeletionStarted {
    /// The answer: from a source that answers at once, or because nothing could be sent.
    Now(DeletionAnswered),
    /// It is out, under this number: its answer comes through [`AccountSource::deletion_answer`].
    Later(u64),
}

/// Why an email change did not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmailRefused {
    /// "This email is already in use."
    InUse,
    NotAnAddress,
    NotConfirmed,
    Offline,
}

/// Why the email's code was not sent again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resend {
    /// Too soon: seconds to wait (Beebeeb's `Retry-After`).
    Wait(u32),
    /// No more codes for this change: start again.
    Limit,
    /// No change is waiting any more: back to step 1.
    Gone,
    Offline,
}

/// The calls of the Account pages that are answered later: a source that sends them on a worker starts one with
/// [`AccountSource::start_call`] and the window takes the answer with [`AccountSource::call_answer`]; nothing of the
/// answer is drawn before it came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallKind {
    /// The new address and the password: Beebeeb mails the 8-digit code.
    StartEmail,
    /// The 8 digits of the email's code.
    ConfirmEmail,
    /// A new authenticator key (the set-up page).
    BeginTwoFactor,
    /// The first 6-digit code: turns two-factor on.
    TurnOnTwoFactor,
    /// A current code: turns two-factor off.
    TurnOffTwoFactor,
    /// A current code, before moving to a new authenticator.
    CheckCode,
    /// A current code: 8 new backup codes.
    NewBackupCodes,
    /// "Send again": the email's code once more.
    ResendEmail,
    /// Change password: `input` is the new password; the current one is the one the step-up kept (never an
    /// argument of the call). The answer is `Done` or `Refused`.
    ChangePassword,
}

/// The latest call of one kind (see [`AccountSource::call_mark`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallMark {
    pub serial: u64,
    pub out: bool,
    /// The session and the account are still the ones this call's press was made under (always true while it is
    /// out). Kept per kind: another kind's answer never makes it true again. An answer, or a late answer kept for a
    /// page, is said only while this holds.
    pub current: bool,
}

/// How a started call ended.
pub enum Answered {
    Done,
    Setup(Setup),
    /// The first code was wrong: the key it belonged to is spent, and this is the new one.
    NewKey(Setup),
    Codes(Vec<Secret>),
    Email(EmailRefused),
    Resend(Resend),
    Code(CodeRefused),
    Refused(Refused),
}

/// Where a pane's content stands. A source that answers at once (the board's fixture) is always `Ready`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneState {
    /// What the pane draws is the signed-in account's, read from Beebeeb.
    Ready,
    /// Nothing answers for this pane yet: it says "not built yet" inside the settings shell (the sidebar stays),
    /// and a page under a section that IS answered for does not open at all.
    Unwired,
    /// Asked, not answered yet.
    Loading,
    /// Nobody is signed in, or the app is locked: nothing of an account is drawn.
    SignedOut,
    /// Beebeeb no longer accepts the session: nothing is asked until the person signs in again.
    SessionEnded,
    /// The read failed: nothing of the account is drawn, and the pane offers to try again.
    Failed,
}

/// What a poll of the source found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pumped {
    /// Something a pane draws changed: the window draws again.
    pub changed: bool,
    /// An answer is still out.
    pub busy: bool,
    /// Nothing is out, but something outside the source can change what a pane says (the engine finds the
    /// session works again): the window looks again soon.
    pub watch: bool,
    /// A toast shows that goes by itself: the window looks again after this long, to take it away (and show
    /// the next one that waits).
    pub wake_in: Option<std::time::Duration>,
}

pub trait AccountSource {
    /// Beebeeb was reached (`shell::ask_again`): what failed to load for want of a connection is asked again, once.
    /// `true`: something was asked.
    fn ask_again(&mut self) -> bool {
        false
    }
    /// Where `pane` stands. Anything but `Ready`: the pane's own accessors are not asked; the view draws the
    /// state instead (`frames::account::state_pane`, or `unbuilt_pane` for `Unwired`).
    fn pane_state(&self, _pane: super::Pane) -> PaneState {
        PaneState::Ready
    }
    /// The window shows `pane` now: a source that reads from Beebeeb asks here, when what it holds is missing
    /// or old. Never called from a draw.
    fn opened(&mut self, _pane: super::Pane) {}
    /// The window shows no account pane any more: nothing is read again until one opens.
    fn closed(&mut self) {}
    /// The settings window shows (any page): its sidebar head needs the name and email, so a source that reads
    /// them asks once per session when it holds none (a lock and an unlock drop them, and no account pane need open).
    fn head_shown(&mut self) {}
    /// "Try again" on a pane that failed to load.
    fn reload(&mut self, _pane: super::Pane) {}
    /// The window's poll: take in what arrived, drop what belongs to a session that is over.
    fn pump(&mut self) -> Pumped {
        Pumped::default()
    }
    /// What the toast over the pane says: how a change ended (taken, refused, not known), or that what the pane
    /// draws could not be read again. One at a time; a source may hold more, and shows the next when this one
    /// has had its time.
    fn notice(&self) -> Option<&'static str> {
        None
    }
    /// The toast says something was NOT done: it is drawn as a failure, never with the mark of a thing that worked.
    fn notice_failed(&self) -> bool {
        false
    }
    /// The toast's button, when what it says can be tried again ("Try again"): `None` draws the words alone.
    fn notice_action(&self) -> Option<&'static str> {
        None
    }
    /// The toast's button was pressed: do again what the toast says was not done.
    fn run_notice_action(&mut self) {}
    /// The window shows another pane: the toasts go.
    fn clear_notice(&mut self) {}
    /// Engine: the signed-in account (`session.account`).
    fn identity(&self) -> Identity;
    /// The address this computer knows without asking Beebeeb: shown while the page is being read.
    fn known_email(&self) -> Option<String> {
        None
    }
    /// Engine: which Beebeeb products hold a session on this PC (the shared credential store).
    fn products(&self) -> Vec<(ProductKind, ProductState)>;
    /// Engine: the plan summary (`GET /api/v1/billing/plan`); `None` hides the card.
    fn plan(&self) -> Option<Plan>;
    /// Engine: the profile's `frozen_at` (`GET /api/v1/auth/me`): Beebeeb refuses this account's uploads, sharing and
    /// permanent deletes. `false` until an answer said so.
    fn frozen(&self) -> bool {
        false
    }
    /// What the Security page draws. This body knows nothing, so a source that forgets it draws no score, no
    /// mark and no control: a source says here what it really read (the board's fixture knows every part). The
    /// engine's source says what Beebeeb answered to `GET /api/v1/account/security-score` and
    /// `GET /api/v1/account/security`, and [`SecurityFacts::reading`] while those are out.
    fn security_facts(&self) -> SecurityFacts {
        SecurityFacts::unknown()
    }
    /// Beebeeb could not be reached for what the Security page reads from it: a part nobody read says "Offline"
    /// there, not "Not known". The page itself (and Sign out) never waits on the network.
    fn offline(&self) -> bool {
        false
    }
    /// Engine: `GET /api/v1/account/sessions`, grouped by device.
    fn sessions(&self) -> Vec<Session>;

    /// Engine: the app-lock setting of this PC (Windows Hello), `settings.app_lock`.
    fn set_app_lock(&mut self, on: bool);
    /// Engine: the plan in full (`GET /api/v1/billing/plan`): size, use, renewal day, billing
    /// period. `None`: not known; the plan card then opens the plan page on the website.
    fn plan_details(&self) -> Option<PlanDetails> {
        None
    }
    /// Engine: how soon the app locks again (the engine's `lock.after`), one of
    /// `app_lock::DELAYS`. A longer delay asks Windows Hello first, as turning app lock off does;
    /// a shorter one asks nothing.
    fn set_lock_after(&mut self, _delay: &str) {}
    /// Engine: app lock's change that Windows Hello did not confirm, with the account password instead (offered in
    /// `security_facts().app_lock_password`). The engine checks it, counted as the screen unlock's tries are, and
    /// makes the change; how it ended comes back through `security_facts` and the toast. A source that cannot do it
    /// offers nothing; given one anyway, it does nothing (the buffer is wiped as it is dropped).
    fn app_lock_with_password(&mut self, _password: super::app_lock_password::LockPassword) {}
    /// Engine: `DELETE /api/v1/account/sessions?device=<id>`: ends all of that device's
    /// Beebeeb sessions. `false`: no such device, or it is this one.
    fn sign_out_device(&mut self, id: &str) -> bool;
    /// Engine: `DELETE /api/v1/account/sessions?except=current`.
    fn sign_out_everywhere_else(&mut self);
    /// Engine: `session.sign_out()`: ends this app's session and clears its keys from memory. The answer says
    /// whether it was done: the page draws nothing of a sign-out before it.
    fn sign_out_this_app(&mut self) -> SignOutAnswer;
    /// [`Self::sign_out_this_app`] after the person chose "Discard and sign out": the open editors' unsaved changes
    /// are dropped with the session. A source that cannot refuse for unsaved changes never needs it.
    fn sign_out_discarding_unsaved(&mut self) -> SignOutAnswer {
        self.sign_out_this_app()
    }
    /// Engine: `session.sign_out_all_on_this_pc()`: ends every Beebeeb session this PC holds
    /// and removes the shared 'Continue as' entry.
    fn sign_out_all_apps(&mut self) -> SignOutAnswer;
    /// How a sign-out that answered `Pending` ended, once (`Done` or `Refused`); `None` while it is out. A
    /// source drops an answer that belongs to a session or an account that is over.
    fn sign_out_result(&mut self) -> Option<SignOutAnswer> {
        None
    }
    /// Engine: how many accounts other than the one signed in still have a key kept on this computer
    /// (`Engine::other_accounts_with_a_key`). `None`: not known, or nothing counted. A source that does not know
    /// answers `None`, and no row is drawn.
    fn kept_keys(&self) -> Option<usize> {
        None
    }
    /// The last removal of those keys left one behind: the row's place says so.
    fn kept_keys_failed(&self) -> bool {
        false
    }
    /// Engine: takes the kept keys of the other accounts away for the session on screen
    /// (`Engine::forget_other_accounts_keys`), on a worker. The number is read again after it.
    fn remove_kept_keys(&mut self) {}

    /// Engine: `core::opaque` step-up (`POST /api/v1/auth/step-up/start` + `/finish`, both
    /// carrying OPAQUE messages only). The one call that takes a password.
    fn step_up(&mut self, password: Password<'_>, purpose: Purpose) -> Result<StepUp, Refused>;

    /// Engine: `PATCH /api/v1/account` `{display_name}`; 1 to 64 characters, trimmed. `Saved` or `NotSaved` from
    /// a source that answers at once, or `Pending` from one that asks Beebeeb on a worker (the answer comes through
    /// [`AccountSource::name_result`]).
    fn save_name(&mut self, name: &str) -> NameAnswer;
    /// How a save that answered `Pending` ended, once; `None` while it is out. A source drops an answer that
    /// belongs to a session or an account that is over.
    fn name_result(&mut self) -> Option<NameAnswer> {
        None
    }
    /// The address Beebeeb sent the email change's code to (its own word, from the start or a resend), while that
    /// change waits for its code: DW-A66 names it, never what a field holds. `None`: not known.
    fn email_code_sent_to(&self) -> Option<String> {
        None
    }
    /// Engine: seconds until another code or link may be sent (60 after each one); 0: now.
    fn resend_wait(&self) -> u32;
    /// Sends the account deletion's code again (DW-A81). `false`: too soon. (The email's code is sent again through
    /// `start_call(ResendEmail)`.)
    fn send_again(&mut self) -> bool;

    /// Starts `kind` on a worker: `input` is the address, or the code; `password` goes with the address only (it is
    /// copied into a wiping buffer for the call). `true`: it is out (or the same call already was: the serial of
    /// `call_mark` says which), and its answer comes through `call_answer`; `false`: nothing was started (no open
    /// session): the page says Beebeeb can't be reached, and nothing else is asked. Change email (both steps and
    /// Send again) and every two-factor call go only this way.
    fn start_call(&mut self, _kind: CallKind, _input: &str, _password: &str) -> bool {
        false
    }
    /// The latest call of this kind: its serial (one per call that was started, never reused) and whether it is
    /// still out. A page that was left and opened again asks this: it shows the wait instead of starting a second
    /// call, and an answer is settled only for the serial the page waits for. `None`: never started (or a source
    /// that answers at once).
    fn call_mark(&self, _kind: CallKind) -> Option<CallMark> {
        None
    }
    /// The answer of a call that was started, once; one that belongs to a session or an account that is over is
    /// dropped by the source.
    fn call_answer(&mut self) -> Option<(CallKind, Answered)> {
        None
    }
    /// Backup codes Beebeeb made that a screen lock kept from the page (review of desktop#424): handed over once,
    /// after the unlock, for the same account; never while the screen is locked, never after a sign-out, a closed
    /// vault or another account.
    fn late_codes(&mut self) -> Option<(CallKind, Vec<Secret>)> {
        None
    }
    /// The page that showed `codes` ends (a lock, a sign-out, another account, a page that was left): the source
    /// keeps them for after the unlock when a screen lock of the same account ended it, else they are wiped.
    fn keep_codes(&mut self, _codes: Vec<Secret>) {}

    /// Whether "Send again" is offered for the account deletion's code (DW-A81): `false` when Beebeeb has no route
    /// that sends it again. A fixture says `true` (the board).
    fn can_send_again_deletion(&self) -> bool {
        true
    }
    /// Engine: `core::password::strength` on this device, and the leak check by hashed prefix.
    fn password_strength(&self, candidate: &Password<'_>) -> Strength;
    /// Engine: core re-wraps the vault key under the new password and registers it with OPAQUE
    /// (`POST /api/v1/auth/password/start` + `/finish`, OPAQUE messages and the wrapped key
    /// only). Devices that never unlocked the data are signed out by the server.
    fn change_password(&mut self, confirmation: StepUp, new: Password<'_>) -> Result<(), Refused>;

    /// Engine: `GET /api/v1/account/two-factor`.
    fn two_factor(&self) -> TwoFactor;

    /// Engine: `GET /api/v1/account/passkeys`.
    fn passkeys(&self) -> Vec<Passkey>;
    /// Engine: the account password (core's step-up: the server requires it), then the system passkey dialog (the
    /// Windows WebAuthn API, no web view) and `POST /api/v1/account/passkeys`. `password`: what the person typed,
    /// where [`Self::passkeys_need_password`]; a source that needs it refuses `None` as not confirmed and asks
    /// nothing. `Ok`: it began (the system dialog is up); how it ended comes as a toast ([`AccountSource::notice`])
    /// and the list is read again. The board's fixture ignores the password.
    fn add_passkey(&mut self, password: Option<Password<'_>>) -> Result<(), Refused>;
    /// Engine: `PATCH /api/v1/account/passkeys/<id>` `{name}`: Beebeeb's name for it only.
    fn rename_passkey(&mut self, id: &str, name: &str) -> bool;
    /// Engine: `DELETE /api/v1/account/passkeys/<id>` after the password, as for the add. The copy in the password
    /// manager stays. `true`: it began (the engine) or was done (the fixture).
    fn remove_passkey(&mut self, id: &str, password: Option<Password<'_>>) -> bool;
    /// Adding and removing a passkey asks the account password first (owner ruling): the pane then draws a password
    /// field and hands it to `add_passkey` / `remove_passkey`. A fixture says `false` (the board draws no field).
    fn passkeys_need_password(&self) -> bool {
        false
    }
    /// `false`: this PC has no passkey dialog (no WebAuthn), so the pane draws no "Add a passkey".
    fn can_add_passkey(&self) -> bool {
        true
    }
    /// `false`: this source cannot rename a passkey, so the menu draws no "Rename".
    fn can_rename_passkey(&self) -> bool {
        true
    }

    /// Engine: `GET /api/v1/account/activity`, by period ("Today", "October", "Earlier");
    /// `None` while security logging is off.
    fn activity(&self) -> Option<Vec<(String, Vec<Event>)>>;
    /// Engine: `PUT /api/v1/account/activity-tracking` on: a new log starts at once.
    fn start_activity(&mut self);
    /// Engine: the same, off, with the account PASSWORD the person typed (owner ruling 2026-11-14: the dialog always
    /// asks it, the board's DW-A78 too): recording stops and what was recorded is deleted within 30 days. `true`: it
    /// began; how it ended comes as a toast and the log is read again.
    fn stop_activity_confirmed(&mut self, _password: Password<'_>) -> bool {
        false
    }
    /// Whether this source can stop the recording from the pane. A source that cannot (Beebeeb asks for the
    /// password's own proof to stop it, which the pane's code dialog does not give) shows the switch as a value,
    /// with the way on the web.
    fn can_stop_activity(&self) -> bool {
        true
    }

    /// Engine: `GET /api/v1/account/deletion`.
    fn deletion(&self) -> Deletion;
    /// Engine: `POST /api/v1/account/deletion` with the step-up's token and the second factor
    /// (6 digits, or an 8-digit backup code): the server sends the confirmation link. Nothing
    /// is scheduled until that link is used. A wrong code hands the confirmation back, so the
    /// person retypes the code and not the password. `store_renewal_known`: the person was told that only they can
    /// stop a plan a store renews, and goes on ([`CodeRefused::StoreRenews`] is what tells them).
    fn request_deletion(
        &mut self,
        confirmation: StepUp,
        code: &str,
        store_renewal_known: bool,
    ) -> Result<(), DeletionRefused>;
    /// Engine: the signed-in `POST /api/v1/auth/account/delete-cancel` with the step-up's token (DW-A81's Cancel
    /// deletion; the password is asked over the page: core and the server require the step-up, D-P40-11). Beebeeb
    /// cancels only a SCHEDULED deletion: `Ok` is how the deletion stands after it, as Beebeeb says. `Ok(None)`:
    /// cancelled. `Ok(LinkSent)`: nothing was scheduled, so nothing was cancelled, and the link in the email still
    /// works until it expires (no route stops it). `Err`: nothing changed (`Unconfirmed`: it was sent and how it
    /// ended is not known). The confirmation is used up either way.
    fn cancel_deletion_request(&mut self, confirmation: StepUp) -> Result<Deletion, Refused>;
    /// Engine: `GET /api/v1/account/deletion` again ("I've opened the link"). `true`: scheduled.
    fn deletion_link_used(&mut self) -> bool;
    /// Engine: the same signed-in cancel with the step-up's token, while the deletion can still be undone (DW-A82's
    /// Undo deletion, until Beebeeb's `cancel_until`). `Ok(None)`: undone. `Ok(Scheduled)`: Beebeeb did not undo it
    /// (the time to undo it has passed). `Err`: nothing changed (`Unconfirmed`: not known). The confirmation is used
    /// up either way.
    fn undo_deletion(&mut self, confirmation: StepUp) -> Result<Deletion, Refused>;
    /// The pages' way to the deletion's calls above (and to the step-up for one): a source that asks Beebeeb on a worker
    /// answers [`DeletionStarted::Later`], so the window goes on while the password is proven and Beebeeb answers. This
    /// body answers at once.
    fn deletion_call(&mut self, call: DeletionCall<'_>) -> DeletionStarted {
        DeletionStarted::Now(match call {
            DeletionCall::Password(password) => {
                DeletionAnswered::Password(self.step_up(password, Purpose::DeleteAccount))
            }
            DeletionCall::Link {
                confirmation,
                code,
                store_renewal_known,
            } => DeletionAnswered::Link(self.request_deletion(confirmation, code, store_renewal_known)),
            DeletionCall::LinkUsed => DeletionAnswered::LinkUsed(self.deletion_link_used()),
            DeletionCall::Cancel(confirmation) => DeletionAnswered::Ended(self.cancel_deletion_request(confirmation)),
            DeletionCall::Undo(confirmation) => DeletionAnswered::Ended(self.undo_deletion(confirmation)),
        })
    }
    /// The answer of the call that was started last, once, with its number. It always comes, whatever became of the
    /// session.
    fn deletion_answer(&mut self) -> Option<(u64, DeletionAnswered)> {
        None
    }
    /// An answer no page waited for any more (the page was left): what the source kept for it goes, and a link that went
    /// out is said where the person is.
    fn deletion_unseen(&mut self, _answered: DeletionAnswered) {}

    // ---- Approving a sign-in from another device (DW-A11 to DW-A17). Every method has a body
    // that answers "nothing waits", so a source that does not know them yet keeps compiling.
    /// Engine: the request that waits for this code (cli_auth's lookup). The code is borrowed
    /// for the call; it is never logged and never kept.
    fn find_sign_in_request(&mut self, _code: &str) -> Lookup {
        Lookup::NotFound
    }
    /// [`Self::find_sign_in_request`] for the code page. `None`: Beebeeb is asked on a worker, so the window goes on, and
    /// the answer comes through [`Self::lookup_answer`]. This body answers at once.
    fn look_up_sign_in(&mut self, code: &str) -> Option<Lookup> {
        Some(self.find_sign_in_request(code))
    }
    /// The answer of the lookup that was started last, once. It always comes, whatever became of the session.
    fn lookup_answer(&mut self) -> Option<Lookup> {
        None
    }
    /// Whether `code` is the code of the request `request` that is under review. A source that holds the request answers
    /// from it and asks nobody.
    fn is_code_of(&mut self, request: &str, code: &str) -> bool {
        matches!(self.find_sign_in_request(code), Lookup::Found(found) if found.id() == request)
    }
    /// Engine: the request `request` that a notification announced (DW-A11), if it still
    /// waits. No code.
    fn waiting_sign_in_request(&self, _request: &str) -> Option<SignInRequest> {
        None
    }
    /// Engine: ask Windows Hello (a confirmation minted for this approval, this code and this
    /// session only), then claim the code and relay the keys, encrypted to the other device.
    /// Core takes the approval's step-up from the account `password` (it requires the password
    /// step-up regardless of Windows Hello), borrowed for the call, never logged and never kept.
    /// The answer comes through `approval_answer`.
    fn begin_approval(&mut self, _request: &str, _code: &str, _password: Password<'_>) {}
    /// Engine: how an approval that was begun ended, once, with the id of the request it is
    /// for; `None` while Windows Hello is up. The screen applies an answer only to the request
    /// it shows and drops every other.
    fn approval_answer(&mut self) -> Option<(String, Approval)> {
        None
    }
    /// The person left while Windows Hello was up for `request`: dismiss it. Nothing more is
    /// claimed or relayed; a claim already on its way cannot be recalled.
    fn cancel_approval(&mut self, _request: &str) {}
    /// Engine: end the request with nothing shared.
    fn deny_sign_in(&mut self, _request: &str) -> Denial {
        Denial::Expired
    }
    /// [`Self::deny_sign_in`] for the review. `None`: Beebeeb is told on a worker, so the window goes on, and how it ended
    /// comes through [`Self::denial_answer`]. This body answers at once.
    fn deny_in_review(&mut self, request: &str) -> Option<Denial> {
        Some(self.deny_sign_in(request))
    }
    /// How the denial that was started last ended, once, with the id of its request. It always comes, whatever became of
    /// the session.
    fn denial_answer(&mut self) -> Option<(String, Denial)> {
        None
    }
    /// Engine: the request under review ran out (`Expired`) or was answered elsewhere.
    fn sign_in_request_gone(&mut self, _request: &str) -> Option<Denial> {
        None
    }
    /// Tests: what a fixture "sent" (`BoardAccount::wire`), read through the trait object.
    #[cfg(test)]
    fn sent(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Counts what is done: "7 of 7".
pub fn score(factors: &[Factor]) -> (usize, usize) {
    (factors.iter().filter(|f| f.done).count(), factors.len())
}

mod board;
// Every public item of the fixture keeps its path here; `BOARD_BACKUP_CODE` has no reader outside it yet.
#[cfg(test)]
pub use board::HeldCalls;
#[allow(unused_imports)]
pub use board::{
    BOARD_BACKUP_CODE, BOARD_CODE, BOARD_EMAIL_CODE, BOARD_PASSWORD, BOARD_SIGN_OUT_REFUSED, BoardAccount, SignOutMode,
};

/// The source the account panes start on. A development build (and every test and headless
/// render) starts on the board's sample content; a build that ships starts with none, so
/// sample values are never shown as a person's own. The engine lane replaces this.
pub fn first(dev_build: bool) -> Option<Box<dyn AccountSource>> {
    if dev_build {
        Some(Box::new(BoardAccount::new()))
    } else {
        None
    }
}
