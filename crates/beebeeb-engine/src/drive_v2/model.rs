//! What the read commands show, computed from the local state DB (the decrypted mirror the engine
//! keeps). Pure over `&StateDb`, so every function here is tested against a temporary database.
//!
//! The list never loads from the network (DW-0401 Rules): it is the copy on this PC.

use std::cmp::{Ordering, Reverse};
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;

use serde::Deserialize;

use super::DriveError;
use super::dto::*;
use crate::state_db::{self, FileContractState, FileEntry, FileStatus, ItemKind, Namespace, PinState, StateDb};

/// The root crumb's name (the board's "Files").
pub const ROOT_NAME: &str = "Files";
/// The first crumb of a folder somebody else shares.
pub const SHARED_NAME: &str = "Shared";
/// A provisional id: an item this PC created whose row the watcher has not minted yet.
pub const LOCAL_ID_PREFIX: &str = "local:";
/// Photos page size.
pub const PHOTOS_PAGE: usize = 200;

pub fn iso(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs.max(0), 0)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// [`iso`] of a row's date; empty while it is not known ([`state_db::date_is_known`]).
fn row_date(secs: i64) -> String {
    if state_db::date_is_known(secs) { iso(secs) } else { String::new() }
}

pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// The display name of a row: its path's leaf, or the stable id label the rest of the app uses.
/// A file whose name never decrypted (empty path, vault was locked) shows the existing
/// "Unavailable file <hex>" label rather than vanishing from the list (task 2445).
pub fn leaf_name(entry: &FileEntry) -> String {
    crate::vault_tree::folder_leaf_name(&entry.path).unwrap_or_else(|| {
        if entry.is_dir() {
            crate::vault_tree::folder_fallback_label(&entry.file_id)
        } else {
            // Display only. The path stays empty, so this label is never uploaded.
            crate::owner_keys::blocked_name(&entry.file_id)
        }
    })
}

fn extension(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

/// The mime type a name implies; the content type the server recorded wins when there is one.
pub fn mime_for_name(name: &str) -> Option<&'static str> {
    Some(match extension(name)?.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        // Camera RAW: the mimes the macOS ImageIO thumbnail decoder (thumbs_mac.rs) matches.
        "dng" => "image/x-adobe-dng",
        "cr2" => "image/x-canon-cr2",
        "cr3" => "image/x-canon-cr3",
        "nef" => "image/x-nikon-nef",
        "arw" => "image/x-sony-arw",
        "raf" => "image/x-fuji-raf",
        "orf" => "image/x-olympus-orf",
        "rw2" => "image/x-panasonic-rw2",
        "svg" => "image/svg+xml",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "3gp" => "video/3gpp",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "pdf" => "application/pdf",
        "txt" | "log" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "csv" => "text/csv",
        "json" => "application/json",
        "html" | "htm" => "text/html",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "zip" => "application/zip",
        _ => return None,
    })
}

/// Images and videos: what Photos shows and what the storage meter counts as Photos.
pub fn is_photo_or_video(name: &str) -> bool {
    mime_for_name(name).is_some_and(|m| m.starts_with("image/") || m.starts_with("video/"))
}

pub fn has_thumbnail(name: &str) -> bool {
    mime_for_name(name).is_some_and(|m| m.starts_with("image/") || m.starts_with("video/") || m == "application/pdf")
}

