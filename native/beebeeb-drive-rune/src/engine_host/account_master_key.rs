//! The Master key row and its pages on the real engine. Part of `EngineAccountSource` (`account.rs`). The format, the
//! proof and the session rules are the engine's (`beebeeb_engine::app::key_entry_api`).
//!
//! Every engine call runs on a worker of its own, stamped with the session and account of the press; an answer for
//! another one, or for a step that was left, is dropped (and its words wiped with it).
//!
//! Must not: log or keep a word or the password.

use std::sync::mpsc;

use beebeeb_engine::app::key_entry_api::{KeyEntryRefused, KeyEntryStatus, RevealProof};
use beebeeb_engine::app::lock_password_api::StartSettingRefused;

use super::*;
use crate::engine_host::hello::{HelloCancel, HelloPrompter, HelloResult, NoHello};
use crate::frames::account::source::{KeyProblem, Words};

/// The line Touch ID or Windows Hello shows.
pub(super) const SHOW_REASON: &str = "Show your master key";
const ADDED: &str = "Master key added";

enum Done {
    Checked(Stamp, KeyState),
    Hello(u64, Stamp, SessionGeneration, HelloResult),
    Answered(u64, Stamp, KeyAnswer),
}

pub(super) struct KeyCalls {
    pub(super) hello: Box<dyn HelloPrompter>,
    /// The Account pane shows.
    pub(super) on_account: bool,
    /// The words were stored while another page showed: said when Account opens (its opening clears the toasts).
    added: Option<Stamp>,
    state: Option<(Stamp, KeyState)>,
    checking: Option<Stamp>,
    /// Counts the person's asks; `wanted`: the one whose answer is still waited for.
    asked: u64,
    wanted: Option<u64>,
    cancel: Option<HelloCancel>,
    answer: Option<(Stamp, KeyAnswer)>,
    tx: mpsc::Sender<Done>,
    rx: mpsc::Receiver<Done>,
}

impl Default for KeyCalls {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            hello: Box::new(NoHello),
            on_account: false,
            added: None,
            state: None,
            checking: None,
            asked: 0,
            wanted: None,
            cancel: None,
            answer: None,
            tx,
            rx,
        }
    }
}

fn status_of(status: Result<KeyEntryStatus, KeyEntryRefused>) -> KeyState {
    match status {
        Ok(KeyEntryStatus::Stored) => KeyState::Stored,
        Ok(KeyEntryStatus::NotStored) => KeyState::Missing,
        Ok(KeyEntryStatus::Hidden) => KeyState::Hidden,
        Err(KeyEntryRefused::Offline) => KeyState::Offline,
        Err(_) => KeyState::Failed,
    }
}

fn problem(why: KeyEntryRefused) -> KeyProblem {
    match why {
        KeyEntryRefused::Offline => KeyProblem::Offline,
        KeyEntryRefused::NeedsAPlan => KeyProblem::NeedsAPlan,
        KeyEntryRefused::WordsDoNotMatch => KeyProblem::WordsDoNotMatch,
        KeyEntryRefused::NotOpen | KeyEntryRefused::Busy | KeyEntryRefused::Failed => KeyProblem::Failed,
    }
}

fn password_problem(why: StartSettingRefused) -> KeyProblem {
    match why {
        StartSettingRefused::Wrong { .. } => KeyProblem::WrongPassword,
        StartSettingRefused::Wait { .. } | StartSettingRefused::ServerLimit { .. } => KeyProblem::Wait,
        StartSettingRefused::Offline => KeyProblem::Offline,
        _ => KeyProblem::Failed,
    }
}

fn reveal<C: CredentialStores>(engine: &Engine<C>, proof: RevealProof) -> KeyAnswer {
    match engine.key_entry_reveal(proof) {
        Ok(Some(words)) => KeyAnswer::Words(Words::new(words)),
        Ok(None) => KeyAnswer::Refused(KeyProblem::NotStored),
        Err(why) => KeyAnswer::Refused(problem(why)),
    }
}

