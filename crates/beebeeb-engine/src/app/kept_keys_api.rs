//! The accounts whose key is still on this computer beside the one that is signed in: how many there are, and taking
//! those keys away when a person says so.
//!
//! An account that signed in here and did not sign out keeps its key in a slot of its own
//! (`credential_stores::AccountSlots`). The credential store is asked for the names of those slots only, never for a key.
//! Whose they are is not known here beyond a server id, so only a number is handed out.
//!
//! An account with changes that still wait on this computer is in neither answer, and keeps its key: the database is its
//! own and something in it waits (`account_switch` leaves it for its return), one that was moved aside is, or unsaved work
//! in a document was put aside at a switch. Waiting work that names no account, or a database that cannot say, could be
//! anybody's: then no account is counted and no key goes.
//!
//! An account that waits in the list of accounts on this computer (`account_switch`) is still signed in here: it is in
//! neither answer. Its own Sign out in that list takes its key.
//!
//! Must not: read, copy or log a key; touch the working key, the session, a lock entry or anything of the account that is
//! signed in; log an id or a number of accounts.

use std::path::Path;

use super::lost_folder_keep::has_unsent_changes;
use super::{CredentialStores, Engine};
use crate::account::SessionGeneration;
use crate::keychain::AuthSecretStore;
use crate::moved_aside::{self, Why};
use crate::state_db::{ReadOnlyOpenError, StateDb};

impl<C: CredentialStores> Engine<C> {
    /// How many accounts, other than the one signed in, have a key on this computer that
    /// [`Self::forget_other_accounts_keys`] would take away. `None`: not known (nobody is signed in, the screen is locked,
    /// or the credential store or the local data could not say). READS the credential store and the disk: call it from a
    /// worker thread.
    pub fn other_accounts_with_a_key(&self) -> Option<usize> {
        let session = self.person_session(|_, turn| turn).ok()?;
        let others = self.other_accounts_keys().ok()?;
        self.acct.session_unchanged_since(session).then_some(others.len())
    }

    /// WRITES (the credential store), only for `session`, the one on screen: the keys
    /// [`Self::other_accounts_with_a_key`] counts are read again and removed, and nothing else is. Such an account signs in
    /// with its twelve words the next time. The number of keys that went; `Err`: nothing was removed, or a key stayed. BLOCKS
    /// on the engine's runtime: call it from a worker thread.
    #[allow(clippy::result_unit_err)] // every refusal is told the same way, and a count of what stayed is asked again
    pub fn forget_other_accounts_keys(&self, session: SessionGeneration) -> Result<usize, ()> {
        let _step = self.runtime.block_on(self.transition.lock());
        self.person_session(|_, _| ()).map_err(|_| ())?;
        // The databases are read before the writes are held: a lock of the screen waits for those.
        let others = self.other_accounts_keys()?;
        // Who is signed in is still who the list was read for, and stays that while the keys go.
        let _writes = self.writes.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !self.acct.session_unchanged_since(session) {
            return Err(());
        }
        let vault = self.vault();
        // Every removal is tried.
        let gone = others.iter().filter(|user_id| vault.forget_kept_key(user_id).is_ok()).count();
        if gone < others.len() {
            tracing::warn!("a stored key of another account on this computer could not be removed");
            return Err(());
        }
        tracing::info!("the stored keys of the other accounts on this computer were removed");
        Ok(gone)
    }

    /// The accounts both answers are about. `Err`: it cannot be told.
    fn other_accounts_keys(&self) -> Result<Vec<String>, ()> {
        let vault = self.vault();
        let mut others = vault.other_kept_keys().map_err(|_| ())?;
        // One that waits in the account list is still signed in; a store that cannot say counts as that.
        others.retain(|user_id| {
            self.parked_store(user_id).is_some_and(|store| matches!(store.holds_session_token(), Ok(false)))
        });
        if others.is_empty() {
            return Ok(others);
        }
        let own = vault.session_owner().map_err(|_| ())?.ok_or(())?;
        let waiting = self.accounts_with_waiting_changes(&own)?;
        others.retain(|user_id| {
            !waiting.iter().any(|owner| owner.eq_ignore_ascii_case(user_id)) && !self.keeps_unsaved_aside(user_id)
        });
        Ok(others)
    }

    /// The accounts, other than `own`, a database in the state folder holds waiting changes of: the one in use, and
    /// those moved aside.
    fn accounts_with_waiting_changes(&self, own: &str) -> Result<Vec<String>, ()> {
        let state_dir = &self.config.state_dir;
        let in_use = crate::state_paths::state_db_path_from_state_dir(state_dir);
        let mut waiting = Vec::new();
        waiting.extend(waits_in(&in_use, own, |db| !nothing_waits(db))?);
        for aside in moved_aside::list(state_dir).map_err(|_| ())? {
            // A damaged one cannot say what it had to send, nor surely whose it is. A start settles it.
            if aside.why == Why::Corrupt {
                return Err(());
            }
            let sealed_copies = aside.sealed_folder().symlink_metadata().is_ok();
            waiting.extend(waits_in(&aside.path, own, |db| {
                // Once its changes were kept for the person, only the sealed copies beside it still need its account.
                sealed_copies || !(matches!(db.changes_kept_aside(), Ok(true)) || nothing_waits(db))
            })?);
        }
        Ok(waiting)
    }
}

/// The account of the database at `path` when it is not `own` and `waits` says something of it waits. `Err`: it could not
/// be read, or something waits and no account is named.
fn waits_in(path: &Path, own: &str, waits: impl FnOnce(&StateDb) -> bool) -> Result<Option<String>, ()> {
    let db = match StateDb::open_read_only(path) {
        Ok(db) => db,
        Err(ReadOnlyOpenError::NotFound) => return Ok(None),
        Err(_) => return Err(()),
    };
    let owner = db.owner().map_err(|_| ())?.and_then(|owner| owner.user_id);
    let owner = owner.map(|id| id.trim().to_string()).filter(|id| !id.is_empty());
    if owner.as_deref() == Some(own.trim()) || !waits(&db) {
        return Ok(None);
    }
    owner.map(Some).ok_or(())
}

/// Nothing in `db` waits to be sent or for an answer. What cannot be read counts as waiting, and so does a file whose
/// content was never compared: its copy here may be the only one.
fn nothing_waits(db: &StateDb) -> bool {
    matches!(has_unsent_changes(db), Ok(false))
        && matches!(db.work_waiting_for_a_person(), Ok(None))
        && db.guarded_paths().is_ok_and(|paths| paths.is_empty())
}

#[cfg(test)]
#[path = "kept_keys_api_tests.rs"]
mod tests;
