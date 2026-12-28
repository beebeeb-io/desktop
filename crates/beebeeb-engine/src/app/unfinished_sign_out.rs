//! A sign-out that did not finish is never taken for one that did. It can stop short in two ways:
//!
//! - **A stop whose end was never confirmed.** A stop takes the engine out of its slot before it knows whether the
//!   engine's task ends (`EngineRunner::abort` consumes it). When the task's end is not confirmed, it may still run
//!   with the keys, and the account's `engine_stop_unconfirmed` is the only record left of it ([`record_the_stop`], at
//!   both stop sites: `Engine::stop_runner` and a start's step 2). An empty slot then answers from that record:
//!   `SyncStop::Unconfirmed`, never `WasNotRunning`, until Beebeeb restarts (the record lives in memory only). So a
//!   sign-out pressed again is refused with the same words ("Quit and reopen Beebeeb"): it deletes nothing, neither
//!   clears the credential store nor ends the session at the server while that task may hold the keys. Every other stop
//!   sees the same answer (a vault lock reports it; File Explorer's Repair and turn-off refuse on it). 0.8.x kept this
//!   gate in its sign-out (`stop_engine_for_sign_out`).
//! - **A Windows stop whose task ended, but whose File Explorer callbacks were not revoked**
//!   (`AbortOutcome::RevokeFailed`) is not that record: nothing holds
//!   the keys, so a sign-out goes on and clears them (refusing would only keep them on the PC longer), and so does the
//!   strong unlock. The callbacks may still be registered, so no start runs until a restart (`windows_cf`'s fence, read
//!   at a start's step 1), and the stop still answers `Unconfirmed` to the callers that need File Explorer let go.
//! - **A clear cut short.** A sign-out's clear removes the session token first, then the key, the address and the owner
//!   tags (`AuthVault::clear_session`). A crash, a power loss or a removal that failed in between leaves a key or an
//!   owner tag with no token. The next start finishes that clear before it reads whether a session is stored
//!   (`signin::key_owner::complete_pending_clear`), in the account's slot and in a 0.8.x PC's flat layout, as 0.8.x's
//!   Windows start did. Not on macOS: `complete_pending_clear`'s own rule (a Mac keeps a key after the server refused
//!   its token, on purpose).
//! - **An account that waited in the list, signed out while the store kept something of it.** Its token is gone, so
//!   the list no longer shows it. Its id stands in `accounts-to-forget`, and the next start removes the rest
//!   ([`Engine::finish_forgotten_accounts`]); an account that signed in again since is only taken out of that note.
//!
//! Must not: log a key, a token, an address or an id (the log lines are fixed words).

use std::sync::atomic::Ordering;

use zeroize::Zeroizing;

use crate::account::AccountRuntime;
#[cfg(not(target_os = "macos"))]
use crate::keychain::AuthSecretStore;
use crate::keychain::AuthVault;
use crate::runner::AbortOutcome;
#[cfg(not(target_os = "macos"))]
use crate::signin::key_owner;

use super::{CredentialStores, Engine, SyncStop};

/// What a stop answers when the engine slot is empty: `Unconfirmed` while an earlier stop of this account was never
/// confirmed (its task may still run), else `WasNotRunning`.
pub(super) fn stop_of_an_empty_slot(acct: &AccountRuntime) -> SyncStop {
    if acct.engine_stop_unconfirmed.load(Ordering::SeqCst) {
        SyncStop::Unconfirmed
    } else {
        SyncStop::WasNotRunning
    }
}

/// A stop's answer from what the engine's abort achieved, and its record: `Stopped` when the task ended and (Windows)
/// File Explorer's callbacks were revoked. Else `Unconfirmed`, and: the task's end not confirmed sets the account's
/// record (every start and every sign-out refuses until a restart); the task ended with the callbacks not revoked
/// fences the start alone ([`fence_the_start`]).
pub(super) fn record_the_stop(acct: &AccountRuntime, outcome: &AbortOutcome) -> SyncStop {
    record_the_stop_with(acct, outcome, fence_the_start)
}

