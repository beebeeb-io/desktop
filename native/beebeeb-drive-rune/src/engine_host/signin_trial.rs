//! The free trial of the no-plan screen on the real engine: whether this account may start one
//! ([`Engine::trial_offer`]) and the start ([`Engine::start_trial`]).
//!
//! Both engine calls block, so neither runs on the window's thread. The question has a thread of its own, so that a
//! press on the same screen never waits behind it; the start is a job of the source's worker. An answer counts only for
//! the session it was asked for.
//!
//! Must not: start a trial without a press; log anything a call sends or receives.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
use std::thread;

use beebeeb_engine::account::SessionGeneration;
use beebeeb_engine::app::CredentialStores;

use super::{EngineSignInSource, Job, lock, log, map_gate_signin};
use crate::frames::signin::source::{GateState, SignInSource, Trial, TrialOffer, TrialStart};

/// What the screen knows of the trial, and for whom.
#[derive(Default)]
pub(super) struct TrialLook {
    /// The session `state` belongs to.
    of: Option<SessionGeneration>,
    /// The no-plan screen showed at the last poll.
    shows: bool,
    /// The offer was asked for, for this showing of the screen.
    asked: bool,
    state: Trial,
    /// `state` as the last poll saw it: the window runs its view again only for a change.
    seen: Trial,
}

impl<C: CredentialStores> EngineSignInSource<C> {
    /// Nothing is known for another session than the one `state` belongs to.
    pub(super) fn trial_known(&self) -> Trial {
        let session = self.engine.session_turn();
        let look = lock(&self.trial);
        if look.of == Some(session) { look.state } else { Trial::default() }
    }

    /// "Check again": the next poll asks once more. What is known stays until the answer comes.
    pub(super) fn ask_trial_again(&mut self) {
        lock(&self.trial).asked = false;
    }

    pub(super) fn follow_trial_offer(&mut self) -> bool {
        let shows = (self.gate() == GateState::NoPlan).then(|| self.engine.session_turn());
        let ask = {
            let mut look = lock(&self.trial);
            match shows {
                // What is known stays until the screen shows again: the window may still draw it for one frame.
                None => {
                    look.shows = false;
                    None
                }
                Some(session) => {
                    if !std::mem::replace(&mut look.shows, true) || look.of != Some(session) {
                        look.of = Some(session);
                        look.asked = false;
                        look.state = Trial::default();
                    }
                    (!std::mem::replace(&mut look.asked, true)).then_some(session)
                }
            }
        };
        if let Some(session) = ask {
            self.ask_trial_offer(session);
        }
        let mut look = lock(&self.trial);
        let changed = look.state != look.seen;
        look.seen = look.state;
        changed
    }

    fn ask_trial_offer(&self, session: SessionGeneration) {
        let (engine, shared) = (self.engine.clone(), self.trial.clone());
        let started = thread::Builder::new().name("signin-trial".into()).spawn(move || {
            let offer = catch_unwind(AssertUnwindSafe(|| engine.trial_offer())).unwrap_or(TrialOffer::Unknown);
            note_offer(&shared, session, offer);
            engine.wake_host();
        });
        if started.is_err() {
            log("sign-in: the trial question could not be asked");
        }
    }

    /// The press on "start the trial".
    pub(super) fn start_free_trial(&mut self) {
        let session = self.engine.session_turn();
        {
            let mut look = lock(&self.trial);
            if look.of != Some(session) || look.state.starting {
                return;
            }
            look.state.starting = true;
            look.state.refused = None;
        }
        let shared = self.trial.clone();
        let job: Job<C> = Box::new(move |engine| {
            // The job may have waited its turn: a press is only for the session it was made in.
            if engine.session_turn() != session {
                engine.wake_host();
                return;
            }
            // A panic would leave the screen busy for good: it ends as a refusal.
            let answer = catch_unwind(AssertUnwindSafe(|| engine.start_trial())).unwrap_or(TrialStart::Failed);
            let gated = map_gate_signin(engine.view().gate) == GateState::NoPlan;
            note_start(&shared, session, answer, gated);
            engine.wake_host();
        });
        if self.jobs.as_ref().is_none_or(|jobs| jobs.send(job).is_err()) {
            note_start(&self.trial, session, TrialStart::Failed, true);
            log("sign-in: the trial start could not be passed to the engine");
        }
    }
}

/// An answer to the question. One that says nothing does not take away what is known.
fn note_offer(shared: &Mutex<TrialLook>, session: SessionGeneration, offer: TrialOffer) {
    let mut look = lock(shared);
    if look.of == Some(session) && (offer != TrialOffer::Unknown || look.state.offer.is_none()) {
        look.state.offer = Some(offer);
    }
}

/// How the start ended. `gated`: the engine's gate still says there is no plan.
fn note_start(shared: &Mutex<TrialLook>, session: SessionGeneration, answer: TrialStart, gated: bool) {
    let mut look = lock(shared);
    if look.of != Some(session) {
        return;
    }
    look.state = match answer {
        // The gate moves the window on: the screen stays busy until it does, and is never left busy.
        TrialStart::Started if !gated => return,
        TrialStart::Started => Trial::default(),
        TrialStart::UsedBefore => Trial {
            offer: Some(TrialOffer::UsedBefore),
            ..Trial::default()
        },
        TrialStart::NotNow => Trial {
            offer: Some(TrialOffer::NotNow),
            ..Trial::default()
        },
        refused => Trial {
            offer: look.state.offer,
            starting: false,
            refused: Some(refused),
        },
    };
}
