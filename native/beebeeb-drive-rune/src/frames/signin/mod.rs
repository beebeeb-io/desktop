//! Sign-in, the gate and the first run (the board's `.au-mac` window, 960 x 640): what Drive
//! shows before Files. `FRAMES.md` beside this file lists every frame of the group and which
//! are built.
//!
//! [`Ui`] is the window's state; every control changes it through one of its methods, and the
//! engine's answers arrive through [`Ui::pump`] ([`source::SignInSource::poll`]). What leaves the
//! group (the web sign-up, recovery, the product's first step) is an [`Intent`] the shell takes
//! with [`Ui::take_intents`].
//!
//! Secrets: the password lives in ONE secure `TextEdit`, made in [`Ui::new`] and never replaced
//! (bullets, no accessibility text, wiped on drop), and is handed to the source as a borrowed
//! `&str`. Nothing here logs, formats or copies it; it is cleared once a sign-in succeeded.
//!
//! The shell registers the group with one line (`shell/registry.rs`: [`frame`], [`on_key`]).
//! Two hooks wait for a caller in `shell/host.rs`: [`poll`] (the engine's answers that arrive
//! between presses) and [`on_window_focus`] (a shown password is hidden when the window is left).

pub mod before_files;
#[cfg(test)]
mod before_files_tests;
pub mod create;
mod create_kit;
pub mod create_source;
// dc-111: "Discard and switch", the refusal modal's confirmation.
pub mod discard_switch;
pub mod icons;
// The two lock levels in the window: the lock screen's Windows Hello and the password in front of it.
pub mod lock;
pub mod qr;
pub mod setup;
pub mod source;
pub mod steps;
mod view;
mod view_create;
mod view_create_phrase;
mod view_recover;
mod view_recovery;
mod view_steps;
pub mod wipe;

#[cfg(test)]
mod create_tests;
#[cfg(test)]
mod device_tests;
#[cfg(test)]
mod hold_tests;
#[cfg(test)]
mod lock_tests;
#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod steps_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wipe_tests;

use std::time::Duration;

use rune::{Cx, El, Key, KeyEvent, SecretCopy, TextEdit, Tx};

use crate::State;
use crate::shell::app::{Event, GateState};
use crate::shell::host;
use source::{
    DeviceRequest, DeviceStatus, FixtureSignInSource, HelloOutcome, NewPasswordProblem, NextAfterSignIn, PhraseProblem,
    Script, SharedSession, SignInAnswer, SignInEvent, SignInProblem, SignInSource, TwoFactorProblem, board,
};
use steps::Pictured;

pub use view::view;

/// The text inputs' keys (`Tx::focus`, tests).
pub const EMAIL_KEY: &str = "signin-email";
pub const PASSWORD_KEY: &str = "signin-password";

/// The screen's title (`ui::au::heading`): focus moves to it when a result replaces the screen.
pub const TITLE_KEY: &str = "title";
/// The first button of a screen's actions: "Try Windows Hello again" on DW-A05 and DW-A06.
pub const FIRST_BUTTON_KEY: &str = "btn-0";

/// The client's own count of wrong tries in a row after which the lock is explained (DW-A22).
const LOCK_HINT_AFTER: u8 = 5;
/// A device request lives 300 s on the server (DW-A07).
pub const REQUEST_SECONDS: u32 = 300;

/// Which screen the window shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    /// DW-A01.
    Welcome,
    /// DW-A02 / DW-A03, and their states DW-A18 to DW-A22.
    SignIn,
    /// DW-A04; DW-A05 and DW-A06 once Windows Hello answered.
    ContinueAs(Option<HelloFailure>),
    /// DW-A07; DW-A10 when `expired`.
    Device { expired: bool },
    /// DW-A08.
    Approved { by: String },
    /// DW-A08's error state: approved, and the keys did not arrive.
    KeysNotReceived,
    /// Approved, and this PC did not sign in (no board frame: `FRAMES.md`, flagged deviations). `other_account`: it
    /// holds another account; else it moved on while it waited, or could not store the session.
    NotSignedIn { other_account: bool },
    /// DW-A09.
    Denied { by: String },
    /// DW-A26 and DW-A27; DW-A28 when `backup`.
    TwoFactor { backup: bool },
    /// DW-A23 and DW-A24: the twelve words on a device that holds no keys.
    Phrase,
    /// DW-A25: no phrase and no signed-in device.
    NoPhrase,
    /// DW-A30: a passkey proved the person; the vault still needs the password.
    UnlockVault,
    /// DW-A45.
    Forgot,
    /// DW-A46.
    CannotRecover,
    /// DW-A47 and DW-A48: recovery, step 1: the email and the twelve words.
    Recover,
    /// DW-A49: recovery, last step: a new password.
    NewPassword,
    /// DW-A50.
    PasswordUpdated,
    /// The new password was set, and the account asks for a normal sign-in with it (two-factor): nothing was signed
    /// in. DW-A50's layout and words for what is true here (no board frame: `FRAMES.md`, flagged deviations).
    PasswordChanged,
    /// DW-A31 to DW-A44: create an account, at one of its steps (`create.rs`).
    Create(create::Step),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelloFailure {
    /// DW-A05.
    NotRecognized,
    /// DW-A06.
    Cancelled,
    /// Recognized, and Drive can't go on with that account (no board frame): the page's title for it.
    Refused(String),
}

