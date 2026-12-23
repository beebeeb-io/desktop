//! 0.9.4: a delete that ends without being sent: the item is here again, it is listed (`state_db/refused_deletes.rs`),
//! and the person is told. So is a move of what somebody else shared itself.

use super::*;
use crate::state_db::DeleteEnd;
use std::sync::atomic::AtomicBool;

/// A refusal nobody was told of yet: of any item, and of what somebody else shared itself. The runner's pulse says each
/// once ([`take_untold`]), however many items there were.
static OWN_UNTOLD: AtomicBool = AtomicBool::new(false);
static SHARED_UNTOLD: AtomicBool = AtomicBool::new(false);

/// A change of an item somebody else shared to be looked at only, refused before anything is queued.
#[derive(Debug)]
#[cfg_attr(not(unix), allow(dead_code))]
pub struct SharedReadOnly {
    pub operation: &'static str,
    /// The item is what was shared itself, not something in it.
    pub share_root: bool,
}

impl SharedReadOnly {
    /// What the person is told in place of the text, for a delete or a move of what was shared itself.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn words(&self) -> Option<&'static str> {
        (self.share_root && matches!(self.operation, "delete" | "move")).then_some(crate::drive_v2::status::SOMEBODY_ELSES)
    }
}

impl std::fmt::Display for SharedReadOnly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "read-only shared item cannot be changed from Finder during {}", self.operation)
    }
}

impl std::error::Error for SharedReadOnly {}

/// How many stopped deletes one transaction takes back.
const BATCH: usize = 256;

/// A delete was not done, or (`share_root`) a delete or move of what somebody else shared itself. A flag: never waits, also
/// in a callback.
pub(crate) fn tell_refused(share_root: bool) {
    if share_root { &SHARED_UNTOLD } else { &OWN_UNTOLD }.store(true, Ordering::SeqCst);
}

/// Whether `file_id` is what somebody else shared itself.
pub(super) fn is_share_root(db: &StateDb, file_id: &str) -> bool {
    matches!(db.get_file_contract_state(file_id), Ok(Some(item)) if item.is_share_root())
}

/// What was not told since the last call: `(any item, what somebody else shared itself)`.
pub(crate) fn take_untold() -> (bool, bool) {
    (
        OWN_UNTOLD.swap(false, Ordering::SeqCst),
        SHARED_UNTOLD.swap(false, Ordering::SeqCst),
    )
}

impl EngineBridge {
    /// Whether `op` is a delete that ends with this failure: refused for good, or its last try. Not one the server has no
    /// item for (404): there is nothing to bring back.
    pub(super) fn is_ended_delete(op: &PendingOperation, origin: &crate::state_db::OpOrigin, error: &anyhow::Error) -> bool {
        op.kind == OperationKind::TrashFile
            && *origin != crate::state_db::OpOrigin::Backup
            && error_http_status(error) != Some(404)
    }

    /// The delete `op`, sent under `claim_id`, ends here ([`Self::is_ended_delete`]): it leaves the queue, its item is
    /// here again, only online, and the person is told. `refused`: by the server, else its tries are used up. `false`:
    /// the queue moved on, nothing is written.
    pub(super) fn put_back_a_delete(
        &self,
        op: &PendingOperation,
        claim_id: &str,
        refused: bool,
    ) -> Result<bool, EngineError> {
        let share_root = op.file_id.as_deref().is_some_and(|id| is_share_root(&self.db, id));
        let end = DeleteEnd { refused, share_root, at: now_secs() };
        if !self.db.drop_refused_trash(op, claim_id, Some(end))? {
            return Ok(false);
        }
        // Its entry is made by the next tick's placeholder pass, one for all of them.
        crate::state_db::note_places_freed();
        tell_refused(share_root);
        tracing::info!(op_id = %op.op_id, refused, shared = share_root, "a delete was not done; the item is put back");
        Ok(true)
    }

    /// The deletes an older version left at rest end the same way ([`crate::state_db::StateDb::take_back_stopped_deletes`]).
    pub(super) fn take_back_stopped_deletes(&self, now: i64) -> Result<(), EngineError> {
        let mut all = 0;
        while !self.is_stopping() {
            let taken = self.db.take_back_stopped_deletes(BATCH, now)?;
            all += taken;
            if taken < BATCH {
                break;
            }
        }
        if all > 0 {
            crate::state_db::note_places_freed();
            tell_refused(false);
            tracing::info!(taken_back = all, "engine start: deletes that were not done are put back");
        }
        Ok(())
    }
}
