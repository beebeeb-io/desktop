//! A file changed in the sync folder while it also changed elsewhere: both are kept, without a question.
//!
//! The server refuses such an edit (its base is stale) and the operation parks with its bytes. It has no write id, so
//! no screen could decide it and nothing sent it again: the edit never left this PC and the newer version never came.
//! Once per tick, after the pull and right before the stale-copy pass, this takes the edits the rule names
//! (`StateDb::list_refused_edits`, those an older version parked too), and for each:
//! 1. asks the server which version refused it, with its size and time (the pull passes over a row with an upload);
//! 2. reads the bytes to keep: those in the file's place now, or the staged copy when the file is gone, holds no bytes
//!    on disk, or was put back to what it was before the edit;
//! 3. stops there when the server's version IS those bytes (the answer to an upload was lost): nothing to keep twice;
//!    When the server has the staged copy instead, the edit had arrived too and the person saved again since: that save
//!    is an ordinary edit of the version now there;
//! 4. writes them beside the file, flushed, under a name made from the operation, never over an entry. The staged copy
//!    too, when it is good and neither the place nor the server's version has its bytes: a file that a power cut or a
//!    program cut short holds less than the edit did, and nothing in it says so;
//! 5. ends the operation and records what the place holds as agreed at the OLD base, in one transaction.
//!
//! The stale-copy pass then brings the place to the current version, only while it still holds exactly those bytes, and
//! the copy goes up as any new file. A stop after 4 finds the same copy by its name and bytes and makes no second; a stop
//! after 5 leaves that pass to do. On Windows one exclusive handle is held from the last read of the place to the end
//! of 5, so no save falls between them; a file open in a program is for later. Whatever is unsure changes nothing
//! and is tried again. The place is where the file's entry is on this PC, which can be another one than its row's while a
//! rename made elsewhere waits (`entry_found.rs`); the copy is made beside it. A Mac's edits come from Finder with a write id and their own window: not here.

use super::*;
use super::hydrate::ServerContent;
use crate::state_db::{PlaceHolds, RefusedEdit, RefusingVersion};
use std::time::Instant;

/// Edits one pass ends, and edits it looks at: each look may read a whole file.
const KEPT_PER_PASS: u32 = 8;
const LOOKS_PER_PASS: usize = 24;
/// Edits one pass reads from the queue: more than it looks at, so ones that wait do not hold back the rest.
const EDITS_READ_PER_PASS: usize = 1024;
/// No new edit is started after this long in one pass; the next tick goes on.
const PASS_BUDGET: Duration = Duration::from_secs(20);
/// The wait after a file open in a program or missing from its place, and the longest wait after anything else.
const SHORT_WAIT: Duration = Duration::from_secs(60);
const LONG_WAIT: Duration = Duration::from_secs(15 * 60);
/// A version of the same size is downloaded to compare up to here; above it the edit is copied without asking, also one
/// that had arrived: the download would hold up the whole tick.
const COMPARE_MAX_BYTES: u64 = 256 * 1024 * 1024;

const IN_USE: &str = "in_use";
const MISSING: &str = "missing";
/// The bytes of the edit are only in its staged copy, and that is damaged (M13).
const DAMAGED: &str = "damaged";

/// An edit that is for later: when it is looked at again. In memory only; a new run looks at once.
struct Wait {
    until: Instant,
    failed: u32,
    missing_since: Option<Instant>,
}

static WAITS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, Wait>>> = std::sync::LazyLock::new(Default::default);

fn waits() -> std::sync::MutexGuard<'static, HashMap<String, Wait>> {
    WAITS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn wait_after(op_id: &str, reason: &str) {
    let now = Instant::now();
    let mut waits = waits();
    let wait = waits.entry(op_id.to_string()).or_insert(Wait {
        until: now,
        failed: 0,
        missing_since: None,
    });
    let pause = if reason == IN_USE || reason == MISSING {
        SHORT_WAIT
    } else {
        wait.failed += 1;
        (SHORT_WAIT * 2u32.saturating_pow((wait.failed - 1).min(4))).min(LONG_WAIT)
    };
    wait.missing_since = (reason == MISSING).then(|| wait.missing_since.unwrap_or(now));
    wait.until = now + pause;
}