/// Where the person goes when they leave this group. The shell opens it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    /// Sign-up, at its email step: DW-A31 (DW-A31 to DW-A44, not built in this group yet).
    CreateAccount,
    /// A sign-in step succeeded and what follows is outside this group: the frame `gate.rs`
    /// names for it (DW-0201). The two-factor code and the twelve words are screens of this group.
    Next(NextAfterSignIn),
    /// DW-A25's rows: Drive's own dialogs (cancel billing; erase all files; delete the account).
    CancelBilling,
    EraseAllFiles,
    DeleteAccount,
    /// The support address (DW-A46): a message to it in the person's mail app.
    WriteToSupport,
    /// DW-A35's rows: the page opens in the browser, not in the app.
    OpenTerms,
    OpenPrivacy,
    /// "Trouble signing in?": the web's recovery page opens in the browser.
    OpenRecoveryPage,
    /// DW-A39: a save dialog for a text file of the phrase, and a print-ready page. No word
    /// travels in the intent: whoever acts on it asks the engine.
    SavePhraseAsFile,
    PrintPhrase,
}

pub struct Ui {
    source: Box<dyn SignInSource>,
    pub screen: Screen,
    shared: Option<SharedSession>,
    /// A card opened the form from the first screen, which it does once.
    shared_opened: bool,
    pub email: TextEdit,
    /// The address an earlier session, or an earlier showing of the window, left in `email`. Sign in keeps it;
    /// sign-up never starts with it. Only what was typed since goes along ([`create`]).
    remembered: String,
    pub password: TextEdit,
    /// The password round trips and the vault unlock are running (DW-A18).
    pub busy: bool,
    pub problem: Option<SignInProblem>,
    failures: u8,
    /// The Windows Hello prompt is up and its answer has not come.
    hello_waiting: bool,
    request: Option<DeviceRequest>,
    seconds_left: u32,
    /// The waiting request's connection dropped (DW-A07: the pill reads "Reconnecting…").
    reconnecting: bool,
    /// The spent code's screen (DW-A10's layout) is for a request that was lost, not one whose code expired. Read only
    /// with `Screen::Device { expired: true }`, and set by both endings that lead there.
    lost: bool,
    /// The pairing code on the clipboard, while this screen put it there.
    code_copy: Option<SecretCopy>,
    /// The element that takes keyboard focus once this change is on screen.
    focus: Option<&'static str>,
    intents: Vec<Intent>,
    /// The password was right and the account is deleted (DW-A63).
    deleted: bool,
    /// The six digits of the authenticator code: ONE secure field, made in `Ui::new`.
    pub code: TextEdit,
    /// The eight digits of a backup code: secure, shown as typed (DW-A28).
    pub backup_code: TextEdit,
    verifying: bool,
    code_problem: Option<TwoFactorProblem>,
    /// The twelve words: secure fields, shown as typed (DW-A23), made in `Ui::new`.
    pub words: [TextEdit; 12],
    restoring: bool,
    phrase_problem: Option<PhraseProblem>,
    /// Windows' passkey dialog is up and its answer has not come (DW-A29).
    passkey_waiting: bool,
    unlocking: bool,
    unlock_problem: Option<SignInProblem>,
    /// The sentence the vault level's password screen starts with after the screen path sent the person there.
    lock_notice: Option<&'static str>,
    /// The field a scene draws holding the keyboard (`steps::Pictured`).
    pictured: Option<Pictured>,
    /// Recovery: the phrase is being verified (DW-A47).
    recovering: bool,
    /// "Confirm password" (DW-A49): secure, made in `Ui::new`. The new password itself is
    /// typed into `password`, the one password field.
    pub confirm: TextEdit,
    setting: bool,
    set_problem: Option<NewPasswordProblem>,
    /// Sign-up's own state (DW-A31 to DW-A44), made ONCE here with its secure fields.
    pub(super) create: create::Create,
    /// The session's gate as the last poll saw it (`follow_gate`).
    gate_seen: Option<GateState>,
    /// The window got the focus before any poll followed a gate (B5): the poll starts the lock's prompt.
    focus_before_first_poll: bool,
    /// What the window keeps while a lock closes the gate (`lock`).
    lock: lock::Lock,
    /// The device request was asked from the twelve words (a session without a key is waiting behind it): leaving
    /// the request, or its refusal, goes back to the words, and the session is not discarded.
    words_behind: bool,
    /// The platform has a print path for sign-up's key sheet (`Platform::can_print_key_sheet`), as the shell said.
    can_print: bool,
}

impl Ui {
    pub fn new(source: Box<dyn SignInSource>) -> Self {
        let shared = source.shared_session();
        Ui {
            // The first screen is skipped when another Beebeeb app is signed in here (DW-A01's rule).
            screen: if shared.is_some() {
                Screen::SignIn
            } else {
                Screen::Welcome
            },
            source,
            shared_opened: shared.is_some(),
            shared,
            email: TextEdit::new(""),
            remembered: String::new(),
            // The one place the password field is made. Scenes and tests fill THIS field.
            password: TextEdit::new("").secure(),
            busy: false,
            problem: None,
            failures: 0,
            hello_waiting: false,
            request: None,
            seconds_left: 0,
            reconnecting: false,
            lost: false,
            code_copy: None,
            focus: None,
            intents: Vec::new(),
            deleted: false,
            // The one place each of these secret fields is made. Scenes and tests fill THESE.
            code: TextEdit::new("").secure(),
            backup_code: TextEdit::new("").secure().revealed(true),
            verifying: false,
            code_problem: None,
            words: std::array::from_fn(|_| TextEdit::new("").secure().revealed(true)),
            restoring: false,
            phrase_problem: None,
            passkey_waiting: false,
            unlocking: false,
            unlock_problem: None,
            lock_notice: None,
            pictured: None,
            recovering: false,
            confirm: TextEdit::new("").secure(),
            setting: false,
            set_problem: None,
            create: create::Create::new(),
            gate_seen: None,
            focus_before_first_poll: false,
            lock: lock::Lock::default(),
            words_behind: false,
            can_print: false,
        }
    }

