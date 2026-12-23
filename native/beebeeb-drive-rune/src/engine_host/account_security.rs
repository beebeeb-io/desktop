//! The Security page's own read on the real engine (Settings > Security): the score's steps, when the password was
//! last changed, how many passkeys the account holds and whether an authenticator is on, from Beebeeb's own two
//! answers ([`Engine::account_security`]: `GET /api/v1/account/security-score` and `GET /api/v1/account/security`,
//! asked at the same time).
//!
//! Only what Beebeeb said is shown; a part it did not say stays unsaid ([`values_of`]):
//! - The score counts the steps Beebeeb can say yes or no to: the mailbox is verified, an authenticator is on, the
//!   account holds a passkey. The master key being confirmed and every device being recognized are counted only when
//!   Beebeeb says yes (it says `null` otherwise: not known, never "no", and nothing can confirm a master key from
//!   here). How strong the password is, and whether it is in a leak, are not counted at all: Beebeeb never sees the
//!   password. With a step missing from the answer there is no score, and the page says so.
//! - The password's day is Beebeeb's own, said as "today", "yesterday" or the date; `null` (a password set before
//!   Beebeeb recorded days) stays "not known".
//! - Two-factor is the profile's mark when the Account read has it (read again at once after a change); this read
//!   says it when the profile did not.
//!
//! Read when the Security page opens, every time (what a page under it changed, a passkey or the password, shows when
//! the person comes back), and once more for a new session while the page shows; never from a draw. An answer for
//! another session or account is dropped. A part that failed keeps what was read before; with that stale the page says
//! it could not refresh, with nothing read it says it could not read everything, both with Try again
//! ([`SecurityPart::notice`]). A read that is out longer than [`READ_BOUND`] counts as one that failed.
//!
//! Must not: log a date, a count or a server's words. The one line each answer writes says which parts are known:
//! booleans only.

use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use beebeeb_engine::account::SessionGeneration;
use beebeeb_engine::account_dto::{AccountSecurity, SecurityScore};
use beebeeb_engine::app::account_api::AccountSecurityRead;
use beebeeb_engine::app::settings_api::AccountCallError;
use beebeeb_engine::app::{CredentialStores, Engine};
use beebeeb_engine::signin::gate::GateState;
use chrono::{DateTime, Local, TimeZone};

use super::{log, stamp, Stamp, NOT_ALL_READ, NOT_REFRESHED};
use crate::frames::account::source::{Factor, FactorKind, SecurityFacts};
use crate::frames::account::Pane;

/// How long a read may be out before the page stops waiting for it: the engine bounds each call at 20 s (it answers
/// `Offline` then), so a read still out after this means its worker is stuck, and the page says it could not read, with
/// Try again, never "Loading" for good. A stuck worker's late answer is still taken in when it comes.
const READ_BOUND: Duration = Duration::from_secs(25);

/// What the page draws from one read ([`values_of`]).
#[derive(Debug, PartialEq)]
pub(super) struct Values {
    /// "on 14 Dec 2026" (the row says "Changed ..."). `None`: Beebeeb gave no day.
    pub(super) password_changed: Option<String>,
    pub(super) two_factor: Option<bool>,
    /// How many passkeys the account holds.
    pub(super) passkeys: Option<usize>,
    /// The score's steps. `None`: a step Beebeeb must say yes or no to is missing, so there is no score.
    pub(super) factors: Option<Vec<Factor>>,
}

/// "on 14 Dec 2026" (the frames' date format), in the days of `now`'s zone; `None` when `at` is not a time.
pub(super) fn when_words<Tz: TimeZone>(at: &str, now: DateTime<Tz>) -> Option<String>
where
    Tz::Offset: std::fmt::Display,
{
    let at = DateTime::parse_from_rfc3339(at).ok()?.with_timezone(&now.timezone());
    Some(format!("on {}", at.format("%-d %b %Y")))
}