/// What the place holds, as the look read it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Place {
    /// The person's bytes (their hash).
    Edited(String),
    /// The content agreed before the edit (its hash): the edit is only in the staged copy.
    Agreed(String),
    Nothing,
}

/// The bytes to keep.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Keep {
    hash: String,
    len: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Look {
    place: Place,
    /// `None`: the place holds nothing, or the agreed content, and there is no staged copy: nothing is left to keep.
    keep: Option<Keep>,
}

/// Which bytes the server's version turned out to be.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Arrived {
    /// Neither: the file changed elsewhere.
    No,
    /// The bytes to keep.
    Kept,
    /// The staged copy, under a later save that is in the place now.
    Staged,
}

/// The server's version, owned for the blocking step.
struct Refusing {
    version: i64,
    size_bytes: i64,
    modified_at: Option<i64>,
    object_version_id: Option<String>,
    moved: bool,
}

/// The file in the place, open for the whole step. Windows: exclusively, and never by a fetch of its own.
struct Held {
    file: std::fs::File,
    #[cfg(target_os = "windows")]
    _no_fetch: crate::no_fetch_scope::NoFetchScope,
}

impl EngineBridge {
    /// The pass (see the module doc). Returns how many edits it ended.
    pub(crate) async fn keep_both_edits(self: &Arc<Self>, sync_root: &Path) -> u32 {
        // Until the first walk ended a file renamed elsewhere under an older version may still be at its old place, with
        // nothing that says so: its newest bytes would be taken for gone.
        if crate::state_db::first_walk_owed() {
            return 0;
        }
        let edits = match self.db.list_refused_edits(EDITS_READ_PER_PASS) {
            Ok(edits) => edits,
            Err(error) => {
                tracing::warn!(%error, "keep both: the refused edits could not be read; next tick retries");
                return 0;
            }
        };
        if edits.is_empty() {
            return 0;
        }
        if edits.len() < EDITS_READ_PER_PASS {
            waits().retain(|op_id, _| edits.iter().any(|edit| edit.op_id == *op_id));
        }
        let started = Instant::now();
        let (mut kept, mut later, mut looked, mut unanswered) = (0, 0, 0, 0);
        for edit in edits {
            if self.is_stopping()
                || kept == KEPT_PER_PASS
                || looked == LOOKS_PER_PASS
                || unanswered == 3
                || started.elapsed() > PASS_BUDGET
            {
                break;
            }
            let gone = match waits().get(&edit.op_id) {
                Some(wait) if Instant::now() < wait.until => continue,
                Some(wait) => wait.missing_since.is_some_and(|since| since.elapsed() >= SHORT_WAIT),
                None => false,
            };
            looked += 1;
            match self.keep_both_edit(sync_root, &edit, gone, &mut unanswered).await {
                Ok(()) => {
                    waits().remove(&edit.op_id);
                    kept += 1;
                }
                Err(reason) => {
                    tracing::debug!(op_id = %edit.op_id, file_id = %edit.file_id, reason, "keep both: a refused edit is for later");
                    // Nothing can be kept of it: listed as damaged from now on, as an upload that finds it is.
                    if reason == DAMAGED
                        && let Err(error) = self.db.refused_edit_is_damaged(&edit.op_id)
                    {
                        tracing::warn!(op_id = %edit.op_id, %error, "keep both: a damaged edit could not be marked; next tick retries");
                    }
                    wait_after(&edit.op_id, reason);
                    later += 1;
                }
            }
        }
        if kept + later > 0 {
            tracing::info!(kept, later, "keep both: refused edits");
        }
        kept
    }