impl<C: CredentialStores + 'static> EngineAccountSource<C> {
    /// Runs `work` on a worker and wakes the window with what it says. `false`: no worker could start.
    fn key_work(&self, work: impl FnOnce(&Engine<C>) -> Done + Send + 'static) -> bool {
        let (engine, tx) = (self.engine.clone(), self.master_key.tx.clone());
        std::thread::Builder::new()
            .name("account-master-key".into())
            .spawn(move || {
                let _ = tx.send(work(&engine));
                engine.wake_host();
            })
            .is_ok()
    }

    fn key_check(&mut self) {
        let now = stamp(&self.engine);
        if !self.open() || self.master_key.checking.as_ref() == Some(&now) {
            return;
        }
        // What is known for this session stays on the row while it is asked again.
        if !matches!(&self.master_key.state, Some((of, KeyState::Stored | KeyState::Missing)) if *of == now) {
            self.master_key.state = None;
        }
        self.master_key.checking = Some(now.clone());
        if !self.key_work(move |engine| Done::Checked(now, status_of(engine.key_entry_status()))) {
            self.master_key.checking = None;
        }
    }

    pub(super) fn key_opened(&mut self, pane: Pane) {
        self.master_key.on_account = pane == Pane::Account;
        if self.master_key.on_account {
            self.key_check();
            if self.master_key.added.take() == Some(stamp(&self.engine)) {
                self.say(Said::done(ADDED));
            }
        }
    }

    pub(super) fn key_shown_state(&self) -> KeyState {
        match &self.master_key.state {
            Some((of, state)) if *of == stamp(&self.engine) => *state,
            _ => KeyState::Loading,
        }
    }

    pub(super) fn key_start(&mut self, ask: KeyAsk) -> bool {
        if matches!(ask, KeyAsk::Check) {
            self.master_key.checking = None;
            self.master_key.state = None;
            self.key_check();
            self.dirty = true;
            return true;
        }
        if !self.open() {
            return false;
        }
        self.key_forget();
        self.master_key.asked += 1;
        let (number, now) = (self.master_key.asked, stamp(&self.engine));
        let started = match ask {
            KeyAsk::Check => false,
            KeyAsk::Password(password) => self.key_work(move |engine| {
                let answer = match engine.key_entry_confirm_password(password) {
                    Ok(proof) => reveal(engine, proof),
                    Err(why) => KeyAnswer::Refused(password_problem(why)),
                };
                Done::Answered(number, now, answer)
            }),
            KeyAsk::Add(words) => self.key_work(move |engine| {
                let answer = match engine.key_entry_add(words) {
                    Ok(KeyEntryStatus::Stored) => KeyAnswer::Added,
                    Ok(_) => KeyAnswer::Refused(KeyProblem::Failed),
                    Err(why) => KeyAnswer::Refused(problem(why)),
                };
                Done::Answered(number, now, answer)
            }),
            KeyAsk::Device => {
                let turn = self.engine.session_turn();
                let (tx, engine) = (self.master_key.tx.clone(), self.engine.clone());
                match self.master_key.hello.start(Box::new(move |result| {
                    let _ = tx.send(Done::Hello(number, now, turn, result));
                    engine.wake_host();
                })) {
                    Ok(cancel) => {
                        self.master_key.cancel = Some(cancel);
                        true
                    }
                    Err(()) => false,
                }
            }
        };
        if started {
            self.master_key.wanted = Some(number);
        }
        started
    }

    /// Takes in what the workers and the prompt sent. `true`: something arrived.
    pub(super) fn key_take_in(&mut self) -> bool {
        let now = stamp(&self.engine);
        let mut changed = false;
        while let Ok(done) = self.master_key.rx.try_recv() {
            changed = true;
            match done {
                Done::Checked(of, state) => {
                    if self.master_key.checking.as_ref() == Some(&of) {
                        self.master_key.checking = None;
                    }
                    if of == now {
                        self.master_key.state = Some((of, state));
                    }
                }
                Done::Hello(number, of, turn, result) => {
                    if self.master_key.wanted != Some(number) || of != now {
                        continue;
                    }
                    self.master_key.cancel = None;
                    let started = matches!(result, HelloResult::Verified) && {
                        let of = of.clone();
                        self.key_work(move |engine| {
                            let answer = match engine.key_entry_device_verified(turn) {
                                Ok(proof) => reveal(engine, proof),
                                Err(why) => KeyAnswer::Refused(problem(why)),
                            };
                            Done::Answered(number, of, answer)
                        })
                    };
                    if !started {
                        self.master_key.wanted = None;
                        self.master_key.answer = Some((of, KeyAnswer::Refused(KeyProblem::Unconfirmed)));
                    }
                }
                Done::Answered(number, of, answer) => {
                    // A store that went through is true of the account, whether its page is still there or not.
                    if of == now && matches!(answer, KeyAnswer::Added) {
                        self.master_key.state = Some((of.clone(), KeyState::Stored));
                        if self.master_key.on_account {
                            self.say(Said::done(ADDED));
                        } else {
                            self.master_key.added = Some(of.clone());
                        }
                    }
                    if of == now && matches!(answer, KeyAnswer::Refused(KeyProblem::NotStored)) {
                        // No words came back. The check says why (none stored, hidden, no answer); the row keeps
                        // what it shows until then.
                        self.master_key.checking = None;
                        self.key_check();
                    }
                    if self.master_key.wanted == Some(number) && of == now {
                        self.master_key.wanted = None;
                        self.master_key.answer = Some((of, answer));
                    }
                }
            }
        }
        // Another session's words are never kept.
        if self.master_key.answer.as_ref().is_some_and(|(of, _)| *of != now) {
            self.master_key.answer = None;
        }
        // A lock or a new sign-in under the Account page: asked again for the session that is open now.
        if self.master_key.on_account && !self.master_key.state.as_ref().is_some_and(|(of, _)| *of == now) {
            self.key_check();
        }
        changed
    }

    pub(super) fn key_taken(&mut self) -> Option<KeyAnswer> {
        let (of, answer) = self.master_key.answer.take()?;
        (of == stamp(&self.engine)).then_some(answer)
    }

    pub(super) fn key_forget(&mut self) {
        self.master_key.wanted = None;
        self.master_key.answer = None;
        if let Some(cancel) = self.master_key.cancel.take() {
            cancel();
        }
    }
}