/// [`record_the_stop`] with the start's fence given, so a test sees it asked on any OS (and a Windows test process is
/// not fenced for the tests after it).
fn record_the_stop_with(acct: &AccountRuntime, outcome: &AbortOutcome, fence_the_start: impl FnOnce()) -> SyncStop {
    if outcome.is_stopped() {
        return SyncStop::Stopped;
    }
    if outcome.task_confirmed() {
        fence_the_start();
    } else {
        acct.engine_stop_unconfirmed.store(true, Ordering::SeqCst);
    }
    SyncStop::Unconfirmed
}

/// Windows: no start of sync in this process until a restart (File Explorer's callbacks may still be registered).
/// `RevokeFailed`, its only cause, exists on Windows only.
fn fence_the_start() {
    #[cfg(target_os = "windows")]
    crate::windows_cf::refuse_unconfirmed_stop();
}

/// Whether a session end (a sign-out, the strong unlock's replacement) that stopped with `stopped` is refused: only
/// while an engine task may still hold the keys, that is this stop's or an earlier one's task end not confirmed (the
/// record). A Windows stop whose task ended with its callbacks not revoked answers `Unconfirmed` and refuses nothing.
pub(super) fn a_task_may_hold_the_keys(acct: &AccountRuntime, stopped: SyncStop) -> bool {
    stopped == SyncStop::Unconfirmed && acct.engine_stop_unconfirmed.load(Ordering::SeqCst)
}

impl<C: CredentialStores> Engine<C> {
    /// The account's credential slot at start, after a clear that was cut short is finished (in the flat layout too).
    /// [`Engine::restore`] reads the stored session through it, in its step, so nothing reads a leftover first.
    pub(super) fn vault_at_start(&self) -> AuthVault<C::Store> {
        #[cfg(not(target_os = "macos"))]
        {
            if finish_a_clear_cut_short(&mut self.vault()) {
                tracing::warn!("startup: finished an interrupted credential clear");
            }
            if let Some(flat) = self.stores.legacy_flat(self.identity)
                && finish_a_clear_cut_short(&mut AuthVault::new(flat))
            {
                tracing::warn!("startup: finished an interrupted credential clear of the old layout");
            }
        }
        self.vault()
    }

    fn refused_clear_note(&self) -> std::path::PathBuf {
        self.config.state_dir.join("sign-out-unfinished")
    }
    pub(super) fn note_refused_clear(&self, token: &str) {
        let _ = std::fs::create_dir_all(&self.config.state_dir);
        if std::fs::write(self.refused_clear_note(), session_mark(token)).is_err() {
            tracing::warn!("sign-out: the note for the next start could not be written");
        }
    }
    pub(super) fn forget_refused_clear_note(&self) {
        let _ = std::fs::remove_file(self.refused_clear_note());
    }
    /// A sign-out the store refused is finished at the start (macOS too). `true`: the store refuses again.
    pub(super) fn finish_refused_clear(&self) -> bool {
        let Ok(note) = std::fs::read_to_string(self.refused_clear_note()) else { return false };
        let mut vault = self.vault();
        let token = match vault.session_token() {
            Ok(token) => token.map(|token| Zeroizing::new(token.expose_for_request().to_string())),
            Err(_) => return true,
        };
        // Another session is stored: the note is not about it.
        if token.as_ref().is_some_and(|token| session_mark(token) != note.trim()) {
            self.forget_refused_clear_note();
            return false;
        }
        super::credential_stores::clear_legacy_flat(self.identity, &self.stores);
        let cleared = vault.clear_session();
        // Again: the first try may not have reached the server, and the store may not have kept it as owed.
        if let Some(token) = token {
            super::session_revoke::revoke_detached(self.client.clone(), self.config.api_base.clone(), token.to_string(), self.owed.clone());
        }
        if cleared.is_err() {
            return true;
        }
        self.forget_refused_clear_note();
        false
    }

    fn accounts_to_forget_note(&self) -> std::path::PathBuf {
        self.config.state_dir.join("accounts-to-forget")
    }

