//! `SignInSource`: what the sign-in frames ask of the engine, and the board's fixture.
//!
//! The enum names mirror `src-tauri/src/auth_v2/gate.rs` (`GateState`, `NextAfterSignIn`,
//! `SignInProblem`), so the engine lane implements this trait without translating. The engine
//! works off the UI thread: every `begin_*` call returns at once, and its result arrives later
//! through [`SignInSource::poll`] as a [`SignInEvent`]. The fixture answers on the next `poll`.
//!
//! Secrets cross this trait as `&str` borrowed from a secure `TextEdit` (wiped on drop). An
//! implementation must not log, store or clone them beyond the call.

// The whole contract is written down, also the values and calls of frames that are listed as not
// built in `FRAMES.md`: the engine lane implements against this file.
#![allow(dead_code)]

use std::collections::VecDeque;

pub use beebeeb_engine::app::trial_api::{TrialOffer, TrialStart};

use super::create_source::{PasswordVerdict, SignUpEvent, SignUpScript};

/// `auth_v2::gate::GateState`: which screen the window shows before Files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateState {
    Ready,
    /// DW-A02 / DW-A03.
    SignedOut,
    /// DW-0009: the SCREEN is locked (core's `ScreenLocked`). The key is in memory and sync runs; Windows Hello
    /// opens it.
    Locked,
    /// The vault is closed (core's `VaultClosed`): no key in this app, nothing syncs. The account's password,
    /// proven to the server, opens it (DW-A30's screen, with the lock's words).
    VaultClosed,
    /// DW-A23.
    NeedsRecoveryPhrase,
    /// DW-0014.
    NoPlan,
    KeyStoreUnavailable,
}

/// `auth_v2::gate::NextAfterSignIn`: what follows a sign-in step that succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextAfterSignIn {
    /// The vault is unlocked: the product's own first step (DW-0201).
    Drive,
    /// The vault key is not on this PC: the 12 words, or another device (DW-A23).
    RecoveryPhrase,
    /// A code is needed first (DW-A26 / DW-A28).
    TwoFactor,
    Reauthenticated,
    AccountMismatch,
}

/// `auth_v2::gate::SignInProblem`: the sign-in form's error state (DW-A19 to DW-A22).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInProblem {
    /// DW-A19. One message for a wrong email and a wrong password.
    Invalid,
    /// DW-A22: the fifth wrong try in a row.
    LockedHint,
    /// DW-A20.
    Offline,
    /// A gateway in front of the API said the API is down (502, 503, 504): this PC is online, Beebeeb is not
    /// reachable. Said as that (item 15b), not as "You're offline".
    Unreachable,
    /// DW-A21.
    RateLimited {
        seconds: u32,
    },
    StaleKey,
    Other,
}

/// The account another Beebeeb app on this device is signed in to (the Continue as card).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedSession {
    pub display_name: String,
    pub initials: String,
    pub email: String,
    /// The app that holds the session, as the card names it: "Drive".
    pub held_by: String,
    /// Which account, and which card of that app: a press continues with exactly this one, never with another that
    /// came in its place. Not drawn, not logged.
    pub user_id: String,
    pub stamp: String,
}

/// A device-approval request this PC started (DW-A07).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRequest {
    /// The code the other device types: "K7QM-4WTD". Shown to the person; it is not a credential
    /// by itself (the other device still proves itself), but it never goes into a log.
    pub code: String,
    /// The QR code's dark modules, row by row. It opens the request and does not hold the code.
    pub qr: Vec<Vec<bool>>,
    pub seconds_left: u32,
    /// This PC's name as the other device will see it: "Anna-Laptop".
    pub asking_as: String,
}