    /// Whether Print is offered on the master key screen. The shell says so at its poll.
    pub fn offer_print(&mut self, can: bool) {
        self.can_print = can;
    }

    pub fn can_print(&self) -> bool {
        self.can_print
    }

    /// The key-store screen stands for a sign-out that is not finished (`SignInSource::sign_out_unfinished`).
    pub fn sign_out_unfinished(&self) -> bool {
        self.source.sign_out_unfinished()
    }

    /// The account of the password just proven is deleted (DW-A63).
    pub fn deleted(&self) -> bool {
        self.deleted
    }

    pub fn pictured(&self) -> Option<Pictured> {
        self.pictured
    }

    /// What the shell should open, oldest first.
    #[cfg_attr(not(test), allow(dead_code))] // waits for its reader in the shell (PR body)
    pub fn take_intents(&mut self) -> Vec<Intent> {
        std::mem::take(&mut self.intents)
    }

    pub fn shared(&self) -> Option<&SharedSession> {
        self.shared.as_ref()
    }

    pub fn request(&self) -> Option<&DeviceRequest> {
        self.request.as_ref()
    }

    pub fn seconds_left(&self) -> u32 {
        self.seconds_left
    }

    /// The spent code's screen is for a request that was lost (`DeviceStatus::Lost`).
    pub fn lost(&self) -> bool {
        self.lost
    }

    pub fn reconnecting(&self) -> bool {
        self.reconnecting
    }

    /// The seconds left of the per-network wait (DW-A21), while it runs.
    pub fn retry_wait(&self) -> Option<u32> {
        match self.problem {
            Some(SignInProblem::RateLimited { seconds }) if seconds > 0 => Some(seconds),
            _ => None,
        }
    }

    /// Sign in is possible once the email looks like an address and a password is typed (DW-A02).
    pub fn can_submit(&self) -> bool {
        let email = self.email.text.trim();
        let looks_like_address = email
            .split_once('@')
            .is_some_and(|(name, host)| !name.is_empty() && host.contains('.') && !host.ends_with('.'));
        looks_like_address
            && !self.password.text.is_empty()
            && !self.busy
            && !self.passkey_waiting
            && self.retry_wait().is_none()
    }

    fn go(&mut self, intent: Intent) {
        self.intents.push(intent);
    }

    /// A link out of the group (create an account). Off while a sign-in runs: "Back and the
    /// other paths are disabled while it runs" (DW-A18).
    pub fn leave(&mut self, intent: Intent) {
        if self.busy || self.passkey_waiting {
            return;
        }
        self.go(intent);
    }

    /// "Open Drive" on DW-A08.
    pub fn open_drive(&mut self) {
        if matches!(self.screen, Screen::Approved { .. }) {
            // The shell held this window over the open gate; leaving the screen lets the gate decide.
            self.screen = Screen::SignIn;
            self.go(Intent::Next(NextAfterSignIn::Drive));
        }
    }

    /// DW-A08 is up, or the request that leads to it is waiting: the shell keeps this window in front although the engine already opened the session.
    pub fn holds_open_gate(&self) -> bool {
        matches!(self.screen, Screen::Approved { .. } | Screen::Device { expired: false })
    }

    /// Whichever wait this screen holds is over: the prompt is dismissed, the request closed,
    /// the code forgotten here and on the clipboard.
    fn drop_waits(&mut self) {
        if self.hello_waiting {
            self.source.cancel_hello();
            self.hello_waiting = false;
        }
        if matches!(self.screen, Screen::Device { .. }) {
            // Leaving the screen closes the socket and forgets the code (DW-A07).
            self.source.cancel_device_request();
        }
        self.request = None;
        self.reconnecting = false;
        if let Some(copy) = self.code_copy.take() {
            copy.clear_now();
        }
        self.drop_steps();
    }

    /// A step the engine is working on (the password, a code, the twelve words, the vault password, recovery):
    /// while one runs the person cannot leave its screen, as during the password check (DW-A18). Leaving discards
    /// the half-done sign-in, and a step that is on its way must not finish after that.
    pub fn step_running(&self) -> bool {
        self.busy || self.verifying || self.restoring || self.unlocking || self.recovering || self.setting
    }

    /// Back to the twelve words from a device request that was asked from them. Nothing is discarded.
    fn back_to_the_words(&mut self) {
        self.source.cancel_device_request();
        self.request = None;
        self.reconnecting = false;
        if let Some(copy) = self.code_copy.take() {
            copy.clear_now();
        }
        self.words_behind = false;
        self.screen = Screen::Phrase;
        self.focus = Some(steps::WORD_KEYS[0]);
    }

    pub fn open_sign_in(&mut self) {
        // While a lock holds the window, back leads to the lock's own screens, never to the form.
        if self.lock_back() || self.step_running() {
            return;
        }
        if self.words_behind && matches!(self.screen, Screen::Device { .. }) {
            return self.back_to_the_words();
        }
        // A password typed to unlock after a passkey is not the sign-in form's.
        if self.screen == Screen::UnlockVault {
            self.password.clear();
        }
        self.drop_waits();
        self.screen = Screen::SignIn;
        // What the source knows by now first: a card that was refused does not show once more.
        self.follow_shared();
        self.source.look_for_shared();
    }

