//! A rename or move the Files window made, which the server refused for good (or whose attempts ran out), put back.
//!
//! The window moves the row when it queues the op (`EngineBridge::queue_app_rename`), so without this the item keeps a
//! name here that no other device shows. On a Mac every such op is the window's. On Windows the window queues one only
//! for an item whose name Windows allows no file to have (`drive_v2::case_place::windows_allows`); a rename made in
//! Explorer has already happened on disk, and is never put back.
//!
//! Windows only: by the time the server answers, the item may be on disk under the new name. It cannot follow the row
//! back (no file there may have the old name), so its placeholders are removed, as for an item the server no longer
//! lists. That is done only when nothing of the person's is there ([`disk_can_follow`]), nothing else of the item is
//! queued, no program has it open and no placeholder pass is running; until then the new name stays, and every queue
//! step looks again ([`EngineBridge::put_back_what_waited`]).
//!
//! Must not: remove or move a byte the server does not have; log a name or a path.

use super::*;
use crate::state_db::PrunedRow;
use crate::unknown_check::{Ownership, ownership};

/// Whether a rename was put back since the runner last asked ([`take_put_back`]). A nudge's queue step runs beside the
/// tick and reports nothing to it.
static PUT_BACK: AtomicBool = AtomicBool::new(false);

/// A row went back to its old name since the last call: the windows read their lists again.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn take_put_back() -> bool {
    PUT_BACK.swap(false, Ordering::AcqRel)
}

impl EngineBridge {
    /// mac-276: the item (or its folder) of `op` still has a create waiting in the queue.
    pub(super) fn create_not_landed(&self, op: &PendingOperation) -> bool {
        let Some(file_id) = op.file_id.as_deref() else {
            return false;
        };
        self.db
            .has_queued_create_for(file_id, op.parent_id.as_deref())
            .unwrap_or(false)
    }

    /// Fix-all 2, item 17: `op` is a rename or move of the Files window that the server will never have (it
    /// refused it for good, or the attempts are used up). The window moved the row when it queued the op, so the old
    /// place is put back here (`StateDb::revert_app_rename`: the row and a folder's descendants, the change logged
    /// for Finder, the hold on the row let go), and the item is signalled by the caller's `invalidated_item_ids`.
    /// The op stays in the queue for the words the window has for a change that was not sent. Never a rename made in
    /// Explorer. `true` (Windows): it must wait, and [`Self::put_back_what_waited`] tries again while the op is there.
    pub(super) fn put_back_a_refused_rename(
        &self,
        op: &PendingOperation,
        #[cfg_attr(not(target_os = "windows"), allow(unused_variables))] sync_root: &Path,
        outcome: &mut TransferLoopOutcome,
    ) -> bool {
        if !matches!(op.kind, OperationKind::RenameFile | OperationKind::MoveFile) || !made_in_the_app(op) {
            return false;
        }
        // A pass that read the rows before this would make the placeholders at the new name again.
        #[cfg(target_os = "windows")]
        let Some(_no_pass) = crate::windows_cf::between_placeholder_passes() else {
            return true;
        };
        #[cfg(target_os = "windows")]
        let on_disk = match self.db.app_rename_rows(op) {
            Ok(Some(found)) if !found.busy && disk_can_follow(&self.db, sync_root, &found.rows, &deletable_state) => {
                found.rows
            }
            // The row is elsewhere by now: only the hold goes, below, and nothing on disk is touched.
            Ok(None) => Vec::new(),
            Ok(Some(_)) => {
                tracing::debug!(
                    op_id = %op.op_id,
                    "a refused rename keeps its new name: this PC holds changes under it"
                );
                return true;
            }
            Err(error) => {
                tracing::warn!(op_id = %op.op_id, error = %error, "a refused rename or move could not be put back");
                return true;
            }
        };
        match self.db.revert_app_rename(op) {
            Ok(true) => {
                // The rows are gone from the new place first, so no delete found there is taken for the person's.
                #[cfg(target_os = "windows")]
                remove_pruned_placeholders(&self.db, sync_root, &on_disk);
                PUT_BACK.store(true, Ordering::Release);
                // Zero-knowledge: the op and the item by id only.
                tracing::warn!(
                    op_id = %op.op_id,
                    file_id = op.file_id.as_deref().unwrap_or_default(),
                    "a refused rename or move was put back"
                );
                outcome.invalidated_item_ids.extend(op.file_id.clone());
                false
            }
            Ok(false) => false,
            Err(error) => {
                tracing::warn!(op_id = %op.op_id, error = %error, "a refused rename or move could not be put back");
                cfg!(target_os = "windows")
            }
        }
    }

