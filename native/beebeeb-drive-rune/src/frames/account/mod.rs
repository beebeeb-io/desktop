//! The account inside settings (the board's five account groups: `FRAMES.md` here is the
//! checklist): Account, Sign-in and security, Devices and sessions, and what opens from them.
//!
//! These are sections of the settings view, in the main window (DW-A51: "Not a separate
//! window"). The shell routes the section (`Screen::Settings(Account | Security |
//! DevicesAndSessions)`); this lane keeps only what is open INSIDE a section (`AccountUi`: a
//! page under it, a confirm over it), and forgets it whenever the route leaves the section
//! (`sync`, called from `shell::host::dispatch`).
//!
//! The board draws these panes in the shared account kit (`.au-set`), not in Drive's own
//! settings classes: the same sidebar entries, drawn by `ui::account_set`.
//!
//! Navigation out of this lane goes through `frames::settings::go`, so the shell lane has ONE
//! queue of requests to drain (`SettingsUi::take_intents`).

mod activity;
pub mod scenes;
mod app_lock;
pub mod app_lock_password;
pub mod approve;
#[cfg(test)]
mod approve_tests;
mod calls;
mod delete;
mod form;
mod forms;
pub mod icons;
pub mod late;
mod kept_keys;
mod overview;
mod passkeys;
mod plan;
mod request;
mod security_overview;
mod sign_out;
mod sessions;
pub mod switcher;
pub mod source;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_calls;
#[cfg(test)]
mod tests_late;
#[cfg(test)]
mod tests_offline;
#[cfg(test)]
mod tests_kept_keys;
#[cfg(test)]
mod tests_security;
#[cfg(test)]
mod tests_wipe;
mod two_factor;

use crate::State;
use crate::frames::settings;
use crate::shell::app::{Event, Screen, SettingsPage, SettingsPane};
use crate::shell::{host, instance, placeholder, registry};
use crate::theme::tokens::{self, Theme};
use crate::ui::settings_shell::AccountHead;
use crate::ui::{account_set as set, caption};
use rune::{Cx, El, Key, KeyEvent, Tx, col, el, row};

use source::AccountSource;

/// A pane of this lane.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pane {
    /// Account (DW-A51).
    Account,
    /// Sign-in and security: ONE page (`security_overview.rs`), in place of DW-A52 and the security checkup
    /// (DW-A84, DW-A84a). Those three frame ids all show it.
    Security,
    /// Devices and sessions (DW-A55).
    Sessions,
    /// Account › Name (DW-A64).
    Name,
    /// Account › Change email (DW-A65), and its code (DW-A66).
    Email,
    EmailCode,
    /// Security › Change password (DW-A67, DW-A68).
    Password,
    /// Security › Two-factor: its status (DW-A71), setting it up (DW-A69), the backup codes (DW-A70).
    TwoFactor,
    TwoFactorSetup,
    BackupCodes,
    /// Security › Passkeys (DW-A73, DW-A74).
    Passkeys,
    /// Security › Sign-in activity (DW-A77, DW-A79).
    Activity,
    /// Security › Delete the account, its four steps (DW-A58, DW-A80, DW-A81, DW-A82) and the
    /// result of undoing it (DW-A83).
    Delete,
    DeleteFactor,
    DeleteLink,
    DeleteScheduled,
    DeleteUndone,
    /// Security › Sign in a new device: the code (DW-A12).
    ApproveCode,
    /// The request under review and how it ended (DW-A13 to DW-A17), over Sign-in and security.
    ApproveReview,
}

impl Pane {
    /// The sidebar section a pane belongs to.
    pub fn section(self) -> SettingsPane {
        match self {
            Pane::Account
            | Pane::Name
            | Pane::Email
            | Pane::EmailCode
            | Pane::Delete
            | Pane::DeleteFactor
            | Pane::DeleteLink
            | Pane::DeleteScheduled
            | Pane::DeleteUndone => SettingsPane::Account,
            Pane::Sessions => SettingsPane::DevicesAndSessions,
            _ => SettingsPane::Security,
        }
    }
    /// The pane a section opens on.
    pub fn root(section: SettingsPane) -> Option<Pane> {
        match section {
            SettingsPane::Account => Some(Pane::Account),
            SettingsPane::Security => Some(Pane::Security),
            SettingsPane::DevicesAndSessions => Some(Pane::Sessions),
            _ => None,
        }
    }
    /// Whether this pane shows key material: a password field, a 2FA secret/QR, backup codes,
    /// or a master key. Used for screen-capture exclusion (task 2460). A new variant is a
    /// compile error (exhaustive match).
    pub fn shows_secret(self) -> bool {
        match self {
            // DW-A65: change email asks for the password.
            Pane::Email => true,
            // DW-A67, DW-A68: change password (current + new).
            Pane::Password => true,
            // DW-A69: 2FA setup shows the secret key and QR code.
            Pane::TwoFactorSetup => true,
            // DW-A70: the 8 single-use backup codes, shown once.
            Pane::BackupCodes => true,
            // DW-A58: delete step 1 asks for the password.
            Pane::Delete => true,
            // DW-A80: delete step 2 asks for the 2FA code.
            Pane::DeleteFactor => true,
            // DW-A12: the code that lets another device receive the account's keys.
            Pane::ApproveCode => true,
            // What is over it decides (`Dialog::shows_secret`: DW-A13 and DW-A14 hold the code).
            Pane::ApproveReview => false,
            // The rest: overviews, lists, confirmations without key material.
            Pane::Account
            | Pane::Security
            | Pane::Sessions
            | Pane::Name
            | Pane::EmailCode
            | Pane::TwoFactor
            | Pane::Passkeys
            | Pane::Activity
            | Pane::DeleteLink
            | Pane::DeleteScheduled
            | Pane::DeleteUndone => false,
        }
    }

    /// The frame Esc goes back to from a page under a section; `None` for a section itself.
    pub fn parent(self) -> Option<&'static str> {
        match self {
            Pane::Account | Pane::Security | Pane::Sessions => None,
            // The delete steps are under Account (their sidebar page lights Account), not under Sign-in and security.
            Pane::Name | Pane::Email | Pane::Delete | Pane::DeleteLink | Pane::DeleteScheduled => Some("DW-A51"),
            Pane::EmailCode => Some("DW-A65"),
            Pane::BackupCodes => Some("DW-A71"),
            Pane::DeleteFactor => Some("DW-A58"),
            Pane::DeleteUndone => Some("DW-0401"),
            _ => Some("DW-A52"),
        }
    }
}