    /// The card of another Beebeeb app's account follows what the source found last. Only at rest on the first screens:
    /// the account somebody was asked about stays the one they saw. A card that is new moves the form down, so it waits
    /// while a password is typed. `true`: the screen changed.
    fn follow_shared(&mut self) -> bool {
        let at_rest = matches!(self.screen, Screen::Welcome | Screen::SignIn)
            && !self.step_running()
            && !self.passkey_waiting
            && !self.hello_waiting;
        if !at_rest {
            return false;
        }
        let found = self.source.shared_session();
        if found == self.shared || (self.shared.is_none() && !self.password.text.is_empty()) {
            return false;
        }
        self.shared = found;
        // With a card the first screen is the form's (DW-A01's rule).
        if self.shared.is_some() && self.screen == Screen::Welcome && !self.shared_opened {
            self.shared_opened = true;
            self.screen = Screen::SignIn;
        }
        true
    }

    /// The Sign in button and Enter.
    pub fn submit(&mut self) {
        if !self.can_submit() {
            return;
        }
        self.busy = true;
        self.problem = None;
        self.deleted = false;
        self.source.begin_sign_in(self.email.text.trim(), &self.password.text);
        self.pump();
    }

    pub fn toggle_password(&mut self) {
        let shown = self.password.is_revealed();
        self.password.set_revealed(!shown);
    }

    /// The Continue as card's button, and "Try again": Windows Hello is asked every time.
    pub fn continue_as(&mut self) {
        // One prompt at a time: a second press while Windows is asking does nothing.
        if self.busy || self.hello_waiting || self.passkey_waiting {
            return;
        }
        let Some(shown) = &self.shared else { return };
        self.screen = Screen::ContinueAs(None);
        self.hello_waiting = true;
        self.source.begin_continue_as(shown);
        self.pump();
    }

    /// "Sign in with another device", "Ask again" and "Get a new code".
    pub fn ask_other_device(&mut self) {
        if !self.in_app_doors() {
            // Approving this PC from another device is the web's here: the door stays, and opens that page.
            self.open_recovery_page_from_any();
            return;
        }
        if self.step_running() || self.passkey_waiting {
            return;
        }
        if matches!(self.screen, Screen::Phrase | Screen::NoPhrase) {
            // Asked from the twelve words: the other device hands its keys to the session that is waiting
            // here, so that session is KEPT (no discard). The words typed so far are forgotten.
            self.words_behind = true;
            for word in &mut self.words {
                word.clear();
            }
            self.phrase_problem = None;
            self.pictured = None;
        } else if !(self.words_behind && matches!(self.screen, Screen::Device { .. })) {
            self.words_behind = false;
            self.drop_waits();
        } else {
            // "Get a new code" on a request asked from the words: the old request closes, the session stays.
            self.source.cancel_device_request();
            self.request = None;
            self.reconnecting = false;
            if let Some(copy) = self.code_copy.take() {
                copy.clear_now();
            }
        }
        self.seconds_left = 0;
        self.screen = Screen::Device { expired: false };
        self.source.begin_device_request();
        self.pump();
    }

    /// Take every answer the engine has ready. `true`: at least one arrived.
    pub fn pump(&mut self) -> bool {
        let mut any = false;
        while let Some(event) = self.source.poll() {
            self.apply(event);
            any = true;
        }
        any
    }

    /// The session's gate moved (or is seen for the first time): the window's screen follows it. `true`: the
    /// screen changed. Nothing here discards a session: the gate is the session's own word.
    ///
    /// - It ARRIVES at "signed in, no key on this computer" (a sign-in that just finished, or a start with such
    ///   a session): the twelve words come in front (DW-A23), and what was typed before is forgotten. Only on
    ///   arrival: while the gate holds, the person may go back to the form (which asks the engine to end that
    ///   session), and the words are not put in front again.
    /// - It LEAVES for signed out while a screen that needs the session is up (the words, the device request
    ///   asked from them, the vault password): the form, with nothing of the step left.
    /// - It leaves for any other state (open, locked, no plan): the steps are over; the window starts from the
    ///   form the next time it shows.
    ///
    /// Sign-up's screens keep their place, but for the last one ("Your account is ready"): once the account made here
    /// is signed out it leads nowhere, so the form comes back.
    ///
    /// The first gate seen moves nothing but the words (a window that opens signed out is already on its form).
    pub fn follow_gate(&mut self, gate: GateState) -> bool {
        let before = self.gate_seen.replace(gate);
        if before == Some(gate) {
            return false;
        }
        if gate != GateState::SignedOut {
            self.remember_email();
        } else {
            // Nobody is signed in here (any more): another Beebeeb app may be.
            self.source.look_for_shared();
        }
        if matches!(self.screen, Screen::Create(_)) {
            // "Your account is ready" is over when its session signed out: Continue would open nothing. A sign-up
            // still under way is not the gate's, and the first gate a window sees is no sign-out.
            let over = before.is_some() && gate == GateState::SignedOut && self.leave_ready();
            if over {
                self.focus = Some(PASSWORD_KEY);
            }
            return over;
        }
        match gate {
            GateState::NeedsRecoveryPhrase => {
                if matches!(self.screen, Screen::Phrase | Screen::NoPhrase) || self.words_behind {
                    return false;
                }
                self.forget_steps();
                self.proceed(NextAfterSignIn::RecoveryPhrase);
                true
            }
            _ if before.is_none() => false,
            GateState::SignedOut => {
                let needs_session = matches!(self.screen, Screen::Phrase | Screen::NoPhrase | Screen::UnlockVault)
                    || (self.words_behind && matches!(self.screen, Screen::Device { .. }));
                if !needs_session {
                    return false;
                }
                self.forget_steps();
                self.screen = Screen::SignIn;
                self.focus = Some(EMAIL_KEY);
                true
            }
            // DW-A08 is seen over the gate the approval opened; "Open Drive" leaves it.
            // The gate opens before the answer reaches the window, so a request still waiting is held too.
            GateState::Ready | GateState::FirstRun if self.holds_open_gate() => false,
            _ => {
                let changed = self.screen != Screen::SignIn;
                self.forget_steps();
                self.screen = Screen::SignIn;
                changed
            }
        }
    }