    async fn keep_both_edit(
        self: &Arc<Self>,
        sync_root: &Path,
        edit: &RefusedEdit,
        gone: bool,
        unanswered: &mut u32,
    ) -> Result<(), &'static str> {
        let Ok(meta) = self.api.get_file(&edit.file_id).await else {
            *unanswered += 1;
            return Err("server");
        };
        let server = self.refusing_version(edit, &meta)?;
        let (bridge, root, of) = (self.clone(), sync_root.to_path_buf(), edit.clone());
        let look = tokio::task::spawn_blocking(move || look(&bridge.db, &root, &of, gone))
            .await
            .map_err(|_| "failed")??;
        let (arrived, staged) = self.what_arrived(edit, &look, &server).await?;
        let (bridge, root, of) = (self.clone(), sync_root.to_path_buf(), edit.clone());
        let released = tokio::task::spawn_blocking(move || {
            bridge.keep_and_retire(&root, &of, &look, &server, arrived, staged.as_ref())
        })
        .await
        .map_err(|_| "failed")??;
        self.unlink_released(&released);
        if arrived == Arrived::Staged {
            // While the row read as failed the scan took the file for settled: nothing would name it again before the
            // hourly walk.
            let (bridge, root, of) = (self.clone(), sync_root.to_path_buf(), edit.clone());
            let _ = tokio::task::spawn_blocking(move || {
                if let Ok(place) = place_of(&bridge.db, &root, &of) {
                    crate::watcher::dispatch_local_create(&bridge, &root, &place, "keep_both");
                }
            })
            .await;
            return Ok(());
        }
        #[cfg(target_os = "windows")]
        if let Ok(place) = try_entry_place(&self.db, sync_root, &edit.file_id, &edit.path) {
            // A program that replaced the file left a plain one: it takes the row's identity again, which the stale-copy
            // pass asks for. What cannot be marked now is the stamp pass's.
            let (bridge, file_id) = (self.clone(), edit.file_id.clone());
            let _ = tokio::task::spawn_blocking(move || {
                crate::windows_cf::placeholders::stamp_if_agreed(&bridge.db, &file_id, &place)
            })
            .await;
        }
        Ok(())
    }

    /// The version that refused `edit`. Nothing is done without one past the edit's base, nor for a file in the Trash.
    fn refusing_version(&self, edit: &RefusedEdit, meta: &serde_json::Value) -> Result<Refusing, &'static str> {
        if meta["is_trashed"].as_bool() == Some(true) {
            return Err("trashed");
        }
        let pin = crate::download_pin::PinnedVersion::from_metadata(meta).map_err(|_| "manifest")?;
        let version = meta["download_version"]["version_number"]
            .as_i64()
            .or_else(|| meta["current_version"].as_i64())
            .or_else(|| meta["version_number"].as_i64())
            .filter(|version| *version > edit.base_version && *version >= edit.current_version)
            .ok_or("version")?;
        let size_bytes = match &pin {
            Some(pin) => i64::try_from(pin.plaintext_size_bytes).ok(),
            None => meta["size_bytes"].as_i64(),
        }
        .ok_or("size")?;
        let key = beebeeb_core::kdf::MasterKey::from_bytes(*self.api.master_key());
        let renamed = meta["name_encrypted"].as_str().is_some_and(|sealed| {
            beebeeb_core::encrypt::decrypt_name(&key, &edit.file_id, sealed)
                .map_or(true, |name| Some(name.trim()) != edit.path.rsplit('/').next())
        });
        let in_other_folder =
            meta.get("parent_id").is_some() && meta["parent_id"].as_str() != edit.parent_id.as_deref();
        Ok(Refusing {
            version,
            size_bytes,
            modified_at: json_timestamp_secs(meta, &["updated_at"]).filter(|at| *at > 0),
            object_version_id: pin.map(|pin| pin.object_version_id),
            moved: renamed || in_other_folder,
        })
    }

    /// Which bytes of this PC the server's version holds: then the edit arrived and its answer was lost. With it the
    /// staged copy that is to be kept as well (step 4).
    async fn what_arrived(
        self: &Arc<Self>,
        edit: &RefusedEdit,
        look: &Look,
        server: &Refusing,
    ) -> Result<(Arrived, Option<Keep>), &'static str> {
        let Some(keep) = &look.keep else {
            return Ok((Arrived::No, None));
        };
        let kept = self.server_hash(edit, keep.len, server).await?;
        let arrived = if kept.as_deref() == Some(keep.hash.as_str()) { Arrived::Kept } else { Arrived::No };
        if !matches!(look.place, Place::Edited(_)) {
            return Ok((arrived, None));
        }
        let (bridge, of) = (self.clone(), edit.clone());
        let staged =
            tokio::task::spawn_blocking(move || staged_bytes(&bridge.db, &of)).await.map_err(|_| "failed")?;
        let staged = match staged {
            Ok(Some(staged)) if staged.hash != keep.hash => staged,
            // The same bytes, none, or no longer what was staged: the place has all there is.
            Ok(_) | Err(DAMAGED) => return Ok((arrived, None)),
            // It may be the edit, and it goes with the operation: not without having read it.
            Err(reason) => return Err(reason),
        };
        if arrived == Arrived::No {
            let of_staged =
                if staged.len == keep.len { kept } else { self.server_hash(edit, staged.len, server).await? };
            if of_staged.as_deref() == Some(staged.hash.as_str()) {
                return Ok((Arrived::Staged, None));
            }
        }
        // An empty copy holds nothing to keep.
        Ok((arrived, (staged.len > 0).then_some(staged)))
    }

    /// The hash of the server's version when it is `len` bytes long. `None`: it is not, or it is too large to compare.
    async fn server_hash(&self, edit: &RefusedEdit, len: u64, server: &Refusing) -> Result<Option<String>, &'static str> {
        if i64::try_from(len) != Ok(server.size_bytes) || len > COMPARE_MAX_BYTES {
            return Ok(None);
        }
        match self.server_content_hash(&edit.file_id, len).await {
            Ok(ServerContent::Hash(version, _)) if version != server.version => Err("version"),
            Ok(ServerContent::Hash(_, hash)) => Ok(Some(hash)),
            Ok(ServerContent::OtherSize) => Ok(None),
            Ok(ServerContent::NoVersion) => Err("version"),
            Err(_) => Err("server"),
        }
    }

    /// Steps 4 and 5, under one handle on the place; `staged_too` is kept as well. Returns the staged copies to unlink.
    fn keep_and_retire(
        &self,
        sync_root: &Path,
        edit: &RefusedEdit,
        look: &Look,
        server: &Refusing,
        arrived: Arrived,
        staged_too: Option<&Keep>,
    ) -> Result<Vec<String>, &'static str> {
        let place = place_of(&self.db, sync_root, edit)?;
        // A copy that a stop left half written, whichever way this edit ends.
        match std::fs::remove_file(temp_beside(edit, &place)?) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err("copy"),
            _ => {}
        }
        let mut held = match &look.place {
            // The place keeps its bytes, which go up as an edit of the version that is there.
            Place::Edited(_) if arrived == Arrived::Staged => None,
            Place::Edited(hash) | Place::Agreed(hash) => {
                let mut held = open_place(edit, &place)?;
                // The copy checks the bytes it writes itself, so an edit that is copied is not read twice here.
                let copied = arrived == Arrived::No && look.keep.is_some() && matches!(look.place, Place::Edited(_));
                if !copied && hash_of(&mut held.file)? != *hash {
                    return Err("changed");
                }
                Some(held)
            }
            Place::Nothing => {
                if !holds_nothing(&place)? {
                    return Err("changed");
                }
                None
            }
        };
        // The copies, whether each was made now, and what is in it.
        let mut beside = Vec::new();
        if let Some(keep) = look.keep.as_ref().filter(|_| arrived == Arrived::No) {
            let mut staged;
            let source = match (&look.place, held.as_mut()) {
                (Place::Edited(_), Some(held)) => &mut held.file,
                _ => {
                    let path = edit.payload_path.as_deref().ok_or("staged")?;
                    staged = std::fs::File::open(path).map_err(|_| "staged")?;
                    &mut staged
                }
            };
            let (copy, new) = self.copy_beside(sync_root, edit, &place, source, &keep.hash)?;
            // The copy was there already, so the place was not read for it: a save since the look is in no copy.
            if !new
                && let (Place::Edited(hash), Some(held)) = (&look.place, held.as_mut())
                && hash_of(&mut held.file)? != *hash
            {
                return Err("changed");
            }
            beside.push((copy, new, keep.hash.as_str()));
        }
        if let Some(staged) = staged_too {
            let path = edit.payload_path.as_deref().ok_or("staged")?;
            let mut source = std::fs::File::open(path).map_err(|_| "staged")?;
            let (copy, new) = self.copy_beside(sync_root, edit, &place, &mut source, &staged.hash)?;
            beside.push((copy, new, staged.hash.as_str()));
        }
        let staged = if arrived == Arrived::Staged {
            Some(staged_bytes(&self.db, edit)?.ok_or("staged")?.hash)
        } else {
            None
        };
        let holds = match &look.place {
            Place::Edited(hash) => match (&staged, arrived) {
                (Some(staged), _) => PlaceHolds::Current(staged),
                (None, Arrived::Kept) => PlaceHolds::Current(hash),
                (None, _) => PlaceHolds::Copied(hash),
            },
            Place::Agreed(_) => PlaceHolds::Agreed,
            Place::Nothing => PlaceHolds::Nothing,
        };
        let version = RefusingVersion {
            version: server.version,
            size_bytes: server.size_bytes,
            modified_at: server.modified_at,
            object_version_id: server.object_version_id.as_deref(),
            moved: server.moved,
        };
        // An error leaves the copies: the next try finds them by their name and bytes.
        match self.db.retire_refused_edit(edit, holds, &version).map_err(|_| "database")? {
            Some(released) => {
                for (copy, _, _) in &beside {
                    self.note_kept_copy(sync_root, edit, copy);
                }
                Ok(released)
            }
            None => {
                // The edit goes another way now, with its bytes where they were: the copies made for it go again.
                for (copy, _, hash) in beside.iter().filter(|(_, new, _)| *new) {
                    if sha256_file_hex(copy).is_ok_and(|now| now == *hash) {
                        let _ = std::fs::remove_file(copy);
                    }
                }
                Err("moved")
            }
        }
    }

    /// The bytes of `source` beside `place`: the copy, and whether it was made now. An entry of the name that holds the
    /// same bytes is the copy (a stop came before the transaction); any other entry, and a file of the folder that has
    /// no entry yet, keeps its name.
    fn copy_beside(
        &self,
        sync_root: &Path,
        edit: &RefusedEdit,
        place: &Path,
        source: &mut std::fs::File,
        hash: &str,
    ) -> Result<(PathBuf, bool), &'static str> {
        let dir = place.parent().ok_or("folder")?;
        let leaf = place.file_name().and_then(|leaf| leaf.to_str()).ok_or("name")?;
        let device = device_in_name();
        let at = chrono::DateTime::from_timestamp(edit.created_at, 0).unwrap_or_default();
        let hhmm = at.with_timezone(&chrono::Local).format("%H.%M").to_string();
        // The folder the copy is made in, which is not the row's while the file waits to be moved there.
        let folder = match folder_at(&self.db, sync_root, dir) {
            ParentFolder::Root => None,
            ParentFolder::Live(id) => Some(id),
            ParentFolder::Unknown | ParentFolder::Trashed => edit.parent_id.clone(),
        };
        let rows = self.db.child_names_lowercase(folder.as_deref()).map_err(|_| "database")?;
        let temp = temp_beside(edit, place)?;
        let mut written = false;
        let mut tried = HashSet::new();
        let result = loop {
            if tried.len() == 99 {
                break Err("name");
            }
            let name = keep_both_name(leaf, &device, &hhmm, &tried);
            let copy = dir.join(&name);
            tried.insert(name.to_lowercase());
            match std::fs::symlink_metadata(&copy) {
                Ok(meta) => {
                    if meta.is_file() && self.entry_has(sync_root, &copy, hash) {
                        break Ok((copy, false));
                    }
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => break Err("folder"),
            }
            if rows.contains(&name.to_lowercase()) {
                continue;
            }
            if !written {
                match super::landing::write_flushed(source, &temp) {
                    Ok(copied) => written = copied == hash,
                    Err(_) => break Err("copy"),
                }
                if !written {
                    let _ = std::fs::remove_file(&temp);
                    break Err("changed");
                }
            }
            match move_no_replace(&temp, &copy) {
                Ok(()) => {
                    // The new name is on disk before the operation goes (Windows moves write-through).
                    #[cfg(unix)]
                    if std::fs::File::open(dir).and_then(|dir| dir.sync_all()).is_err() {
                        break Err("copy");
                    }
                    break Ok((copy, true));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => break Err("copy"),
            }
        };
        if written && !matches!(result, Ok((_, true))) {
            let _ = std::fs::remove_file(&temp);
        }
        result
    }

    /// Whether the file at `copy` has the content `hash`: read when it is on disk, else as its row has it (the copy went up
    /// and was freed meanwhile).
    fn entry_has(&self, sync_root: &Path, copy: &Path, hash: &str) -> bool {
        #[cfg(target_os = "windows")]
        let on_disk = crate::windows_cf::placeholders::fully_on_disk(copy);
        #[cfg(not(target_os = "windows"))]
        let on_disk = true;
        if on_disk {
            return sha256_file_hex(copy).is_ok_and(|now| now == hash);
        }
        let Some(rel) = relative_db_path(sync_root, copy) else {
            return false;
        };
        let Ok(Some(row)) = self.db.get_file_by_disk_path(&rel) else {
            return false;
        };
        let agreed = self.db.get_file_contract_state(&row.file_id).ok().flatten();
        let fetched = self.db.fetched_content(&row.file_id).ok().flatten();
        agreed.and_then(|contract| contract.local_hash).as_deref() == Some(hash)
            || fetched.and_then(|(_, fetched)| fetched).as_deref() == Some(hash)
    }

    fn note_kept_copy(&self, sync_root: &Path, edit: &RefusedEdit, copy: &Path) {
        let Some(rel) = relative_db_path(sync_root, copy) else {
            return;
        };
        let noted = self.db.record_local_activity(LocalActivityEventInput {
            event_type: LocalActivityKind::KeptLocalCopy,
            file_id: Some(edit.file_id.clone()),
            file_name: display_name_for_path(&rel),
            rel_path: Some(rel),
            occurred_at: now_secs(),
        });
        if let Err(error) = noted {
            tracing::warn!(op_id = %edit.op_id, %error, "keep both: the copy is not in the activity list");
        }
    }
}

