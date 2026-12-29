//! What the account changed in a folder that is not shared with it any more goes to its own top level (the page "Files"):
//! automatic here, when a refresh notices the end of the share, and by a press in `conflicts.rs` and in the viewers.
//!
//! Owns: the place of the new file, its name, and the order: the new file and the end of the old change in one
//! transaction, then the rows go. A change is only taken together with an earlier one it names: one it does not name may
//! hold other words and becomes a file of its own.
//!
//! Must not: log a name, a path or an id; send anything into a share; take a change of which the bytes are not whole.

use super::*;
use crate::state_db::{EndedShares, PlaceOfNew, RestingSave, RetireParked};
use std::io::{Seek, Write};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How long a change that could not be taken is left alone.
const TRIED_AGAIN_AFTER: Duration = Duration::from_secs(600);
/// What one refresh makes at most; the next one goes on. One file is always made.
const MOST_FILES: usize = 20;
const MOST_BYTES: i64 = 1 << 30;
/// The changes of one file that are looked at in one refresh.
const MOST_OF_ONE_FILE: usize = 16;
/// The files [`went_home`] knows.
const MOST_REMEMBERED: usize = 64;
/// The source of bytes that lie in no file of the person's, as a save in a viewer names it.
const NO_FILE: &str = "viewer-edit";

/// Where a new file with the bytes of a change goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CopyPlace {
    /// Next to the file: the folder's id and its path; both `None` at the own top level.
    Beside {
        parent_id: Option<String>,
        parent_path: Option<String>,
    },
    /// The account's own top level.
    Top,
}

/// The place of a new file with the bytes of a change of `row`. `refused`: the server refused the change in that folder.
pub(crate) fn place_of_a_copy(
    db: &StateDb,
    row: &FileEntry,
    contract: &FileContractState,
    refused: bool,
) -> anyhow::Result<CopyPlace> {
    let parent = contract.parent_id.as_deref().filter(|id| !id.is_empty());
    if contract.is_share_root() || (contract.is_shared() && parent.is_none()) {
        return Ok(CopyPlace::Top);
    }
    let beside = match db.place_of_new(parent)? {
        // Never by the permission of an own folder: it can be 0.
        PlaceOfNew::OwnDrive => true,
        PlaceOfNew::Unknown => false,
        PlaceOfNew::Share(_) => {
            let folder = match parent {
                Some(id) if !refused => db.get_file_contract_state(id)?,
                _ => None,
            };
            folder.is_some_and(|folder| folder.can_write())
        }
    };
    if !beside {
        return Ok(CopyPlace::Top);
    }
    Ok(CopyPlace::Beside {
        parent_id: contract.parent_id.clone(),
        parent_path: row.path.trim_matches('/').rsplit_once('/').map(|(folder, _)| folder.to_string()),
    })
}

/// `leaf` when it is free at the own top level, else the name every copy takes.
pub(crate) fn home_name(leaf: &str, device: &str, hhmm: &str, taken: &HashSet<String>) -> String {
    if taken.contains(&leaf.to_lowercase()) {
        keep_both_name(leaf, device, hhmm, taken)
    } else {
        leaf.to_string()
    }
}

/// A change that could not be taken.
struct Tried {
    at: Instant,
    /// A newer change of its file was made a file before it: this one is not what the file became.
    behind_a_newer: bool,
}

/// Of this run of the app; ids only.
#[derive(Default)]
struct Memory {
    /// The old file and the new one, the oldest first.
    went: VecDeque<(String, String)>,
    /// By the id of the operation.
    tried: HashMap<String, Tried>,
}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

fn memory() -> MutexGuard<'static, Option<Memory>> {
    MEMORY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The own file the last change of `file_id` became in this run of the app.
pub(crate) fn went_home(file_id: &str) -> Option<String> {
    let memory = memory();
    let went = &memory.as_ref()?.went;
    went.iter().rev().find(|(old, _)| old == file_id).map(|(_, new)| new.clone())
}

fn remember_went(file_id: &str, new_id: &str) {
    let mut memory = memory();
    let went = &mut memory.get_or_insert_default().went;
    while went.len() >= MOST_REMEMBERED {
        went.pop_front();
    }
    went.push_back((file_id.to_string(), new_id.to_string()));
}

/// What one refresh made.
#[derive(Default)]
struct Made {
    files: usize,
    bytes: i64,
}

impl EngineBridge {
    /// [`StateDb::purge_ended_shares`], and what the account changed there goes to its own top level. The rows it was
    /// changed in go in the same call.
    pub(super) fn take_home_and_purge(
        &self,
        active: &[String],
        only_staged: &[String],
        now: i64,
    ) -> anyhow::Result<EndedShares> {
        let mut ended = self.db.purge_ended_shares(active, only_staged, now)?;
        let mut made = Made::default();
        for file_id in std::mem::take(&mut ended.at_rest) {
            if self.is_stopping() || made.files >= MOST_FILES || made.bytes > MOST_BYTES {
                break;
            }
            self.saves_home(&file_id, &mut made);
        }
        if made.files == 0 {
            return Ok(ended);
        }
        // With the same `only_staged`: an edit that was being sent until now has its bytes in its staged copy only. An
        // error is not returned: what the first look took out of the list still has to leave the sync folder.
        match self.db.purge_ended_shares(active, only_staged, now) {
            Ok(again) => ended.take_in(again),
            Err(error) => tracing::warn!(
                reason = crate::engine_bridge::error_category(&error),
                "shares that ended could not be looked at again now; the next refresh does"
            ),
        }
        tracing::info!(
            changes = made.files,
            "changes of items that are no longer shared with this account are in its own files now"
        );
        Ok(ended)
    }

