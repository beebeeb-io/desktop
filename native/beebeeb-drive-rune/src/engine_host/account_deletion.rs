//! Deleting the account from this PC (DW-A58, DW-A80 to DW-A83). Part of
//! [`EngineAccountSource`] (`account.rs`): the step-up of [`Purpose::DeleteAccount`] (one line there routes it here),
//! the deletion's panes, its state, the request, the link's use, the cancel and the undo. The engine's calls are
//! `beebeeb_engine::app::bindings::account_deletion` (core's flow, Beebeeb's routes).
//!
//! - The step-up (DW-A58, and the password asked over DW-A81 and DW-A82) proves the password first
//!   ([`Engine::step_up_for`]), so a wrong one is said on the page that asked it. Core's request runs its OWN step-up
//!   (Beebeeb consumes a step-up's token before it reads the second factor, so a token would be gone after a wrong
//!   code): the typed password is KEPT for the request, as `account_password.rs` keeps it for a change, together
//!   with the step-up's token for a cancel or an undo.
//! - What is kept is for ONE confirmation (its handle and purpose), under the session and account it was typed in,
//!   for [`KEPT_FOR`] at most. It is dropped at once when that session or account moves on (a lock, a sign-out,
//!   another account: [`watch`] looks every [`WATCH_EVERY`], also while no account page is drawn and while the request
//!   is out), when the request was asked, when it is used for a cancel or an undo, and on a new step-up. It is wiped
//!   when dropped ([`Zeroizing`]; the token by core).
//! - A wrong code keeps it (the same handle, the same four minutes) and hands the confirmation back: the person
//!   retypes the code, not the password.
//! - A plan a store renews is told first ([`CodeRefused::StoreRenews`]): what is kept stays as after a wrong code, so
//!   the person who goes on types nothing again. Whether they go on is the page's to say, with each request.
//! - The state is Beebeeb's (`GET …/deletion`), read when the person says the link was used, after a request Beebeeb
//!   refused as already scheduled, and after a cancel it did not take. What was read is kept for the session and
//!   account it was read under and is never shown under another. A scheduled deletion is named by the last moment it
//!   can be undone (Beebeeb's `cancel_until`), never by a length of time this app assumes.
//! - Beebeeb cancels only a SCHEDULED deletion; a link that was not used yet cannot be stopped (no route does it; it
//!   expires by itself): a cancel then answers [`Deletion::LinkSent`] and the page says nothing is scheduled.
//!
//! Thread rule: the pages' calls ([`EngineAccountSource::account_deletion_call`]) run on a worker and their answers are
//! taken in by the window's poll ([`EngineAccountSource::account_deletion_answer`]), so the window never waits for the
//! password's proof or for Beebeeb. The trait's methods that answer at once make the same calls ([`run`]) on the
//! calling thread. The engine bounds each call (`DELETION_WITHIN`). Every press stamps the session and the account; an
//! answer that lands under another one is dropped (nothing kept, nothing said). A call that panicked is answered as one
//! that did not work.
//!
//! Must not: log a password, a code, a token, an email or a server's words; keep the password past [`KEPT_FOR`].

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use beebeeb_engine::app::account_actions_api::{ActionError, StepUpGrant};
use beebeeb_engine::app::bindings::account_deletion::{DeletionError, DeletionState};
use beebeeb_engine::signin::gate::GateState;
use chrono::{DateTime, Datelike, Local};
use zeroize::Zeroizing;

use super::account_approve::keeps_late;
use super::*;

/// The typed password is kept for the request this long at most.
const KEPT_FOR: Duration = Duration::from_secs(4 * 60);
/// How often [`watch`] looks whether what is kept still belongs to the session and account it was typed in.
const WATCH_EVERY: Duration = Duration::from_millis(100);
/// This slice's confirmations are numbered from here: never the number of a confirmation `account_actions.rs` holds
/// for another purpose (its `spend` looks a confirmation up by its number first).
const DELETION_HANDLES: u64 = 1 << 32;

/// The toasts of a request Beebeeb refused for a reason that is not the code. Nothing changed in any of them.
pub(super) const PLAN_FIRST: &str = "Cancel your plan first. No link was sent.";
pub(super) const LINK_TOO_SOON: &str =
    "A link was sent less than a minute ago. Check your email, or try again in a minute.";
