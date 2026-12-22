//! M13: an upload found its staged copy damaged (a power cut, a bad disk). Nothing of it is on the server: the session
//! was given up before its last chunk. The bytes on disk in the sync folder are never touched.

use super::*;
use crate::staged_payload::{StagedCopyDamaged, StagedPayload};

impl EngineBridge {
    /// How the attempt that found it ends: a retry when the sync folder still holds the very bytes that were staged (a
    /// new copy of them took the damaged one's place), else a park the person sees.
    pub(super) fn after_damaged_copy(
        &self,
        op: &PendingOperation,
        claim: Option<&ClaimedOp>,
        sync_root: &Path,
    ) -> EngineError {
        if let Some(claim) = claim
            && self
                .stage_again_from_sync_folder(op, claim, sync_root)
                .unwrap_or(false)
        {
            tracing::warn!(op_id = %op.op_id, "upload: the staged copy was damaged; it is taken again from the sync folder");
            return anyhow::Error::new(StagedCopyDamaged).into();
        }
        anyhow::Error::new(ParkNow(ParkReason::PayloadDamaged)).into()
    }

    /// `true`: the op names a new copy with the hash the damaged one was given. Any doubt is `false`.
    fn stage_again_from_sync_folder(
        &self,
        op: &PendingOperation,
        claim: &ClaimedOp,
        sync_root: &Path,
    ) -> anyhow::Result<bool> {
        let (Some(file_id), Some(damaged)) = (op.file_id.as_deref(), op.payload_path.as_deref()) else {
            return Ok(false);
        };
        let Some(hash) = self.db.staged_payload_hash(damaged)? else {
            return Ok(false);
        };
        let Some(row) = self.db.get_file(file_id)? else {
            return Ok(false);
        };
        let place = local_file_path_under_sync_root(sync_root, &row.path)?;
        // Task 2407: the row's own file only, never another one its name reaches.
        crate::name_alias::refuse_conflict_below(sync_root, &place)?;
        // Reading a placeholder that is not wholly on disk would fetch it.
        #[cfg(target_os = "windows")]
        if !crate::windows_cf::placeholders::fully_on_disk(&place) {
            return Ok(false);
        }
        let staged = StagedPayload::copy(self.db.clone(), &place, self.finder_staging_root()?)?;
        if staged.content_hash()? != hash
            || !self
                .db
                .swap_staged_payload_claimed(&op.op_id, &claim.claim_id, damaged, staged.path())?
        {
            return Ok(false);
        }
        staged.retain();
        crate::staged_payload::remove_or_log(&self.db, Path::new(damaged));
        Ok(true)
    }
}
