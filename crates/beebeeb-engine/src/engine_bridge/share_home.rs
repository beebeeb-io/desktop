//! What the account changed in a folder that is not shared with it any more goes to its own top level (the page "Files"):
//! automatic here, when a refresh notices the end of the share, and by a press in `conflicts.rs` and in the viewers.
//!
//! Owns: the place of the new file, its name, and the order: the new file and the end of the old change in one
//! transaction, then the rows go. A change is only taken together with an earlier one it names: one it does not name may
//! hold other words and becomes a file of its own.
//!
//! What was made new in such a folder goes first ([`EngineBridge::new_items_home`]): it keeps its row, its id and what is
//! queued for it, and only its place changes (`state_db/new_items_home.rs`).
//!
//! Must not: log a name, a path or an id; send anything into a share; take a change of which the bytes are not whole.

use super::*;
use crate::account::SessionGeneration;
use crate::state_db::{EndedShares, NewItemHome, PlaceOfNew, RestingSave, RetireParked};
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
/// More new files of one folder than this go into a folder of their own, not loose among the account's files.
const MOST_LOOSE: usize = 10;
/// The new items that move in one transaction.
const MOST_AT_ONCE: usize = 200;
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

/// Where the words of a file went.
struct Went {
    /// The sign-in it was for (`AccountRuntime::sign_in`).
    sign_in: SessionGeneration,
    from: String,
    to: String,
    /// The write that put them there: while it is the newest of `to`, nobody else's words are in that file.
    write: Option<String>,
}

/// Of this run of the app; ids only.
#[derive(Default)]
struct Memory {
    /// The oldest first.
    went: VecDeque<Went>,
    /// By the id of the operation.
    tried: HashMap<String, Tried>,
}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

fn memory() -> MutexGuard<'static, Option<Memory>> {
    MEMORY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// When this run of the app last read the list of shares and what is in each of them.
static SHARES_READ: Mutex<Option<Instant>> = Mutex::new(None);

/// Every share was read to its end now: a file of a share that has no row here is not in it.
pub(super) fn note_shares_read() {
    shares_were_read_at(Instant::now());
}

fn shares_were_read_at(at: Instant) {
    let mut read = SHARES_READ.lock().unwrap_or_else(PoisonError::into_inner);
    *read = (*read).max(Some(at));
}

/// Whether every share was read to its end at `since` or later.
pub(crate) fn shares_read_since(since: Instant) -> bool {
    SHARES_READ.lock().unwrap_or_else(PoisonError::into_inner).is_some_and(|read| read >= since)
}

/// [`note_shares_read`] at a moment of a test's own; it is of the whole process, and only ever moves on.
#[cfg(test)]
pub(crate) fn set_shares_read_for_test(at: Instant) {
    shares_were_read_at(at);
}

/// The own file the last change of `file_id` became in this run of the app, for the sign-in `sign_in`.
pub(crate) fn went_home(sign_in: SessionGeneration, file_id: &str) -> Option<String> {
    went_home_by(sign_in, file_id).map(|(to, _)| to)
}

/// [`went_home`], and the write that put the words there.
pub(crate) fn went_home_by(sign_in: SessionGeneration, file_id: &str) -> Option<(String, Option<String>)> {
    let memory = memory();
    let went = &memory.as_ref()?.went;
    went.iter()
        .rev()
        .find(|went| went.sign_in == sign_in && went.from == file_id)
        .map(|went| (went.to.clone(), went.write.clone()))
}

/// `new_id` is the file at the account's own top level that took the words of `file_id` in `sign_in`, by its write
/// `write`: the engine's own move of an ended share's change, or a save at the top made from that file.
pub(crate) fn remember_went(sign_in: SessionGeneration, file_id: &str, new_id: &str, write: Option<String>) {
    let mut memory = memory();
    let went = &mut memory.get_or_insert_default().went;
    went.retain(|went| went.sign_in != sign_in || went.from != file_id);
    while went.iter().filter(|went| went.sign_in == sign_in).count() >= MOST_REMEMBERED {
        let Some(at) = went.iter().position(|went| went.sign_in == sign_in) else {
            break;
        };
        went.remove(at);
    }
    went.push_back(Went {
        sign_in,
        from: file_id.to_string(),
        to: new_id.to_string(),
        write,
    });
}

/// What one refresh made.
#[derive(Default)]
struct Made {
    files: usize,
    bytes: i64,
}

impl EngineBridge {
    /// [`StateDb::purge_ended_shares`], and what the account made and changed there goes to its own top level. The rows it
    /// was changed in go in the same call.
    pub(super) fn take_home_and_purge(
        &self,
        active: &[String],
        only_staged: &[String],
        now: i64,
    ) -> anyhow::Result<EndedShares> {
        // First: the folders new items were in go with the rest then, and their saves stay behind their creates.
        let new_items = self.new_items_home(active, now).unwrap_or_else(|error| {
            say_new_items_are_kept(crate::engine_bridge::error_category(error.as_ref()));
            0
        });
        let mut ended = self.db.purge_ended_shares(active, only_staged, now)?;
        let mut made = Made::default();
        for file_id in std::mem::take(&mut ended.at_rest) {
            if self.is_stopping() || made.files >= MOST_FILES || made.bytes > MOST_BYTES {
                break;
            }
            self.saves_home(&file_id, &mut made, now);
        }
        if made.files > 0 {
            // With the same `only_staged`: an edit that was being sent until now has its bytes in its staged copy only. An
            // error is not returned: what the first look took out of the list still has to leave the sync folder.
            match self.db.purge_ended_shares(active, only_staged, now) {
                Ok(again) => ended.take_in(again),
                Err(error) => tracing::warn!(
                    reason = crate::engine_bridge::error_category(&error),
                    "shares that ended could not be looked at again now; the next refresh does"
                ),
            }
        }
        super::home_told::tell_of_a_refresh(made.files + new_items, ended.edited);
        Ok(ended)
    }