pub(super) const EMAIL_NOT_SENT: &str =
    "The email with the link could not be sent. Nothing was scheduled. Try again later.";
/// A cancel or an undo Beebeeb did not take, and the deletion still stands.
pub(super) const TOO_LATE_TO_UNDO: &str = "It can no longer be undone. Nothing changed.";
/// A scheduled deletion whose time Beebeeb did not say.
const NO_DATE: &str = "the date in the email we sent";
/// The link went out while the screen locked: said after the unlock. Nothing is scheduled until the link is used.
pub(super) const LINK_SENT_LATE: &str =
    "The deletion link was sent to your email. Nothing is deleted until you open it.";
/// "I've opened the link" when Beebeeb could not be asked: never said as "not used".
pub(super) const NOT_CHECKED: &str = "Couldn't check with Beebeeb. Nothing changed. Try again.";

/// How a read of Beebeeb's state ended.
enum Read {
    /// Beebeeb answered (kept for the session and account of the press).
    Known(Deletion),
    /// The read failed: nothing is known, and nothing may be said as known.
    NotKnown,
    /// The session or the account moved on while it was out: dropped, nothing said.
    Moved,
}

/// The password and the step-up's token kept for one confirmation (see the module's doc).
struct Kept {
    password: Zeroizing<String>,
    /// For a cancel or an undo; the request does not use it (core proves the password again).
    grant: Option<StepUpGrant>,
    pressed: Stamp,
    handle: u64,
    made: Instant,
}

impl Kept {
    /// Whether it is what was kept for `confirmation`: its own handle and purpose, under the session and account it was
    /// typed in (`now`), within [`KEPT_FOR`].
    fn is_for(&self, confirmation: &StepUp, now: &Stamp) -> bool {
        confirmation.purpose() == Purpose::DeleteAccount
            && confirmation.handle() == self.handle
            && self.made.elapsed() < KEPT_FOR
            && self.pressed == *now
    }
}

/// A press's call on its way to the engine ([`run`]): what it needs, copied.
enum Call {
    Password {
        pressed: Stamp,
        password: Zeroizing<String>,
        handle: u64,
        kept: Arc<Mutex<Option<Kept>>>,
        wanted: Arc<AtomicU64>,
    },
    Link {
        pressed: Stamp,
        password: Zeroizing<String>,
        confirmation: StepUp,
        code: Zeroizing<String>,
        store_renewal_known: bool,
    },
    LinkUsed {
        pressed: Stamp,
    },
    Cancel {
        pressed: Stamp,
        grant: StepUpGrant,
    },
}

/// Beebeeb's state of the deletion, as it answered.
type StateRead = Result<DeletionState, DeletionError>;

/// What a [`Call`] came back with, taken in on the window's thread ([`EngineAccountSource::account_deletion_came`]).
enum Came {
    Password(Result<StepUp, Refused>),
    Link {
        pressed: Stamp,
        confirmation: StepUp,
        answer: Result<(), DeletionError>,
        /// Read after a request refused as already scheduled.
        stands: Option<StateRead>,
    },
    LinkUsed {
        pressed: Stamp,
        state: StateRead,
    },
    Cancel {
        pressed: Stamp,
        answer: Result<(), DeletionError>,
        /// Read after a cancel Beebeeb did not take, or whose end is not known.
        stands: Option<StateRead>,
    },
}

/// What this file keeps between a press and its answer. The adapter holds one (`EngineAccountSource::account_deletion`).
pub(super) struct DeletionCalls {
    /// Shared with the worker that proves the password, and with the [`watch`] of the step-up that made it.
    kept: Arc<Mutex<Option<Kept>>>,
    /// The step-up whose password may be kept, by its handle (0: none). Read and written under the lock of `kept`.
    wanted: Arc<AtomicU64>,
    /// The handles made so far (one per step-up).
    made: u64,
    /// The number of the pages' call that was started last.
    serial: u64,
    /// The deletion as Beebeeb last answered it, with the session and account it was asked under.
    known: Option<(Stamp, Deletion)>,
    /// The request whose link WENT OUT while the session turned (a lock during the round trip): the stamp it was made
    /// under. Told once after the unlock ([`account_deletion_tell_late`]); wiped unsaid for a sign-out, a closed vault
    /// or another account (`keeps_late`, as `account_approve.rs` keeps a late approval).
    late: Option<Stamp>,
    tx: mpsc::Sender<(u64, Came)>,
    rx: mpsc::Receiver<(u64, Came)>,
}