/// Where a copy is written before it gets its name: one per file, which one pass does one edit of at a time, so the next
/// try finds what a stop left. Its name is never sent.
fn temp_beside(edit: &RefusedEdit, place: &Path) -> Result<PathBuf, &'static str> {
    Ok(place.parent().ok_or("folder")?.join(format!(".{}.tmp", edit.file_id)))
}

/// This PC's name in the copy's; a name that no file may have, or none, is "this PC".
pub(super) fn device_in_name() -> String {
    crate::runner::device_name()
        .map(|name| name.trim().to_string())
        .filter(|name| {
            !name.is_empty() && !name.contains(|c: char| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        })
        .unwrap_or_else(|| device_word!().to_string())
}

/// The edit's place: where the file's entry is on this PC, through none of its other names, in a folder that is there.
fn place_of(db: &StateDb, sync_root: &Path, edit: &RefusedEdit) -> Result<PathBuf, &'static str> {
    let place = try_entry_place(db, sync_root, &edit.file_id, &edit.path).map_err(|_| "place")?;
    if !matches!(crate::name_alias::conflict_below(sync_root, &place), Ok(None)) {
        return Err("alias");
    }
    if !place.parent().is_some_and(Path::is_dir) {
        return Err("folder");
    }
    Ok(place)
}

