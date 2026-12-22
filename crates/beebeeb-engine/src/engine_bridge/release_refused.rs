//! 0.9.4, at the engine's start, once per database: the uploads and new folders an older version stopped for good (a
//! full plan, a refusal, a locked database, 25 failed tries) are sent again. A delete, rename or move it stopped is NOT:
//! what the person wanted then may not be what they want now, so those stay listed under "Not sent". Except a rename or
//! move the server refused only because that version was too old: it is sent once more, unless the account has a newer
//! name or place for the item by then ([`EngineBridge::changed_elsewhere`]).
//!
//! What was refused only because the app was too old is looked for at every start, not once: an older version may have
//! run in between. This version is not refused for that, and an edit is released once at most.
//!
//! It runs before the first tick and asks for a reconcile pass, and the queue sends nothing until one has committed: a
//! released create may be one the server has already, which only that pass sees. Nothing is sent here: a change is made
//! due, and an edit still goes up over the version it was made on.

use super::*;
use crate::state_db::OldStops as Stops;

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

/// A released rename or move that is not sent: the item was renamed or moved elsewhere since.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ChangedElsewhere;

impl std::fmt::Display for ChangedElsewhere {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::state_db::STOPPED_RENAMED_ELSEWHERE)
    }
}

impl std::error::Error for ChangedElsewhere {}

/// The name a path ends in.
fn leaf(path: &str) -> &str {
    path.trim_matches('/').rsplit('/').next().unwrap_or_default()
}

impl EngineBridge {
    /// Whether the account's name (or, for a move, folder) of this released rename's item is neither what this PC
    /// renamed it from nor what it renamed it to. A name that does not open, or a change that does not say where the
    /// item was, counts as changed. Any other rename or move answers `false` without asking.
    pub(super) async fn changed_elsewhere(
        &self,
        op: &PendingOperation,
        metadata: &serde_json::Value,
    ) -> Result<bool, EngineError> {
        if metadata["too_old_rename"] != serde_json::Value::Bool(true) {
            return Ok(false);
        }
        let (Some(file_id), Some(from), Some(to)) =
            (op.file_id.as_deref(), metadata["vacated_path"].as_str(), op.target_path.as_deref())
        else {
            return Ok(true);
        };
        let row = self.api.get_file(file_id).await?;
        let (key, _, _) = owned_material(&self.db, self.api.master_key(), file_id)?;
        let name = row["name_encrypted"]
            .as_str()
            .and_then(|sealed| beebeeb_core::encrypt::decrypt_file_metadata_with_key(&key, sealed).ok())
            .map(|opened| opened.name);
        let named = name.is_some_and(|name| name == leaf(from) || name == leaf(to));
        let parent = row["parent_id"].as_str();
        let placed = op.kind != OperationKind::MoveFile
            || parent == metadata["vacated_parent_id"].as_str()
            || parent == op.parent_id.as_deref();
        Ok(!(named && placed))
    }

    /// Release what an older version stopped. `Some(how many)` the one time it runs to its end, and at a later start that
    /// found changes refused because the app was too old; a start that was cut goes on with what is left. A change queued
    /// under a vault key that was replaced since is held as every other such change is, never sent.
    pub fn release_what_an_older_version_stopped(&self, now: i64) -> Result<Option<usize>, EngineError> {
        let done = self.db.old_stops_released();
        if matches!(done, Ok(true)) {
            let mut released = 0;
            for stops in [Stops::TooOldRenames, Stops::TooOldEdits] {
                released += self.release_stops(stops, now)?.unwrap_or(0);
            }
            if released > 0 {
                self.resume.pass_wanted.fetch_add(1, Ordering::SeqCst);
            }
            return Ok(Some(released).filter(|released| *released > 0));
        }
        // Asked for before anything is released, and whatever comes of it: an earlier start may have released some
        // before it was cut. An empty queue has nothing a pass could stop.
        if self.db.queued_or_staged_count().map_or(true, |waiting| waiting > 0) {
            self.resume.pass_wanted.fetch_add(1, Ordering::SeqCst);
        }
        done?;
        let Some(released) = self.release_stops(Stops::All, now)? else {
            return Ok(None);
        };
        self.db.set_old_stops_released()?;
        Ok(Some(released))
    }

    /// `None`: cut, the engine stops.
    fn release_stops(&self, stops: Stops, now: i64) -> Result<Option<usize>, EngineError> {
        let mut released = 0;
        let mut after = i64::MIN;
        loop {
            if self.is_stopping() {
                return Ok(None);
            }
            let batch = self.db.old_stops(stops, after, BATCH)?;
            let Some((last, _)) = batch.last() else {
                return Ok(Some(released));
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
    }
}