    /// The refused renames that could not be put back when the answer came ([`Self::put_back_a_refused_rename`]). Each
    /// look reads the item and, for a folder, what is under it, so the next one waits fifty times as long as the last
    /// one took: a folder of 100,000 files that can never go back costs 2% of the time, one file is looked at within
    /// the second.
    #[cfg(target_os = "windows")]
    pub(super) fn put_back_what_waited(&self, sync_root: &Path, outcome: &mut TransferLoopOutcome) {
        use std::time::Instant;
        static LOOK_AGAIN: std::sync::Mutex<std::collections::BTreeMap<String, Instant>> =
            std::sync::Mutex::new(std::collections::BTreeMap::new());
        let look_again = || LOOK_AGAIN.lock().unwrap_or_else(|p| p.into_inner());
        let ops = match self.db.refused_app_renames() {
            Ok(ops) => ops,
            Err(error) => {
                tracing::warn!(error = %error, "a refused rename or move could not be put back");
                return;
            }
        };
        for op in ops {
            let started = Instant::now();
            if look_again().get(&op.op_id).is_some_and(|at| started < *at) {
                continue;
            }
            if self.put_back_a_refused_rename(&op, sync_root, outcome) {
                look_again().insert(op.op_id, Instant::now() + started.elapsed() * 50);
            } else {
                look_again().remove(&op.op_id);
            }
        }
    }
}

/// What the file at `path` holds, as the platform says; one a program has open cannot be deleted and reads as in use.
#[cfg(target_os = "windows")]
fn deletable_state(path: &Path, agreed: bool) -> LocalEntry {
    use crate::windows_cf::placeholders::{can_be_deleted, placeholder_local_entry_trusting};
    if can_be_deleted(path) {
        placeholder_local_entry_trusting(path, agreed)
    } else {
        LocalEntry::Unreadable
    }
}

/// Whether the Files window queued `op` (`queue_app_rename` marks it). A Mac's ops of an earlier version carry no
/// mark, and there every `local_rename` op is the window's.
fn made_in_the_app(op: &PendingOperation) -> bool {
    cfg!(target_os = "macos")
        || op
            .metadata_json
            .as_deref()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
            .is_some_and(|metadata| metadata["made_in_app"] == serde_json::Value::Bool(true))
}

/// Whether the entries of `rows` (a refused rename's item and what is under it, at the new place) hold nothing but
/// what the server has, so they may go when the rows go back: each is missing, or the row's own, in sync or empty,
/// and a folder holds nothing besides them. Anything else, or anything that cannot be read, is `false`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(super) fn disk_can_follow(
    db: &StateDb,
    sync_root: &Path,
    rows: &[PrunedRow],
    local: &dyn Fn(&Path, bool) -> LocalEntry,
) -> bool {
    use crate::drive_v2::case_place::windows_allows;
    let place = |path: &str| path.trim_matches('/').to_lowercase();
    let known: HashSet<String> = rows.iter().map(|row| place(&row.path)).collect();
    rows.iter().all(|row| {
        // Below a folder whose name Windows refuses nothing is on disk.
        if cfg!(target_os = "windows") && !windows_allows(&row.path) {
            return true;
        }
        let Some(path) = EngineBridge::placeholder_path_under(sync_root, &row.path) else {
            return false;
        };
        if !matches!(crate::name_alias::conflict_below(sync_root, &path), Ok(None)) {
            return false;
        }
        match std::fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(error) => return error.kind() == std::io::ErrorKind::NotFound,
        }
        if ownership(db, &entry_identity(&path), &row.file_id, &row.path) != Ownership::Own {
            return false;
        }
        if row.is_dir {
            let folder = place(&row.path);
            return std::fs::read_dir(&path).is_ok_and(|mut entries| {
                entries.all(|entry| {
                    entry.is_ok_and(|entry| {
                        known.contains(&format!("{folder}/{}", entry.file_name().to_string_lossy().to_lowercase()))
                    })
                })
            });
        }
        let agreed = row.local_hash.is_some() || row.fetched_hash.is_some();
        matches!(local(&path, agreed), LocalEntry::InSync | LocalEntry::NothingLocal)
    })
}