/// The score's steps, in the order the page lists them (the ones left to do each get a button).
fn steps(email: bool, two_factor: bool, passkeys: usize, master_key: bool, devices: bool) -> Vec<Factor> {
    let step = |kind, done, says: &str| Factor {
        kind,
        done,
        says: says.to_string(),
    };
    let mut steps = vec![
        step(
            FactorKind::EmailVerified,
            email,
            if email { "Email verified" } else { "Verify your email" },
        ),
        step(
            FactorKind::TwoFactor,
            two_factor,
            if two_factor {
                "Authenticator app"
            } else {
                "Add a second factor"
            },
        ),
    ];
    // Counted only when Beebeeb says yes: it says nothing else (`null`), and "no" is never its word.
    if master_key {
        steps.push(step(FactorKind::RecoveryPhraseSaved, true, "Confirmed"));
    }
    steps.push(match passkeys {
        0 => step(FactorKind::Passkeys, false, "Add a passkey"),
        1 => step(FactorKind::Passkeys, true, "1 passkey"),
        n => step(FactorKind::Passkeys, true, &format!("{n} passkeys")),
    });
    if devices {
        steps.push(step(FactorKind::Sessions, true, "Every device is recognized"));
    }
    steps
}

/// What the page draws, from what Beebeeb answered. `profile_two_factor`: the Account read's mark, which wins for
/// two-factor when it has one. Nothing is made up: a part Beebeeb did not say is `None`.
pub(super) fn values_of<Tz: TimeZone>(
    security: Option<&AccountSecurity>,
    score: Option<&SecurityScore>,
    profile_two_factor: Option<bool>,
    now: DateTime<Tz>,
) -> Values
where
    Tz::Offset: std::fmt::Display,
{
    let honest = score.and_then(|score| score.honest.as_ref());
    let held_two_factor = security.and_then(|read| read.two_factor.as_ref());
    let two_factor = profile_two_factor
        .or(honest.and_then(|honest| honest.totp_enabled))
        .or(held_two_factor.and_then(|held| held.totp));
    let passkeys = honest
        .and_then(|honest| honest.passkey_count)
        .or(held_two_factor.and_then(|held| held.passkeys))
        .and_then(|count| usize::try_from(count).ok());
    // The one step the released score still says plainly: the mailbox (`users.email_verified`).
    let email = score
        .and_then(|score| score.factors.iter().find(|factor| factor.key == "email_verified"))
        .map(|factor| factor.satisfied);
    let master_key = honest.is_some_and(|honest| honest.phrase_saved == Some(true));
    let devices = honest.is_some_and(|honest| honest.all_devices_recognized == Some(true));
    Values {
        password_changed: security
            .and_then(|read| read.password_changed_at.as_deref())
            .and_then(|at| when_words(at, now)),
        two_factor,
        passkeys,
        factors: match (email, two_factor, passkeys) {
            (Some(email), Some(two_factor), Some(passkeys)) => {
                Some(steps(email, two_factor, passkeys, master_key, devices))
            }
            _ => None,
        },
    }
}

/// The line a read leaves in the log: which parts are known, and nothing else (booleans).
fn read_line(whole: bool, score: bool, said: &Values) -> String {
    format!(
        "security: read whole={whole} score={score} steps={} password_changed={} passkeys={} two_factor={}",
        said.factors.is_some(),
        said.password_changed.is_some(),
        said.passkeys.is_some(),
        said.two_factor.is_some(),
    )
}

struct Answer {
    number: u64,
    made_for: Option<Stamp>,
    result: Result<AccountSecurityRead, AccountCallError>,
}

/// What was read for one session of one account: each part is the last answer that was whole for it.
struct Held {
    stamp: Stamp,
    security: Option<AccountSecurity>,
    score: Option<SecurityScore>,
}

pub(super) struct SecurityPart<C: CredentialStores> {
    engine: Arc<Engine<C>>,
    held: Option<Held>,
    reads: u64,
    reading: Option<u64>,
    /// When the read that is out was sent ([`READ_BOUND`]).
    started: Option<Instant>,
    /// The session the last read did not answer in full for (a part failed, or the call did).
    failed_for: Option<SessionGeneration>,
    /// The last failure was Beebeeb out of reach.
    offline: bool,
    /// The last read, or a part of it, got no answer from Beebeeb: asked again once it was reached (`ask_again`).
    unreached: bool,
    /// The session the last read was asked for.
    asked_for: Option<SessionGeneration>,
    /// The session whose read found no session to ask under, and was asked again once for it.
    retried_for: Option<SessionGeneration>,
    /// The Security page is on screen.
    showing: bool,
    tx: mpsc::Sender<Answer>,
    rx: mpsc::Receiver<Answer>,
}