    /// The address in the form is a session's, or an earlier showing's: from now on sign-up does not start with it.
    fn remember_email(&mut self) {
        self.remembered = self.email.text.trim().to_string();
    }

    /// Every wait and every typed secret of the steps is forgotten, WITHOUT telling the engine to discard
    /// anything: the session's gate moved by itself. The email stays.
    fn forget_steps(&mut self) {
        if self.hello_waiting {
            self.source.cancel_hello();
            self.hello_waiting = false;
        }
        // The gate moved by itself, most often by this very passkey: the source is not told that the person left, since
        // it would undo the sign-in. An answer that still comes finds no wait and is dropped (`apply_step`).
        self.passkey_waiting = false;
        if matches!(self.screen, Screen::Device { .. }) {
            self.source.cancel_device_request();
        }
        self.request = None;
        self.reconnecting = false;
        if let Some(copy) = self.code_copy.take() {
            copy.clear_now();
        }
        self.words_behind = false;
        self.busy = false;
        self.verifying = false;
        self.restoring = false;
        self.unlocking = false;
        self.recovering = false;
        self.setting = false;
        self.problem = None;
        self.code_problem = None;
        self.phrase_problem = None;
        self.unlock_problem = None;
        self.set_problem = None;
        self.deleted = false;
        self.pictured = None;
        self.password.clear();
        self.confirm.clear();
        self.code.clear();
        self.backup_code.clear();
        for word in &mut self.words {
            word.clear();
        }
    }

    /// Hand the focus this change asked for to Rune.
    fn settle(&mut self, tx: &mut Tx) {
        if let Some(key) = self.focus.take() {
            tx.focus(key, tx.focus_visible());
        }
    }

    /// Ctrl+C on the screen with the code (DW-A07): the code goes to the clipboard, kept out
    /// of clipboard histories, and is cleared when the code expires or the screen is left.
    fn copy_code(&mut self, tx: &mut Tx) -> bool {
        if self.screen != (Screen::Device { expired: false }) {
            return false;
        }
        let Some(request) = &self.request else { return false };
        let life = Duration::from_secs(u64::from(self.seconds_left.max(1)));
        self.code_copy = Some(tx.copy_secret(request.code.clone(), life));
        true
    }