impl Default for DeletionCalls {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            kept: Arc::default(),
            wanted: Arc::default(),
            made: 0,
            serial: 0,
            known: None,
            late: None,
            tx,
            rx,
        }
    }
}

fn held<T>(slot: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn refused(why: CodeRefused, confirmation: Option<StepUp>) -> DeletionRefused {
    DeletionRefused { why, confirmation }
}

/// Drops what is kept under `handle` the moment its session or account moves on, or [`KEPT_FOR`] has passed; ends
/// when it was used, dropped or replaced. `false`: no watch could start (then nothing may be kept).
fn watch<C: CredentialStores + 'static>(engine: Arc<Engine<C>>, kept: Arc<Mutex<Option<Kept>>>, handle: u64) -> bool {
    std::thread::Builder::new()
        .name("account-deletion-kept".into())
        .spawn(move || {
            loop {
                std::thread::sleep(WATCH_EVERY);
                // Read before the lock: no lock of the engine is ever taken while this one is held.
                let now = stamp(&engine);
                let mut slot = held(&kept);
                let Some(this) = slot.as_ref().filter(|this| this.handle == handle) else {
                    return;
                };
                if this.made.elapsed() >= KEPT_FOR || this.pressed != now {
                    *slot = None;
                    return;
                }
            }
        })
        .is_ok()
}

/// Keeps `this` under its [`watch`]. `false`: nothing is kept (another step-up was asked since, what is kept was dropped
/// meanwhile, or no watch could start).
fn keep<C: CredentialStores + 'static>(
    engine: &Arc<Engine<C>>,
    kept: &Arc<Mutex<Option<Kept>>>,
    wanted: &AtomicU64,
    this: Kept,
) -> bool {
    let handle = this.handle;
    {
        let mut slot = held(kept);
        if wanted.load(Ordering::SeqCst) != handle {
            return false;
        }
        *slot = Some(this);
    }
    let watched = watch(engine.clone(), kept.clone(), handle);
    if !watched {
        *held(kept) = None;
    }
    watched
}

/// `call`, or `or` when it panicked.
fn guarded<T>(or: T, call: impl FnOnce() -> T) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)).unwrap_or(or)
}

/// Beebeeb's state of the deletion, for the session of the press `pressed`.
fn read<C: CredentialStores>(engine: &Engine<C>, pressed: &Stamp) -> StateRead {
    guarded(Err(DeletionError::Failed), || engine.account_deletion_for(pressed.0))
}

