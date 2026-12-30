//! What was typed in a file that is not here any more (its share ended, or it was deleted for good elsewhere) and never saved
//! becomes a new file at the account's own top level. Its draft (`office_recovery.rs`) is only offered in the editor of that
//! file, which does not open without a row.
//!
//! [`Engine::drafts_go_home`] waits until this run has read the account's list and the list of its shares: before that every
//! file can look gone.
//!
//! BLOCKS: the disk and the database. Must not: touch the draft of a file that has a row; log a name or an id; take a draft
//! away before its file is in the queue.

use std::time::Instant;

use zeroize::Zeroizing;

use super::office_recovery::{kind_of, split_content_id, split_name, text_of};
use super::{CredentialStores, Engine};
use crate::account::SessionGeneration;
use crate::engine_bridge::{note_home, shares_read_since};

/// What a look at the kept drafts did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftsHome {
    /// The list of the account or of its shares was not read since `since`: ask again.
    NotYet,
    /// Every draft was looked at; so many are files now.
    Done(usize),
}

/// The name of a file made of a draft that names none, by what the draft is.
fn name_without_one(plain: &[u8]) -> &'static str {
    match kind_of(plain) {
        _ if text_of(plain).is_some() => "Unsaved text.txt",
        Some(2) => "Unsaved workbook.xlsx",
        Some(3) => "Unsaved presentation.pptx",
        _ => "Unsaved document.docx",
    }
}

impl<C: CredentialStores> Engine<C> {
    /// WRITES, a worker's: each draft of `ids` whose file is not here any more becomes a new own file, or the next version
    /// of the own file a save of it made since this sign-in, while nothing else was saved in that one.
    pub fn drafts_go_home(
        &self,
        session: SessionGeneration,
        ids: &[String],
        since: Instant,
        device: &str,
        hhmm: &str,
    ) -> DraftsHome {
        if !self.first_list_is_in(session) || !shares_read_since(since) {
            return DraftsHome::NotYet;
        }
        let (mut made, mut kept) = (0, false);
        for id in ids {
            // What an earlier save of it became is not asked: the draft can hold words that save did not have.
            if self.not_here_any_more(session, id).is_none() {
                continue;
            }
            let Ok(plain) = self.take_office_snapshot_for(session, id) else {
                continue;
            };
            let of = split_name(&plain).0;
            let name = of.as_ref().map_or_else(|| name_without_one(&plain), |of| of.name);
            let copy = match text_of(&plain) {
                Some(text) => self.save_text_at_the_top_for(session, id, name, text, device, hhmm),
                None => {
                    let package = Zeroizing::new(split_content_id(&plain).1.to_vec());
                    self.save_office_at_the_top_for(session, id, name, &package, device, hhmm)
                }
            };
            let Ok(copy) = copy else {
                kept = true;
                continue;
            };
            made += 1;
            // A draft written again meanwhile holds other words: it stays.
            let _ = self.discard_office_snapshot_if_same(session, id, &plain);
            if of.is_some_and(|of| of.shared)
                && let Ok(state) = self.local_state_for_changes()
                && state.session() == session
            {
                let _ = state.with(|db| note_home(db, &copy.id, &copy.name));
            }
        }
        if kept {
            tracing::warn!("kept words of an item that is not here any more could not become a file now; they are kept");
        }
        DraftsHome::Done(made)
    }

    /// Whether the account's file list has arrived in the local state of `session`. `false` also when that can not be asked.
    fn first_list_is_in(&self, session: SessionGeneration) -> bool {
        let Some(state) = self.local_state().ok().filter(|state| state.session() == session) else {
            return false;
        };
        matches!(state.with(|db| db.get_sync_cursor()), Ok(Ok(Some(_))))
    }
}