/// Whether the place has no bytes to keep: no entry, or a placeholder with nothing on disk.
fn holds_nothing(place: &Path) -> Result<bool, &'static str> {
    let meta = match std::fs::symlink_metadata(place) {
        Ok(meta) if meta.is_file() => meta,
        Ok(_) => return Err("place"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(_) => return Err("place"),
    };
    #[cfg(target_os = "windows")]
    if meta.len() > 0 {
        return match crate::windows_cf::placeholders::placeholder_local_entry_trusting(place, false) {
            LocalEntry::NothingLocal => Ok(true),
            // Part of an edit may be on disk, and reading it would fetch the rest.
            LocalEntry::PartlyLocal => Err("not_wholly_on_disk"),
            LocalEntry::Unreadable => Err(IN_USE),
            LocalEntry::InSync | LocalEntry::WhollyLocal => Ok(false),
        };
    }
    let _ = meta;
    Ok(false)
}

/// The place's file, open. Windows: exclusively, wholly on disk, and only when it is this file's.
fn open_place(edit: &RefusedEdit, place: &Path) -> Result<Held, &'static str> {
    #[cfg(target_os = "windows")]
    {
        use crate::windows_cf::placeholders;
        const SHARING_VIOLATION: i32 = 32;
        let no_fetch = crate::no_fetch_scope::enter(&[edit.file_id.as_str()]);
        if !placeholders::fully_on_disk(place) {
            return Err("not_wholly_on_disk");
        }
        let file = placeholders::open_exclusive_without_write_data(place).map_err(|e| match e.raw_os_error() {
            Some(SHARING_VIOLATION) => IN_USE,
            _ => "open",
        })?;
        if !placeholders::held_fully_on_disk(&file) {
            return Err("not_wholly_on_disk");
        }
        Ok(Held {
            file,
            _no_fetch: no_fetch,
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = edit;
        let file = std::fs::File::open(place).map_err(|_| "open")?;
        Ok(Held { file })
    }
}

/// The SHA-256 of an open file, read from its start; it stands at its start again after.
fn hash_of(file: &mut std::fs::File) -> Result<String, &'static str> {
    use sha2::{Digest, Sha256};
    use std::io::Seek;
    let mut hasher = Sha256::new();
    file.rewind().map_err(|_| "read")?;
    std::io::copy(file, &mut hasher).map_err(|_| "read")?;
    file.rewind().map_err(|_| "read")?;
    Ok(format!("{:x}", hasher.finalize()))
}

