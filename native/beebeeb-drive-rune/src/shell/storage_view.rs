//! The storage figure the sidebars show (`State::storage`): the signed-in account's used and total bytes.
//!
//! It belongs to ONE account. A sign-out and a change of account clear it at once (the sidebars then say the figure
//! is unavailable, never the earlier account's), and the figure of the account that signs in is read again on a
//! worker (the server answers it; the window never waits for it). A lock of the same account keeps it: the same
//! person comes back to the same figure. An answer is taken only while the account that asked is still the one
//! signed in with an open gate. A check that changed something makes the figure old: it is read again ([`Age`]).

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use beebeeb_engine::app::settings_api::AccountCallError;

use super::app::GateState;
use super::state::State;
use crate::frames::files::reread::Waker;
use crate::source::StorageSummary;

/// Reads the signed-in account's storage; it may block on the network, so it never runs on the window's thread.
pub type StorageReader = Arc<dyn Fn() -> Result<StorageSummary, AccountCallError> + Send + Sync>;

/// A read in flight, stamped with the account that asked for it.
pub struct Pending {
    account: String,
    answer: mpsc::Receiver<Result<StorageSummary, AccountCallError>>,
}

#[cfg(test)]
impl Pending {
    /// A read in flight for `account`, for a test.
    pub fn stamped(account: &str, answer: mpsc::Receiver<Result<StorageSummary, AccountCallError>>) -> Pending {
        Pending {
            account: account.to_owned(),
            answer,
        }
    }
}

/// A figure on screen is read again at most this often, as the window of the b does with its own.
const READ_AGAIN_EVERY: Duration = Duration::from_secs(60);

/// How old the figure on screen is.
#[derive(Default)]
pub struct Age {
    /// When Beebeeb last answered a read of it, a refusal too; `None` when no read of this account ended.
    answered: Option<Instant>,
    /// Something in the account changed since it was asked for.
    old: bool,
}

/// Forgets the figure: nothing of an account is shown without being that account's.
pub fn clear(s: &mut State) {
    s.storage = StorageSummary {
        used_bytes: 0,
        quota_bytes: 0,
    };
    s.storage_known = false;
    s.storage_split = None;
    s.storage_refused = false;
    s.storage_pending = None;
    s.storage_age = Age::default();
}

/// Reads the figure again for the account signed in now. Nothing is asked while the gate is closed, there is no
/// account, or no reader was wired (a scene or a `--db` window).
pub fn start_read(s: &mut State) {
    let (Some(reader), Some(account)) = (s.storage_reader.clone(), s.shell.app.account().map(str::to_owned)) else {
        return;
    };
    if s.shell.app.gate() != GateState::Ready {
        return;
    }
    s.storage_age.old = false;
    // The answer wakes the window, as a folder read's does.
    s.storage_pending = Some(ask(reader, account, s.folder_reads.waker.clone()));
}

/// A check changed something in the account, here or on another device: the figure on screen is from before it.
pub fn after_a_check(s: &mut State) {
    s.storage_age.old = true;
}

/// An old figure is read again, once in [`READ_AGAIN_EVERY`] at most and only for a window that is seen. It stays on
/// screen until the answer. No timer of its own: the engine's checks wake the window.
fn read_an_old_one(s: &mut State) {
    let long_ago = s.storage_age.answered.is_some_and(|at| at.elapsed() >= READ_AGAIN_EVERY);
    if s.storage_known && s.storage_age.old && long_ago && s.shell.main_is_visible() {
        start_read(s);
    }
}

/// Asks for the figure of `account` on a thread of its own; `wake` is called once it answered.
pub fn ask(reader: StorageReader, account: String, wake: Option<Waker>) -> Pending {
    let (send, answer) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(reader());
        if let Some(wake) = wake {
            wake();
        }
    });
    Pending { account, answer }
}

/// Beebeeb was reached (`shell::ask_again`): the figure that could not be read without it is read now, the app
/// start's own read included. Not while one is out, and not when Beebeeb refused it. `true`: it was asked.
pub fn ask_again(s: &mut State) -> bool {
    if s.storage_known || s.storage_refused || s.storage_pending.is_some() {
        return false;
    }
    start_read(s);
    s.storage_pending.is_some()
}

/// The session changed from what the last poll saw: `(gate, account)` then and now. Clears for a sign-out and for
/// another account, then reads again when an account has an open gate and no figure of its own. `true`: the
/// window changed.
pub fn session_moved(s: &mut State, was: (GateState, Option<&str>), now: (GateState, Option<&str>)) -> bool {
    let account_left = was.1 != now.1;
    let signed_out = now.0 == GateState::SignedOut;
    let mut changed = false;
    if (account_left || signed_out) && s.storage_reader.is_some() {
        clear(s);
        changed = true;
    }
    if now.0 == GateState::Ready && now.1.is_some() && !s.storage_known && s.storage_pending.is_none() {
        start_read(s);
    }
    changed
}

/// Takes the answer of a read that finished, or asks for one when the figure is old. `true`: the figure changed.
pub fn poll(s: &mut State) -> bool {
    let Some(pending) = &s.storage_pending else {
        read_an_old_one(s);
        return false;
    };
    let answer = match pending.answer.try_recv() {
        Ok(answer) => answer,
        Err(mpsc::TryRecvError::Empty) => return false,
        Err(mpsc::TryRecvError::Disconnected) => Err(AccountCallError::ServerError),
    };
    let asked_for = pending.account.clone();
    s.storage_pending = None;
    s.storage_age.answered = Some(Instant::now());
    // Another account, a sign-out or a lock moved on while it was read: the answer is not shown.
    if s.shell.app.account() != Some(asked_for.as_str()) || s.shell.app.gate() != GateState::Ready {
        s.storage_age.old = true;
        return false;
    }
    let figure = match answer {
        Ok(figure) => figure,
        Err(kind) => {
            s.storage_refused = !kind.asks_again();
            s.storage_age.old |= kind.asks_again();
            return false;
        }
    };
    s.storage = figure;
    s.storage_known = true;
    true
}