/// Makes the engine's calls of `call`. BLOCKS: a worker runs it for the pages, the calling thread for the trait's
/// methods that answer at once.
fn run<C: CredentialStores + 'static>(engine: &Arc<Engine<C>>, call: Call) -> Came {
    match call {
        Call::Password {
            pressed,
            password,
            handle,
            kept,
            wanted,
        } => {
            let typed = Zeroizing::new(password.to_string());
            let proven = guarded(Err(ActionError::Offline), || engine.step_up_for(pressed.0, typed));
            Came::Password(match proven {
                Ok(grant) => {
                    let this = Kept {
                        password,
                        grant: Some(grant),
                        pressed,
                        handle,
                        made: Instant::now(),
                    };
                    // The session or the account moved on while the password was proven: nothing is kept.
                    if this.pressed == stamp(engine) && keep(engine, &kept, &wanted, this) {
                        Ok(StepUp::granted(Purpose::DeleteAccount, handle))
                    } else {
                        Err(Refused::Offline)
                    }
                }
                Err(error) => {
                    log(format!("account: the password was not confirmed ({})", error.words()));
                    Err(match error {
                        ActionError::WrongPassword => Refused::WrongPassword,
                        // Nothing was confirmed, and nothing changed: said as "could not be reached".
                        _ => Refused::Offline,
                    })
                }
            })
        }
        Call::Link {
            pressed,
            password,
            confirmation,
            code,
            store_renewal_known,
        } => {
            let answer = guarded(Err(DeletionError::Unconfirmed), || {
                engine.request_account_deletion_for(pressed.0, password, &code, store_renewal_known)
            });
            // The page moves to the schedule Beebeeb has (`delete.rs`).
            let stands = (answer == Err(DeletionError::AlreadyScheduled)).then(|| read(engine, &pressed));
            Came::Link {
                pressed,
                confirmation,
                answer,
                stands,
            }
        }
        Call::LinkUsed { pressed } => {
            let state = read(engine, &pressed);
            Came::LinkUsed { pressed, state }
        }
        Call::Cancel { pressed, grant } => {
            let answer = guarded(Err(DeletionError::Unconfirmed), || {
                engine.cancel_account_deletion_for(pressed.0, grant)
            });
            // Nothing Beebeeb may still cancel, or a cancel whose end is not known: what stands is read again.
            let stands = matches!(
                answer,
                Err(DeletionError::NotScheduled | DeletionError::Unconfirmed)
            )
            .then(|| read(engine, &pressed));
            Came::Cancel {
                pressed,
                answer,
                stands,
            }
        }
    }
}

/// The answer of a call no worker could start for: nothing was sent.
fn nothing_sent(call: &Call) -> DeletionAnswered {
    match call {
        Call::Password { .. } => DeletionAnswered::Password(Err(Refused::Offline)),
        Call::Link { .. } => DeletionAnswered::Link(Err(refused(CodeRefused::Offline, None))),
        Call::LinkUsed { .. } => DeletionAnswered::LinkUsed(false),
        Call::Cancel { .. } => DeletionAnswered::Ended(Err(Refused::Offline)),
    }
}

/// The deletion as the pages say it.
fn shown(state: &DeletionState) -> Deletion {
    match state {
        DeletionState::None => Deletion::None,
        DeletionState::Requested => Deletion::LinkSent,
        DeletionState::Scheduled {
            shred_after,
            cancel_until,
            store_renews,
        } => Deletion::Scheduled {
            // The last moment it can be undone; the account is deleted right after it.
            on: (*cancel_until)
                .or(*shred_after)
                .map_or_else(|| NO_DATE.to_string(), on_words),
            store_renews: *store_renews,
        },
    }
}

/// "14 December at 18:42" on this PC's clock; the year only when it is not this one.
fn on_words(at: DateTime<Utc>) -> String {
    let local = at.with_timezone(&Local);
    if local.year() == Local::now().year() {
        local.format("%-d %B at %H:%M").to_string()
    } else {
        local.format("%-d %B %Y at %H:%M").to_string()
    }
}

