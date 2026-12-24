//! M13: an upload found its staged copy damaged (a power cut, a bad disk). Nothing of it is on the server: the session
//! was given up before its last chunk. The bytes on disk in the sync folder are never touched.

use super::*;
use crate::staged_payload::{StagedCopyDamaged, StagedPayload};

/// Windows: another program has the file open or locked (`ERROR_SHARING_VIOLATION`, `ERROR_LOCK_VIOLATION`).
fn is_in_use(error: &anyhow::Error) -> bool {
    cfg!(target_os = "windows")
        && error
            .chain()
            .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
            .any(|cause| matches!(cause.raw_os_error(), Some(32 | 33)))
}

impl EngineBridge {
    /// How the attempt that found it ends: a retry when a new copy from the sync folder took the damaged one's place, or
    /// when that file could not be read just now (open in a program); else a park the person sees.
    pub(super) fn after_damaged_copy(
        &self,
        op: &PendingOperation,
        claim: Option<&ClaimedOp>,
        sync_root: &Path,
    ) -> EngineError {
        if let Some(claim) = claim {
            match self.stage_again_from_sync_folder(op, claim, sync_root) {
                Ok(true) => {
                    tracing::warn!(op_id = %op.op_id, "upload: the staged copy was damaged; it is taken again from the sync folder");
                    return anyhow::Error::new(StagedCopyDamaged).into();
                }
                Err(e) if claim.write.is_none() && is_in_use(&e) => return anyhow::Error::new(StagedCopyDamaged).into(),
                Ok(false) | Err(_) => {}
            }
        }
        anyhow::Error::new(ParkNow(ParkReason::PayloadDamaged)).into()
    }

    /// `true`: the op names a new copy. A save made in the app needs the hash the damaged copy was given. A change of the
    /// sync folder (no write id) takes what the folder holds now, a later save on the same base: while the op waits, no
    /// later save is queued, so nothing else would send it. Any doubt is `false`.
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
        let place = try_entry_place(&self.db, sync_root, file_id, &row.path)?;
        // Task 2407: the row's own file only, never another one its name reaches.
        crate::name_alias::refuse_conflict_below(sync_root, &place)?;
        // Reading a placeholder that is not wholly on disk would fetch it.
        #[cfg(target_os = "windows")]
        if !crate::windows_cf::placeholders::fully_on_disk(&place) {
            return Ok(false);
        }
        // The place must be this item's own: without the equal hash nothing else says so.
        let rel = self.db.disk_path_of(file_id, &row.path)?;
        let identity = crate::unknown_check::entry_identity_at(&place);
        if crate::unknown_check::ownership(&self.db, &identity, file_id, &rel) != crate::unknown_check::Ownership::Own {
            return Ok(false);
        }
        let staged = StagedPayload::copy(self.db.clone(), &place, self.finder_staging_root()?)?;
        if (claim.write.is_some() && staged.content_hash()? != hash)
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
