//! What becomes of the databases that were moved aside (`crate::moved_aside`), at each start once the local data is the
//! session's account's.
//!
//! What one still had to send is kept first, when that did not happen as it was moved (the app stopped, or an older
//! version left it): in the app's kept folder, told like a lost folder's. After that its content is needed for two more
//! things: the check of the files on disk that a fresh database owes, and the sealed copies kept beside it. It goes when
//! neither is left, or, whatever that check still owes, when the account's data was thrown away. A corrupt one cannot
//! say what it had to send: it stays while a staging folder holds a copy nothing else names. Every doubt keeps it.

use super::lost_folder_keep::LostFolderWord;
use super::{CredentialStores, Engine};
use crate::account_binding::{Identity, same_account};
use crate::config::DesktopConfig;
use crate::local_state::RebuiltCheck;
use crate::moved_aside::{self, MovedAside, Why};
use crate::sign_out::waiting::{WaitingChanges, WriteState, staged_copy_exists};
use crate::state_db::StateDb;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const UNREADABLE: &str = "a database moved aside could not be read";

impl<C: CredentialStores> Engine<C> {
    /// See the module. `live`: the database in use. `thrown_away`: this start removed the data of the account before.
    pub(super) fn settle_moved_aside(&self, live: &StateDb, session: &Identity, sync_root: &Path, thrown_away: bool) {
        let state_dir = &self.config.state_dir;
        let Ok(asides) = moved_aside::list(state_dir) else {
            tracing::warn!("the databases moved aside could not be read");
            return;
        };
        let may_go = thrown_away || matches!(RebuiltCheck::read(state_dir), Ok(None));
        for aside in asides {
            let removed = self
                .copies_it_leaves(&aside, live, session, sync_root)
                .and_then(|left| if may_go { self.remove_aside(&aside, &left).map(|()| true) } else { Ok(false) });
            match removed {
                Ok(true) => tracing::info!("a database moved aside was removed"),
                Ok(false) => {}
                Err(reason) => tracing::info!(reason, "a database moved aside stays"),
            }
        }
    }

    /// The staged copies that are left of `aside` and that nobody needs, once what it had to send is kept. `Err` (a
    /// fixed word): it is still needed.
    fn copies_it_leaves(
        &self,
        aside: &MovedAside,
        live: &StateDb,
        session: &Identity,
        sync_root: &Path,
    ) -> Result<Vec<PathBuf>, &'static str> {
        let opened = StateDb::open(&aside.path).and_then(|db| db.has_account_data().map(|_| db));
        let left = match opened {
            Ok(db) => self.keep_what_it_had_to_send(aside, &db, session, sync_root)?,
            Err(error) if crate::local_state::is_corrupt_state_db_error(&error) => Vec::new(),
            Err(_) => return Err(UNREADABLE),
        };
        // One that says it is the whole list is believed only for a lost folder's.
        let may_not_know_all = aside.why == Why::Corrupt || left.is_empty();
        let roots = crate::engine_bridge::finder_staging_candidates(self.identity);
        if may_not_know_all && self.is_corrupt(aside) && moved_aside::has_loose_copies(live, &roots) {
            return Err("staged copies are there that nothing names");
        }
        // Only an empty folder goes this way.
        match std::fs::remove_dir(aside.sealed_folder()) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err("sealed copies need it"),
            _ => Ok(left),
        }
    }
}