/// A confirm over a pane. A destructive choice is confirmed, never one press. `Debug` is written by hand
/// (below): three of them hold the server's id of a device or a passkey.
#[derive(Clone, PartialEq, Eq)]
pub enum Dialog {
    /// Sign out one device (DW-A56): the server's id of the device.
    SignOutDevice(String),
    /// Sign out every device but this one (DW-A55's button, "after a confirm").
    SignOutElsewhere,
    /// Sign out of this app only (DW-A57).
    SignOutApp,
    /// Sign out of all Beebeeb apps on this PC (DW-A57a).
    SignOutAllApps,
    /// A change that a current two-factor code confirms (DW-A72, DW-A78).
    Code(CodeFor),
    /// The menu on one passkey (DW-A75): the server's id of the passkey.
    PasskeyMenu(String),
    /// Remove a passkey (DW-A76).
    RemovePasskey(String),
    /// Leaving the backup codes without "I've saved them" (DW-A70's rule).
    LeaveCodes,
    /// No longer opens or draws: the plan card is on the Account page (`DW-0708` lands on Account). Kept only until
    /// the tests that name it are rewritten.
    #[allow(dead_code)]
    Plan,
    /// The menu of App lock's delays (DW-0716): the item under the pointer or the keys.
    LockDelay(Option<usize>),
    /// App lock's change with the account password (no board frame: D-2; `app_lock_password`). `sent`: the password
    /// went to the engine and its answer has not come (the field is not focused meanwhile).
    LockPassword {
        sent: bool,
    },
    /// Approving a sign-in: the review with its code field (DW-A13), Windows Hello asking
    /// (DW-A14), and the three ends (DW-A15, DW-A16, DW-A17; `handled`: "Already handled").
    ApproveReview,
    ApproveHello,
    ApproveApproved,
    ApproveDenied,
    ApproveExpired {
        handled: bool,
    },
    /// No board frame: the server could not be reached, so the end is not known (`denying`:
    /// the denial was not sent; else the approval may or may not have gone through).
    ApproveUnsure {
        denying: bool,
    },
    /// No board frame: Deny came after this PC's own approval had gone through.
    ApproveTooLate,
    /// The account password, asked over DW-A81 (Cancel deletion) and DW-A82 (Undo deletion) before the signed-in
    /// cancel: core and the server require the step-up (D-P40-11; the board draws no password there).
    DeletionPassword(delete::DeletionAsk),
    /// Before a deletion is asked for: only the person can stop a plan a store renews. "I know, go on" asks for it.
    StoreRenewal,
    /// Remove the keys other accounts kept on this computer (W285): how many accounts they are for.
    RemoveKeptKeys(usize),
}

// By hand: which confirm it is, never the id it holds.
impl std::fmt::Debug for Dialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Dialog::SignOutDevice(_) => f.write_str("SignOutDevice(..)"),
            Dialog::SignOutElsewhere => f.write_str("SignOutElsewhere"),
            Dialog::SignOutApp => f.write_str("SignOutApp"),
            Dialog::SignOutAllApps => f.write_str("SignOutAllApps"),
            Dialog::Code(what) => write!(f, "Code({what:?})"),
            Dialog::PasskeyMenu(_) => f.write_str("PasskeyMenu(..)"),
            Dialog::RemovePasskey(_) => f.write_str("RemovePasskey(..)"),
            Dialog::LeaveCodes => f.write_str("LeaveCodes"),
            Dialog::Plan => f.write_str("Plan"),
            Dialog::LockDelay(hot) => write!(f, "LockDelay({hot:?})"),
            Dialog::LockPassword { sent } => write!(f, "LockPassword {{ sent: {sent} }}"),
            Dialog::ApproveReview => f.write_str("ApproveReview"),
            Dialog::ApproveHello => f.write_str("ApproveHello"),
            Dialog::ApproveApproved => f.write_str("ApproveApproved"),
            Dialog::ApproveDenied => f.write_str("ApproveDenied"),
            Dialog::ApproveExpired { handled } => write!(f, "ApproveExpired {{ handled: {handled} }}"),
            Dialog::ApproveUnsure { denying } => write!(f, "ApproveUnsure {{ denying: {denying} }}"),
            Dialog::ApproveTooLate => f.write_str("ApproveTooLate"),
            Dialog::StoreRenewal => f.write_str("StoreRenewal"),
            Dialog::DeletionPassword(ask) => write!(f, "DeletionPassword({ask:?})"),
            Dialog::RemoveKeptKeys(_) => f.write_str("RemoveKeptKeys(..)"),
        }
    }
}

impl Dialog {
    /// Whether this dialog shows or takes key material (a 2FA code). Used for screen-capture
    /// exclusion (task 2460): a secret dialog over a non-secret pane sets the exclusion.
    pub fn shows_secret(&self) -> bool {
        match self {
            // DW-A72, DW-A78: takes a current 2FA code.
            Dialog::Code(_) => true,
            // DW-A13, DW-A14: the approval code is typed and shown.
            Dialog::ApproveReview | Dialog::ApproveHello => true,
            // Over DW-A81, DW-A82: takes the account password.
            Dialog::DeletionPassword(_) => true,
            // DW-A15 to DW-A17: results; the code is wiped before they show.
            Dialog::ApproveApproved
            | Dialog::ApproveDenied
            | Dialog::ApproveExpired { .. }
            | Dialog::ApproveUnsure { .. }
            | Dialog::ApproveTooLate => false,
            // Confirmations without key material.
            Dialog::SignOutDevice(_)
            | Dialog::SignOutElsewhere
            | Dialog::SignOutApp
            | Dialog::SignOutAllApps
            | Dialog::PasskeyMenu(_)
            | Dialog::RemovePasskey(_)
            | Dialog::LeaveCodes
            | Dialog::StoreRenewal
            | Dialog::RemoveKeptKeys(_) => false,
            // DW-0708: the plan's size, use, renewal day and billing period. No key material.
            Dialog::Plan => false,
            // DW-0716: four lengths of time. No key material.
            Dialog::LockDelay(_) => false,
            // D-2: takes the account password.
            Dialog::LockPassword { .. } => true,
        }
    }
}