    fn apply(&mut self, event: SignInEvent) {
        let waiting_for_device = self.screen == Screen::Device { expired: false };
        match event {
            // An answer nobody is waiting for (a screen already left, a request already closed)
            // changes nothing: each arm below names the wait it answers.
            SignInEvent::SignedIn(Ok(next)) if self.busy => {
                self.busy = false;
                self.failures = 0;
                self.problem = None;
                // The password did its work: it does not stay in memory behind the next screens.
                self.password.clear();
                self.proceed(next);
            }
            SignInEvent::SignedIn(Err(problem)) if self.busy => {
                self.busy = false;
                if problem == SignInProblem::Invalid {
                    self.failures = self.failures.saturating_add(1);
                }
                // The lock is invisible on the wire: after the fifth wrong try here, explain it.
                self.problem = Some(
                    if problem == SignInProblem::Invalid && self.failures >= LOCK_HINT_AFTER {
                        SignInProblem::LockedHint
                    } else {
                        problem
                    },
                );
                // "The field with the problem keeps focus" (DW-A18 to DW-A22). The button that was
                // pressed took no focus while it ran, so focus is put back: in the password
                // field, where Enter tries again (offline too: a press re-checks the connection).
                self.focus = Some(PASSWORD_KEY);
            }
            SignInEvent::AccountDeleted if self.busy => {
                // Said plainly, once, under the field whose password was right (DW-A63). The
                // form stays as it is: Sign in tries again.
                self.busy = false;
                self.problem = None;
                self.deleted = true;
                self.focus = Some(PASSWORD_KEY);
            }
            SignInEvent::RetryAfter { seconds } => {
                if let Some(SignInProblem::RateLimited { .. }) = self.problem {
                    // The wait is over: the message goes and Sign in works again (DW-A21).
                    self.problem = (seconds > 0).then_some(SignInProblem::RateLimited { seconds });
                }
            }
            SignInEvent::Hello(outcome) if self.lock_hello_waiting() => self.lock_hello_answered(outcome),
            SignInEvent::ScreenPassword(outcome) if self.unlocking => self.lock_screen_password_answered(outcome),
            SignInEvent::ScreenWaitLeft { seconds } => self.lock_wait_left(seconds),
            SignInEvent::Hello(outcome) if self.hello_waiting && self.screen == Screen::ContinueAs(None) => {
                self.hello_waiting = false;
                match outcome {
                    HelloOutcome::Succeeded(next) => self.proceed(next),
                    // No prompt at all is not "you cancelled": the frame that says nothing was signed in.
                    HelloOutcome::NotRecognized | HelloOutcome::Unavailable => {
                        self.screen = Screen::ContinueAs(Some(HelloFailure::NotRecognized));
                        // "Focus returns to Try again" (DW-A05).
                        self.focus = Some(FIRST_BUTTON_KEY);
                    }
                    HelloOutcome::Cancelled | HelloOutcome::UsePassword => {
                        self.screen = Screen::ContinueAs(Some(HelloFailure::Cancelled));
                        self.focus = Some(FIRST_BUTTON_KEY);
                    }
                    HelloOutcome::Refused(title) => {
                        self.screen = Screen::ContinueAs(Some(HelloFailure::Refused(title)));
                        self.focus = Some(FIRST_BUTTON_KEY);
                    }
                }
            }
            SignInEvent::DeviceRequested(Ok(request)) if waiting_for_device && self.request.is_none() => {
                self.seconds_left = request.seconds_left;
                self.request = Some(request);
            }
            SignInEvent::DeviceRequested(Err(_))
                if waiting_for_device && self.request.is_none() && self.words_behind =>
            {
                // Asked from the twelve words: back to them, with the session, and said there.
                self.back_to_the_words();
                self.phrase_problem = Some(PhraseProblem::Other);
            }
            SignInEvent::DeviceRequested(Err(problem)) if waiting_for_device && self.request.is_none() => {
                self.drop_waits();
                self.problem = Some(problem);
                self.screen = Screen::SignIn;
            }
            // Leaving a step did not end its session: the gate is read as new, so the screen it asks for
            // (the twelve words) comes back in front on this poll. Back tries the sign-out again.
            SignInEvent::StillSignedIn => self.gate_seen = None,
            SignInEvent::DeviceTick { seconds_left } if waiting_for_device => self.seconds_left = seconds_left,
            SignInEvent::DeviceConnection { connected } if waiting_for_device => self.reconnecting = !connected,
            SignInEvent::Device(status) if waiting_for_device => {
                self.reconnecting = false;
                match status {
                    DeviceStatus::Approved { by } => {
                        // The other device signed this one in: a password typed in the form before is not needed.
                        self.password.clear();
                        self.screen = Screen::Approved { by };
                        // "Focus moves to the heading" (DW-A08).
                        self.focus = Some(TITLE_KEY);
                    }
                    DeviceStatus::KeysNotReceived { .. } => {
                        self.screen = Screen::KeysNotReceived;
                        self.focus = Some(TITLE_KEY);
                    }
                    DeviceStatus::OtherAccount => {
                        self.screen = Screen::NotSignedIn { other_account: true };
                        self.focus = Some(TITLE_KEY);
                    }
                    DeviceStatus::NotSignedIn => {
                        self.screen = Screen::NotSignedIn { other_account: false };
                        self.focus = Some(TITLE_KEY);
                    }
                    DeviceStatus::Denied { by } => self.screen = Screen::Denied { by },
                    DeviceStatus::Expired => {
                        self.lost = false;
                        self.seconds_left = 0;
                        self.screen = Screen::Device { expired: true };
                    }
                    DeviceStatus::Lost => {
                        self.lost = true;
                        self.seconds_left = 0;
                        self.screen = Screen::Device { expired: true };
                    }
                }
                // The request is over either way: its code is spent, here and on the clipboard.
                if let Some(copy) = self.code_copy.take() {
                    copy.clear_now();
                }
            }
            SignInEvent::SignUp(event) => self.apply_sign_up(event),
            // The steps after the password (`steps.rs`), or an answer of a screen already left.
            other => self.apply_step(other),
        }
    }
}

fn ui(s: &mut State) -> Option<&mut Ui> {
    s.signin.as_mut()
}

/// A control's handler (`El::on_press_tx`): `f` on the sign-in state, then the engine's ready
/// answers, then the focus the change asked for.
pub fn act(f: fn(&mut Ui)) -> impl Fn(&mut State, &mut Tx) + 'static {
    move |s: &mut State, tx: &mut Tx| {
        if let Some(ui) = ui(s) {
            ui.pictured = None;
            f(ui);
            ui.pump();
            ui.settle(tx);
        }
    }
}

/// The state a signed-out window starts from, until the engine lane passes the real source:
/// the fixture with no other Beebeeb app signed in, so no person's name is ever invented.
pub fn start() -> Option<Ui> {
    Some(Ui::new(Box::new(FixtureSignInSource::new(Script {
        shared_session: false,
        // A build that ships shows no sample account: sign-up opens on the fixture in a development build only.
        sign_up: create_source::SignUpScript {
            available: crate::shell::instance::DEV_BUILD,
            ..Default::default()
        },
        ..Script::default()
    }))))
}

/// The registry's line for `FrameGroup::SignIn`: the whole first-run window.
pub fn frame(s: &State, cx: &mut Cx<State>) -> El {
    let name = s.identity.product_name();
    match &s.signin {
        Some(ui) => view(ui, name, s.global.update.as_ref(), cx),
        None => view::closed(name, cx),
    }
}

/// The engine's answers that arrive between presses (a tick, the other device's answer, a
/// sign-in that took a second). `true`: the view must run again. For `shell::host::poll`.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let gate = s.shell.app.gate();
    let Some(ui) = ui(s) else { return false };
    let mut changed = ui.pump();
    changed |= ui.follow_gate(gate);
    let hold = ui.holds_open_gate();
    changed |= ui.follow_lock(gate == GateState::Locked);
    changed |= ui.follow_shared();
    changed |= ui.source.follow_trial();
    // A focus that came before the first poll followed the lock: the prompt starts now (once per lock).
    if std::mem::take(&mut ui.focus_before_first_poll) {
        ui.lock_window_focused();
    }
    ui.settle(tx);
    changed |= s.shell.app.hold_sign_in(hold);
    changed
}