/// Step 2. `gone`: the file was missing at a look a while ago too, so it is not a program in the middle of a save, nor a
/// delete or move the watcher still has to queue.
fn look(db: &StateDb, sync_root: &Path, edit: &RefusedEdit, gone: bool) -> Result<Look, &'static str> {
    let place = place_of(db, sync_root, edit)?;
    if holds_nothing(&place)? {
        if std::fs::symlink_metadata(&place).is_err() && !gone {
            return Err(MISSING);
        }
        return Ok(Look {
            place: Place::Nothing,
            // `None`: no bytes of the edit are left anywhere, and the file is only online again.
            keep: staged_bytes(db, edit)?,
        });
    }
    // A placeholder that names another file is not this one's place.
    let own = is_items_own(db, &place, &edit.file_id);
    if !own {
        return Err("identity");
    }
    // Bytes the engine put there itself are nobody's edit.
    if is_failed_own_placement(db, &edit.file_id, &place).map_err(|_| "read")? {
        return Err("own_placement");
    }
    let mut held = open_place(edit, &place)?;
    let hash = hash_of(&mut held.file)?;
    let len = held.file.metadata().map_err(|_| "read")?.len();
    if edit.agreed_hash.as_deref() == Some(hash.as_str()) {
        return Ok(Look {
            place: Place::Agreed(hash),
            keep: staged_bytes(db, edit)?,
        });
    }
    Ok(Look {
        place: Place::Edited(hash.clone()),
        keep: Some(Keep { hash, len }),
    })
}

/// The staged copy's content; `None` when there is none. A copy that is no longer what was staged is nobody's edit.
fn staged_bytes(db: &StateDb, edit: &RefusedEdit) -> Result<Option<Keep>, &'static str> {
    let Some(path) = edit.payload_path.as_deref() else {
        return Ok(None);
    };
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("staged"),
    };
    let hash = hash_of(&mut file)?;
    let len = file.metadata().map_err(|_| "staged")?.len();
    if db.staged_payload_hash(path).map_err(|_| "database")?.is_some_and(|recorded| recorded != hash) {
        return Err(DAMAGED);
    }
    Ok(Some(Keep { hash, len }))
}