/// What a code in a confirm is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CodeFor {
    /// Turn two-factor off (DW-A72).
    TurnOffTwoFactor,
    /// Make new backup codes (DW-A71: "Asks for a code, then shows 8 new codes").
    NewBackupCodes,
    /// Move to a new authenticator (DW-A71: "Asks for the current code, then the set-up screen").
    MoveAuthenticator,
    /// Stop security logging (DW-A78).
    StopActivity,
}

/// What is open inside the account sections. (Which section shows is the shell's route.)
pub struct AccountUi {
    pub pane: Pane,
    pub dialog: Option<Dialog>,
    /// What is typed and shown on the pages with a field, a code or a secret.
    pub form: form::Form,
    /// Approving a sign-in (DW-A12 to DW-A17): the code, the request, the wait on Windows Hello.
    pub approve: approve::Approve,
    /// `None`: nothing answers yet (a build that ships before the engine lane wires it); the
    /// view then draws the shell's "not built yet" frame, never sample values.
    pub source: Option<Box<dyn AccountSource>>,
    /// The pane the source was last told is showing (`None`: no account section shows).
    told_open: Option<Pane>,
    /// A sign-out asked from the Security page's confirm: waiting for its answer, or refused.
    pub signing_out: security_overview::SigningOut,
    /// The open document that holds the unsaved changes a sign-out met (for its question).
    pub unsaved_name: String,
    /// A password change answered while its page was not open, to be said wherever the person is (`late`). Outside
    /// the form: leaving the account's sections keeps it; the end of the session drops it.
    pub late_change: Option<late::Late>,
    /// One slot per page file: its own state, so no two page tasks touch this struct.
    pub pages: Pages,
}

/// One `Local` per page file of this lane (set-01's slots).
#[derive(Default)]
pub struct Pages {
    pub activity: activity::Local,
    pub approve: approve::Local,
    pub delete: delete::Local,
    pub forms: forms::Local,
    pub overview: overview::Local,
    pub passkeys: passkeys::Local,
    pub security_overview: security_overview::Local,
    pub sessions: sessions::Local,
    pub two_factor: two_factor::Local,
}

impl Default for AccountUi {
    fn default() -> Self {
        Self {
            pane: Pane::Account,
            dialog: None,
            form: form::Form::default(),
            approve: approve::Approve::default(),
            source: source::first(instance::DEV_BUILD),
            told_open: None,
            signing_out: security_overview::SigningOut::default(),
            unsaved_name: String::new(),
            late_change: None,
            pages: Pages::default(),
        }
    }
}

impl AccountUi {
    /// Show `pane` with nothing over it.
    /// Whether the current pane or dialog shows key material (task 2460).
    pub fn shows_secret(&self) -> bool {
        self.pane.shows_secret() || self.dialog.as_ref().is_some_and(|d| d.shows_secret())
    }

    pub fn show(&mut self, pane: Pane) {
        // "Deletion cancelled" is said above Account's first card until the person leaves the page.
        if pane != Pane::Account {
            self.pages.overview.deletion_cancelled = false;
        }
        // "I know, go on" is for this try: gone once the person leaves the steps before the link.
        if !matches!(pane, Pane::Delete | Pane::DeleteFactor) {
            self.pages.delete.forget_word();
        }
        self.pages.delete.leave();
        self.pane = pane;
        self.dialog = None;
        // Passkeys' "Add a passkey" dialog is open only on its page.
        passkeys::set_adding(false);
    }
}

/// The section of this lane the shell's route shows, if it shows one.
fn routed(s: &State) -> Option<SettingsPane> {
    match s.shell.app.screen() {
        Screen::Settings(section) if Pane::root(section).is_some() => Some(section),
        _ => None,
    }
}

/// Brings what this lane holds in line with the shell's route (the route moves without a word
/// to this lane: Ctrl+, a link, Esc): what was open inside another section, or before the
/// window left settings, is forgotten.
pub fn sync(s: &mut State) {
    let section = routed(s);
    if section != Some(s.account.pane.section()) {
        s.account.show(section.and_then(Pane::root).unwrap_or(Pane::Account));
        // What was typed, and every secret a page held, goes with the page. Backup codes on screen go back to the
        // source, which keeps them for after a screen lock of the same account and wipes them otherwise.
        hand_back_codes(&mut s.account);
        s.account.form = form::Form::default();
        approve::leave(&mut s.account);
    }
}

/// The session ended under what was open (the app locked, the account signed out, another
/// account signed in): every flow of this lane ends. What was typed is wiped, a Windows Hello
/// that is up is cancelled (its late answer finds no wait), the request under review is
/// forgotten, and the section is back on its list, so the person starts again from there.
pub fn end_flows(s: &mut State) {
    let ui = &mut s.account;
    approve::leave(ui);
    // Backup codes on screen: the source keeps them through a screen lock of the same account (review of
    // desktop#424), and wipes them for a sign-out, a closed vault or another account.
    hand_back_codes(ui);
    ui.form = form::Form::default();
    // A password answer kept to be said belongs to the session that ended.
    ui.late_change = None;
    // A sign-out that waited for its answer: the session it was for is over, its late answer is the source's to drop.
    ui.signing_out = security_overview::SigningOut::default();
    ui.show(Pane::root(ui.pane.section()).unwrap_or(Pane::Account));
    ui.pages.delete.forget_left();
}

/// The window went to the notification area: a deletion that waits on the notice about a store's plan, or goes on
/// after it, ends there. The next try starts at its first step and is told again.
pub fn on_window_closed(s: &mut State) {
    let ui = &mut s.account;
    if ui.dialog == Some(Dialog::StoreRenewal) || ui.pages.delete.word_given() {
        ui.form = form::Form::default();
        ui.show(Pane::Account);
    }
}

/// Backup codes a page held go back to the source when the page ends ([`AccountSource::keep_codes`]).
fn hand_back_codes(ui: &mut AccountUi) {
    if let Some(codes) = ui.form.codes.take()
        && let Some(source) = ui.source.as_deref_mut()
    {
        source.keep_codes(codes);
    }
}

/// Backup codes a screen lock kept from the page, once the window is open again (the gate is Ready): the Backup
/// codes page shows them, as it does for an answer the page waited for.
fn show_late_codes(s: &mut State) -> bool {
    if s.shell.app.gate() != crate::shell::app::GateState::Ready {
        return false;
    }
    let Some((kind, codes)) = s.account.source.as_deref_mut().and_then(|source| source.late_codes()) else {
        return false;
    };
    if s.account.form.waiting == Some(kind) {
        s.account.form.waiting = None;
    }
    s.account.form.codes = Some(codes);
    s.account.pane = Pane::BackupCodes;
    go(s, "DW-A70");
    true
}