    /// The changes that rest on `file_id` become own files, the newest first. One that cannot be taken keeps its ways out.
    fn saves_home(&self, file_id: &str, made: &mut Made) {
        let before = made.files;
        for _ in 0..MOST_OF_ONE_FILE {
            if self.is_stopping() {
                return;
            }
            let save = match self.db.resting_save_of(file_id) {
                Ok(Some(save)) => save,
                Ok(None) => return,
                Err(_) => return say_it_is_kept(),
            };
            let mut behind_a_newer = made.files > before;
            if let Some(tried) = memory().get_or_insert_default().tried.get(&save.op_id) {
                if tried.at.elapsed() < TRIED_AGAIN_AFTER {
                    return;
                }
                behind_a_newer |= tried.behind_a_newer;
            }
            match self.save_home(file_id, &save) {
                Ok(Some(new_id)) => {
                    memory().get_or_insert_default().tried.remove(&save.op_id);
                    if !behind_a_newer {
                        remember_went(file_id, &new_id);
                    }
                    made.files += 1;
                    made.bytes += self.db.get_file(&new_id).ok().flatten().map_or(0, |row| row.size_bytes);
                }
                // It moved: the next refresh looks again.
                Ok(None) => return,
                Err(_) => {
                    let tried = Tried { at: Instant::now(), behind_a_newer };
                    memory().get_or_insert_default().tried.insert(save.op_id, tried);
                    return say_it_is_kept();
                }
            }
        }
    }

    /// `save` becomes a new file at the own top level and its change goes, with the ones it names, in one transaction.
    /// `None`: it is no longer the resting change it was, and nothing was written.
    fn save_home(&self, file_id: &str, save: &RestingSave) -> anyhow::Result<Option<String>> {
        let row = self.db.get_file(file_id)?.ok_or_else(|| anyhow::anyhow!("the file has no row"))?;
        let contract = self
            .db
            .get_file_contract_state(file_id)?
            .ok_or_else(|| anyhow::anyhow!("the file has no contract"))?;
        let op = self
            .db
            .get_operation(&save.op_id)?
            .ok_or_else(|| anyhow::anyhow!("the change is not in the queue"))?;
        let payload = op
            .payload_path
            .clone()
            .ok_or_else(|| anyhow::anyhow!("the change has no staged copy"))?;
        // A damaged copy is not the person's change.
        if let Some(staged) = self.db.staged_payload_hash(&payload)?
            && sha256_file_hex(Path::new(&payload))? != staged
        {
            return Err(anyhow::Error::new(crate::staged_payload::StagedCopyDamaged));
        }
        let contents = self.contents_of(&op, Path::new(&payload))?;
        let leaf = row.path.trim_matches('/').rsplit('/').next().unwrap_or_default();
        let hhmm = chrono::Local::now().format("%H.%M").to_string();
        let name = home_name(leaf, &super::held_exits::device_in_name(), &hhmm, &self.db.names_at_the_top()?);
        let target = FinderWriteTarget {
            file_id: None,
            parent_id: None,
            filename: name.clone(),
            rel_path: Some(name),
            kind: FinderWriteItemKind::File,
            contents_path: Some(source_of(&op, &payload)),
            content_type: contract.content_type.clone(),
            base_version_identifier: None,
        };
        let retire = RetireParked {
            op_id: &save.op_id,
            shown_version: save.shown_version,
            row_goes: true,
        };
        let Some((written, released)) = self.queue_file_provider_create_retiring(target, Some(&contents), Some(retire))?
        else {
            return Ok(None);
        };
        match written.outcome {
            FinderWriteOutcome::Queued { file_id: Some(new_id), .. } => {
                self.unlink_released(released.as_slice());
                Ok(Some(new_id))
            }
            _ => Err(anyhow::anyhow!("the change could not be queued as a new file")),
        }
    }

    /// The bytes of the change `op`, whose staged copy is at `payload`. An Office save an older version staged is a sealed
    /// copy: the document itself.
    pub(super) fn contents_of(&self, op: &PendingOperation, payload: &Path) -> anyhow::Result<std::fs::File> {
        if !is_sealed_copy(op) {
            return Ok(std::fs::File::open(payload)?);
        }
        let plain = self.open_sealed_office(op, payload, None)?;
        let mut file = tempfile::tempfile()?;
        file.write_all(&plain)?;
        file.flush()?;
        file.rewind()?;
        Ok(file)
    }
}

fn say_it_is_kept() {
    tracing::warn!(
        "a change of an item that is no longer shared could not go to the account's own files now; it is kept here"
    );
}

fn is_sealed_copy(op: &PendingOperation) -> bool {
    op.metadata_json
        .as_deref()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .is_some_and(|metadata| is_sealed_office(&metadata))
}

/// What a new file names as the source of [`EngineBridge::contents_of`]. The copy of a staged copy is held against the
/// hash that one was given; an opened document has other bytes than its sealed copy, so it names none.
pub(super) fn source_of(op: &PendingOperation, payload: &str) -> String {
    if is_sealed_copy(op) { NO_FILE.to_string() } else { payload.to_string() }
}