pub fn initials(name: &str) -> String {
    let base = name.split('@').next().unwrap_or(name);
    let mut out: String = base
        .split(['.', ' ', '_', '-'])
        .filter_map(|part| part.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect();
    if out.is_empty() {
        out = "?".to_string();
    }
    out
}

/// Where a row's bytes are on this device. `None` for a folder that is not kept offline.
pub fn local_state(status: &FileStatus, is_folder: bool, pinned: bool) -> Option<LocalState> {
    if is_folder {
        return pinned.then_some(LocalState::AvailableOffline);
    }
    // On a Mac a kept file stays marked as kept from the press on, and says whether its bytes are here.
    if pinned && crate::file_provider_port::local_copies_are_finders() {
        return Some(match status {
            FileStatus::Local | FileStatus::Uploading | FileStatus::Conflict => LocalState::AvailableOffline,
            FileStatus::CloudOnly | FileStatus::Downloading | FileStatus::Error => LocalState::Keeping,
            FileStatus::Trashing => LocalState::Failed,
        });
    }
    Some(match status {
        FileStatus::CloudOnly => LocalState::OnlineOnly,
        FileStatus::Local if pinned => LocalState::AvailableOffline,
        FileStatus::Local => LocalState::Downloaded,
        FileStatus::Downloading | FileStatus::Uploading => LocalState::Syncing,
        FileStatus::Conflict | FileStatus::Error | FileStatus::Trashing => LocalState::Failed,
    })
}

/// A file whose upload is still queued (parked while sync is paused included) has not reached the server: it
/// shows as waiting (`Syncing`), never as synced. Reads the queue, not the file status.
pub fn with_queue(mut local: Option<LocalState>, upload_queued: bool) -> Option<LocalState> {
    let kept_in_finder =
        local == Some(LocalState::AvailableOffline) && crate::file_provider_port::local_copies_are_finders();
    if upload_queued
        && matches!(local, Some(LocalState::Downloaded | LocalState::AvailableOffline))
        && !kept_in_finder
    {
        local = Some(LocalState::Syncing);
    }
    local
}

/// The copy on this device is older than the version in Beebeeb, which this account can't open: it never looks up to date.
fn with_newer(local: Option<LocalState>, newer: bool) -> Option<LocalState> {
    match local {
        Some(LocalState::Downloaded) if newer => Some(LocalState::NewerNotOpened),
        Some(LocalState::AvailableOffline) if newer => Some(LocalState::NewerNotOpenedKept),
        local => local,
    }
}

/// [`with_newer`] for one file's item, asked of the state database.
pub fn mark_newer_not_opened(db: &StateDb, item: &mut DriveItem) {
    if !item.is_folder && matches!(item.local, Some(LocalState::Downloaded | LocalState::AvailableOffline)) {
        item.local = with_newer(item.local.take(), db.newer_not_opened(&item.id).unwrap_or(false));
    }
}

fn queued_local(db: &StateDb, entry: &FileEntry, item: &mut DriveItem) {
    // dc-136b: the honest state of a row whose newest server name did not decrypt.
    item.name_unreadable = db.name_unreadable(&entry.file_id).unwrap_or(false).then_some(true);
    if !entry.is_dir() && entry.status == FileStatus::Local {
        let queued = db.sync_folder_upload_queued(&entry.file_id).unwrap_or(false);
        item.local = with_queue(item.local.take(), queued);
        mark_newer_not_opened(db, item);
    }
    kept_folder_mark(db, entry, item);
}

/// On a Mac a kept folder is available offline only once every file in it that is kept is here, by the answer its files'
/// own rows get: Finder's. The engine's record stands only where nobody can ask Finder.
fn kept_folder_mark(db: &StateDb, entry: &FileEntry, item: &mut DriveItem) {
    if !entry.is_dir()
        || item.local != Some(LocalState::AvailableOffline)
        || !crate::file_provider_port::local_copies_are_finders()
    {
        return;
    }
    let of_a_share =
        db.get_file_contract_state(&entry.file_id).ok().flatten().is_some_and(|contract| contract.is_shared());
    let mut kept = db.kept_files_below(&entry.path, of_a_share).unwrap_or_default();
    if kept.is_empty() {
        return;
    }
    let backups = crate::backup_protect::BackupsTree::read(db);
    kept.retain(|(_, path, _)| !backups.is_hidden(path));
    let recorded = kept.iter().all(|(_, _, recorded)| *recorded);
    let ids: Vec<String> = kept.into_iter().map(|(id, _, _)| id).collect();
    if !crate::file_provider_port::copies_are_here(&ids).unwrap_or(recorded) {
        item.local = Some(LocalState::Keeping);
    }
}

/// `queued_local` for a whole listing: the marks are read once for the folder (`unreadable_name_ids_in_folder`,
/// `sync_folder_upload_queued_ids_in_folder`, `newer_not_opened_ids_in_folder`), not once per row and not for the whole table. A mark that cannot be read is no mark, as there.
struct RowMarks {
    unreadable: std::collections::HashSet<String>,
    queued: std::collections::HashSet<String>,
    newer: std::collections::HashSet<String>,
}

impl RowMarks {
    fn read(db: &StateDb, parent_id: Option<&str>) -> Self {
        Self {
            unreadable: db.unreadable_name_ids_in_folder(parent_id).unwrap_or_default(),
            queued: db.sync_folder_upload_queued_ids_in_folder(parent_id).unwrap_or_default(),
            newer: db.newer_not_opened_ids_in_folder(parent_id).unwrap_or_default(),
        }
    }

    fn apply(&self, entry: &FileEntry, item: &mut DriveItem) {
        item.name_unreadable = self.unreadable.contains(&entry.file_id).then_some(true);
        if !entry.is_dir() && entry.status == FileStatus::Local {
            item.local = with_queue(item.local.take(), self.queued.contains(&entry.file_id));
            item.local = with_newer(item.local.take(), self.newer.contains(&entry.file_id));
        }
    }
}

fn is_pinned(contract: Option<&FileContractState>) -> bool {
    contract.is_some_and(|c| c.effective_pin_state() == PinState::Pinned)
}

/// One row as the window shows it.
pub fn item_from(entry: &FileEntry, contract: Option<&FileContractState>, child_count: Option<i64>) -> DriveItem {
    let name = leaf_name(entry);
    let is_folder = entry.is_dir();
    let shared_with_me = contract.is_some_and(|c| c.namespace == Namespace::SharedWithMe);
    let shared = match contract
        .and_then(|c| c.owner_email.as_deref())
        .filter(|_| shared_with_me)
    {
        Some(owner) => SharedState::People {
            people: vec![Person {
                name: owner.to_string(),
                initials: initials(owner),
            }],
        },
        None => SharedState::None,
    };
    let read_only = (shared_with_me && contract.is_some_and(|c| c.permission_bits & state_db::PERMISSION_WRITE == 0))
        .then_some(true);
    let mime = if is_folder {
        None
    } else {
        contract
            .and_then(|c| c.content_type.clone())
            .filter(|t| !t.is_empty())
            .or_else(|| mime_for_name(&name).map(str::to_string))
    };
    DriveItem {
        id: entry.file_id.clone(),
        parent_id: entry.parent_id.clone(),
        is_folder,
        size: (!is_folder).then_some(entry.size_bytes.max(0)),
        child_count: if is_folder { child_count } else { None },
        modified_at: row_date(entry.modified_at),
        mime,
        shared,
        local: local_state(&entry.status, is_folder, is_pinned(contract)),
        read_only,
        has_thumbnail: !is_folder && has_thumbnail(&name),
        name_unreadable: None,
        backup: crate::backup_actions::BackupMark::default(),
        name,
    }
}

/// An item read fresh for one id (contract and child count included).
pub fn item_for_entry(db: &StateDb, entry: &FileEntry) -> Result<DriveItem, DriveError> {
    let contract = db.get_file_contract_state(&entry.file_id).map_err(DriveError::db)?;
    let count = if entry.is_dir() {
        Some(db.child_item_count(&entry.file_id).map_err(DriveError::db)?)
    } else {
        None
    };
    let mut item = item_from(entry, contract.as_ref(), count);
    queued_local(db, entry, &mut item);
    Ok(item)
}

/// The row behind an id: a server id, or a provisional `local:<path>` id for an item this PC just
/// created. A row being trashed is gone from the window.
pub fn resolve(db: &StateDb, id: &str) -> Result<FileEntry, DriveError> {
    let found = match id.strip_prefix(LOCAL_ID_PREFIX) {
        Some(path) => db.get_file_by_path(path).map_err(DriveError::db)?,
        None => db.get_file(id).map_err(DriveError::db)?,
    };
    found
        .filter(|e| e.status != FileStatus::Trashing)
        .ok_or(DriveError::NotFound)
}

pub fn resolve_folder(db: &StateDb, id: Option<&str>) -> Result<Option<FileEntry>, DriveError> {
    match id {
        None => Ok(None),
        Some(id) => {
            let entry = resolve(db, id)?;
            if entry.is_dir() {
                Ok(Some(entry))
            } else {
                Err(DriveError::NotFound)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SortKey {
    #[default]
    Name,
    Modified,
    Size,
    Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SortDir {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
pub struct Sort {
    #[serde(default)]
    pub key: SortKey,
    #[serde(default)]
    pub dir: SortDir,
}

fn by_name(a: &DriveItem, b: &DriveItem) -> Ordering {
    a.name
        .to_lowercase()
        .cmp(&b.name.to_lowercase())
        .then_with(|| a.name.cmp(&b.name))
        .then_with(|| a.id.cmp(&b.id))
}

/// Folders first, always; then the chosen key, ties by name.
pub fn sort_items(items: &mut [DriveItem], sort: Sort) {
    if sort.key == SortKey::Name {
        // `by_name`, each name lowercased once: a folder can hold tens of thousands.
        let key = |item: &DriveItem| (item.name.to_lowercase(), item.name.clone(), item.id.clone());
        return match sort.dir {
            SortDir::Desc => items.sort_by_cached_key(|item| (!item.is_folder, Reverse(key(item)))),
            SortDir::Asc => items.sort_by_cached_key(|item| (!item.is_folder, key(item))),
        };
    }
    items.sort_by(|a, b| {
        let folders = b.is_folder.cmp(&a.is_folder);
        if folders != Ordering::Equal {
            return folders;
        }
        let key = match sort.key {
            SortKey::Name => Ordering::Equal,
            SortKey::Modified => a.modified_at.cmp(&b.modified_at),
            SortKey::Size => a.size.unwrap_or(0).cmp(&b.size.unwrap_or(0)),
            SortKey::Kind => extension(&a.name).cmp(&extension(&b.name)),
        };
        let ordered = key.then_with(|| by_name(a, b));
        if sort.dir == SortDir::Desc {
            ordered.reverse()
        } else {
            ordered
        }
    });
}

/// The web's `backupsRootFirst`: the protected Backups root is the first row in every sort and both directions.
/// Stable, so the rows keep the order [`sort_items`] gave them. For the native window's listing
/// ([`children_of`]); the web view's `list` is as it was.
pub fn backups_root_first(items: &mut [DriveItem]) {
    items.sort_by_key(|item| !item.backup.is_protected);
}

/// Every live row (a row being trashed is gone), as Selective sync shows them: every row the server confirmed stays,
/// each by its own id, even when two share a path; a row the server never confirmed folds into the server's row at its
/// path, and several such rows at a path with no server row are one (see `prefer`). Kinds never mix.
pub fn live_rows(db: &StateDb) -> Result<Vec<FileEntry>, DriveError> {
    Ok(live_rows_pinned(db)?.into_iter().map(|(entry, _)| entry).collect())
}

/// [`live_rows`] with each row's effective pinned flag, from the same read.
pub fn live_rows_pinned(db: &StateDb) -> Result<Vec<(FileEntry, bool)>, DriveError> {
    Ok(live_rows_dated(db)?
        .into_iter()
        .map(|(entry, pinned, _)| (entry, pinned))
        .collect())
}

/// [`live_rows_pinned`] with the date Photos shows each row by, from the same read: the day in the file's encrypted
/// record, else the server's creation time; `None` while neither is known.
pub fn live_rows_dated(db: &StateDb) -> Result<Vec<(FileEntry, bool, Option<i64>)>, DriveError> {
    Ok(live_of(db.file_overview_rows_dated().map_err(DriveError::db)?))
}

/// The live ones of all rows (see [`live_rows`]).
fn live_of(rows: Vec<(FileEntry, bool, Option<i64>)>) -> Vec<(FileEntry, bool, Option<i64>)> {
    let mut kept = Vec::new();
    // Per (kind, path): the best row the server has not confirmed, kept only when no server row shares the path.
    let mut unsent: HashMap<(bool, String), (FileEntry, bool, Option<i64>)> = HashMap::new();
    let mut served: HashSet<(bool, String)> = HashSet::new();
    for (entry, pinned, created) in rows {
        if entry.status == FileStatus::Trashing {
            continue;
        }
        let path = entry.path.trim_matches('/').to_lowercase();
        if path.is_empty() {
            kept.push((entry, pinned, created));
            continue;
        }
        let key = (entry.is_dir(), path);
        if entry.remote_updated_at > 0 {
            served.insert(key);
            kept.push((entry, pinned, created));
            continue;
        }
        match unsent.get(&key) {
            Some((best, _, _)) if !prefer(&entry, best) => {}
            _ => {
                unsent.insert(key, (entry, pinned, created));
            }
        }
    }
    kept.extend(
        unsent
            .into_iter()
            .filter(|(key, _)| !served.contains(key))
            .map(|(_, e)| e),
    );
    kept
}

/// Whether `a` should stay at a shared path instead of `b` (rows the server has not confirmed; a confirmed row never
/// loses to another): a row with a remote time recorded (none can reach here today, so this clause is idle), then a row that is not merely local, then the smaller id.
fn prefer(a: &FileEntry, b: &FileEntry) -> bool {
    let known = |e: &FileEntry| e.remote_updated_at > 0;
    let not_local = |e: &FileEntry| e.status != FileStatus::Local;
    (known(a), not_local(a), std::cmp::Reverse(&a.file_id)) > (known(b), not_local(b), std::cmp::Reverse(&b.file_id))
}

/// Drop the rows a freshly applied snapshot no longer has. `prune_absent` keeps a row whose
/// operation is still queued; a terminal-failed operation (out of attempts, not paused) is not in
/// flight, so its row must leave with the snapshot instead of staying forever (slice 58: a failed
/// upload left an "Unavailable file …" row that could not be trashed). Returns every pruned row,
/// children before parents, so the caller can remove each on-disk placeholder.
pub fn drop_absent_rows(
    db: &StateDb,
    seen: &HashSet<String>,
    snapshot_fetched_at: i64,
) -> rusqlite::Result<Vec<state_db::PrunedRow>> {
    drop_absent_rows_with(db, seen, snapshot_fetched_at, &mut |file_id| db.delete_file_subtree(file_id).map(Some))
}

/// [`drop_absent_rows`] with the delete of a row whose changes all failed: `None` leaves it for the next list.
pub fn drop_absent_rows_with(
    db: &StateDb,
    seen: &HashSet<String>,
    snapshot_fetched_at: i64,
    delete: &mut dyn FnMut(&str) -> rusqlite::Result<Option<Vec<state_db::PrunedRow>>>,
) -> rusqlite::Result<Vec<state_db::PrunedRow>> {
    let mut pruned = db.prune_absent(seen, snapshot_fetched_at)?;
    // `prune_absent` refuses an empty snapshot; never drop on one here either.
    if seen.is_empty() {
        return Ok(pruned);
    }
    // A row leaves only when every op it still has is a terminal failure. `waiting_rows` is the
    // queue as the sign-out path reads it: one row per op, with its attempts and pause.
    let mut ops_by_file: HashMap<String, Vec<state_db::WaitingRow>> = HashMap::new();
    for op in db.waiting_rows()? {
        if let Some(file_id) = &op.file_id {
            ops_by_file.entry(file_id.clone()).or_default().push(op);
        }
    }
    for (file_id, ops) in ops_by_file {
        if seen.contains(&file_id) {
            continue;
        }
        if ops
            .iter()
            .any(|op| op.paused || op.attempts < op.max_attempts || op.waits_for_folder)
        {
            continue; // still in flight, or it goes on now that its folder is live: the snapshot cannot contradict it
        }
        let Some(entry) = db.get_file(&file_id)? else {
            continue;
        };
        if entry.status == FileStatus::Uploading || entry.status == FileStatus::Trashing {
            continue;
        }
        if entry.remote_updated_at >= snapshot_fetched_at {
            continue; // touched at/after the snapshot: the snapshot predates it
        }
        let contract = db.get_file_contract_state(&file_id)?;
        if contract.is_some_and(|c| c.namespace != Namespace::MyFiles) {
            continue;
        }
        if let Some(parent) = entry.parent_id.as_deref()
            && db.get_file(parent)?.is_some_and(|p| p.status == FileStatus::Trashing)
        {
            continue; // the trash view's content, not a dead row
        }
        pruned.extend(delete(&file_id)?.unwrap_or_default());
    }
    Ok(pruned)
}

/// The crumbs from the root to `folder` (both included). The first one is Files, or Shared for a folder somebody else
/// shares. A cycle or a missing parent ends the walk.
pub fn crumbs(db: &StateDb, folder: Option<&FileEntry>) -> Result<Vec<Crumb>, DriveError> {
    let mut chain = Vec::new();
    let mut next = folder.cloned();
    let mut seen = std::collections::HashSet::new();
    while let Some(entry) = next {
        if !seen.insert(entry.file_id.clone()) || seen.len() > 256 {
            break;
        }
        chain.push(Crumb {
            id: Some(entry.file_id.clone()),
            name: leaf_name(&entry),
        });
        next = match entry.parent_id.as_deref() {
            Some(parent) => db.get_file(parent).map_err(DriveError::db)?,
            None => None,
        };
    }
    // The topmost folder says which list it stands in.
    let topmost = match chain.last().and_then(|crumb| crumb.id.as_deref()) {
        Some(id) => db.get_file_contract_state(id).map_err(DriveError::db)?,
        None => None,
    };
    chain.push(if topmost.is_some_and(|c| c.namespace == Namespace::SharedWithMe) {
        Crumb {
            id: Some(crate::state_db::fp_shared::FP_SHARED_WITH_ME.to_string()),
            name: SHARED_NAME.to_string(),
        }
    } else {
        Crumb {
            id: None,
            name: ROOT_NAME.to_string(),
        }
    });
    chain.reverse();
    Ok(chain)
}

/// A system file (`desktop.ini`, `Thumbs.db`, ...) is hidden from listings; its row stays.
fn hidden_system_file(entry: &FileEntry) -> bool {
    !entry.is_dir()
        && crate::engine_bridge::is_system_file_name(entry.path.trim_matches('/').rsplit('/').next().unwrap_or(""))
}

/// `drive_list`: one folder's children from the copy on this PC, using the
/// `idx_files_parent_id` index (task 2445). A 70k-row DB reads only one
/// folder's children instead of every row.
pub fn list(db: &StateDb, folder_id: Option<&str>, sort: Sort, stale: bool) -> Result<Listing, DriveError> {
    let folder = resolve_folder(db, folder_id)?;
    let want_parent = folder.as_ref().map(|f| f.file_id.as_str());
    // P2-5: fetch all children with contract + child count joined in SQL (no per-row query).
    let (rows, _) = db.children_paged(want_parent, 0, i64::MAX).map_err(DriveError::db)?;
    // Dedupe: a row the server never confirmed folds into the server's row at the same path.
    let mut best: HashMap<(bool, String), (FileEntry, state_db::FileContractState, i64)> = HashMap::new();
    let mut unkeyed: Vec<(FileEntry, state_db::FileContractState, i64)> = Vec::new();
    for (entry, contract, child_count) in rows {
        // Shared-with-me roots have no parent; listed in Shared, not in Files.
        if want_parent.is_none() && contract.namespace == Namespace::SharedWithMe {
            continue;
        }
        if hidden_system_file(&entry) {
            continue;
        }
        let path = entry.path.trim_matches('/').to_lowercase();
        if path.is_empty() {
            unkeyed.push((entry, contract, child_count));
            continue;
        }
        let key = (entry.is_dir(), path);
        match best.get(&key) {
            Some((kept, _, _)) if !prefer(&entry, kept) => {}
            _ => {
                best.insert(key, (entry, contract, child_count));
            }
        }
    }
    let mut all: Vec<_> = best.into_values().collect();
    all.extend(unkeyed);
    let mut items: Vec<DriveItem> = Vec::with_capacity(all.len());
    for (entry, contract, child_count) in &all {
        let count = if entry.is_dir() { Some(*child_count) } else { None };
        let mut item = item_from(entry, Some(contract), count);
        queued_local(db, entry, &mut item);
        items.push(item);
    }
    sort_items(&mut items, sort);
    let path = crumbs(db, folder.as_ref())?;
    let folder_crumb = path.last().cloned().unwrap_or(Crumb {
        id: None,
        name: ROOT_NAME.to_string(),
    });
    Ok(Listing {
        folder: folder_crumb,
        path,
        items,
        as_of: now_iso(),
        stale,
    })
}

/// P2-5 (task 2445): a paged listing with contract joined in SQL (no per-row contract query).
/// Sorts folders-first, then by the given key. Offset/limit applied after filtering and sorting
/// in Rust (the Rust filter drops SharedWithMe at the root, and sort order may differ from SQL).
/// Pure over `StateDb`; no Tauri types.
pub fn children_of(
    db: &StateDb,
    folder_id: Option<&str>,
    sort: Sort,
    offset: usize,
    limit: usize,
) -> Result<(Vec<DriveItem>, usize), DriveError> {
    let folder = resolve_folder(db, folder_id)?;
    let (_, items) = listed(db, folder.as_ref().map(|f| f.file_id.as_str()), sort)?;
    let total = items.len();
    let page: Vec<DriveItem> = items.into_iter().skip(offset).take(limit).collect();
    Ok((page, total))
}

/// Every row of a folder that is not being trashed, with its contract and how many items it holds.
type ChildRows = Vec<(FileEntry, FileContractState, i64)>;

/// The rows of the folder `want_parent` (`None`: the root) as the local state has them, and the listing made of them.
fn listed(db: &StateDb, want_parent: Option<&str>, sort: Sort) -> Result<(ChildRows, Vec<DriveItem>), DriveError> {
    // Fetch all children with contract joined (no per-row query), then filter and sort in Rust.
    let (rows, _sql_total) = db.children_paged(want_parent, 0, i64::MAX).map_err(DriveError::db)?;
    // LD-0113, as the web lists it: a device's manifest is never listed, each row carries its place in the
    // Backups tree, and the Backups root is the first row.
    let backups = crate::backup_protect::BackupsTree::read(db);
    let mut items: Vec<DriveItem> = Vec::with_capacity(rows.len());
    let marks = RowMarks::read(db, want_parent);
    for (entry, contract, child_count) in &rows {
        // Shared-with-me roots at the top level go in Shared, not Files.
        if want_parent.is_none() && contract.namespace == Namespace::SharedWithMe {
            continue;
        }
        if backups.is_hidden(&entry.path) || hidden_system_file(entry) {
            continue;
        }
        let count = if entry.is_dir() { Some(*child_count) } else { None };
        let mut item = item_from(entry, Some(contract), count);
        marks.apply(entry, &mut item);
        kept_folder_mark(db, entry, &mut item);
        item.backup = crate::backup_actions::BackupMark::at(backups.position(&entry.path));
        items.push(item);
    }
    sort_items(&mut items, sort);
    backups_root_first(&mut items);
    Ok((rows, items))
}

/// What one read of a folder gives the window (mac-267): its rows, the folder itself and its crumbs.
pub struct FolderRead {
    pub rows: Vec<DriveItem>,
    pub folder: Option<FileEntry>,
    pub crumbs: Vec<Crumb>,
    /// Milliseconds the rows, the places and the crumbs took (counts only, for the log line).
    pub children_ms: u128,
    pub places_ms: u128,
    pub crumbs_ms: u128,
}

/// The whole folder, name ascending, as the window shows it: rows, marks, shared places and crumbs in ONE hold of the
/// state's connection (mac-267). Under Finder listings each separate call waited its turn behind them (RC46: 1.8-3 s
/// for a folder of 1 row); one hold waits once. The rows are the ones `children_of` and `case_place::mark_shared_places`
/// give. `sync_root`: `None` skips the shared-places mark.
pub fn folder_read(
    db: &StateDb,
    folder_id: Option<&str>,
    sync_root: Option<&std::path::Path>,
) -> Result<FolderRead, DriveError> {
    db.with_lock_held(|| {
        let started = std::time::Instant::now();
        let folder = resolve_folder(db, folder_id)?;
        let id = folder.as_ref().map(|f| f.file_id.as_str());
        let (children, mut rows) = listed(db, id, Sort::default())?;
        let children_ms = started.elapsed().as_millis();
        if let Some(sync_root) = sync_root {
            super::case_place::mark_shared_places_in_folder(db, sync_root, id, &children, &mut rows);
        }
        let places_ms = started.elapsed().as_millis() - children_ms;
        let crumbs = crumbs(db, folder.as_ref())?;
        let crumbs_ms = started.elapsed().as_millis() - children_ms - places_ms;
        Ok(FolderRead {
            rows,
            folder,
            crumbs,
            children_ms,
            places_ms,
            crumbs_ms,
        })
    })
}

/// `drive_details`. `versionCount` is the current version number the server recorded (the version
/// list itself is `drive_versions`); a folder has none.
pub fn details(db: &StateDb, id: &str) -> Result<ItemDetails, DriveError> {
    let entry = resolve(db, id)?;
    let item = item_for_entry(db, &entry)?;
    let parent = match entry.parent_id.as_deref() {
        Some(p) => db.get_file(p).map_err(DriveError::db)?,
        None => None,
    };
    let path = crumbs(db, parent.as_ref())?;
    let version_count = if entry.is_dir() {
        0
    } else {
        db.get_file_contract_state(&entry.file_id)
            .map_err(DriveError::db)?
            .map_or(1, |c| c.current_version.max(1))
    };
    Ok(ItemDetails {
        item,
        path,
        changed_on: None,
        version_count,
    })
}

/// `drive_recent`: the newest files, newest first.
pub fn recent(db: &StateDb, limit: usize) -> Result<Vec<DriveItem>, DriveError> {
    let limit = limit.clamp(1, 200);
    let rows = db.newest_file_rows(limit + 16).map_err(DriveError::db)?;
    let mut out = Vec::new();
    for (entry, _) in rows
        .into_iter()
        .filter(|(e, _)| e.status != FileStatus::Trashing)
        .take(limit)
    {
        out.push(item_for_entry(db, &entry)?);
    }
    Ok(out)
}

/// The date a photo is listed by: `taken_at` as [`live_rows_dated`] gives it (the day it was taken, else the server's
/// creation time), else the row's own modified time. Never what a later operation (a thumbnail, a rename) did. A day
/// before 1970 is negative and counts like any other.
pub fn photo_date(modified_at: i64, taken_at: Option<i64>) -> i64 {
    taken_at.filter(|at| *at != 0).unwrap_or(modified_at)
}

/// [`row_date`] of a photo's date, which is negative for a day before 1970.
fn photo_day(secs: i64) -> String {
    match chrono::DateTime::from_timestamp(secs, 0) {
        Some(day) if secs < 0 => day.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        _ => row_date(secs),
    }
}

/// `drive_photos`: images and videos, newest first, a page at a time. The cursor is an offset.
/// `takenAt` is the date the mirror holds for the photo ([`photo_date`]): the day in the file's encrypted record, which
/// was read when its row came in, else the server's creation time.
pub fn photos(db: &StateDb, cursor: Option<&str>) -> Result<PhotoPage, DriveError> {
    let start: usize = match cursor {
        None => 0,
        Some(c) => c.parse().map_err(|_| DriveError::Failed("cursor"))?,
    };
    let mut rows: Vec<(FileEntry, i64)> = live_rows_dated(db)?
        .into_iter()
        .filter(|(r, _, _)| !r.is_dir() && is_photo_or_video(&leaf_name(r)))
        .map(|(r, _, created)| {
            let date = photo_date(r.modified_at, created);
            (r, date)
        })
        .collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.path.cmp(&b.0.path)));
    let total = rows.len();
    let mut entries = Vec::new();
    for (entry, date) in rows.into_iter().skip(start).take(PHOTOS_PAGE) {
        let item = item_for_entry(db, &entry)?;
        entries.push(PhotoEntry {
            taken_at: photo_day(date),
            item,
        });
    }
    let end = start + entries.len();
    Ok(PhotoPage {
        entries,
        next: (end < total).then(|| end.to_string()),
    })
}

fn role_for_bits(bits: i64) -> ShareRole {
    if bits & state_db::PERMISSION_WRITE != 0 {
        ShareRole::Editor
    } else {
        ShareRole::Viewer
    }
}

fn role_for_label(label: &str) -> ShareRole {
    match label {
        "write" | "edit" | "editor" | "admin" => ShareRole::Editor,
        _ => ShareRole::Viewer,
    }
}

/// `drive_shared`, the "with me" half: the shared roots in the mirror, each with its owner.
pub fn shared_with_me(db: &StateDb) -> Result<Vec<ShareEntry>, DriveError> {
    let contracts = db
        .list_contract_states_by_namespace(Namespace::SharedWithMe)
        .map_err(DriveError::db)?;
    let mut out = Vec::new();
    for contract in contracts.into_iter().filter(|c| c.parent_id.is_none()) {
        let Some(entry) = db.get_file(&contract.file_id).map_err(DriveError::db)? else {
            continue;
        };
        if entry.status == FileStatus::Trashing {
            continue;
        }
        let item = item_for_entry(db, &entry)?;
        let people = contract
            .owner_email
            .iter()
            .map(|owner| SharePerson {
                name: owner.clone(),
                email: Some(owner.clone()),
                role: role_for_bits(contract.permission_bits),
            })
            .collect();
        out.push(ShareEntry {
            item,
            direction: ShareDirection::WithMe,
            people,
            has_link: false,
        });
    }
    Ok(out)
}

/// `drive_shared`, the "by me" half: the invites the server lists as sent, joined to the mirror for
/// the decrypted name (the invite's own name field is ciphertext and is never read here). Revoked
/// and declined invites are left out; an item not in the mirror is left out.
pub fn shared_by_me(db: &StateDb, sent: &serde_json::Value) -> Result<Vec<ShareEntry>, DriveError> {
    let invites = sent
        .get("invites")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut order: Vec<String> = Vec::new();
    let mut people: HashMap<String, Vec<SharePerson>> = HashMap::new();
    for invite in &invites {
        let status = invite.get("status").and_then(|v| v.as_str()).unwrap_or("");
        if matches!(status, "revoked" | "declined" | "expired") {
            continue;
        }
        let (Some(file_id), Some(email)) = (
            invite.get("file_id").and_then(|v| v.as_str()),
            invite.get("recipient_email").and_then(|v| v.as_str()),
        ) else {
            continue;
        };
        let role = role_for_label(invite.get("permission").and_then(|v| v.as_str()).unwrap_or(""));
        if !people.contains_key(file_id) {
            order.push(file_id.to_string());
        }
        people.entry(file_id.to_string()).or_default().push(SharePerson {
            name: email.to_string(),
            email: Some(email.to_string()),
            role,
        });
    }
    let mut out = Vec::new();
    for file_id in order {
        let Ok(entry) = resolve(db, &file_id) else { continue };
        let mut item = item_for_entry(db, &entry)?;
        let list = people.remove(&file_id).unwrap_or_default();
        item.shared = SharedState::People {
            people: list
                .iter()
                .map(|p| Person {
                    name: p.name.clone(),
                    initials: initials(&p.name),
                })
                .collect(),
        };
        out.push(ShareEntry {
            item,
            direction: ShareDirection::ByMe,
            people: list,
            has_link: false,
        });
    }
    Ok(out)
}

/// How large the file of a version is: the stored bytes less what encryption adds to each chunk. A row without its
/// chunk count keeps the stored size.
fn version_size(row: &serde_json::Value) -> i64 {
    let number = |key: &str| row.get(key).and_then(|x| x.as_i64()).unwrap_or(0);
    let overhead = i64::try_from(beebeeb_core::chunk_stream::CHUNK_OVERHEAD).unwrap_or(0);
    let added = number("chunk_count").max(0).saturating_mul(overhead);
    number("size_bytes").saturating_sub(added).max(0)
}

/// `drive_versions`: the server's version list (`list_file_versions`'s payload) as the window shows it.
pub fn versions_from_payload(body: &serde_json::Value) -> Result<Vec<VersionEntry>, DriveError> {
    let list = body
        .get("versions")
        .and_then(|v| v.as_array())
        .ok_or(DriveError::Failed("versions"))?;
    let current = body.get("current_version").and_then(|v| v.as_i64());
    let mut out: Vec<VersionEntry> = list
        .iter()
        .filter_map(|v| {
            let id = v.get("id").and_then(|x| x.as_str())?.to_string();
            let number = v.get("version_number").and_then(|x| x.as_i64());
            Some(VersionEntry {
                id,
                created_at: v
                    .get("created_at")
                    .and_then(|x| x.as_str())
                    .unwrap_or_default()
                    .to_string(),
                size: version_size(v),
                current: number.is_some() && number == current,
            })
        })
        .collect();
    if current.is_none()
        && let Some(first) = out.first_mut()
    {
        first.current = true;
    }
    Ok(out)
}

/// What the storage meter and Insights count a file as. Defined once: both read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageCategory {
    Files,
    Photos,
    Backups,
}

/// The Backups roots' paths, lowercase and without outer slashes, for [`storage_category`].
pub fn backups_root_paths(db: &StateDb) -> Result<Vec<String>, DriveError> {
    Ok(db
        .backups_roots()
        .map_err(DriveError::db)?
        .into_iter()
        .map(|(_, p)| p.trim_matches('/').to_lowercase())
        .filter(|p| !p.is_empty())
        .collect())
}

/// Anything under a Backups root is Backups; else a photo or video is Photos; else Files. `name` is the file's
/// own name (the last part of `path`).
pub fn storage_category(path: &str, name: &str, backups: &[String]) -> StorageCategory {
    let path = path.trim_matches('/').to_lowercase();
    if backups.iter().any(|b| path == *b || path.starts_with(&format!("{b}/"))) {
        StorageCategory::Backups
    } else if is_photo_or_video(name) {
        StorageCategory::Photos
    } else {
        StorageCategory::Files
    }
}

/// The sidebar's two figures, from one read of every row, so asked for only after a change: the files kept on this device
/// (pinned, own or inherited), and the Files, Photos and Backups bytes (the meter's split), over the same rows
/// Insights counts (never a device's manifest in Backups). The three add up to Insights' local total.
///
/// The rows are the ones [`live_of`] keeps, summed while they are read: only a row the server never confirmed is held
/// until the end, and of a confirmed one no more than a hash of its kind and path.
pub fn sidebar_figures(db: &StateDb) -> Result<(u32, (i64, i64, i64)), DriveError> {
    // Both before the rows: the database cannot be asked anything while they are read.
    let backups = backups_root_paths(db)?;
    let tree = crate::backup_protect::BackupsTree::read(db);
    let hasher = RandomState::new();
    let hash_of = |is_dir: bool, path: &str| hasher.hash_one((is_dir, path));
    let mut kept = 0u32;
    let mut split = (0i64, 0i64, 0i64);
    let mut unsent: HashMap<(bool, String), FileEntry> = HashMap::new();
    let mut served: HashSet<u64> = HashSet::new();
    db.each_overview_row(&mut |entry, pinned| {
        if pinned && entry.item_kind == ItemKind::File {
            kept += 1;
        }
        if entry.status == FileStatus::Trashing {
            return;
        }
        let path = entry.path.trim_matches('/').to_lowercase();
        if path.is_empty() {
            add_to_split(&mut split, &entry, &tree, &backups);
            return;
        }
        if entry.remote_updated_at > 0 {
            served.insert(hash_of(entry.is_dir(), &path));
            add_to_split(&mut split, &entry, &tree, &backups);
            return;
        }
        let key = (entry.is_dir(), path);
        match unsent.get(&key) {
            Some(best) if !prefer(&entry, best) => {}
            _ => {
                unsent.insert(key, entry);
            }
        }
    })
    .map_err(DriveError::db)?;
    for ((is_dir, path), entry) in &unsent {
        if !served.contains(&hash_of(*is_dir, path)) {
            add_to_split(&mut split, entry, &tree, &backups);
        }
    }
    Ok((kept, split))
}

/// Add a live row's bytes to the Files, Photos and Backups bytes of [`sidebar_figures`]; a folder and a device's
/// manifest in Backups add nothing.
fn add_to_split(
    (files, photos, backup_bytes): &mut (i64, i64, i64),
    row: &FileEntry,
    tree: &crate::backup_protect::BackupsTree,
    backups: &[String],
) {
    if row.is_dir() || tree.is_hidden(&row.path) {
        return;
    }
    let sum = match storage_category(&row.path, &leaf_name(row), backups) {
        StorageCategory::Backups => backup_bytes,
        StorageCategory::Photos => photos,
        StorageCategory::Files => files,
    };
    *sum = sum.saturating_add(row.size_bytes.max(0));
}

/// The counts the status line shows, read through indexed counts.
pub struct SyncCounts {
    pub on_device: u32,
    pub online_only: u32,
    /// Without the uploads that rest ([`StateDb::resting_uploads`]).
    pub moving: u32,
    pub conflicts: u32,
    pub on_hold: u32,
}

pub fn sync_counts(db: &StateDb) -> SyncCounts {
    let count = |s| db.count_by_status(s).unwrap_or(0);
    SyncCounts {
        on_device: count(FileStatus::Local),
        online_only: count(FileStatus::CloudOnly),
        moving: count(FileStatus::Downloading)
            + count(FileStatus::Uploading)
                .saturating_sub(db.resting_uploads().map_or(0, |resting| resting.len() as u32)),
        conflicts: count(FileStatus::Conflict),
        on_hold: db.count_operations_on_hold().unwrap_or(0),
    }
}

/// `drive_sync_summary`'s phase, from the engine's mirrored state and the counts.
pub fn sync_phase(signed_in: bool, engine_raw: &str, paused: bool, counts: &SyncCounts) -> SyncPhase {
    if !signed_in {
        return SyncPhase::Stopped;
    }
    if paused || engine_raw == "paused" {
        return SyncPhase::Paused;
    }
    match engine_raw {
        "offline" => SyncPhase::Offline,
        "error" | "stopped" => SyncPhase::Stopped,
        "running" | "idle" | "syncing" => {
            if counts.conflicts > 0 {
                SyncPhase::NeedsDecision
            } else if engine_raw == "syncing" || counts.moving > 0 {
                SyncPhase::Syncing
            } else {
                SyncPhase::UpToDate
            }
        }
        _ => SyncPhase::Checking,
    }
}

pub fn sync_summary(phase: SyncPhase, counts: &SyncCounts, available_offline: u32) -> SyncSummary {
    SyncSummary {
        phase,
        on_device: counts.on_device,
        available_offline,
        online_only: counts.online_only,
        pending: counts.moving + counts.on_hold,
    }
}