/// The pane the window shows now, when the route is on one of this lane's sections.
fn showing(s: &State) -> Option<Pane> {
    let section = routed(s)?;
    if s.account.pane.section() == section {
        Some(s.account.pane)
    } else {
        Pane::root(section)
    }
}

/// The window's poll for the account sections: tells the source which pane shows when that changed (it reads
/// then, never from a draw), and takes in what its workers answered. `true`: something a pane draws changed.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    crate::ui::settings_shell::report_depth(s);
    // Save asked by a sign-out's question: wait for the editor, then sign out.
    let followed = security_overview::follow_save(s, tx);
    let now = showing(s);
    let in_settings = matches!(s.shell.app.screen(), Screen::Settings(_));
    let ui = &mut s.account;
    let Some(source) = ui.source.as_mut() else {
        ui.told_open = None;
        return false;
    };
    if ui.told_open != now {
        // The code page went back to the password page: the toast says why, and goes by its own time.
        let step_back = ui.told_open == Some(Pane::DeleteFactor) && now == Some(Pane::Delete);
        ui.told_open = now;
        // Any other toast belongs to the pane it was said over.
        if !step_back {
            source.clear_notice();
        }
        match now {
            Some(pane) => source.opened(pane),
            // No account pane shows: the source reads nothing more until one opens.
            None => source.closed(),
        }
    }
    if now.is_none() && in_settings {
        source.head_shown();
    }
    let pumped = source.pump();
    let call = source.call_answer();
    let deletion = source.deletion_answer();
    // A password answer kept to be said: dropped once its press's session or account is no longer the one now.
    late::check(ui);
    // App lock's password step closes once nothing offers it any more.
    let step_closed = app_lock_password::follow(ui);
    let Some(source) = ui.source.as_mut() else {
        return false;
    };
    // A sign-out that is out: its answer, when it came. Only then is anything of it drawn.
    let answered = match ui.signing_out.waiting {
        Some(all) => source.sign_out_result().map(|answer| (all, answer)),
        None => None,
    };
    // A name that was sent: its answer, when it came.
    let named = forms::take_in_name(ui);
    if pumped.busy
        || pumped.watch
        || ui.signing_out.waiting.is_some()
        || ui.form.saving_name
        || ui.pages.delete.waits()
        || ui.approve.asks()
    {
        tx.wake_after(POLL_EVERY);
    }
    // A toast that goes by itself: look again when its time is up.
    if let Some(stay) = pumped.wake_in {
        tx.wake_after(stay);
    }
    // Each answer is handed out once, so all that came are settled: one that came with another is never lost.
    let settled = call.is_some() || deletion.is_some() || answered.is_some() || named.is_some();
    if let Some((kind, answered)) = call {
        // Beebeeb's answer to a call a page started: shown as the press would have shown it, or dropped when the
        // page no longer waits for it.
        let frame = calls::settle(&mut s.account, kind, answered);
        if let Some(frame) = frame {
            go(s, frame);
        }
    }
    if let Some((serial, answered)) = deletion
        && let Some(frame) = delete::settle(&mut s.account, serial, answered)
    {
        go(s, frame);
    }
    if let Some(frame) = named {
        go(s, frame);
    }
    if let Some((all, answer)) = answered {
        s.account.signing_out.waiting = None;
        sign_out::settle_late(s, all, answer);
    }
    if settled {
        return true;
    }
    // Last: everything taken from the source above is settled first.
    if show_late_codes(s) {
        return true;
    }
    pumped.changed || step_closed || followed
}

/// The toast over a pane. Something that worked is the settings toast, as before. Something that was not done
/// is the failure toast (`ui::toast`: its own mark, read at once), laid where the settings toast sits, with its
/// button when it can be tried again.
fn notice_toast(source: &dyn AccountSource, t: &Theme) -> Option<El> {
    use crate::ui::toast::{self, Lead};
    let words = source.notice()?;
    let failed = source.notice_failed();
    let action = source.notice_action().map(|action| {
        crate::ui::button::button(
            crate::ui::button::keys("toast-action"),
            action,
            None,
            crate::ui::button::Variant::Secondary,
            crate::ui::button::Size::Md,
            crate::ui::button::ButtonState::Enabled,
            t,
        )
        .on_press(|s: &mut State| {
            if let Some(source) = s.account.source.as_mut() {
                source.run_notice_action();
            }
        })
    });
    let lead = match (failed, app_lock::is_lock_notice(words)) {
        (_, true) => Lead::Lock,
        (true, false) => Lead::Warn,
        (false, false) => Lead::Check,
    };
    // Over the pane, 23 pt above its foot (every Settings frame), right of the sidebar, so no row moves when it comes
    // or goes.
    Some(
        rune::row()
            .key("toast-line")
            .pin(Some(crate::ui::settings_shell::SIDEBAR_W), None, Some(0.0), Some(toast::SETTINGS_INSET))
            .justify_center()
            .child(toast::settings_toast("toast", words, lead, failed, action, t)),
    )
}

/// How soon the window looks again while an answer is out (the worker also wakes it).
const POLL_EVERY: std::time::Duration = std::time::Duration::from_millis(250);

/// The heading of the section a pane belongs to.
fn title_of(pane: Pane) -> &'static str {
    match pane.section() {
        SettingsPane::DevicesAndSessions => "Devices and sessions",
        SettingsPane::Security => "Sign-in and security",
        _ => "Account",
    }
}

/// A pane the source does not answer for yet, INSIDE the settings shell: the sidebar stays, so there is always
/// a way back (the shell's full-window frame has none outside Drive). Honest as that frame is: what it is, one
/// sentence, nothing that could be read as the account's data. Keyed as the shell's notice is.
fn unbuilt_pane(pane: Pane, t: &Theme) -> El {
    let title = title_of(pane);
    let notice = col()
        .key("not-built")
        .role("group")
        .label(format!("{title}: not built yet"))
        .gap(crate::theme::scale::space::S4)
        .child(crate::ui::kit::label(
            "not-built-label",
            "NOT BUILT YET",
            set::SUB_MONO,
            t.text_tertiary,
        ))
        .child(crate::ui::kit::label(
            "not-built-line",
            "This part of Beebeeb Drive has no screen yet. Nothing here is your data.",
            set::SUB,
            t.text_tertiary,
        ));
    set::pane(vec![set::heading(title, None, None, t), notice], t)
}