    /// The new items in the folders of shares that ended go to the own top level, each under a name that is free there;
    /// more than [`MOST_LOOSE`] files of one folder go together into a new one. How many went; the others stay for now.
    fn new_items_home(&self, active: &[String], now: i64) -> anyhow::Result<usize> {
        let items = self.db.new_items_of_ended_shares(active)?;
        if items.is_empty() {
            return Ok(0);
        }
        let mut taken = self.db.names_at_the_top()?;
        let device = super::held_exits::device_in_name();
        let hhmm = chrono::Local::now().format("%H.%M").to_string();
        let mut files_of: HashMap<&str, usize> = HashMap::new();
        items.iter().filter(|item| !item.is_dir).for_each(|item| *files_of.entry(&item.folder_id).or_default() += 1);
        // By the folder they were in: the new folder's id and path, or that there is none now.
        let mut groups: HashMap<&str, Option<(String, String)>> = HashMap::new();
        let mut homes = Vec::with_capacity(items.len());
        for item in &items {
            let folder_id = item.folder_id.as_str();
            let leaf = item.path.trim_matches('/').rsplit('/').next().unwrap_or_default();
            let (parent_id, name, path) = if !item.is_dir && files_of[folder_id] > MOST_LOOSE {
                if !groups.contains_key(folder_id) {
                    // Two folders of one name get two: files of one name in both would meet in one.
                    let given: Vec<&str> = groups.values().flatten().map(|(id, _)| id.as_str()).collect();
                    let group = self.group_folder(folder_id, &given, &device, &hhmm, &mut taken).unwrap_or_else(|error| {
                        say_new_items_are_kept(crate::engine_bridge::error_category(error.as_ref()));
                        None
                    });
                    groups.insert(folder_id, group);
                }
                let Some((id, at)) = &groups[folder_id] else {
                    continue;
                };
                // They were in one folder: no two have one name.
                (Some(id.clone()), leaf.to_string(), format!("{at}/{leaf}"))
            } else {
                let name = home_name(leaf, &device, &hhmm, &taken);
                taken.insert(name.to_lowercase());
                (None, name.clone(), name)
            };
            let name_encrypted = match self.new_item_init_name(&item.file_id, &name, item.content_type.as_deref()) {
                Ok(sealed) => sealed,
                Err(error) => {
                    say_new_items_are_kept(crate::engine_bridge::error_category(&error));
                    continue;
                }
            };
            homes.push(NewItemHome {
                file_id: item.file_id.clone(),
                was_in: item.folder_id.clone(),
                was_at: item.path.clone(),
                parent_id,
                path,
                name_encrypted,
            });
        }
        let mut went = 0;
        let mut told = HashSet::new();
        for homes in homes.chunks(MOST_AT_ONCE) {
            if self.is_stopping() {
                break;
            }
            went += self.db.take_new_items_home(homes, now)?;
            self.tell_new_items_are_home(homes, &mut told, now);
        }
        Ok(went)
    }

    /// The new folder at the top for the files of `folder_id`, called after it: the empty one an earlier refresh made (none of
    /// `given`, those of this refresh), else one made now. Its id and its path; `None`: it could not be queued now.
    fn group_folder(
        &self,
        folder_id: &str,
        given: &[&str],
        device: &str,
        hhmm: &str,
        taken: &mut HashSet<String>,
    ) -> anyhow::Result<Option<(String, String)>> {
        let Some(folder) = self.db.get_file(folder_id)? else {
            return Ok(None);
        };
        let leaf = folder.path.trim_matches('/').rsplit('/').next().unwrap_or_default();
        if let Some(id) = self.db.empty_new_folder_at_the_top(leaf, given)? && let Some(row) = self.db.get_file(&id)? {
            return Ok(Some((id, row.path.trim_matches('/').to_string())));
        }
        let name = home_name(leaf, device, hhmm, taken);
        let target = new_at_the_top(name.clone(), FinderWriteItemKind::Folder);
        let FinderWriteOutcome::Queued { file_id: Some(id), .. } = self.queue_finder_create_from(target, None)? else {
            return Ok(None);
        };
        taken.insert(name.to_lowercase());
        Ok(Some((id, name)))
    }

    /// The changes that rest on `file_id` become own files, the newest first. One that cannot be taken keeps its ways out.
    fn saves_home(&self, file_id: &str, made: &mut Made, now: i64) {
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
                    self.tell_it_is_home(&new_id, now);
                    memory().get_or_insert_default().tried.remove(&save.op_id);
                    if !behind_a_newer
                        && let Some(session) = self.session
                    {
                        let write = self.db.held_write(&new_id).ok().flatten().map(|held| held.write_id);
                        remember_went(session, file_id, &new_id, write);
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
            contents_path: Some(source_of(&op, &payload)),
            content_type: contract.content_type.clone(),
            ..new_at_the_top(name, FinderWriteItemKind::File)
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

/// A new item called `name` at the own top level.
fn new_at_the_top(name: String, kind: FinderWriteItemKind) -> FinderWriteTarget {
    FinderWriteTarget {
        file_id: None,
        parent_id: None,
        filename: name.clone(),
        rel_path: Some(name),
        kind,
        contents_path: None,
        content_type: None,
        base_version_identifier: None,
    }
}

fn say_it_is_kept() {
    tracing::warn!(
        "a change of an item that is no longer shared could not go to the account's own files now; it is kept here"
    );
}

fn say_new_items_are_kept(reason: &'static str) {
    tracing::warn!(reason, "new items of a folder that is no longer shared could not be moved now; they are kept here");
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
