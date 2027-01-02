//! The free trial, for the No plan screen of a host without a UI toolkit: whether this account may start one, and
//! starting it.
//!
//! Both methods BLOCK on the handle's runtime: call them from a worker thread, never from the UI thread. Each belongs
//! to the session in memory when it is called; an answer that lands after that session moved on is dropped.
//!
//! WRITES account state: [`Engine::start_trial`], sent once per press and never again by itself. No answer to it is
//! not a "no": the server is asked for the plan before anything is said. Must not: subscribe, open a payment, follow
//! an address the server names, log anything a call sends or receives.
//! Tests: `trial_api_tests.rs`.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use super::plan_gate::PLAN_TIMEOUT;
use super::settings_api::AccountCallError;
use super::{CredentialStores, Engine};
use crate::account::SessionGeneration;
use crate::api_client::{TrialOfferAnswer, TrialStartAnswer};

/// The trial is as large on every plan and the person picks a plan when they pay, so the app starts the one the
/// website has selected at first.
const TRIAL_PLAN: &str = "basic";
const TRIAL_CYCLE: &str = "monthly";

/// Whether this account may start a free trial.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrialOffer {
    /// It may: how long the trial runs, and how much it stores.
    Offered { days: u32, cap_bytes: u64 },
    /// This account had its trial, or paid before.
    UsedBefore,
    /// Not at this moment: no trials are handed out now.
    NotNow,
    /// Nothing to say about a trial: no answer, one that does not read, a document without the offer, or an account
    /// whose email address is not confirmed yet (the website takes the person through that).
    Unknown,
}

/// How a start of the free trial ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrialStart {
    /// The account has a plan now, and the gate was published.
    Started,
    /// The account's email address has to be confirmed first.
    ConfirmEmail,
    /// Too many trials were started from this network; later again.
    TooMany,
    /// This account had its trial, or paid before.
    UsedBefore,
    /// No trials without a payment method are handed out now.
    NotNow,
    /// No answer, and the account has no plan as far as the server could be asked. Also when the session moved on.
    NoAnswer,
    /// Refused for another reason, or there was no session to ask with.
    Failed,
}

/// The presses on "start the trial". One is out at a time; one made meanwhile sends nothing and gets its answer.
#[derive(Default)]
pub(super) struct TrialPresses {
    /// How many ended: read before the wait, so a press knows whether another one ended while it waited.
    ended: AtomicU64,
    /// Held while one is out. How the last one ended, and for which session.
    last: Mutex<Option<(SessionGeneration, TrialStart)>>,
}

impl<C: CredentialStores> Engine<C> {
    /// Whether this account may start a free trial (`GET /api/v1/onboarding`, its `offers.trial`).
    pub fn trial_offer(&self) -> TrialOffer {
        let session = self.session_turn();
        let answer = self.account_call_for_within(session, PLAN_TIMEOUT, |api| async move { api.trial_offer().await });
        if !self.account_session_is_still(session) {
            return TrialOffer::Unknown;
        }
        match answer {
            Ok(Some(offer)) => offer_of(&offer),
            Ok(None) | Err(_) => TrialOffer::Unknown,
        }
    }

    /// WRITES: start the free trial of this account (`POST /api/v1/billing/trial/start`). `Started`: the plan was
    /// asked again and the gate published, so the window goes on to the files. A press while another one is out sends
    /// nothing: it waits for that one and returns its answer.
    pub fn start_trial(&self) -> TrialStart {
        let presses = self.plan.lock().unwrap_or_else(|p| p.into_inner()).trial.clone();
        let session = self.session_turn();
        let ended = presses.ended.load(Ordering::SeqCst);
        let mut last = presses.last.lock().unwrap_or_else(|p| p.into_inner());
        if presses.ended.load(Ordering::SeqCst) != ended
            && let Some((of, answer)) = *last
            && of == session
        {
            return answer;
        }
        let answer = self.start_trial_once(session);
        *last = Some((session, answer));
        presses.ended.fetch_add(1, Ordering::SeqCst);
        answer
    }

    fn start_trial_once(&self, session: SessionGeneration) -> TrialStart {
        let answer = self.account_call_for(session, |api| async move {
            api.start_trial(TRIAL_PLAN, TRIAL_CYCLE).await
        });
        if !self.account_session_is_still(session) {
            return TrialStart::NoAnswer;
        }
        match answer {
            Ok(TrialStartAnswer::Started) => {
                self.note_plan_given(session);
                self.ask_plan(true);
                self.publish();
                TrialStart::Started
            }
            Ok(TrialStartAnswer::TooMany) => TrialStart::TooMany,
            Ok(TrialStartAnswer::Refused(code)) => match code.as_str() {
                "email_unverified" => TrialStart::ConfirmEmail,
                // Also the server's answer while the account's one trial runs (another device, or an earlier press
                // whose answer was lost).
                "trial_already_used" | "trial_previously_subscribed" => {
                    self.started_after_all(session, TrialStart::UsedBefore)
                }
                "trial_requires_payment_method" | "trial_temporarily_unavailable" => TrialStart::NotNow,
                // `trial_has_active_subscription`, or a reason this app does not know: there may be a plan.
                _ => self.started_after_all(session, TrialStart::Failed),
            },
            // It may have reached the server all the same.
            Err(AccountCallError::Offline | AccountCallError::Unavailable) => {
                self.started_after_all(session, TrialStart::NoAnswer)
            }
            Err(AccountCallError::ServerError | AccountCallError::Unreadable) => {
                self.started_after_all(session, TrialStart::Failed)
            }
            Err(AccountCallError::NotSignedIn | AccountCallError::SessionEnded) => TrialStart::Failed,
        }
    }

    /// Ask the server for the plan: one is there, so the gate is published and the trial counts as started.
    /// `otherwise`: none is. `NoAnswer`: this question got no answer either.
    fn started_after_all(&self, session: SessionGeneration, otherwise: TrialStart) -> TrialStart {
        let answered = self.ask_plan(true);
        if !self.account_session_is_still(session) {
            return TrialStart::NoAnswer;
        }
        if !self.plan_known_there(session) {
            return if answered { otherwise } else { TrialStart::NoAnswer };
        }
        self.publish();
        TrialStart::Started
    }
}

fn offer_of(offer: &TrialOfferAnswer) -> TrialOffer {
    if offer.available {
        return TrialOffer::Offered {
            days: offer.length_days,
            cap_bytes: offer.cap_bytes,
        };
    }
    match offer.unavailable_reason.as_deref() {
        Some("already_used") => TrialOffer::UsedBefore,
        Some("email_unverified") => TrialOffer::Unknown,
        _ => TrialOffer::NotNow,
    }
}

#[cfg(test)]
#[path = "trial_api_tests.rs"]
mod tests;