/// The app is quitting (`shell::host::on_quit`): a Windows Hello prompt the lock screen waits for is taken away, and a
/// sign-in of the Continue as page is stopped (a Mac's process ends without dropping the source).
pub fn on_quit(s: &mut State) {
    if let Some(ui) = ui(s) {
        ui.lock_end_hello();
        if std::mem::take(&mut ui.hello_waiting) {
            ui.source.cancel_hello();
            ui.screen = Screen::ContinueAs(Some(HelloFailure::Cancelled));
        }
    }
}

/// The window lost or got focus. Leaving it hides a password that was shown, so the app
/// switcher's picture of the window holds bullets (DW-A02). For `App::on_focus` in the shell.
pub fn on_window_focus(s: &mut State, focused: bool) {
    // DW-0014: "Beebeeb continues here by itself". Back from the browser, the plan is asked for once; no timer.
    if focused && s.shell.app.gate() == GateState::NoPlan {
        s.shell.actions.check_plan_again();
    }
    let signed_out = s.shell.app.gate() == GateState::SignedOut;
    let Some(ui) = ui(s) else { return };
    if focused {
        // Back from another Beebeeb app, where they may have signed in or out. Not behind the Continue as page: the
        // question of the system takes the focus itself, and gives it back.
        if signed_out && matches!(ui.screen, Screen::Welcome | Screen::SignIn) {
            ui.source.look_for_shared();
        }
        // DW-0009: "Windows Hello starts by itself when the window opens". A focus before the first poll waits
        // for the poll to follow the lock; a lock that begins later never starts a prompt by itself.
        if ui.gate_seen.is_none() {
            ui.focus_before_first_poll = true;
        }
        ui.lock_window_focused();
    } else {
        ui.focus_before_first_poll = false;
        if ui.password.is_revealed() {
            ui.password.set_revealed(false);
        }
    }
}

/// Escape goes back where a screen has a back link. Return is Rune's: it presses the screen's
/// default button (Sign in, from either field), and Space presses the focused control.
///
/// Ctrl+C on the screen with the code copies the code (DW-A07).
pub fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(ui) = ui(s) else { return false };
    if ev.key == Key::Escape {
        // Escape goes where the screen's back link goes.
        match ui.screen {
            Screen::Welcome | Screen::SignIn | Screen::Approved { .. } | Screen::PasswordUpdated => return false,
            Screen::Recover => ui.leave_recovery(),
            Screen::NewPassword => ui.recover_with_phrase(),
            Screen::NoPhrase => ui.lost_phrase(false),
            Screen::CannotRecover => ui.cannot_recover(false),
            Screen::Create(_) => ui.create_back(),
            _ => ui.open_sign_in(),
        }
        ui.settle(tx);
        return true;
    }
    if ev.key == Key::Command('c') && !ev.mods.alt && !ev.mods.shift {
        return ui.copy_code(tx);
    }
    false
}

// ---------------------------------------------------------------------------
// Scenes: each board frame, reached through the same calls a person's presses make
// ---------------------------------------------------------------------------

fn fixture(script: Script) -> Ui {
    let mut ui = Ui::new(Box::new(FixtureSignInSource::new(script)));
    // The board draws the form filled in. The fixture's password is fourteen x's, never a real one.
    ui.email.replace_text(board::EMAIL);
    ui.password.replace_text("x".repeat(board::PASSWORD_LEN));
    ui
}

fn failing(problem: SignInProblem) -> Ui {
    let mut ui = fixture(Script {
        sign_in: SignInAnswer::Problem(problem),
        ..Script::default()
    });
    ui.submit();
    ui
}