    /// The signed-out accounts the credential store kept something of, one id per line.
    fn accounts_to_forget(&self) -> Vec<String> {
        std::fs::read_to_string(self.accounts_to_forget_note())
            .map(|text| text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
            .unwrap_or_default()
    }

    fn write_accounts_to_forget(&self, ids: &[String]) -> std::io::Result<()> {
        let path = self.accounts_to_forget_note();
        if ids.is_empty() {
            return match std::fs::remove_file(&path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            };
        }
        let temporary = path.with_extension("new");
        let mut text = ids.join("\n");
        text.push('\n');
        {
            use std::io::Write;
            let mut file = std::fs::File::create(&temporary)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
        }
        std::fs::rename(&temporary, &path)
    }

    /// The next start removes what the credential store kept of `user_id`. `true`: the note stands on disk.
    pub(super) fn note_account_to_forget(&self, user_id: &str) -> bool {
        let _ = std::fs::create_dir_all(&self.config.state_dir);
        let mut ids = self.accounts_to_forget();
        if ids.iter().any(|id| id == user_id) {
            return true;
        }
        ids.push(user_id.to_string());
        self.write_accounts_to_forget(&ids).is_ok()
    }

    /// `user_id` signed in again, or nothing of it is left: the next start leaves it alone.
    pub(super) fn drop_account_to_forget(&self, user_id: &str) {
        let mut ids = self.accounts_to_forget();
        let before = ids.len();
        ids.retain(|id| id != user_id.trim());
        if ids.len() != before && self.write_accounts_to_forget(&ids).is_err() {
            tracing::warn!("account switch: the note of signed-out accounts was not updated");
        }
    }

    /// At the start, in its step: what the credential store kept of the accounts in the note is removed. An account
    /// that is signed in here, in use or waiting in the list, is only taken out of the note. A read that fails
    /// deletes nothing, and the note stays for the next start.
    pub(super) fn finish_forgotten_accounts(&self) {
        let ids = self.accounts_to_forget();
        if ids.is_empty() {
            return;
        }
        let mut vault = self.vault();
        let (Ok(token), Ok(owner)) = (vault.session_token(), vault.session_owner()) else { return };
        // A session of an unknown account can be the one of an account in the note.
        if token.is_some() && owner.is_none() {
            return;
        }
        let in_use = owner.filter(|_| token.is_some());
        for id in ids {
            let Some(store) = self.parked_store(&id) else {
                self.drop_account_to_forget(&id);
                continue;
            };
            let Ok(waiting) = store.load_session_token() else { continue };
            if waiting.is_some() || in_use.as_deref().is_some_and(|owner| owner.trim() == id) {
                self.drop_account_to_forget(&id);
                continue;
            }
            let cleared = super::account_switch::clear_parked(&store);
            let forgotten = vault.forget_account_key(&id);
            if cleared.is_ok() && forgotten.is_ok() {
                self.drop_account_to_forget(&id);
                tracing::info!("startup: the rest of a signed-out account was removed");
            } else {
                tracing::warn!("startup: the rest of a signed-out account could not be removed");
            }
        }
    }
}

/// Names a session on disk without its token.
fn session_mark(token: &str) -> String {
    use sha2::Digest as _;
    format!("{:x}", sha2::Sha256::digest(token.as_bytes()))
}

/// [`key_owner::complete_pending_clear`] on one layout: `true` when it removed something. A removal that fails is
/// logged by fixed words and tried again at the next start; a sign-in meanwhile removes a key that is not its account's
/// before it stores its token, or is refused (`key_owner::remove_foreign_key`).
#[cfg(not(target_os = "macos"))]
fn finish_a_clear_cut_short<S: AuthSecretStore>(vault: &mut AuthVault<S>) -> bool {
    match key_owner::complete_pending_clear(vault) {
        Ok(removed) => removed,
        Err(_) => {
            tracing::warn!("startup: an interrupted credential clear could not be finished");
            false
        }
    }
}

#[cfg(test)]
#[path = "unfinished_sign_out_tests.rs"]
mod tests;