/// The pane in a state that is not its content, in the page's own shape where it has one (Account, Devices and
/// sessions, Sign-in activity), else the lane's generic one ([`state_pane`]).
fn state_page(pane: Pane, state: source::PaneState, source: &dyn AccountSource, form: &form::Form, t: &Theme) -> El {
    // Pages with a state of their own: Account's, the devices' and the sign-in activity's, each in its own shape.
    match pane {
        Pane::Account => return overview::state(source, state, t),
        Pane::Sessions => {
            if let Some(page) = sessions::state_page(state, t) {
                return page;
            }
        }
        Pane::Activity if matches!(state, source::PaneState::Loading | source::PaneState::Failed) => {
            let shown = if state == source::PaneState::Loading {
                activity::Shown::Loading
            } else {
                activity::Shown::Failed
            };
            // The page draws what its switch says: set for this draw, then back to the log.
            activity::render_as(shown);
            let (page, _) = activity::pane(source, form, None, t);
            activity::render_as(activity::Shown::Log);
            return page;
        }
        _ => {}
    }
    state_pane(pane, state, t)
}

/// The pane in a state that is not its content: asked and not answered, nobody signed in, the session ended,
/// or the read failed. Nothing of an account is in it.
fn state_pane(pane: Pane, state: source::PaneState, t: &Theme) -> El {
    let title = title_of(pane);
    let (head, words) = match state {
        source::PaneState::Loading => ("Loading", "Asking Beebeeb for your account."),
        source::PaneState::SignedOut => (
            "Not signed in",
            "Sign in and unlock Beebeeb to see your account.",
        ),
        source::PaneState::SessionEnded => (
            "Your session ended",
            "Sign in again to see your account. Nothing was changed.",
        ),
        _ => (
            "Couldn't load this",
            // Not "nothing was changed": this state also follows a sign-out Beebeeb took, when the list
            // could not be read after it.
            "Beebeeb didn't answer.",
        ),
    };
    use crate::ui::view_state::{self as vs, ViewState};
    let body = match state {
        source::PaneState::Loading => vs::view_state(ViewState::Loading { words }, t),
        source::PaneState::SignedOut | source::PaneState::SessionEnded => vs::view_state(
            ViewState::Empty {
                key: "account-state",
                icon: &icons::SHIELD,
                title: head,
                body: words,
                action: None,
            },
            t,
        ),
        _ => vs::view_state(
            ViewState::Failed {
                key: "account-state",
                title: head,
                why: words,
                retry: Some(vs::try_again("account-state", t).on_press(move |s: &mut State| {
                    if let Some(source) = s.account.source.as_mut() {
                        source.reload(pane);
                    }
                })),
            },
            t,
        ),
    };
    set::pane(vec![set::heading(title, None, None, t), body], t)
}

/// A board frame of this lane's as a state of it: the pane, and the confirm over it.
fn local(frame: &str) -> Option<(Pane, Option<Dialog>)> {
    Some(match frame {
        "DW-A51" => (Pane::Account, None),
        "DW-A52" => (Pane::Security, None),
        // The sign-out rows are on Account now: their confirms open over it (A-account-signout*).
        "DW-A57" => (Pane::Account, Some(Dialog::SignOutApp)),
        "DW-A57a" => (Pane::Account, Some(Dialog::SignOutAllApps)),
        // The checkup is on the page itself now: its ids lead there, so a link to one still arrives.
        "DW-A84" | "DW-A84a" => (Pane::Security, None),
        "DW-A55" => (Pane::Sessions, None),
        "DW-A64" => (Pane::Name, None),
        "DW-A65" => (Pane::Email, None),
        "DW-A66" => (Pane::EmailCode, None),
        "DW-A67" | "DW-A68" => (Pane::Password, None),
        "DW-A69" => (Pane::TwoFactorSetup, None),
        "DW-A70" => (Pane::BackupCodes, None),
        "DW-A71" => (Pane::TwoFactor, None),
        "DW-A72" => (Pane::TwoFactor, Some(Dialog::Code(CodeFor::TurnOffTwoFactor))),
        "DW-A73" | "DW-A74" => (Pane::Passkeys, None),
        "DW-A77" | "DW-A79" => (Pane::Activity, None),
        "DW-A78" => (Pane::Activity, Some(Dialog::Code(CodeFor::StopActivity))),
        "DW-A58" => (Pane::Delete, None),
        "DW-A80" => (Pane::DeleteFactor, None),
        "DW-A81" => (Pane::DeleteLink, None),
        "DW-A82" => (Pane::DeleteScheduled, None),
        "DW-A83" => (Pane::DeleteUndone, None),
        // The plan has no dialog: its card is on the Account page.
        "DW-0708" => (Pane::Account, None),
        // The menu opens on the current choice (`app_lock::arrive`).
        "DW-0716" => (Pane::Security, Some(Dialog::LockDelay(None))),
        "DW-0716b" => (Pane::Security, None),
        "DW-A12" => (Pane::ApproveCode, None),
        "DW-A13" => (Pane::ApproveReview, Some(Dialog::ApproveReview)),
        _ => return None,
    })
}

/// Go where a row, a button or a sidebar item points. A frame of this lane's is shown here
/// (the shell's route follows); any other goes to `frames::settings::go`, which shows its own
/// and asks the shell for the rest.
pub fn go(s: &mut State, frame: &'static str) {
    let Some((pane, dialog)) = local(frame) else {
        s.account.dialog = None;
        settings::go(s, frame);
        return;
    };
    let want = pane.section();
    // A page under a section opens only when something answers for it. When the section itself is answered
    // for and the page is not, the person stays where they are. (A section nothing answers for says so inside
    // the settings shell, `unbuilt_pane`.)
    if let Some(source) = s.account.source.as_deref()
        && let Some(root) = Pane::root(want)
        && pane != root
        && source.pane_state(pane) == source::PaneState::Unwired
        && source.pane_state(root) != source::PaneState::Unwired
    {
        return;
    }
    if s.shell.app.screen() != Screen::Settings(want) {
        host::dispatch(s, Event::OpenSettings(want));
    }
    s.account.show(pane);
    s.account.dialog = dialog;
    form::arrive(&mut s.account);
    app_lock::arrive(&mut s.account);
    security_overview::arrive(&mut s.account);
    sign_out::read_kept(s);
    if plan::arrive(&mut s.account) {
        // Nothing can say what the plan is: the website can.
        s.settings.ask(settings::Intent::Web(plan::PLAN_PAGE));
    }
    approve::arrive(&mut s.account);
}

