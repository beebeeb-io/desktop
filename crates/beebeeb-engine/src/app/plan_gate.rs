//! The No plan gate's memory: what the server last said about the plan, for the session in memory.
//!
//! The server is the only authority (`GET /api/v1/billing/subscription`, its `plan_state`). A call that does not
//! answer (offline, a 5xx, an answer that does not read) changes nothing: the last known state stays, and with none
//! known the gate never blocks. In memory only, and tied to the session generation, so a sign-out or another
//! account never inherits it.

use super::settings_api::{kind_of, AccountCallError};
use super::{CredentialStores, Engine};
use crate::account::SessionGeneration;
use crate::api_client::ApiClient;
use crate::signin::gate::{has_no_plan, GateState};

#[derive(Default)]
pub(super) struct PlanKnown {
    /// The session whose plan was asked once at its start, answered or not (offline asks again on Check again). Not
    /// one whose question could not be sent (a locked screen).
    asked: Option<SessionGeneration>,
    /// The session whose background question found no way to the server ([`Engine::ask_plan_again`]).
    unreached: Option<SessionGeneration>,
    /// The last answer the server gave for a session: whether it has no active plan.
    answer: Option<(SessionGeneration, bool)>,
    /// The session whose first ask is still out: `SyncView::plan_pending`.
    waiting: Option<SessionGeneration>,
    /// The presses on "start the trial" (`trial_api`).
    pub(super) trial: std::sync::Arc<super::trial_api::TrialPresses>,
}

impl<C: CredentialStores> Engine<C> {
    pub(super) fn plan_known_none(&self) -> bool {
        let now = self.acct.session_generation();
        let known = self.plan.lock().unwrap_or_else(|p| p.into_inner());
        matches!(known.answer, Some((generation, none)) if generation == now && none)
    }

    /// Whether the server's last answer for `session` was that it has a plan.
    pub(super) fn plan_known_there(&self, session: SessionGeneration) -> bool {
        self.plan.lock().unwrap_or_else(|p| p.into_inner()).answer == Some((session, false))
    }

    /// The server just gave `session` a plan (a trial that started): known from here on, also when the question that
    /// follows finds no way to the server.
    pub(super) fn note_plan_given(&self, session: SessionGeneration) {
        self.plan.lock().unwrap_or_else(|p| p.into_inner()).answer = Some((session, false));
    }

    /// Whether the first answer about the plan of the session `now` is still out. Asked inside the view's write, as
    /// the ask's end takes the view after it let go of this: an end never lands between the two.
    pub(super) fn plan_waits(&self, now: SessionGeneration) -> bool {
        self.plan.lock().unwrap_or_else(|p| p.into_inner()).waiting == Some(now)
    }

    /// Ask the server for the plan of the unlocked session. `again` false (the end of each transition, so the start
    /// path): only once per session, IN THE BACKGROUND with a timeout, so a slow or silent server never holds up a
    /// start or the first pull; the answer is applied when it lands. `again` true (Check again, a button the person
    /// pressed): asks now and waits. Skipped inside an async context, where the blocking call is not allowed, and
    /// when nobody is unlocked.
    pub(super) fn ask_plan(&self, again: bool) {
        if tokio::runtime::Handle::try_current().is_ok() || !self.unlocked() {
            return;
        }
        let generation = self.acct.session_generation();
        {
            let mut known = self.plan.lock().unwrap_or_else(|p| p.into_inner());
            if !again && known.asked == Some(generation) {
                return;
            }
            known.asked = Some(generation);
            if !again {
                // Asked now: the round of `ask_plan_again` does not ask it a second time beside this one.
                known.unreached = None;
            }
        }
        if again {
            let Ok(stamped) = self.account_subscription() else {
                return;
            };
            let mut known = self.plan.lock().unwrap_or_else(|p| p.into_inner());
            known.answer = Some((stamped.session, none_of(&stamped.value)));
            known.unreached = None;
            return;
        }
        let (mut token, session) = match self.token_of_this_session() {
            Ok(held) => held,
            Err(why) => {
                // Nothing was asked (a locked screen keeps the session and refuses the call): the publish of the
                // unlock, which is the same session, asks.
                let mut known = self.plan.lock().unwrap_or_else(|p| p.into_inner());
                if known.asked == Some(generation) {
                    known.asked = None;
                }
                if why.asks_again() && self.acct.session_generation() == generation {
                    known.unreached = Some(generation);
                }
                return;
            }
        };
        let api = ApiClient::new(self.config.api_base.clone(), std::mem::take(&mut *token), [0; 32]);
        let (plan, acct, view, host) = (self.plan.clone(), self.acct.clone(), self.view.clone(), self.host.clone());
        plan.lock().unwrap_or_else(|p| p.into_inner()).waiting = Some(session);
        self.runtime.spawn(async move {
            // No answer in time changes nothing: the gate never blocks without one.
            let answered = match tokio::time::timeout(PLAN_TIMEOUT, api.subscription()).await {
                Ok(answered) => answered.map_err(|error| kind_of(&error)),
                Err(_) => Err(AccountCallError::Offline),
            };
            let mut known = plan.lock().unwrap_or_else(|p| p.into_inner());
            // The answer of an earlier session is not this one's.
            if known.waiting == Some(session) {
                known.waiting = None;
            }
            if acct.session_generation() != session {
                return;
            }
            let none = match answered {
                Ok(subscription) => Some(none_of(&subscription)),
                Err(kind) => {
                    // A late failure of an earlier session says nothing about this one's question.
                    if kind.asks_again() {
                        known.unreached = Some(session);
                    }
                    None
                }
            };
            if let Some(none) = none {
                known.answer = Some((session, none));
                known.unreached = None;
            }
            drop(known);
            // The gate was Ready when the transition published; a no-plan answer blocks Files now.
            let mut changed = false;
            view.write(|v| {
                changed = std::mem::take(&mut v.plan_pending);
                if none == Some(true) && v.gate == GateState::Ready {
                    v.gate = GateState::NoPlan;
                    changed = true;
                }
            });
            if changed {
                host.wake();
            }
        });
    }

    /// Whether the plan of the session in memory is still to be asked: its question found no way to the server.
    /// Never waits.
    pub fn plan_unreached(&self) -> bool {
        self.plan.lock().unwrap_or_else(|p| p.into_inner()).unreached == Some(self.acct.session_generation())
    }

    /// The server was reached again: the plan question that found no way to it ([`Engine::plan_unreached`]) is asked
    /// once more, in the background as at the start. Nothing is asked when it was answered. `true`: it was asked.
    pub fn ask_plan_again(&self) -> bool {
        let now = self.acct.session_generation();
        {
            let mut known = self.plan.lock().unwrap_or_else(|p| p.into_inner());
            if known.unreached != Some(now) {
                return false;
            }
            known.unreached = None;
            known.asked = None;
        }
        self.ask_plan(false);
        true
    }
}

/// How long the background plan question waits before it gives up (the safe default: not blocked).
pub(super) const PLAN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

fn none_of(plan: &crate::account_dto::Subscription) -> bool {
    has_no_plan(
        plan.plan_state.as_deref(),
        Some(plan.plan.as_str()),
        Some(plan.status.as_str()),
        Some(plan.quota_bytes),
    )
}