impl<C: CredentialStores + 'static> EngineAccountSource<C> {
    /// The deletion's panes: ready while a session is open (they read nothing before a press).
    pub(super) fn account_deletion_pane_state(&self, pane: Pane) -> Option<PaneState> {
        if !matches!(
            pane,
            Pane::Delete | Pane::DeleteFactor | Pane::DeleteLink | Pane::DeleteScheduled | Pane::DeleteUndone
        ) {
            return None;
        }
        Some(if !self.engine.has_session() {
            PaneState::SignedOut
        } else if self.refused() {
            PaneState::SessionEnded
        } else {
            PaneState::Ready
        })
    }

    /// A page's press: its call goes to a worker, and its answer comes through [`Self::account_deletion_answer`]. What
    /// is refused before anything is sent is answered at once.
    pub(super) fn account_deletion_call(&mut self, call: DeletionCall<'_>) -> DeletionStarted {
        let call = match self.account_deletion_prepare(call) {
            Ok(call) => call,
            Err(answered) => return DeletionStarted::Now(answered),
        };
        let nothing = nothing_sent(&call);
        let calls = &mut self.account_deletion;
        calls.serial += 1;
        let serial = calls.serial;
        let (engine, tx) = (self.engine.clone(), calls.tx.clone());
        let started = std::thread::Builder::new()
            .name("account-deletion".into())
            .spawn(move || {
                let came = run(&engine, call);
                let _ = tx.send((serial, came));
                engine.wake_host();
            });
        if started.is_ok() {
            return DeletionStarted::Later(serial);
        }
        log("account: could not start a thread for the deletion");
        self.account_deletion_forget();
        if matches!(nothing, DeletionAnswered::LinkUsed(_)) {
            self.say(Said::failed(NOT_CHECKED, None, false));
        }
        DeletionStarted::Now(nothing)
    }

    /// The answer of the pages' call that was started last, once, with its number. An older one's page was left, and
    /// another press was made since: it is nobody's.
    pub(super) fn account_deletion_answer(&mut self) -> Option<(u64, DeletionAnswered)> {
        while let Ok((serial, came)) = self.account_deletion.rx.try_recv() {
            let answered = self.account_deletion_came(came);
            if serial == self.account_deletion.serial {
                return Some((serial, answered));
            }
            self.account_deletion_unseen(answered);
        }
        None
    }

    /// No page waited for `answered` any more: what was kept for it goes. A link that went out is told on an account page
    /// ([`Self::account_deletion_tell_late`]).
    pub(super) fn account_deletion_unseen(&mut self, answered: DeletionAnswered) {
        match answered {
            DeletionAnswered::Password(Ok(confirmation))
            | DeletionAnswered::Link(Err(DeletionRefused {
                confirmation: Some(confirmation),
                ..
            })) => self.account_deletion_forget_for(&confirmation),
            DeletionAnswered::Link(Ok(())) => self.account_deletion.late = Some(stamp(&self.engine)),
            _ => {}
        }
    }

    /// One call, made and waited for here: the trait's methods that answer at once.
    fn account_deletion_now(&mut self, call: DeletionCall<'_>) -> DeletionAnswered {
        match self.account_deletion_prepare(call) {
            Ok(call) => {
                let came = run(&self.engine, call);
                self.account_deletion_came(came)
            }
            Err(answered) => answered,
        }
    }

    /// What a press needs, copied for the engine under the stamp of the press. `Err`: refused, nothing is sent.
    fn account_deletion_prepare(&mut self, call: DeletionCall<'_>) -> Result<Call, DeletionAnswered> {
        match call {
            DeletionCall::Password(password) => self
                .account_deletion_prepare_password(password)
                .map_err(|why| DeletionAnswered::Password(Err(why))),
            DeletionCall::Link {
                confirmation,
                code,
                store_renewal_known,
            } => match self.account_deletion_copy(&confirmation) {
                Some((pressed, password)) => Ok(Call::Link {
                    pressed,
                    password,
                    confirmation,
                    code: Zeroizing::new(code.to_owned()),
                    store_renewal_known,
                }),
                None => Err(DeletionAnswered::Link(Err(refused(CodeRefused::NotConfirmed, None)))),
            },
            DeletionCall::LinkUsed => Ok(Call::LinkUsed {
                pressed: stamp(&self.engine),
            }),
            // A cancel needs no password: it is wiped here, with what was kept.
            DeletionCall::Cancel(confirmation) | DeletionCall::Undo(confirmation) => {
                match self
                    .account_deletion_take(&confirmation)
                    .and_then(|mut kept| Some((kept.pressed.clone(), kept.grant.take()?)))
                {
                    Some((pressed, grant)) => Ok(Call::Cancel { pressed, grant }),
                    None => Err(DeletionAnswered::Ended(Err(Refused::NotConfirmed))),
                }
            }
        }
    }

    fn account_deletion_prepare_password(&mut self, password: Password<'_>) -> Result<Call, Refused> {
        self.account_deletion_forget();
        if !self.engine.has_session() {
            return Err(Refused::Offline);
        }
        let Ok(text) = std::str::from_utf8(password.for_opaque()) else {
            return Err(Refused::WrongPassword);
        };
        if text.is_empty() {
            return Err(Refused::WrongPassword);
        }
        let calls = &mut self.account_deletion;
        calls.made += 1;
        let handle = DELETION_HANDLES + calls.made;
        {
            let _slot = held(&calls.kept);
            calls.wanted.store(handle, Ordering::SeqCst);
        }
        Ok(Call::Password {
            pressed: stamp(&self.engine),
            password: Zeroizing::new(text.to_string()),
            handle,
            kept: calls.kept.clone(),
            wanted: calls.wanted.clone(),
        })
    }

    /// Takes in what a call came back with, on the window's thread: what is known is noted, what must be said is said.
    fn account_deletion_came(&mut self, came: Came) -> DeletionAnswered {
        match came {
            Came::Password(answer) => DeletionAnswered::Password(answer),
            Came::Link {
                pressed,
                confirmation,
                answer,
                stands,
            } => DeletionAnswered::Link(self.account_deletion_asked(pressed, confirmation, answer, stands)),
            Came::LinkUsed { pressed, state } => {
                DeletionAnswered::LinkUsed(match self.account_deletion_read(pressed, state) {
                    Read::Known(deletion) => matches!(deletion, Deletion::Scheduled { .. }),
                    // Said as a check that failed (a toast), so the page never says "not used" for an answer it did
                    // not get.
                    Read::NotKnown => {
                        self.say(Said::failed(NOT_CHECKED, None, false));
                        false
                    }
                    Read::Moved => false,
                })
            }
            Came::Cancel {
                pressed,
                answer,
                stands,
            } => DeletionAnswered::Ended(self.account_deletion_ended(pressed, answer, stands)),
        }
    }

    /// The step-up of [`Purpose::DeleteAccount`]: the password is proven and kept (see the module's doc).
    pub(super) fn account_deletion_step_up(&mut self, password: Password<'_>) -> Result<StepUp, Refused> {
        match self.account_deletion_now(DeletionCall::Password(password)) {
            DeletionAnswered::Password(answer) => answer,
            _ => Err(Refused::Offline),
        }
    }

    /// Whatever is kept is dropped (and wiped), and what a worker is still proving is not kept.
    pub(super) fn account_deletion_forget(&mut self) {
        let mut slot = held(&self.account_deletion.kept);
        self.account_deletion.wanted.store(0, Ordering::SeqCst);
        *slot = None;
    }

    /// What is kept for `confirmation` is dropped; what a later step-up kept stays.
    fn account_deletion_forget_for(&mut self, confirmation: &StepUp) {
        let mut slot = held(&self.account_deletion.kept);
        if slot.as_ref().is_some_and(|kept| kept.handle == confirmation.handle()) {
            *slot = None;
        }
    }

    /// What was kept for `confirmation`, taken ([`Kept::is_for`]). Anything else is dropped.
    fn account_deletion_take(&mut self, confirmation: &StepUp) -> Option<Kept> {
        let now = stamp(&self.engine);
        let kept = held(&self.account_deletion.kept).take()?;
        kept.is_for(confirmation, &now).then_some(kept)
    }

    /// The password kept for `confirmation`, copied for one request ([`Kept::is_for`]); what is kept stays under its
    /// [`watch`] until the answer says whether only the code is typed again. Anything else is dropped.
    fn account_deletion_copy(&mut self, confirmation: &StepUp) -> Option<(Stamp, Zeroizing<String>)> {
        let now = stamp(&self.engine);
        let mut slot = held(&self.account_deletion.kept);
        let copy = slot
            .as_ref()
            .filter(|kept| kept.is_for(confirmation, &now))
            .map(|kept| (kept.pressed.clone(), Zeroizing::new(kept.password.to_string())));
        if copy.is_none() {
            *slot = None;
        }
        copy
    }

    /// The request was not asked for and the proof of the password still stands: it stays kept (the same handle, the
    /// same four minutes), and the confirmation is handed back, so the person retypes the code and not the password.
    fn account_deletion_back(&self, confirmation: StepUp, why: CodeRefused) -> DeletionRefused {
        let stands = held(&self.account_deletion.kept)
            .as_ref()
            .is_some_and(|kept| kept.handle == confirmation.handle());
        refused(why, stands.then_some(confirmation))
    }

    /// Beebeeb's state of the deletion, kept for the session and account of the press it was read for.
    fn account_deletion_read(&mut self, pressed: Stamp, state: StateRead) -> Read {
        if stamp(&self.engine) != pressed {
            return Read::Moved;
        }
        match state {
            Ok(state) => {
                let deletion = shown(&state);
                self.account_deletion.known = Some((pressed, deletion.clone()));
                Read::Known(deletion)
            }
            Err(error) => {
                log(format!("account: the deletion was not read ({})", error.words()));
                Read::NotKnown
            }
        }
    }

    /// What Beebeeb last answered, for the session and account that are the engine's now; else nothing asked.
    pub(super) fn account_deletion_deletion(&self) -> Deletion {
        match &self.account_deletion.known {
            Some((at, deletion)) if *at == stamp(&self.engine) => deletion.clone(),
            _ => Deletion::None,
        }
    }

    /// The request (DW-A80): core's step-up with the kept password, then the second factor.
    pub(super) fn account_deletion_request_deletion(
        &mut self,
        confirmation: StepUp,
        code: &str,
        store_renewal_known: bool,
    ) -> Result<(), DeletionRefused> {
        match self.account_deletion_now(DeletionCall::Link {
            confirmation,
            code,
            store_renewal_known,
        }) {
            DeletionAnswered::Link(answer) => answer,
            _ => Err(refused(CodeRefused::NotConfirmed, None)),
        }
    }

    /// How the request ended. `stands`: Beebeeb's state, read after a request it refused as already scheduled.
    fn account_deletion_asked(
        &mut self,
        pressed: Stamp,
        confirmation: StepUp,
        answer: Result<(), DeletionError>,
        stands: Option<StateRead>,
    ) -> Result<(), DeletionRefused> {
        // A late answer: the session or the account moved on while it was out. Nothing is kept; if the link went out
        // under a turn of this same account that stays open (a lock), it is told after the unlock.
        let now = stamp(&self.engine);
        if now != pressed || answer == Err(DeletionError::SentThenMoved) {
            if matches!(answer, Ok(()) | Err(DeletionError::SentThenMoved)) && keeps_late(&pressed, &now, self.open()) {
                self.account_deletion.late = Some(pressed);
            }
            self.account_deletion_forget_for(&confirmation);
            return Err(refused(CodeRefused::NotConfirmed, None));
        }
        let error = match answer {
            Ok(()) => {
                // Asked: what was kept goes; nothing is scheduled until the link is used.
                self.account_deletion_forget_for(&confirmation);
                self.account_deletion.known = Some((pressed, Deletion::LinkSent));
                return Ok(());
            }
            Err(error) => error,
        };
        log(format!("account: the deletion was not asked for ({})", error.words()));
        Err(match error {
            DeletionError::WrongCode | DeletionError::SecondFactorRequired => {
                self.account_deletion_back(confirmation, CodeRefused::Wrong)
            }
            DeletionError::Offline
            | DeletionError::Unconfirmed
            | DeletionError::Failed
            | DeletionError::TooManyTries => self.account_deletion_back(confirmation, CodeRefused::Offline),
            DeletionError::TooSoon => {
                self.say(Said::failed(LINK_TOO_SOON, None, false));
                self.account_deletion_back(confirmation, CodeRefused::NotConfirmed)
            }
            DeletionError::EmailNotSent => {
                self.say(Said::failed(EMAIL_NOT_SENT, None, false));
                self.account_deletion_back(confirmation, CodeRefused::NotConfirmed)
            }
            // The page tells it, and the person may go on with what is kept.
            DeletionError::StoreRenews => self.account_deletion_back(confirmation, CodeRefused::StoreRenews),
            // Nothing the code can change: what was kept is dropped, and the page says why.
            DeletionError::SubscriptionActive => {
                self.say(Said::failed(PLAN_FIRST, None, false));
                self.account_deletion_forget_for(&confirmation);
                refused(CodeRefused::NotConfirmed, None)
            }
            // The page moves to the schedule Beebeeb has (`delete.rs`).
            DeletionError::AlreadyScheduled => {
                if let Some(state) = stands {
                    self.account_deletion_read(pressed, state);
                }
                self.account_deletion_forget_for(&confirmation);
                refused(CodeRefused::NotConfirmed, None)
            }
            DeletionError::WrongPassword
            | DeletionError::SentThenMoved
            | DeletionError::NotConfirmed
            | DeletionError::NotScheduled
            | DeletionError::NotSignedIn
            | DeletionError::SessionEnded => {
                self.account_deletion_forget_for(&confirmation);
                refused(CodeRefused::NotConfirmed, None)
            }
        })
    }

    /// A link that went out while the screen locked: wiped for another account, a sign-out or a closed vault; said once,
    /// as a toast, when the window is open (the gate is Ready) on an account page. Every window poll (`pump`) asks.
    pub(super) fn account_deletion_tell_late(&mut self) {
        let now = stamp(&self.engine);
        let open = self.open();
        let Some(made_for) = self.account_deletion.late.as_ref() else {
            return;
        };
        if !keeps_late(made_for, &now, open) {
            self.account_deletion.late = None;
            return;
        }
        if self.engine.gate() != GateState::Ready || self.showing.is_none() {
            return;
        }
        self.account_deletion.late = None;
        self.say(Said::done(LINK_SENT_LATE));
    }

    /// "I've opened the link" (DW-A81): `true` only when Beebeeb says the deletion is scheduled. A check that failed is
    /// said as one (a toast), so the page never says "not used" for an answer it did not get.
    pub(super) fn account_deletion_deletion_link_used(&mut self) -> bool {
        matches!(
            self.account_deletion_now(DeletionCall::LinkUsed),
            DeletionAnswered::LinkUsed(true)
        )
    }

    /// Cancel deletion (DW-A81), with the password asked over the page.
    pub(super) fn account_deletion_cancel_deletion_request(
        &mut self,
        confirmation: StepUp,
    ) -> Result<Deletion, Refused> {
        match self.account_deletion_now(DeletionCall::Cancel(confirmation)) {
            DeletionAnswered::Ended(answer) => answer,
            _ => Err(Refused::NotConfirmed),
        }
    }

    /// Undo deletion (DW-A82), with the password asked over the page: the same signed-in cancel.
    pub(super) fn account_deletion_undo_deletion(&mut self, confirmation: StepUp) -> Result<Deletion, Refused> {
        self.account_deletion_cancel_deletion_request(confirmation)
    }

    /// How the signed-in cancel ended. `Ok`: how the deletion stands after it, as Beebeeb says. `stands`: Beebeeb's
    /// state, read after a cancel it did not take or whose end is not known.
    fn account_deletion_ended(
        &mut self,
        pressed: Stamp,
        answer: Result<(), DeletionError>,
        stands: Option<StateRead>,
    ) -> Result<Deletion, Refused> {
        // A late answer: nothing is kept or said for a session or an account that is over.
        if stamp(&self.engine) != pressed {
            return Err(Refused::NotConfirmed);
        }
        let error = match answer {
            Ok(()) => {
                self.account_deletion.known = Some((pressed, Deletion::None));
                return Ok(Deletion::None);
            }
            Err(error) => error,
        };
        log(format!("account: the deletion was not cancelled ({})", error.words()));
        let Some(state) = stands else {
            return Err(match error {
                DeletionError::NotConfirmed | DeletionError::WrongPassword => Refused::NotConfirmed,
                _ => Refused::Offline,
            });
        };
        match self.account_deletion_read(pressed, state) {
            // Beebeeb said it takes nothing, and the schedule stands: the time to undo it has passed.
            Read::Known(deletion @ Deletion::Scheduled { .. }) if error == DeletionError::NotScheduled => {
                self.say(Said::failed(TOO_LATE_TO_UNDO, None, false));
                Ok(deletion)
            }
            // The cancel's answer was lost and the schedule stands: it did not land. Nothing changed; the dialog stays
            // for another try (never "it can no longer be undone").
            Read::Known(Deletion::Scheduled { .. }) => Err(Refused::Offline),
            Read::Known(deletion) => Ok(deletion),
            Read::NotKnown if error == DeletionError::Unconfirmed => Err(Refused::Unconfirmed),
            Read::NotKnown => Err(Refused::Offline),
            Read::Moved => Err(Refused::NotConfirmed),
        }
    }
}

#[cfg(test)]
#[path = "account_deletion_tests.rs"]
mod tests;