/// A handler of a page: it works on what this lane holds, and names the frame to show next
/// (`None`: stay).
pub(super) fn act(f: fn(&mut AccountUi) -> Option<&'static str>) -> impl Fn(&mut State) + 'static {
    move |s: &mut State| {
        if let Some(frame) = f(&mut s.account) {
            go(s, frame);
        }
    }
}

/// Open the confirm `dialog` over the page that shows now.
pub(super) fn ask(s: &mut State, dialog: Dialog) {
    s.account.dialog = Some(dialog);
    form::arrive(&mut s.account);
    sign_out::read_kept(s);
}

/// Ask to sign out the device `id` (DW-A56).
pub fn confirm_device(s: &mut State, id: String) {
    go(s, "DW-A55");
    s.account.dialog = Some(Dialog::SignOutDevice(id));
}

fn open_on(s: &mut State, frame: &'static str) {
    s.account.source = Some(Box::new(source::BoardAccount::new()));
    go(s, frame);
}

/// A scene has no poll: the answers the board gave are taken here, as the window's poll takes them (`poll`).
fn take_answers(s: &mut State) {
    while let Some((kind, answered)) = s.account.source.as_deref_mut().and_then(|source| source.call_answer()) {
        if let Some(frame) = calls::settle(&mut s.account, kind, answered) {
            go(s, frame);
        }
    }
}

/// The frames of this group that are built: the id, and what shows it on a fresh `State`.
/// A scene: a name and the setup that puts the state there.
pub type SceneFn = fn(&mut State);

/// A page whose board frame shows typed text gets that text; the board draws most of them at
/// a later moment than their opening (fields filled, no field in focus).
const BOARD_FRAMES: &[(&str, SceneFn)] = &[
    ("DW-A51", |s| open_on(s, "DW-A51")),
    // Sign-in and security, the one page (no board frame: `FRAMES.md`, "Sign-in and security, one page"). Its
    // states have ids of their own, DW-S..; the board ids it replaced (DW-A52, DW-A84, DW-A84a, DW-A57,
    // DW-A57a, DW-0716, DW-0716b) are retired as frames and stay as names `go` understands.
    ("DW-S01", |s| open_on(s, "DW-A52")),
    // The page as a source draws it that knows two-factor and how many are signed in and nothing else (the
    // running app before it read the score, the password's day and the passkeys).
    ("DW-S01u", |s| {
        s.account.source = Some(Box::new(
            source::BoardAccount::new()
                .knowing(|all| source::SecurityFacts {
                    two_factor: all.two_factor,
                    sessions: all.sessions,
                    ..source::SecurityFacts::unknown()
                })
                .sections_only(),
        ));
        go(s, "DW-A52");
    }),
    ("DW-S01a", |s| {
        open_on(s, "DW-A84a");
        s.account.source = Some(Box::new(source::BoardAccount::new().without_passkeys()));
    }),
    ("DW-A55", |s| open_on(s, "DW-A55")),
    ("DW-A56", |s| {
        open_on(s, "DW-A55");
        confirm_device(s, "dev-iphone".into());
    }),
    ("DW-S02", |s| open_on(s, "DW-A57")),
    ("DW-S02a", |s| open_on(s, "DW-A57a")),
    // The confirm while its sign-out is out: it says so and takes no press.
    ("DW-S02w", |s| {
        s.account.source = Some(Box::new(
            source::BoardAccount::new().answering_sign_out(source::SignOutMode::After(u32::MAX)),
        ));
        go(s, "DW-A57");
        if let Some(source) = s.account.source.as_mut() {
            let answer = source.sign_out_this_app();
            security_overview::settle_sign_out(s, false, answer);
        }
    }),
    ("DW-A64", |s| open_on(s, "DW-A64")),
    ("DW-A65", |s| {
        open_on(s, "DW-A65");
        let f = &mut s.account.form;
        form::type_in(&mut f.email, "anna.visser@northwind.studio");
        form::type_in(&mut f.current, "............");
    }),
    ("DW-A66", |s| {
        s.account.source = Some(Box::new(
            source::BoardAccount::new().changing_email_to("anna.visser@northwind.studio"),
        ));
        go(s, "DW-A65");
        form::type_in(&mut s.account.form.email, "anna.visser@northwind.studio");
        go(s, "DW-A66");
        form::type_in(&mut s.account.form.code, "4827");
    }),
    ("DW-A67", |s| {
        open_on(s, "DW-A67");
        form::fill_passwords(&mut s.account.form);
    }),
    ("DW-A68", |s| {
        open_on(s, "DW-A68");
        form::fill_passwords(&mut s.account.form);
        s.account.form.problem = Some(form::Problem::WrongPassword);
    }),
    ("DW-A69", |s| {
        open_on(s, "DW-A69");
        take_answers(s);
        form::type_in(&mut s.account.form.code, "51");
    }),
    ("DW-A70", |s| {
        open_on(s, "DW-A69");
        take_answers(s);
        form::type_in(&mut s.account.form.code, source::BOARD_CODE);
        if let Some(frame) = two_factor::turn_on(&mut s.account) {
            go(s, frame);
        }
        take_answers(s);
    }),
    ("DW-A71", |s| open_on(s, "DW-A71")),
    ("DW-A72", |s| {
        open_on(s, "DW-A72");
        form::type_in(&mut s.account.form.code, "51");
    }),
    ("DW-A73", |s| open_on(s, "DW-A73")),
    ("DW-A74", |s| {
        open_on(s, "DW-A74");
        s.account.source = Some(Box::new(source::BoardAccount::new().without_passkeys()));
    }),
    ("DW-A75", |s| {
        open_on(s, "DW-A73");
        ask(s, Dialog::PasskeyMenu("pk-icloud".into()));
    }),
    ("DW-A76", |s| {
        open_on(s, "DW-A73");
        ask(s, Dialog::RemovePasskey("pk-icloud".into()));
    }),
    ("DW-A77", |s| open_on(s, "DW-A77")),
    ("DW-A78", |s| {
        open_on(s, "DW-A78");
    }),
    ("DW-A79", |s| {
        open_on(s, "DW-A79");
        s.account.source = Some(Box::new(source::BoardAccount::new().without_activity()));
    }),
    ("DW-A58", |s| {
        open_on(s, "DW-A58");
        form::type_in(&mut s.account.form.current, "............");
        s.account.form.current.focused = false;
    }),
    ("DW-A80", |s| {
        open_on(s, "DW-A58");
        form::type_in(&mut s.account.form.current, source::BOARD_PASSWORD);
        if let Some(frame) = delete::check_password(&mut s.account) {
            go(s, frame);
        }
        form::type_in(&mut s.account.form.code, "51");
    }),
    ("DW-A81", |s| {
        s.account.source = Some(Box::new(
            source::BoardAccount::new().with_deletion(source::Deletion::LinkSent),
        ));
        go(s, "DW-A81");
    }),
    ("DW-A82", |s| {
        s.account.source = Some(Box::new(source::BoardAccount::new().with_deletion(
            source::Deletion::Scheduled {
                // The board's own sample date (the flow's fixture keeps its own, `board.rs`).
                on: "5 December at 18:42".into(),
                store_renews: false,
            },
        )));
        go(s, "DW-A82");
    }),
    ("DW-A83", |s| open_on(s, "DW-A83")),
    ("DW-0708", |s| open_on(s, "DW-0708")),
    ("DW-S03", |s| open_on(s, "DW-0716")),
    ("DW-S03b", |s| {
        open_on(s, "DW-0716b");
        if let Some(source) = s.account.source.as_mut() {
            source.set_app_lock(false);
        }
    }),
    ("DW-A12", |s| approve::scene(s, "DW-A12")),
    ("DW-A13", |s| approve::scene(s, "DW-A13")),
    ("DW-A14", |s| approve::scene(s, "DW-A14")),
    ("DW-A15", |s| approve::scene(s, "DW-A15")),
    ("DW-A16", |s| approve::scene(s, "DW-A16")),
    ("DW-A17", |s| approve::scene(s, "DW-A17")),
];

/// The board frames, then each page's own scenes (`scenes/<page>.rs`), as one list.
pub const FRAMES: &[(&str, SceneFn)] = crate::join_scenes!(
    BOARD_FRAMES,
    scenes::account::SCENES,
    scenes::activity::SCENES,
    scenes::approve::SCENES,
    scenes::delete::SCENES,
    scenes::forms::SCENES,
    scenes::passkeys::SCENES,
    scenes::security_overview::SCENES,
    scenes::sessions::SCENES,
    scenes::two_factor::SCENES,
);

/// Show the frame `id` on `s` (a scene). `false`: this group has not built it.
#[cfg(test)]
pub fn scene(id: &str, s: &mut State) -> bool {
    match FRAMES.iter().find(|(frame, _)| *frame == id) {
        Some((_, apply)) => {
            apply(s);
            true
        }
        None => false,
    }
}

/// The sidebar page an account route belongs to.
fn section_page(section: SettingsPane) -> SettingsPage {
    SettingsPage::of(section)
}

/// Who the sidebar's account head shows: the signed-in person, or nobody while no source answers.
pub fn head(s: &State) -> AccountHead {
    match s.account.source.as_deref() {
        Some(source) => {
            let who = source.identity();
            AccountHead {
                initials: who.initials,
                name: who.name,
                email: who.email,
            }
        }
        None => AccountHead::default(),
    }
}

/// The one settings sidebar (`settings_shell::app_sidebar`), never a copy of it.
fn sidebar(s: &State, section: SettingsPane, t: &Theme) -> El {
    crate::ui::settings_shell::app_sidebar(
        section_page(section),
        head(s),
        crate::ui::settings_shell::SearchField::of(&s.settings.search),
        go,
        t,
    )
}

/// Whether the page shown is a sub-page of this lane (Name under Account): Esc goes up first.
pub fn deeper(s: &State) -> bool {
    routed(s).is_some_and(|section| s.account.pane.section() == section && s.account.pane.parent().is_some())
}

/// Esc inside a page that has a level above it (Name to Account, Passkeys to Security). `true`: went up.
pub fn up_inside(s: &mut State) -> bool {
    match s.account.pane.parent() {
        Some(frame) => {
            go(s, frame);
            true
        }
        None => false,
    }
}

/// The window while one of the account sections is open.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let ui = &s.account;
    let Some(source) = ui.source.as_deref() else {
        return placeholder::window(s, cx, registry::group_for(&s.shell.app));
    };
    // Keyboard as Windows has it: Tab visits every control, Space and Enter press the focused one.
    cx.web_focus();
    let t = tokens::theme(crate::theme::dark(cx));
    // The shell says which section shows. What this lane has open inside a section counts only
    // while it belongs to that section (`sync` forgets the rest on the next input).
    let section = routed(s).unwrap_or(SettingsPane::Account);
    let inside = ui.pane.section() == section;
    let pane = if inside {
        ui.pane
    } else {
        Pane::root(section).unwrap_or(Pane::Account)
    };
    let dialog = ui.dialog.as_ref().filter(|_| inside);
    // A source that does not answer for this pane (or not yet): its state, never the pane on empty values.
    let state = source.pane_state(pane);
    if pane == Pane::DeleteUndone && state != source::PaneState::Unwired {
        // The result of undoing a deletion is a screen of its own (the account window's
        // layout, DW-A83), not a pane of settings.
        return delete::undone(s.identity.product_name(), &t, cx);
    }
    let form = &ui.form;
    let (pane_el, overlay) = match pane {
        // Nothing answers for it: said inside the settings shell, where the sidebar leads back.
        _ if state == source::PaneState::Unwired => (unbuilt_pane(pane, &t), None),
        // Account's failed page keeps its sign-out rows, so the question they open is drawn over it.
        Pane::Account if state == source::PaneState::Failed => {
            overview::failed(source, dialog, &ui.signing_out, &ui.unsaved_name, &t)
        }
        _ if state != source::PaneState::Ready => (state_page(pane, state, source, form, &t), None),
        Pane::Account => overview::page(source, dialog, &ui.signing_out, &ui.unsaved_name, &ui.pages.overview, &t),
        Pane::Security => {
            let (page, over) = security_overview::pane(source, dialog, &ui.signing_out, &ui.unsaved_name, s.shell.hide_from_capture(), &t);
            (page, over.or_else(|| app_lock_password::over(source, form, dialog, &t)))
        }
        Pane::Sessions => sessions::pane(source, dialog, &t),
        Pane::Name => (forms::name(form, &t), None),
        Pane::Email => (forms::email(form, &t), None),
        Pane::EmailCode => (forms::email_code(source, form, &t), None),
        Pane::Password => (forms::password(source, form, &t), None),
        Pane::TwoFactor | Pane::TwoFactorSetup | Pane::BackupCodes => two_factor::pane(pane, source, form, dialog, &t),
        Pane::Passkeys => passkeys::pane(source, form, dialog, &t),
        Pane::Activity => activity::pane(source, form, dialog, &t),
        Pane::Delete | Pane::DeleteFactor | Pane::DeleteLink | Pane::DeleteScheduled | Pane::DeleteUndone => {
            let waits = &ui.pages.delete;
            (delete::pane(pane, source, form, waits, &t), delete::overlay(dialog, form, waits, &t))
        }
        Pane::ApproveCode => (approve::code_pane(&ui.approve, &t), None),
        Pane::ApproveReview => approve::review_pane(source, &ui.approve, dialog, &t),
    };
    let mut body = row()
        .key("body")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .child(crate::ui::focus::pane(row().h_full().child(sidebar(s, section, &t)), "settings-sidebar"))
        // One scroller per pane (Rune keeps a scroller's offset by its path): a page opened from a page that
        // was scrolled down starts at its own top, never at the other's offset.
        .child(
            row()
                .key(format!("pane-{pane:?}"))
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .h_full()
                .child(crate::ui::focus::pane(row().grow(1.0).min_w(0.0).h_full().child(pane_el), "settings-page")),
        );
    // A toast never shows behind a dialog (index.md "Dialogs, menus, states"): while one is open it waits, and shows
    // again when the dialog closes. A pop-up menu is not a dialog.
    let dialog_open = overlay.is_some() && !matches!(dialog, Some(Dialog::LockDelay(_)));
    if let Some(overlay) = overlay {
        body = body.child(overlay);
    }
    if let Some(toast) = notice_toast(source, &t).filter(|_| !dialog_open) {
        body = body.child(toast);
    }
    col()
        .key("window")
        .role("window")
        .label(format!("{}, Settings", s.identity.main_window_title()))
        .on_key(on_key)
        .w_full()
        .h_full()
        .fill(t.surface)
        .child(caption::caption_bar(s.identity.main_window_title(), &t, cx))
        .child(body)
}

