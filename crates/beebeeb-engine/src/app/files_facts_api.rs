//! What the Files window's sidebar says about the account beside the list, for a host without a UI toolkit: how
//! many files are kept on this PC and what the storage in use is made of ([`Engine::files_facts_since`]).
//!
//! Read from the signed-in account's local state, through the account-bound handle (task 2488): a state that is not
//! the session's answers nothing. The answer carries the session it was read for, for the host to compare.
//!
//! BLOCKS: the figures come from one read of every row of the local state; call it from a worker, and only after a change (never
//! per frame). Asked with the number of the last read, it reads no row when nothing changed. No network. Must not: log or return a name or a path.

use super::{CredentialStores, Engine, LocalStateRefused};
use crate::account::SessionGeneration;
use crate::drive_v2::model::sidebar_figures;

#[cfg(test)]
#[path = "files_facts_api_tests.rs"]
mod tests;

/// The figures, and the session they were read for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FilesFacts {
    pub session: SessionGeneration,
    /// Files kept on this PC (pinned, by their own pin or a folder's).
    pub available_offline: u32,
    /// Bytes of the files outside Backups that are no photo or video.
    pub files_bytes: i64,
    /// Bytes of the photos and videos outside Backups.
    pub photos_bytes: i64,
    /// Bytes of everything under Backups.
    pub backups_bytes: i64,
}

/// The answer of [`Engine::files_facts_since`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FactsRead {
    /// Nothing they come from changed since `held`.
    Same,
    /// Read now. `mark`: the number to hand back at the next ask; `None`: not known, so the next ask reads.
    Read { facts: FilesFacts, mark: Option<i64> },
}

impl<C: CredentialStores> Engine<C> {
    /// The figures, read now.
    pub fn files_facts(&self) -> Result<FilesFacts, LocalStateRefused> {
        match self.files_facts_since(None)? {
            FactsRead::Read { facts, .. } => Ok(facts),
            // Only ever the answer to a number that was handed in.
            FactsRead::Same => Err(LocalStateRefused::Unreadable),
        }
    }

    /// The figures, unless nothing they come from changed since the read that answered the number `held`
    /// (`state_db/files_mark.rs`): then no row is read. The caller hands in only a number it got under the session
    /// and the account that are here now.
    pub fn files_facts_since(&self, held: Option<i64>) -> Result<FactsRead, LocalStateRefused> {
        // First: a session change during the read makes the facts older than the session, never newer.
        let session = self.acct.session_generation();
        let read = self.local_state()?.with(|db| {
            // Before the rows: a change during the read is read once more, and never missed. A number that cannot be
            // read is no number.
            let mark = db.files_mark().ok().flatten();
            if mark.is_some() && mark == held {
                return Ok(None);
            }
            sidebar_figures(db).map(|figures| Some((figures, mark)))
        })?;
        let Some((figures, mark)) = read.map_err(|_| LocalStateRefused::Unreadable)? else {
            return Ok(FactsRead::Same);
        };
        let (available_offline, (files_bytes, photos_bytes, backups_bytes)) = figures;
        Ok(FactsRead::Read {
            facts: FilesFacts {
                session,
                available_offline,
                files_bytes,
                photos_bytes,
                backups_bytes,
            },
            mark,
        })
    }
}
