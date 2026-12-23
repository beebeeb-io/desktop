//! 0.9.4, at the engine's start, once each time an older version ran (`state_db/release_refused.rs`): the uploads and new
//! folders it stopped for good (a full plan, a refusal, a locked database, 25 failed tries) are sent again. A delete,
//! rename or move it stopped is NOT: what the person wanted then may not be what they want now, so a rename or move stays
//! listed under "Not sent", and a delete is dropped: its item is here again and listed
//! ([`EngineBridge::take_back_stopped_deletes`]). A refused rename or move of an item somebody else shared is, unless it
//! was a step of a save, and a delete of one is taken back, with the renames that rest with it
//! ([`EngineBridge::release_refused_shared_changes`]).
//!
//! It runs before the first tick and asks for a reconcile pass, and the queue sends nothing until one has committed: a
//! released create may be one the server has already, which only that pass sees. Nothing is sent here: a change is made
//! due, and an edit still goes up over the version it was made on.

use super::*;
use crate::state_db::RefusedShared;
use crate::unknown_check::{EntryIdentity, entry_identity_at};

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

/// Whether nothing is at `rel` in the sync folder. A place that cannot be read, or a sync folder that is not there, says
/// nothing.
pub(super) fn nothing_is_at(sync_root: &Path, rel: &str) -> bool {
    sync_root.is_dir()
        && crate::stored_path::path_under(sync_root, rel).is_some_and(|place| {
            std::fs::symlink_metadata(place).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        })
}

impl EngineBridge {
    /// Release what an older version stopped. `Some(how many)` when it runs to its end, `None` until one ran again; a
    /// start that was cut goes on with what is left. A change queued under a vault key that was replaced since is held as
    /// every other such change is, never sent.
    pub fn release_what_an_older_version_stopped(&self, now: i64) -> Result<Option<usize>, EngineError> {
        let done = self.db.old_stops_released();
        if matches!(done, Ok(true)) {
            return Ok(None);
        }
        // Asked for before anything is released, and whatever comes of it: an earlier start may have released some
        // before it was cut. An empty queue has nothing a pass could stop.
        if self.db.queued_or_staged_count().map_or(true, |waiting| waiting > 0) {
            self.resume.pass_wanted.fetch_add(1, Ordering::SeqCst);
        }
        done?;
        // Before anything is sent and before the first pull.
        if cfg!(target_os = "macos") {
            self.mark_old_saves_that_kept_the_name()?;
        } else {
            self.db.mark_old_saves_as_edits()?;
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

    /// macOS, where a save an older version accepted can carry a new name and does not say so: the saves of a file are
    /// marked as edits when every change waiting for it has the name the server was last seen with. A name that differs
    /// or cannot be read says nothing, and the saves of that file stay as they are.
    fn mark_old_saves_that_kept_the_name(&self) -> Result<(), EngineError> {
        let master = beebeeb_core::kdf::MasterKey::from_bytes(*self.api.master_key());
        let mut after = String::new();
        while !self.is_stopping() {
            let files = self.db.files_with_old_saves(&after, BATCH)?;
            let Some(last) = files.last() else {
                break;
            };
            after.clone_from(last);
            for file_id in &files {
                let Some(record) = self.db.get_owned_key_record(file_id)? else {
                    continue;
                };
                let kind = crate::owner_keys::kind_in_db(&self.db, file_id);
                let Ok((key, served)) = crate::owner_keys::record_key(&master, &record, kind) else {
                    continue;
                };
                let kept = self.db.waiting_sealed_names(file_id)?.iter().all(|sealed| {
                    sealed.as_deref().is_some_and(|sealed| {
                        beebeeb_core::encrypt::decrypt_file_metadata_with_key(&key, sealed)
                            .is_ok_and(|queued| queued.name == served.name)
                    })
                });
                if kept {
                    self.db.mark_old_saves_of_as_edits(file_id)?;
                }
            }
        }
        Ok(())
    }

    /// Make the changes of items somebody else shared that the server refused due again, and take back their deletes that
    /// rest, once each time an older version ran: `Some(how many)` when it is done, `None` after that. A start that was cut
    /// goes on where it was. The next placeholder pass makes the entries of what came back.
    pub fn release_refused_shared_changes(&self, sync_root: &Path, now: i64) -> Result<Option<RefusedShared>, EngineError> {
        // Elsewhere the bytes of a file are not in the sync folder, so an empty place says nothing.
        let gone = |rel: &str| cfg!(any(target_os = "windows", test)) && nothing_is_at(sync_root, rel);
        // One that cannot be read now (a program has it open) counts as one too: a rename is sent only when it is sure.
        let ordinary = |rel: &str| {
            cfg!(any(target_os = "windows", test))
                && crate::stored_path::path_under(sync_root, rel).is_some_and(|place| {
                    std::fs::symlink_metadata(&place).is_ok_and(|meta| meta.is_file())
                        && matches!(entry_identity_at(&place), EntryIdentity::NotPlaceholder | EntryIdentity::Unreadable)
                })
        };
        let mut done: Option<RefusedShared> = None;
        while !self.is_stopping()
            && let Some(more) = self.db.release_refused_shared_changes(BATCH, now, &gone, &ordinary)?
        {
            let so_far = done.unwrap_or_default();
            done = Some(RefusedShared {
                released: so_far.released + more.released,
                taken_back: so_far.taken_back + more.taken_back,
                listed: so_far.listed + more.listed,
            });
        }
        if done.is_some_and(|done| done.taken_back > 0) {
            crate::state_db::note_places_freed();
        }
        if done.is_some_and(|done| done.listed > 0) {
            super::refused_deletes::tell_refused(false);
        }
        // Every start: what an older version leaves behind can come later too, and there is nothing to read otherwise.
        self.take_back_stopped_deletes(now)?;
        Ok(done)
    }
}