/// What a key does to the row it was pressed on (or in): the row's own actions, where it has them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum RowKey {
    /// Delete: the row's remove, revoke or sign-out, with its confirm.
    Remove,
    /// F2: the row's rename.
    Rename,
    /// The Menu key or Shift+F10: the row's menu.
    Menu,
}

impl RowKey {
    /// The row action a key asks for. Account lists are single-select: Shift and Ctrl extend nothing.
    pub(super) fn of(ev: &KeyEvent) -> Option<RowKey> {
        let m = ev.mods;
        let ctrl = m.ctrl || m.cmd;
        match ev.key {
            Key::Delete if !ctrl && !m.alt && !m.shift => Some(RowKey::Remove),
            Key::Function(2) if !ctrl && !m.alt && !m.shift => Some(RowKey::Rename),
            Key::ContextMenu => Some(RowKey::Menu),
            Key::Function(10) if m.shift && !ctrl && !m.alt => Some(RowKey::Menu),
            _ => None,
        }
    }
}

/// A row's own keys (`RowKey`), taken while the focus is on the row or on a control inside it. `act` returns
/// `false` for a key the row has no action for: nothing happens and the key goes on.
pub(super) fn row_keys(row: El, act: impl Fn(&mut State, RowKey) -> bool + 'static) -> El {
    row.on_key(move |s: &mut State, ev: &KeyEvent, _: &mut Tx| RowKey::of(ev).is_some_and(|k| act(s, k)))
}

