//! 0.9.4, at the engine's start, once per database: the uploads and new folders an older version stopped for good (a
//! full plan, a refusal, a locked database, 25 failed tries) are sent again. A delete, rename or move it stopped is NOT:
//! what the person wanted then may not be what they want now, so those stay listed under "Not sent".
//!
//! It runs before the first tick, so the reconcile pass sees every change it released before one is sent. Nothing is
//! sent here: a change is made due, and an edit still goes up over the version it was made on.

use super::*;

/// How many changes one transaction takes, so the database is never held for a whole long queue.
const BATCH: usize = 256;

/// Whether the name `op` carries, if it can be checked, was sealed under `master_key` (spec D12): `None` when there is
/// none to check (no name, a name that is not an envelope, or an item of a shared folder).
pub(super) fn queued_name_opens(master_key: &[u8; 32], op: &PendingOperation) -> Option<bool> {
    let file_id = op.file_id.as_deref()?;
    let metadata: serde_json::Value = serde_json::from_str(op.metadata_json.as_deref()?).ok()?;
    let shared = ["shared_root_id", "share_id"].iter().any(|field| {
        metadata
            .get(*field)
            .is_some_and(|value| !value.is_null() && value.as_str() != Some(""))
    });
    let sealed = metadata
        .get("name_encrypted")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|sealed| sealed.starts_with('{'))?;
    (!shared).then(|| name_opens(master_key, file_id, sealed))
}

impl EngineBridge {
    /// Release what an older version stopped. `Some(how many)` the one time it runs to its end; a start that was cut
    /// goes on with what is left. A change queued under a vault key that was replaced since is held as every other
    /// such change is, never sent.
    pub fn release_what_an_older_version_stopped(&self, now: i64) -> Result<Option<usize>, EngineError> {
        if self.db.old_stops_released()? {
            return Ok(None);
        }
        let mut released = 0;
        let mut after = i64::MIN;
        loop {
            if self.is_stopping() {
                return Ok(None);
            }
            let batch = self.db.old_stopped_uploads(after, BATCH)?;
            let Some((last, _)) = batch.last() else {
                break;
            };
            after = *last;
            let checked: Vec<(String, bool)> = batch
                .into_iter()
                .map(|(_, op)| {
                    let opens = queued_name_opens(self.api.master_key(), &op) != Some(false);
                    (op.op_id, opens)
                })
                .collect();
            released += self.db.release_old_stops(&checked, now)?;
        }
        self.db.set_old_stops_released()?;
        Ok(Some(released))
    }
}