/// The state of one board frame, by its id. `None`: not a frame of this group (or not built).
pub fn scene(frame: &str) -> Option<Ui> {
    let no_session = || Script {
        shared_session: false,
        ..Script::default()
    };
    let hello = |outcome| {
        let mut ui = fixture(Script {
            hold: outcome == HelloOutcome::Succeeded(NextAfterSignIn::Drive),
            hello: outcome,
            ..Script::default()
        });
        ui.continue_as();
        ui
    };
    let device = |status: Option<DeviceStatus>| {
        let mut ui = fixture(Script {
            device: status,
            ..Script::default()
        });
        ui.ask_other_device();
        ui
    };
    Some(match frame {
        "DW-A01" => fixture(no_session()),
        "DW-A02" => fixture(Script::default()),
        "DW-A03" => {
            let mut ui = fixture(no_session());
            ui.open_sign_in();
            ui
        }
        // The system's Windows Hello prompt is up: no answer yet.
        "DW-A04" => hello(HelloOutcome::Succeeded(NextAfterSignIn::Drive)),
        "DW-A05" => hello(HelloOutcome::NotRecognized),
        "DW-A06" => hello(HelloOutcome::Cancelled),
        "DW-A07" => device(None),
        "DW-A08" => device(Some(DeviceStatus::Approved {
            by: board::OTHER_DEVICE.into(),
        })),
        "DW-A09" => device(Some(DeviceStatus::Denied {
            by: board::OTHER_DEVICE.into(),
        })),
        "DW-A10" => device(Some(DeviceStatus::Expired)),
        "DW-A18" => {
            let mut ui = fixture(Script {
                hold: true,
                ..Script::default()
            });
            ui.submit();
            ui
        }
        "DW-A19" => failing(SignInProblem::Invalid),
        "DW-A20" => failing(SignInProblem::Offline),
        "DW-A21" => failing(SignInProblem::RateLimited { seconds: 30 }),
        "DW-A22" => failing(SignInProblem::LockedHint),
        "DW-A63" => {
            let mut ui = fixture(Script {
                sign_in: SignInAnswer::AccountDeleted,
                ..Script::default()
            });
            ui.submit();
            ui
        }
        // Four digits typed: the fifth box is next.
        "DW-A26" => {
            let mut ui = two_factor(None);
            ui.code.replace_text(&board::TOTP[..4]);
            ui
        }
        "DW-A27" => {
            let mut ui = two_factor(Some(TwoFactorProblem::WrongCode));
            ui.code.replace_text(board::TOTP);
            ui.code_changed();
            ui
        }
        "DW-A28" => {
            let mut ui = two_factor(None);
            ui.switch_code(true);
            ui.backup_code.replace_text(board::BACKUP_CODE);
            ui.pictured = Some(Pictured::BackupCode);
            ui
        }
        // Five words typed: the sixth box holds the keyboard.
        "DW-A23" => {
            let mut ui = phrase(&board::WORDS[..5]);
            ui.pictured = Some(Pictured::Word(5));
            ui
        }
        "DW-A24" => {
            let mut words = board::WORDS;
            words[2] = board::WRONG_WORD;
            let mut ui = phrase(&words);
            ui.restore();
            ui
        }
        "DW-A25" => {
            let mut ui = phrase(&[]);
            ui.lost_phrase(true);
            ui
        }
        // Windows' passkey dialog is up: no answer yet.
        "DW-A29" => {
            let mut ui = fixture(Script {
                hold: true,
                ..no_session()
            });
            ui.open_sign_in();
            ui.use_passkey();
            ui
        }
        "DW-A30" => {
            let mut ui = fixture(no_session());
            ui.open_sign_in();
            ui.use_passkey();
            ui.password.replace_text("x".repeat(board::PASSWORD_LEN));
            ui.pictured = Some(Pictured::VaultPassword);
            ui
        }
        "DW-A45" => {
            let mut ui = fixture(Script::default());
            ui.forgot();
            ui
        }
        "DW-A46" => {
            let mut ui = fixture(Script::default());
            ui.forgot();
            ui.cannot_recover(true);
            ui
        }
        // Eight words typed: the ninth box holds the keyboard.
        "DW-A47" => {
            let mut ui = recovery(&board::WORDS[..8]);
            ui.pictured = Some(Pictured::Word(8));
            ui
        }
        "DW-A48" => {
            let mut words = board::WORDS;
            words[2] = board::WRONG_WORD;
            let mut ui = recovery(&words);
            ui.verify_phrase();
            ui
        }
        "DW-A49" => new_password(),
        "DW-A50" => {
            let mut ui = new_password();
            ui.set_password();
            ui
        }
        id if create::FRAME_IDS.contains(&id) => create::scene(id)?,
        _ => return None,
    })
}

/// Recovery at its first step (DW-A47), with `words` typed.
fn recovery(words: &[&str]) -> Ui {
    let mut ui = fixture(Script::default());
    ui.forgot();
    ui.recover_with_phrase();
    for (i, word) in words.iter().enumerate() {
        ui.words[i].replace_text(*word);
    }
    ui
}

/// The phrase was verified and the new password is typed twice (DW-A49).
fn new_password() -> Ui {
    let mut ui = recovery(&board::WORDS);
    ui.verify_phrase();
    ui.password.replace_text("x".repeat(board::PASSWORD_LEN));
    ui.confirm.replace_text("x".repeat(board::PASSWORD_LEN));
    ui.pictured = Some(Pictured::NewPassword);
    ui
}

/// The password was right and a code is asked for (DW-A26); `problem` is what the code gets.
fn two_factor(problem: Option<TwoFactorProblem>) -> Ui {
    let mut ui = fixture(Script {
        two_factor_problem: problem,
        ..Script::default()
    });
    ui.submit();
    ui
}

/// The password was right and this PC holds no keys (DW-A23), with `words` typed.
fn phrase(words: &[&str]) -> Ui {
    let mut ui = fixture(Script {
        sign_in: SignInAnswer::Next(NextAfterSignIn::RecoveryPhrase),
        ..Script::default()
    });
    ui.submit();
    for (i, word) in words.iter().enumerate() {
        ui.words[i].replace_text(*word);
    }
    ui
}

/// One board frame or scene: its id, and what shows it on a fresh state.
pub type Scene<S> = (&'static str, fn(&mut S));

/// The frames of this group whose scenes live here (`frames::scenes`); DW-A01 to DW-A22 are
/// named in `shell::SCENES`.
pub const FRAMES: &[Scene<State>] = &[
    ("DW-A23", |s| set_scene(s, "DW-A23")),
    ("DW-A24", |s| set_scene(s, "DW-A24")),
    ("DW-A25", |s| set_scene(s, "DW-A25")),
    ("DW-A26", |s| set_scene(s, "DW-A26")),
    ("DW-A27", |s| set_scene(s, "DW-A27")),
    ("DW-A28", |s| set_scene(s, "DW-A28")),
    ("DW-A29", |s| set_scene(s, "DW-A29")),
    ("DW-A30", |s| set_scene(s, "DW-A30")),
    ("DW-A45", |s| set_scene(s, "DW-A45")),
    ("DW-A46", |s| set_scene(s, "DW-A46")),
    ("DW-A47", |s| set_scene(s, "DW-A47")),
    ("DW-A48", |s| set_scene(s, "DW-A48")),
    ("DW-A49", |s| set_scene(s, "DW-A49")),
    ("DW-A50", |s| set_scene(s, "DW-A50")),
    ("DW-A63", |s| set_scene(s, "DW-A63")),
];

/// Put the window in a board frame's state (`shell/mod.rs` `SCENES`): signed out, so the
/// registry draws this group, and the frame's own state.
pub fn set_scene(s: &mut State, frame: &str) {
    host::dispatch(s, Event::Gate(GateState::SignedOut));
    s.signin = scene(frame);
}