/// `ui::dialog::modal_back` for the account kit's confirms. `account_set::dialog` hands back the scrim with the
/// card already in it (no card alone to give `modal_back`), so its two return layers go on that scrim here, as
/// `modal_back` puts them: focus back on `opener` while it is still there, else into `fallback` (the list).
pub(super) fn modal_back(scrim: El, opener: &str, fallback: &str, dismiss: impl Fn(&mut State) + 'static) -> El {
    let back = el().size(0.0, 0.0).pin(Some(0.0), Some(0.0), None, None).focus_return(opener);
    scrim.child(back).modal(false, dismiss).focus_return(fallback)
}

/// The account sections' keyboard. Esc closes what is open, innermost first: a confirm, a page
/// under a section, then settings. Everything else is Rune's (Tab, Space, Enter on the focused
/// control; in a confirm Enter is its default button, the safe choice).
pub fn on_key(s: &mut State, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    sync(s);
    if let Some(Dialog::LockDelay(hot)) = s.account.dialog
        && let Some(taken) = app_lock::on_key(s, hot, ev)
    {
        return taken;
    }
    if crate::ui::settings_shell::search_key(s, ev) {
        return true;
    }
    if ev.key != Key::Escape {
        return false;
    }
    // A typed search clears before anything else goes up.
    if !s.settings.search.text.is_empty() {
        return crate::ui::settings_shell::esc_up(s);
    }
    if approve::on_escape(s) || app_lock_password::on_escape(s) {
        return true;
    }
    // A sign-out that is out cannot be called back: its confirm stays until the answer. So does a dialog of the deletion.
    if s.account.signing_out.waiting.is_some()
        || (s.account.form.saving_name && s.account.pane == Pane::Name)
        || (s.account.dialog.is_some() && s.account.pages.delete.waits())
    {
        return true;
    }
    if let Some(closed) = s.account.dialog.take() {
        // As its Cancel: "I know, go on" was for the notice that closes here.
        if closed == Dialog::StoreRenewal {
            s.account.pages.delete.forget_word();
        }
        form::arrive(&mut s.account);
        return true;
    }
    if s.account.form.renaming.take().is_some() {
        return true;
    }
    // Passkeys' "Add a passkey" dialog: Esc closes it and wipes the password typed into it.
    if s.account.pane == Pane::Passkeys && passkeys::adding() {
        passkeys::set_adding(false);
        form::arrive(&mut s.account);
        return true;
    }
    if s.account.pane == Pane::BackupCodes {
        // "Did you save your backup codes? They won't be shown again."
        ask(s, Dialog::LeaveCodes);
        return true;
    }
    crate::ui::settings_shell::esc_up(s)
}