impl<C: CredentialStores + 'static> SecurityPart<C> {
    pub(super) fn new(engine: Arc<Engine<C>>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            engine,
            held: None,
            reads: 0,
            reading: None,
            started: None,
            failed_for: None,
            offline: false,
            unreached: false,
            asked_for: None,
            retried_for: None,
            showing: false,
            tx,
            rx,
        }
    }

    fn open(&self) -> bool {
        self.engine.has_session() && !self.engine.account_session_refused()
    }

    /// A person's call can be made now: a session Beebeeb accepts, under a screen and a vault that are open (the engine
    /// refuses every such call under a lock, whatever the session). While it cannot, nothing is asked and nothing is
    /// said; the page is read when it can.
    fn can_ask(&self) -> bool {
        self.open() && !matches!(self.engine.gate(), GateState::ScreenLocked | GateState::Locked)
    }

    fn is_now(&self, of: &Stamp) -> bool {
        self.open() && *of == stamp(&self.engine)
    }

    fn current(&self) -> Option<&Held> {
        self.held.as_ref().filter(|held| self.is_now(&held.stamp))
    }

    /// A pane opened: the Security page reads, every time it opens (when a call can be made: else `pump` reads once it
    /// can).
    pub(super) fn opened(&mut self, pane: Pane) {
        self.showing = pane == Pane::Security;
        if self.showing {
            self.read();
        }
    }

    pub(super) fn closed(&mut self) {
        self.showing = false;
    }

    /// "Try again", or the page read again: one read at a time.
    pub(super) fn reload(&mut self) {
        self.read();
    }

    /// Beebeeb was reached: the page that shows is read again when its last read found no way to it.
    pub(super) fn ask_again(&mut self) -> bool {
        let due = self.showing && self.unreached && self.reading.is_none() && self.open();
        if due {
            self.read();
        }
        due
    }

    fn read(&mut self) {
        if !self.can_ask() || self.reading.is_some() {
            return;
        }
        self.reads += 1;
        let number = self.reads;
        let turn = self.engine.session_turn();
        let (engine, tx) = (self.engine.clone(), self.tx.clone());
        let started = std::thread::Builder::new()
            .name("account-security".into())
            .spawn(move || {
                let before = stamp(&engine);
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.account_security()))
                    .unwrap_or(Err(AccountCallError::Offline));
                // Made for the session and account it was asked under, and answered for that session: else dropped.
                let made_for = (stamp(&engine) == before)
                    .then_some(before.clone())
                    .filter(|_| !matches!(&result, Ok(answer) if answer.session != before.0));
                let _ = tx.send(Answer {
                    number,
                    made_for,
                    result: result.map(|answer| answer.value),
                });
                engine.wake_host();
            })
            .is_ok();
        self.asked_for = Some(turn);
        if started {
            self.reading = Some(number);
            self.started = Some(Instant::now());
            self.failed_for = None;
        } else {
            log("security: could not start a thread for a read");
            self.failed_for = Some(turn);
            self.offline = false;
            self.unreached = false;
        }
    }

    /// Takes in what a worker answered. A read that was not for this session and account is never drawn.
    fn take_in(&mut self, answer: Answer) {
        if self.reading == Some(answer.number) {
            self.reading = None;
            self.started = None;
        }
        let Some(made_for) = answer.made_for.filter(|made_for| self.is_now(made_for)) else {
            return;
        };
        match answer.result {
            Ok(read) => {
                let before = self.held.take().filter(|held| held.stamp == made_for);
                let whole = read.security.is_ok() && read.score.is_ok();
                let failed = [read.security.as_ref().err().copied(), read.score.as_ref().err().copied()];
                self.offline = failed.contains(&Some(AccountCallError::Offline));
                self.unreached = failed.into_iter().flatten().any(AccountCallError::asks_again);
                // A part that failed keeps what was read for it before (this session's, this account's).
                let held = Held {
                    stamp: made_for.clone(),
                    security: read
                        .security
                        .ok()
                        .or_else(|| before.as_ref().and_then(|held| held.security.clone())),
                    score: read
                        .score
                        .ok()
                        .or_else(|| before.as_ref().and_then(|held| held.score.clone())),
                };
                let said = values_of(held.security.as_ref(), held.score.as_ref(), None, Local::now());
                log(read_line(whole, held.score.is_some(), &said));
                self.held = Some(held);
                self.failed_for = (!whole).then_some(made_for.0);
                // The next lock under a read of this session is cut short once more, and asked again once more.
                self.retried_for = None;
            }
            // No session was there for the call (the screen locked under it, or a session change was under way): nothing
            // was asked of Beebeeb, so nothing is said. It is asked again as soon as a call can be made (`pump`), and
            // once per answer at most: a session that stays out of reach is a read that failed.
            Err(AccountCallError::NotSignedIn) if self.retried_for != Some(made_for.0) => {
                self.retried_for = Some(made_for.0);
                self.asked_for = None;
            }
            Err(error) => {
                log(format!("security: a read did not answer ({})", error.words()));
                self.failed_for = Some(made_for.0);
                self.offline = error == AccountCallError::Offline;
                self.unreached = error.asks_again();
            }
        }
    }

    /// Tests: an answer for the session that is now, as a worker would send it.
    #[cfg(test)]
    pub(super) fn answer_for_test(&self, result: Result<AccountSecurityRead, AccountCallError>) {
        let _ = self.tx.send(Answer {
            number: 0,
            made_for: Some(stamp(&self.engine)),
            result,
        });
    }

    /// Tests: the read that is out has been out for the whole bound.
    #[cfg(test)]
    pub(super) fn out_for_too_long(&mut self) {
        self.started = self.started.and_then(|at| at.checked_sub(READ_BOUND));
    }

    /// The window's poll: `(changed, busy)`.
    pub(super) fn pump(&mut self) -> (bool, bool) {
        let mut changed = false;
        // What is held for a session or an account that is over goes at once.
        if self.held.as_ref().is_some_and(|held| !self.is_now(&held.stamp)) {
            self.held = None;
            changed = true;
        }
        // A read that is out too long failed: the page says so, with Try again, and does not wait for it.
        if self.reading.is_some() && self.started.is_some_and(|at| at.elapsed() >= READ_BOUND) {
            self.reading = None;
            self.started = None;
            self.failed_for = Some(self.engine.session_turn());
            self.offline = true;
            self.unreached = true;
            changed = true;
        }
        while let Ok(answer) = self.rx.try_recv() {
            self.take_in(answer);
            changed = true;
        }
        // Nothing was asked while no call can be made (no session, a locked screen): when one can, while the page
        // shows, it is read once.
        if !self.can_ask() {
            self.asked_for = None;
        }
        if self.showing
            && self.can_ask()
            && self.reading.is_none()
            && self.asked_for != Some(self.engine.session_turn())
        {
            self.read();
            changed = true;
        }
        (changed, self.reading.is_some())
    }

    /// What the page says over itself, with Try again: a read of the page's own values failed, and none answered
    /// after it. Never while the session is not open (nothing is said over "your session ended").
    pub(super) fn notice(&self) -> Option<&'static str> {
        if !(self.showing && self.open() && self.reading.is_none())
            || self.failed_for != Some(self.engine.session_turn())
        {
            return None;
        }
        let whole_before = self
            .current()
            .is_some_and(|held| held.security.is_some() && held.score.is_some());
        Some(if whole_before { NOT_REFRESHED } else { NOT_ALL_READ })
    }

    /// The last read found Beebeeb out of reach, and none answered after it: the parts nobody read say "Offline".
    pub(super) fn offline(&self) -> bool {
        self.open() && self.reading.is_none() && self.offline && self.failed_for == Some(self.engine.session_turn())
    }

    /// Puts what was read into the page's facts. `facts.two_factor` is the Account read's mark: it wins when it has
    /// one. While a read is out, a part that is not held says it is loading (`SecurityFacts::reading`).
    pub(super) fn fill(&self, facts: &mut SecurityFacts) {
        facts.reading = self.reading.is_some();
        let Some(held) = self.current() else {
            return;
        };
        let said = values_of(
            held.security.as_ref(),
            held.score.as_ref(),
            facts.two_factor,
            Local::now(),
        );
        facts.two_factor = said.two_factor;
        facts.password_changed = said.password_changed;
        facts.passkeys = said.passkeys;
        facts.factors = said.factors;
    }
}

#[cfg(test)]
#[path = "account_security_tests.rs"]
mod tests;