/// [`HelloOutcome::Refused`] when Beebeeb did not answer: the page draws this one as a status, not as an alert.
pub const OFFLINE_TITLE: &str = "You're offline";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelloOutcome {
    Succeeded(NextAfterSignIn),
    /// DW-A05.
    NotRecognized,
    /// DW-A06.
    Cancelled,
    /// Added by the lock lane: no prompt could be shown (Windows Hello is not set up, not present, or turned off
    /// on this PC). The lock screen then offers the password.
    Unavailable,
    /// The person chose the prompt's own "Use Password": the lock screen opens its account-password screen.
    UsePassword,
    /// The Continue as page only: they were recognized, and Drive can't go on with that account. What is the matter,
    /// as the page's title says it.
    Refused(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceStatus {
    /// DW-A08. `by` is the approving device's name: "Anna's iPhone".
    Approved { by: String },
    /// DW-A09.
    Denied { by: String },
    /// DW-A10.
    Expired,
    /// DW-A08's error state: the other device approved, and the key payload did not decrypt
    /// here. Nothing was signed in.
    KeysNotReceived { by: String },
    /// Added by lane fx-signin (no board frame: `FRAMES.md`, flagged deviations): the request was lost after its
    /// code was shown: the connection dropped (a new connection is a new code), or Beebeeb ended the request with an
    /// error. Drawn as DW-A10, with its own words. Nothing was signed in.
    Lost,
    /// Added by lane fx-signin: the other device approved an account other than the one this PC holds (its stored
    /// session, or its local files). Nothing was signed in, and no keys were kept.
    OtherAccount,
    /// Added by lane fx-signin: the other device approved, and this PC did not sign in: it moved on while it waited
    /// (a sign-in, a lock or a sign-out here), or it could not store the session. Nothing was signed in.
    NotSignedIn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeKind {
    /// Six digits from the authenticator app (DW-A26).
    Authenticator,
    /// An eight-digit backup code (DW-A28).
    Backup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TwoFactorProblem {
    /// DW-A27.
    WrongCode,
    /// The partial sign-in ran out: back to the password.
    Expired,
    Offline,
    /// A gateway said the API is down (item 15b): see [`SignInProblem::Unreachable`].
    Unreachable,
    RateLimited,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhraseProblem {
    /// DW-A24 / DW-A48. `bad_word`: the first word that is not in the word list, if the engine
    /// can tell (a checksum failure cannot).
    WrongPhrase {
        bad_word: Option<usize>,
    },
    TooManyTries,
    Offline,
    /// A gateway said the API is down (item 15b): see [`SignInProblem::Unreachable`].
    Unreachable,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasskeyOutcome {
    /// DW-A30: the passkey proved the person; the vault still needs the password here.
    NeedsPassword,
    Succeeded(NextAfterSignIn),
    Cancelled,
    Unavailable,
}

/// Why the recovery's new password did not end signed in (DW-A49). The engine's set-password step answers from three
/// places: before anything is sent (the minimum, the breach check), at the registration (the recovery stays held and
/// the password can be tried again) and at the last request (the recovery is over whatever the answer, and the password
/// may have changed). The window cannot tell the last two apart for a wait, an outage or a refusal it cannot read, so
/// their words are true for both: try again, and a password that was set already works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewPasswordProblem {
    /// Shorter than the account's minimum. Nothing was sent; the words stay verified.
    TooShort,
    /// In a list of leaked passwords. Nothing was changed; the words stay verified.
    Breached,
    /// No answer from Beebeeb (or the breach check could not be made).
    Offline,
    /// Too many tries: the server's wait. No countdown runs for it.
    RateLimited {
        seconds: u32,
    },
    /// This recovery is over: it was left, the server ended it, or the session here moved. A password that was set
    /// works; otherwise the recovery starts again from the words.
    Ended,
    /// The password WAS changed, and nothing was signed in here: the account asks for a normal sign-in with it
    /// (two-factor). Not a failure: the window shows the password updated and the way to sign in.
    SignInRequired,
    Other,
}

/// What the strength meter under a new password shows (`.kit-strength`): how many of its four
/// bars are lit and the engine's words for it ("Strong."). The rules are the engine's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordStrength {
    /// 1 to 4.
    pub bars: u8,
    pub words: String,
}

/// What a `begin_*` call answers with, later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInEvent {
    SignedIn(Result<NextAfterSignIn, SignInProblem>),
    /// The password was proven and the account turned out to be deleted (DW-A63). Never sent
    /// before the password is proven (`gate.rs`: the form must not say an account existed).
    AccountDeleted,
    Hello(HelloOutcome),
    DeviceRequested(Result<DeviceRequest, SignInProblem>),
    /// One second passed on a waiting request.
    DeviceTick {
        seconds_left: u32,
    },
    Device(DeviceStatus),
    /// The waiting request's socket dropped (`false`) or is back (`true`). The countdown goes
    /// on either way; the request is lost only when the code expires (DW-A07).
    DeviceConnection {
        connected: bool,
    },
    /// The wait after `SignInProblem::RateLimited`, once a second; `0` when it is over (DW-A21).
    RetryAfter {
        seconds: u32,
    },
    TwoFactor(Result<NextAfterSignIn, TwoFactorProblem>),
    PhraseRestored(Result<NextAfterSignIn, PhraseProblem>),
    Passkey(PasskeyOutcome),
    VaultUnlocked(Result<NextAfterSignIn, SignInProblem>),
    /// The screen lock's password path answered (`begin_screen_password`).
    ScreenPassword(ScreenPasswordOutcome),
    /// The wait after a wrong try or a refusal to try, once a second; `0` when it is over.
    ScreenWaitLeft {
        seconds: u32,
    },
    /// Recovery, step 1 (DW-A47): the phrase re-derived this account's key.
    RecoveryPhraseVerified(Result<(), PhraseProblem>),
    /// Recovery, last step (DW-A49).
    PasswordSet(Result<(), NewPasswordProblem>),
    /// Added by lane signin-create: an answer of sign-up (DW-A31 to DW-A44).
    SignUp(SignUpEvent),
    /// Added by lane bind-signin: the person left a step (`discard_partial_sign_in`) and the session that step
    /// belonged to could NOT be ended: this computer is still signed in. The window shows the screen the
    /// session's gate asks for again, never a form that can only refuse.
    StillSignedIn,
}

/// What the engine's screen-lock password path answered (`Engine::unlock_screen_with_password`), with the two
/// answers that are not its own: the press could not be checked, and the press was overtaken. Waits are the
/// engine's, in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenPasswordOutcome {
    /// Accepted: the engine opened the lock, and the gate says so.
    Opened,
    Wrong {
        wait_ms: u64,
    },
    Wait {
        wait_ms: u64,
    },
    ServerLimit {
        wait_ms: Option<u64>,
    },
    LocalCheckOff,
    OfflineNoRecord,
    /// A gateway in front of the API said the API is down: nothing was checked or counted, the screen stays locked
    /// (item 15b: said as "Beebeeb can't be reached", not as a failed check).
    ServerDown,
    /// The account must sign in again to finish its upgrade: the vault level's password screen follows.
    AccountUpgradeNeeded,
    /// The server ended the session: the vault is closed and its password screen follows.
    SessionEnded,
    /// The check could not run (nothing was counted, nothing opened).
    Failed,
    /// The session or the lock moved while the check ran: nothing opened, nothing is said.
    Overtaken,
}

/// What the no-plan screen knows of the free trial. The default knows nothing: the screen without an offer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Trial {
    /// `None`: not asked, or no answer yet.
    pub offer: Option<TrialOffer>,
    /// A start is out.
    pub starting: bool,
    /// How the last start was refused.
    pub refused: Option<TrialStart>,
}

pub trait SignInSource {
    fn gate(&self) -> GateState;
    /// The gate screens' "Try again" and "Check again" (w16-gates): read the gate once more and publish it, so
    /// `gate()` follows the credential store and the plan check. Never the start path. The default asks nothing.
    fn recheck_gate(&mut self) {}
    /// What is known of the free trial. Read while drawing, so it never waits.
    fn trial(&self) -> Trial {
        Trial::default()
    }
    /// Engine: `start_trial`, off the window's thread: `trial` follows. The default starts nothing.
    fn start_trial(&mut self) {}
    /// On every poll: while the gate is `NoPlan`, asks once whether a trial is offered (and again after
    /// `recheck_gate`), off the window's thread. `true`: `trial` changed since the last poll.
    fn follow_trial(&mut self) -> bool {
        false
    }
    /// The key store kept something at a sign-out: Try again finishes it. Read while drawing, so it never waits.
    fn sign_out_unfinished(&self) -> bool {
        false
    }
    /// The no-plan screen's "Sign out": the existing sign-out of this app (the engine's `sign_out_for`), with the
    /// gate closed. The window follows the engine's gate when it ends. The default does nothing.
    fn sign_out_from_gate(&mut self) {}
    /// [`Self::sign_out_from_gate`] after the person chose "Discard and sign out": an open editor's unsaved changes
    /// are dropped with the session. The default is the plain sign-out.
    fn sign_out_from_gate_discarding_unsaved(&mut self) {
        self.sign_out_from_gate()
    }
    /// `None`: no other Beebeeb app is signed in here, or Windows Hello is not set up (DW-A03). What the last look
    /// found: read on every poll, so it never waits.
    fn shared_session(&self) -> Option<SharedSession>;
    /// Look for the account of another Beebeeb app again, off the window's thread: `shared_session` follows. The
    /// default looks nowhere.
    fn look_for_shared(&mut self) {}
    /// Engine: `auth_v2::sign_in` (OPAQUE login + vault unlock).
    fn begin_sign_in(&mut self, email: &str, password: &str);
    /// Engine: Windows Hello (`UserConsentVerifier`), then the shared credential store entry.
    fn begin_hello(&mut self);
    /// The Continue as page: ask the person, then sign in with the account of `shown`, the card they pressed. The
    /// answer is a `Hello` event, as the lock screen's; `cancel_hello` ends it. The default asks the plain prompt.
    fn begin_continue_as(&mut self, shown: &SharedSession) {
        let _ = shown;
        self.begin_hello();
    }
    /// The person left while the Windows Hello prompt was up: dismiss it. No `Hello` event of
    /// that attempt may arrive after this call.
    fn cancel_hello(&mut self);
    /// Engine: `auth_v2::device_request_start`; ticks and the outcome follow as events.
    fn begin_device_request(&mut self);
    /// Engine: `auth_v2::device_request_cancel`. No event of that request may arrive after this call.
    fn cancel_device_request(&mut self);
    /// Engine: `auth_v2::verify_two_factor`.
    fn begin_two_factor(&mut self, code: &str, kind: CodeKind);
    /// Engine: `auth_v2::unlock_with_recovery_phrase`.
    fn begin_restore(&mut self, words: &[&str]);
    /// `false` (the default): the doors that need another sign-in on this account to approve this PC, and the
    /// in-app recovery with the 12 words, are not available here: they are not drawn, and "Trouble signing in?"
    /// opens the web's recovery page. A source that binds `begin_device_request` and `begin_recovery_verify`
    /// says `true`.
    fn in_app_doors_available(&self) -> bool {
        false
    }
    /// `false` (the default): sign-in with a passkey is not available here, and the "Use a
    /// passkey" door is not drawn. A source that binds `begin_passkey` says `true`.
    fn passkey_available(&self) -> bool {
        false
    }
    /// Engine: the system passkey prompt (WebAuthn), then `auth_v2::passkey_sign_in`.
    fn begin_passkey(&mut self);
    /// Engine: `auth_v2::unlock_vault` with the password, after a passkey.
    fn begin_unlock(&mut self, password: &str);
    /// The SCREEN lock's password (a locked screen whose Windows Hello cannot answer): counted tries and the
    /// server's proof that makes no session (`Engine::unlock_screen_with_password`); the answer is
    /// `SignInEvent::ScreenPassword`. The default does nothing: a source that can show a locked screen binds it.
    fn begin_screen_password(&mut self, _password: &str) {}
    /// Engine: `auth_v2::recovery_verify_phrase`.
    fn begin_recovery_verify(&mut self, email: &str, words: &[&str]);
    /// Engine: `auth_v2::recovery_set_password`.
    fn begin_set_password(&mut self, password: &str);
    /// The next finished answer, if any.
    fn poll(&mut self) -> Option<SignInEvent>;
    /// Added by lane f-signin-rest (a default, so an implementation written before it compiles):
    /// the person went back from a step after the password (the code, the twelve words, the
    /// vault password) or from the recovery's screens (the words, the new password). The partial
    /// session is discarded (`auth_v2`: drop the partial token), a recovery the engine holds (the
    /// derived key, the recovery token) is forgotten, and no `TwoFactor`, `PhraseRestored`,
    /// `VaultUnlocked`, `RecoveryPhraseVerified` or `PasswordSet` event of it may arrive after this
    /// call.
    fn discard_partial_sign_in(&mut self) {}
    /// Added by lane f-signin-rest (a default): how strong a password being chosen is, by the
    /// same rules as sign-up (DW-A49). Local and at once (it runs on every keystroke); `None`:
    /// no verdict, the meter stays empty.
    fn password_strength(&self, _password: &str) -> Option<PasswordStrength> {
        None
    }
    /// Added by lane f-signin-rest (a default): the person left while Windows' passkey dialog
    /// was up: dismiss it. No `Passkey` event of that attempt may arrive after this call.
    fn cancel_passkey(&mut self) {}
    /// Added by lane bind-acct-d (a default that ignores the address): "Use a passkey" for the address typed in the
    /// form. Beebeeb's passkey sign-in starts from an account's address, so a source that needs it takes it here.
    fn begin_passkey_for(&mut self, _email: &str) {
        self.begin_passkey();
    }

    // ---- Sign-up (DW-A31 to DW-A44), added by lane signin-create. Every method has a default,
    // so a source written before it compiles and has no sign-up: `sign_up_available` is then
    // `false`, the window never opens these screens, and none of the other calls is made. ----

    /// `false`: this source cannot create an account. "Create an account" then stays the
    /// shell's (`Intent::CreateAccount`), as before these screens existed.
    fn sign_up_available(&self) -> bool {
        false
    }
    /// The web page the server names for creating an account, once it refused sign-up from this app
    /// (`SendProblem::WebOnly`). `None`: it named none.
    fn sign_up_web_address(&self) -> Option<String> {
        None
    }
    /// Engine: send the email code, the first one and every new one (the old one stops
    /// working). Answers `SignUp(CodeSent)`; `SignUp(ResendTick)` follows once a second.
    fn begin_sign_up_code(&mut self, _email: &str) {}
    /// Engine: check the code from the email. Answers `SignUp(Verified)`.
    fn begin_sign_up_verify(&mut self, _code: &str) {}
    /// How strong a password being chosen is (core's evaluator). Local and at once: it runs
    /// on every keystroke. `None`: no verdict, and nobody continues.
    fn sign_up_password(&self, _password: &str) -> Option<PasswordVerdict> {
        None
    }
    /// Engine: the breach check (k-anonymity: only a hash prefix leaves this PC). Answers
    /// `SignUp(PasswordChecked)`. On `Ok` the engine keeps the password, zeroizing, for the
    /// account it will create; the window forgets it.
    fn begin_sign_up_password(&mut self, _password: &str) {}
    /// The master key, lent for one draw or one copy: `show` is called once with the
    /// twelve words while the engine holds them, and not at all otherwise. The words are the
    /// engine's (generated by core on this device, zeroizing); a caller keeps none of them.
    fn with_sign_up_phrase(&self, _show: &mut dyn FnMut(&[&str])) {}
    /// The person left the screen that shows the phrase (DW-A39).
    fn sign_up_phrase_left(&mut self) {}
    /// Engine: record in core that the phrase was saved (the box on DW-A39 was ticked and Continue pressed).
    /// Answers `SignUp(PhraseSaved)`.
    fn begin_sign_up_phrase_saved(&mut self) {}
    /// The computer's name, as Windows Settings has it: the device name's first value.
    fn sign_up_device_name(&self) -> String {
        String::new()
    }
    /// Engine: register the account and this device. Answers `SignUp(Created)`.
    fn begin_sign_up_create(&mut self, _device_name: &str) {}
    /// The person left sign-up: the engine forgets the password and the phrase it held. No
    /// `SignUp` event of that attempt may arrive after this call.
    fn cancel_sign_up(&mut self) {}
}

// ---------------------------------------------------------------------------
// The board's fixture
// ---------------------------------------------------------------------------

/// The board's sample values, in one place.
pub mod board {
    pub const NAME: &str = "Anna Visser";
    pub const INITIALS: &str = "AV";
    pub const EMAIL: &str = "anna@northwind.studio";
    pub const HELD_BY: &str = "Drive";
    pub const DEVICE: &str = "Anna-Laptop";
    pub const OTHER_DEVICE: &str = "Anna's iPhone";
    pub const CODE: &str = "K7QM-4WTD";
    pub const SECONDS_LEFT: u32 = 4 * 60 + 12;
    /// The length of the password the board draws (14 bullets). The fixture never holds a real one.
    pub const PASSWORD_LEN: usize = 14;
    pub const WORDS: [&str; 12] = [
        "harbor", "maple", "quiet", "lantern", "orbit", "copper", "meadow", "ribbon", "atlas", "velvet", "thunder",
        "pebble",
    ];
    /// DW-A24's third word.
    pub const WRONG_WORD: &str = "quite";
    pub const TOTP: &str = "482019";
    pub const BACKUP_CODE: &str = "48201395";
}

/// What the fixture answers to each call. A test (or a scene) sets the answers it wants.
#[derive(Debug, Clone)]
pub struct Script {
    pub gate: GateState,
    pub shared_session: bool,
    pub sign_in: SignInAnswer,
    pub hello: HelloOutcome,
    /// What the screen lock's password path answers.
    pub screen_password: ScreenPasswordOutcome,
    pub device: Option<DeviceStatus>,
    pub passkey: PasskeyOutcome,
    /// Whether the source offers sign-in with a passkey (the door is drawn only then).
    pub passkey_available: bool,
    /// Whether the source offers the in-app doors (approval from another device, recovery with the 12 words).
    pub in_app_doors: bool,
    /// What a two-factor code gets instead of the check against the board's code (DW-A27 draws
    /// the board's own six digits as the wrong ones).
    pub two_factor_problem: Option<TwoFactorProblem>,
    /// `true`: answers wait until [`FixtureSignInSource::release`] (the board's in-flight frames).
    pub hold: bool,
    /// Sign-up's answers (lane signin-create).
    pub sign_up: SignUpScript,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInAnswer {
    Next(NextAfterSignIn),
    Problem(SignInProblem),
    AccountDeleted,
}

impl Default for Script {
    fn default() -> Self {
        Script {
            gate: GateState::SignedOut,
            shared_session: true,
            sign_in: SignInAnswer::Next(NextAfterSignIn::TwoFactor),
            hello: HelloOutcome::Succeeded(NextAfterSignIn::Drive),
            screen_password: ScreenPasswordOutcome::Opened,
            device: None,
            passkey: PasskeyOutcome::NeedsPassword,
            passkey_available: true,
            in_app_doors: true,
            two_factor_problem: None,
            hold: false,
            sign_up: SignUpScript::default(),
        }
    }
}

/// The fixture: the board's account, answering as the board's flow does. No network, no secrets:
/// a password is right when it is [`board::PASSWORD_LEN`] characters long, a phrase when it is
/// the board's twelve words.
#[derive(Default)]
pub struct FixtureSignInSource {
    pub script: Script,
    queue: VecDeque<SignInEvent>,
    /// The calls made, by name: tests assert on them. Never the arguments.
    #[cfg(test)]
    pub calls: std::rc::Rc<std::cell::RefCell<Vec<&'static str>>>,
}

impl FixtureSignInSource {
    pub fn new(script: Script) -> Self {
        FixtureSignInSource {
            script,
            ..Default::default()
        }
    }

    #[cfg(test)]
    fn called(&mut self, name: &'static str) {
        self.calls.borrow_mut().push(name);
    }

    #[cfg(not(test))]
    fn called(&mut self, _name: &'static str) {}

    /// Let held answers through.
    pub fn release(&mut self) {
        self.script.hold = false;
    }

    /// Queue an event as if the engine sent it (a tick, the other device's answer).
    pub fn push(&mut self, event: SignInEvent) {
        self.queue.push_back(event);
    }

    fn after_proof(&self) -> NextAfterSignIn {
        NextAfterSignIn::Drive
    }

    pub fn request() -> DeviceRequest {
        DeviceRequest {
            code: board::CODE.into(),
            qr: super::qr::board_modules(),
            seconds_left: board::SECONDS_LEFT,
            asking_as: board::DEVICE.into(),
        }
    }
}

impl SignInSource for FixtureSignInSource {
    fn gate(&self) -> GateState {
        self.script.gate
    }

    fn shared_session(&self) -> Option<SharedSession> {
        self.script.shared_session.then(|| SharedSession {
            display_name: board::NAME.into(),
            initials: board::INITIALS.into(),
            email: board::EMAIL.into(),
            held_by: board::HELD_BY.into(),
            user_id: "sample-account".into(),
            stamp: "sample-card".into(),
        })
    }

    fn begin_sign_in(&mut self, _email: &str, _password: &str) {
        self.called("sign_in");
        self.queue.push_back(match self.script.sign_in {
            SignInAnswer::Next(next) => SignInEvent::SignedIn(Ok(next)),
            SignInAnswer::Problem(problem) => SignInEvent::SignedIn(Err(problem)),
            SignInAnswer::AccountDeleted => SignInEvent::AccountDeleted,
        });
    }

    fn begin_hello(&mut self) {
        self.called("hello");
        self.queue.push_back(SignInEvent::Hello(self.script.hello.clone()));
    }

    fn cancel_hello(&mut self) {
        self.called("cancel_hello");
        self.queue.retain(|e| !matches!(e, SignInEvent::Hello(_)));
    }

    fn begin_device_request(&mut self) {
        self.called("device_request");
        self.queue.push_back(SignInEvent::DeviceRequested(Ok(Self::request())));
        // The scripted answer is for one request: a new code waits, as a real one does.
        if let Some(status) = self.script.device.take() {
            self.queue.push_back(SignInEvent::Device(status));
        }
    }

    fn cancel_device_request(&mut self) {
        self.called("cancel_device_request");
        self.queue.retain(|e| {
            !matches!(
                e,
                SignInEvent::Device(_)
                    | SignInEvent::DeviceTick { .. }
                    | SignInEvent::DeviceRequested(_)
                    | SignInEvent::DeviceConnection { .. }
            )
        });
    }

    fn begin_two_factor(&mut self, code: &str, kind: CodeKind) {
        self.called("two_factor");
        let right = match kind {
            CodeKind::Authenticator => board::TOTP,
            CodeKind::Backup => board::BACKUP_CODE,
        };
        self.queue
            .push_back(SignInEvent::TwoFactor(match self.script.two_factor_problem {
                Some(problem) => Err(problem),
                None if code == right => Ok(self.after_proof()),
                None => Err(TwoFactorProblem::WrongCode),
            }));
    }

    fn begin_restore(&mut self, words: &[&str]) {
        self.called("restore");
        self.queue.push_back(SignInEvent::PhraseRestored(
            check_phrase(words).map(|()| self.after_proof()),
        ));
    }

    fn passkey_available(&self) -> bool {
        self.script.passkey_available
    }

    fn in_app_doors_available(&self) -> bool {
        self.script.in_app_doors
    }

    fn begin_passkey(&mut self) {
        self.called("passkey");
        self.queue.push_back(SignInEvent::Passkey(self.script.passkey));
    }

    fn begin_unlock(&mut self, password: &str) {
        self.called("unlock");
        self.queue.push_back(SignInEvent::VaultUnlocked(
            if password.chars().count() == board::PASSWORD_LEN {
                Ok(self.after_proof())
            } else {
                Err(SignInProblem::Invalid)
            },
        ));
    }

    fn begin_screen_password(&mut self, _password: &str) {
        self.called("screen_password");
        self.queue
            .push_back(SignInEvent::ScreenPassword(self.script.screen_password));
    }

    fn begin_recovery_verify(&mut self, _email: &str, words: &[&str]) {
        self.called("recovery_verify");
        self.queue
            .push_back(SignInEvent::RecoveryPhraseVerified(check_phrase(words)));
    }

    fn begin_set_password(&mut self, _password: &str) {
        self.called("set_password");
        self.queue.push_back(SignInEvent::PasswordSet(Ok(())));
    }

    fn poll(&mut self) -> Option<SignInEvent> {
        if self.script.hold {
            return None;
        }
        self.queue.pop_front()
    }

    fn discard_partial_sign_in(&mut self) {
        self.called("discard_partial_sign_in");
        self.queue.retain(|e| {
            !matches!(
                e,
                SignInEvent::TwoFactor(_)
                    | SignInEvent::PhraseRestored(_)
                    | SignInEvent::VaultUnlocked(_)
                    | SignInEvent::RecoveryPhraseVerified(_)
                    | SignInEvent::PasswordSet(_)
            )
        });
    }

    fn password_strength(&self, password: &str) -> Option<PasswordStrength> {
        // The board draws one verdict, for its own password: the fixture has no other.
        (password.chars().count() == board::PASSWORD_LEN).then(|| PasswordStrength {
            bars: 4,
            words: "Strong.".into(),
        })
    }

    fn cancel_passkey(&mut self) {
        self.called("cancel_passkey");
        self.queue.retain(|e| !matches!(e, SignInEvent::Passkey(_)));
    }

    fn sign_up_available(&self) -> bool {
        self.script.sign_up.available
    }

    fn begin_sign_up_code(&mut self, _email: &str) {
        self.called("sign_up_code");
        self.queue
            .push_back(SignInEvent::SignUp(self.script.sign_up.code_sent()));
    }

    fn begin_sign_up_verify(&mut self, code: &str) {
        self.called("sign_up_verify");
        self.queue.push_back(SignInEvent::SignUp(SignUpScript::verified(code)));
    }

    fn sign_up_password(&self, password: &str) -> Option<PasswordVerdict> {
        Some(SignUpScript::verdict(password))
    }

    fn begin_sign_up_password(&mut self, _password: &str) {
        self.called("sign_up_password");
        self.queue
            .push_back(SignInEvent::SignUp(self.script.sign_up.password_checked()));
    }

    fn with_sign_up_phrase(&self, show: &mut dyn FnMut(&[&str])) {
        // The board's sample words, and no others.
        show(&board::WORDS);
    }

    fn sign_up_phrase_left(&mut self) {
        self.called("sign_up_phrase_left");
    }

    fn begin_sign_up_phrase_saved(&mut self) {
        self.called("sign_up_phrase_saved");
        self.queue
            .push_back(SignInEvent::SignUp(SignUpEvent::PhraseSaved(true)));
    }

    fn sign_up_device_name(&self) -> String {
        board::DEVICE.into()
    }

    fn begin_sign_up_create(&mut self, _device_name: &str) {
        self.called("sign_up_create");
        if self.script.sign_up.create_answers {
            self.queue.push_back(SignInEvent::SignUp(self.script.sign_up.created()));
        }
    }

    fn cancel_sign_up(&mut self) {
        self.called("cancel_sign_up");
        self.queue.retain(|e| !matches!(e, SignInEvent::SignUp(_)));
    }
}

fn check_phrase(words: &[&str]) -> Result<(), PhraseProblem> {
    if words == board::WORDS {
        return Ok(());
    }
    let bad_word = words
        .iter()
        .zip(board::WORDS)
        .position(|(typed, right)| *typed != right);
    Err(PhraseProblem::WrongPhrase { bad_word })
}
