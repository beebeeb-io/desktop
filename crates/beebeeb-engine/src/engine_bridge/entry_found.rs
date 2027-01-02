//! 0.9.4: which item an entry of the sync folder is, and where an item's entry is.
//!
//! The account's row and the entry of an item can be at two places while a rename made elsewhere is not on this PC yet
//! (`state_db::moved_places`). A path is therefore one of two kinds, never both: a ROW path (`files.path`) or a DISK
//! path (what is really in the folder). [`entry_place`] goes from a row to the disk; from the disk to an item it is the
//! identity first ([`item_id_of`]), then `StateDb::file_rows_at_disk`.

use super::*;
use crate::unknown_check::{EntryIdentity, entry_identity_at};

/// The file id the identity of a placeholder stands for now: itself, or the server's id of an upload that landed while
/// the placeholder still names the id it was queued under.
pub(crate) fn item_id_of(db: &StateDb, identity: &str) -> Result<String, rusqlite::Error> {
    if let Some(server_id) = db.resolve_alias(identity)? {
        return Ok(server_id);
    }
    if db.get_file(identity)?.is_none()
        && let Some(landed) = db.upload_finalizations()?.into_iter().find(|landed| landed.local_file_id == identity)
    {
        return Ok(landed.server_file_id);
    }
    Ok(identity.to_string())
}

/// What an identity that nothing here knows stands for by its place ([`item_by_place`]).
#[derive(Debug, Clone)]
pub(crate) enum ByPlace {
    /// Not such an identity, or the place does not say whose it is.
    No,
    /// It may be this place's item; not certain before one whole walk ended.
    Later,
    Item(FileEntry),
}

/// Up to 0.8.20 a file sent from this PC could keep a throwaway id on its placeholder: no row, alias or upload knows it.
/// The one live file whose entry is at that place (`rel`, on disk) is the item then. Not the original of a kept copy,
/// whose item is gone. Not before `places_known` either: under an older version a rename elsewhere may have given that
/// path to a row whose own entry is still at its old name, and this entry is what a purged item left.
pub(crate) fn item_by_place(db: &StateDb, identity: &str, rel: &str) -> Result<ByPlace, rusqlite::Error> {
    if item_id_of(db, identity)? != identity || db.get_file(identity)?.is_some() || db.is_kept_original(rel)? {
        return Ok(ByPlace::No);
    }
    let mut rows = db.file_rows_at_disk(rel)?;
    rows.retain(|row| row.status != FileStatus::Trashing);
    match rows.pop() {
        Some(row) if rows.is_empty() && !row.is_dir() => {
            Ok(if db.places_known()? { ByPlace::Item(row) } else { ByPlace::Later })
        }
        _ => Ok(ByPlace::No),
    }
}

/// Whether two stored paths are one place in the sync folder (Windows reads names whatever their case).
pub(crate) fn same_place(a: &str, b: &str) -> bool {
    a.trim_matches('/').to_lowercase() == b.trim_matches('/').to_lowercase()
}

/// Where the entry of the row `file_id`, stored at `row_path`, is in the sync folder. `None`: the path is no place in
/// it, or the state DB could not say; nothing may be done on this item's behalf then.
pub fn entry_place(db: &StateDb, sync_root: &Path, file_id: &str, row_path: &str) -> Option<PathBuf> {
    let rel = db.disk_path_of(file_id, row_path).ok()?;
    EngineBridge::placeholder_path_under(sync_root, &rel)
}

/// [`entry_place`] for a caller that reports why there is none.
pub fn try_entry_place(
    db: &StateDb,
    sync_root: &Path,
    file_id: &str,
    row_path: &str,
) -> Result<PathBuf, EngineError> {
    local_file_path_under_sync_root(sync_root, &db.disk_path_of(file_id, row_path)?)
}

/// Whether what is at `place` may be emptied, replaced or removed as `file_id`'s: its placeholder names that item, or it
/// is an ordinary file, which has no name on it (its place and its content decide). Not read, or another item's: no.
/// One with an id nothing knows is that item's when its place says so ([`item_by_place`]).
pub fn is_items_own(db: &StateDb, place: &Path, file_id: &str) -> bool {
    match entry_identity_at(place) {
        EntryIdentity::NotPlaceholder => true,
        EntryIdentity::Names(id) => {
            id == file_id
                || item_id_of(db, &id).is_ok_and(|id| id == file_id)
                || is_own_by_place(db, place, &id, file_id).unwrap_or(false)
        }
        EntryIdentity::Nameless | EntryIdentity::Unreadable => false,
    }
}

fn is_own_by_place(db: &StateDb, place: &Path, identity: &str, file_id: &str) -> Result<bool, rusqlite::Error> {
    let Some(row) = db.get_file(file_id)? else {
        return Ok(false);
    };
    let rel = db.disk_path_of(file_id, &row.path)?;
    let rel = rel.trim_matches('/');
    if rel.is_empty() || !place.ends_with(rel) {
        return Ok(false);
    }
    let sync_root = place.ancestors().nth(rel.split('/').count()).unwrap_or(place);
    Ok(place_decides(db, sync_root, rel)?
        && matches!(item_by_place(db, identity, rel)?, ByPlace::Item(item) if item.file_id == file_id))
}

/// Whether the placeholder at `place` names another item than `file_id`: a press on `file_id` never reaches it. A folder
/// that names one no longer in the account is not another's: a live folder can have taken the place of a trashed one.
pub(crate) fn names_another(db: &StateDb, place: &Path, file_id: &str) -> Result<bool, rusqlite::Error> {
    let EntryIdentity::Names(id) = entry_identity_at(place) else {
        return Ok(false);
    };
    let id = item_id_of(db, &id)?;
    if id == file_id {
        return Ok(false);
    }
    let live = db.get_file(&id)?.is_some_and(|row| row.status != FileStatus::Trashing);
    Ok(live || !place.is_dir())
}

/// `rows` with the path each one's entry has on disk, for a pass that lists the folder. A row whose path another item's
/// entry still has is left out: what the pass would read there is not this row's.
pub(crate) fn rows_where_they_are(
    db: &StateDb,
    mut rows: Vec<(FileEntry, bool)>,
) -> Result<Vec<(FileEntry, bool)>, rusqlite::Error> {
    if !db.any_moved_place()? {
        return Ok(rows);
    }
    let mut lines = HashMap::new();
    for (line, row) in db.due_moved_places(i64::MAX, usize::MAX)? {
        lines.insert(line.file_id, db.disk_path_of(&row.file_id, &row.path)?);
    }
    let taken: HashSet<String> = lines.values().map(|place| place.trim_matches('/').to_lowercase()).collect();
    // One lookup per folder, not per row.
    let mut folders: HashMap<String, String> = HashMap::new();
    for (row, _) in &mut rows {
        if let Some(place) = lines.get(&row.file_id) {
            row.path.clone_from(place);
            continue;
        }
        let rel = row.path.trim_matches('/').to_string();
        let (above, name) = rel.rsplit_once('/').unwrap_or(("", &rel));
        if !above.is_empty() {
            let on_disk = match folders.get(above) {
                Some(on_disk) => on_disk.clone(),
                None => {
                    let on_disk = db.disk_path_at(above)?;
                    folders.insert(above.to_string(), on_disk.clone());
                    on_disk
                }
            };
            row.path = format!("{}/{name}", on_disk.trim_matches('/'));
        }
    }
    rows.retain(|(row, _)| {
        lines.contains_key(&row.file_id) || !taken.contains(&row.path.trim_matches('/').to_lowercase())
    });
    Ok(rows)
}

/// Whether the container on disk may still have the identity of the own folder `file_id`, which an earlier version took it
/// for: that folder has a place of its own now, and this entry is not it.
pub(crate) fn is_left_on_the_container(db: &StateDb, file_id: &str) -> Result<bool, rusqlite::Error> {
    for left in db.left_on_the_container()? {
        if left == file_id || item_id_of(db, &left)? == file_id {
            return Ok(true);
        }
    }
    Ok(false)
}

fn names_item(db: &StateDb, identity: &EntryIdentity, file_id: &str) -> Result<bool, rusqlite::Error> {
    Ok(match identity {
        EntryIdentity::Names(id) => id == file_id || item_id_of(db, id)? == file_id,
        _ => false,
    })
}

/// The folder the directory `dir` (in the sync folder) is: the one its placeholder names, wherever that folder's row
/// is; else the one the lines and paths say is there.
pub(crate) fn folder_at(db: &StateDb, sync_root: &Path, dir: &Path) -> ParentFolder {
    if dir == sync_root {
        return ParentFolder::Root;
    }
    let Some(rel) = relative_db_path(sync_root, dir) else {
        return ParentFolder::Unknown;
    };
    // No item, whatever identity an earlier version left on it: nothing directly in it is sent.
    if crate::shared_container::is_container(&rel) {
        return ParentFolder::Unknown;
    }
    match entry_identity_at(dir) {
        EntryIdentity::Names(id) => match item_id_of(db, &id).and_then(|id| db.get_file(&id)) {
            Ok(Some(row)) if row.status != FileStatus::Trashing => {
                return if row.is_dir() { ParentFolder::Live(row.file_id) } else { ParentFolder::Unknown };
            }
            // A folder can keep a trashed folder's identity while a live one has its place: the place decides.
            Ok(_) => {}
            Err(_) => return ParentFolder::Unknown,
        },
        EntryIdentity::Unreadable => return ParentFolder::Unknown,
        EntryIdentity::NotPlaceholder | EntryIdentity::Nameless => {}
    }
    // The place says nothing in a share's folder that names another item than the row there.
    if !matches!(share_places::is_another_items_folder(db, sync_root, &rel), Ok(false)) {
        return ParentFolder::Unknown;
    }
    let mut above = rel.as_str();
    loop {
        match db.get_file_by_disk_path(above) {
            Ok(Some(row)) if row.status == FileStatus::Trashing => return ParentFolder::Trashed,
            Ok(Some(row)) if above.len() == rel.len() && row.is_dir() => return ParentFolder::Live(row.file_id),
            // A row that is somehow a file, or a live folder above one with no row yet.
            Ok(Some(_)) | Err(_) => return ParentFolder::Unknown,
            Ok(None) => {}
        }
        match above.rsplit_once('/') {
            Some((up, _)) => above = up,
            None => return ParentFolder::Unknown,
        }
    }
}

/// What a walk makes of an entry whose placeholder names an item ([`entry_found`]).
#[derive(Debug, Clone)]
pub(crate) enum EntryFound {
    /// No placeholder, no name on it, or an item that is in the Trash or gone from the account.
    NotAnItem,
    /// The item's entry is where the account or its line says, or where a change made here that still waits put it.
    InPlace(FileEntry),
    /// The item's own entry is at its own place too: this one is a copy that was left behind. Never moved or sent.
    LeftBehind(FileEntry),
    /// The item was renamed or moved elsewhere: its line now says it is here, and the mover brings it to its place.
    Followed(FileEntry),
    /// The person renamed or moved it on this PC while nobody watched. Nothing was written: the caller sends it.
    RenamedHere(FileEntry),
    /// Not certain now (a program's temporary name, an entry that cannot be read): look again later.
    Later,
}

/// R6: the entry at `path` was found by a walk, no event, and its placeholder is `identity`. The ONE place that decides
/// what an entry at another place than its item's means, and that writes its line.
///
/// With a line the account wins: the line follows the entry. Without one, and once a whole walk has ended under a
/// version that keeps the lines (`places_known`), only this PC can have moved it. Before that a rename made elsewhere
/// may have left it there under an older version, so the account wins once.
pub(crate) fn entry_found(
    db: &StateDb,
    sync_root: &Path,
    path: &Path,
    identity: &EntryIdentity,
) -> Result<EntryFound, rusqlite::Error> {
    let (EntryIdentity::Names(named), Some(rel)) = (identity, relative_db_path(sync_root, path)) else {
        return Ok(EntryFound::NotAnItem);
    };
    let id = item_id_of(db, named)?;
    let Some(row) = db.get_file(&id)?.filter(|row| row.status != FileStatus::Trashing) else {
        return Ok(EntryFound::NotAnItem);
    };
    if crate::shared_container::is_container(&rel) && is_left_on_the_container(db, &id)? {
        return Ok(EntryFound::NotAnItem);
    }
    // The row's own path in the folder as it is on disk, without the item's own line.
    let row_path = row.path.trim_matches('/');
    // A name that could not be read is no place: nothing is concluded, and never sent over it.
    if row_path.is_empty() {
        return Ok(EntryFound::Later);
    }
    let home = match row_path.rsplit_once('/') {
        Some((above, leaf)) => format!("{}/{leaf}", db.disk_path_at(above)?),
        None => row_path.to_string(),
    };
    let line = db.moved_place(&id)?;
    if same_place(&home, &rel) {
        // Moved there, and the line was not dropped any more (a stop between the two). A name that differs by case
        // alone is still the mover's. A row that was changed since it was read here keeps a line.
        if let Some(line) = line.filter(|_| home.trim_matches('/') == rel)
            && !db.goes_with_another_folder(&line, &row)?
        {
            db.placeholder_came_along(&id)?;
            db.moved_place_followed(&line, &row)?;
        }
        return Ok(EntryFound::InPlace(row));
    }
    let own = db.disk_path_of(&id, &row.path)?;
    if same_place(&own, &rel) {
        return Ok(EntryFound::InPlace(row));
    }
    // In its own folder under its own name: that folder was renamed here and is not sent yet, so the row is behind.
    if line.is_none()
        && row_path.rsplit('/').next() == rel.rsplit('/').next()
        && let (Some(folder), Some(dir)) = (row.parent_id.as_deref(), path.parent())
        && matches!(folder_at(db, sync_root, dir), ParentFolder::Live(id) if id == folder)
    {
        return Ok(EntryFound::InPlace(row));
    }
    // A program puts the document under a name like this while it saves; that is nobody's rename.
    if path.file_name().and_then(|name| name.to_str()).is_none_or(|name| {
        is_ignored_finder_name(name) && !crate::engine_bridge::is_left_out_only_when_new(name)
    }) {
        return Ok(EntryFound::Later);
    }
    // Windows allows no entry with this name: nothing is there, and nothing can be read there.
    let cannot_be = |place: &str| cfg!(target_os = "windows") && !crate::follow_places::allowed(place.trim_matches('/'));
    for place in [&own, &home] {
        if cannot_be(place) {
            continue;
        }
        let Some(place) = EngineBridge::placeholder_path_under(sync_root, place) else {
            continue;
        };
        let there = entry_identity_at(&place);
        if there == EntryIdentity::Unreadable {
            return Ok(EntryFound::Later);
        }
        // An ordinary file at its place is its newest save (a program that saves through a new file). Not where nothing of
        // the item was ever on this PC, so no program had it to save: the person renamed it and put another file there
        // (`state_db::over_placeholder`). Nor one with the very content the item had: that is a copy the person put back
        // under the old name, and this entry is the item.
        let its_save = there == EntryIdentity::NotPlaceholder
            && !row.is_dir()
            && !db.never_had_bytes(&id)?
            && std::fs::symlink_metadata(&place).is_ok_and(|meta| meta.is_file())
            && db.get_file_by_disk_path(&relative_db_path(sync_root, &place).unwrap_or_default())?
                .is_some_and(|at| at.file_id == id)
            && !matches!(sync_folder_content(db, &id, &place, None), Ok(SyncFolderContent::Agreed));
        if its_save || names_item(db, &there, &id)? {
            return Ok(EntryFound::LeftBehind(row));
        }
    }
    if line.is_none() {
        if moved_here_to(db, &row, &rel)? {
            return Ok(EntryFound::InPlace(row));
        }
        // An item whose name Windows refuses never had its entry there, so nobody renamed it away from it.
        if db.places_known()? && !cannot_be(&home) {
            return Ok(EntryFound::RenamedHere(row));
        }
    }
    entry_is_at(db, sync_root, path, &rel, &id)?;
    Ok(EntryFound::Followed(row))
}

impl EngineBridge {
    /// A walk found the entry at `path` left behind ([`EntryFound::LeftBehind`]), with nothing in it that the account does
    /// not have.
    pub(crate) fn note_left_behind(&self, file_id: &str, path: &Path) {
        let mut noted = self.left_behind.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        noted.insert(file_id.to_string(), path.to_path_buf());
    }

    /// The person deleted the own entry of `row`, where the account has the item, and the other one a walk found is still
    /// here: whether that is the item's entry from now on. Its line says so then, and the mover brings it to the row's
    /// place. Not when something is at that place again (a program's save), nor for a file with other bytes than the item
    /// had here: they would pass for the item's.
    pub(crate) fn left_behind_takes_over(&self, sync_root: &Path, row: &FileEntry) -> Result<bool, rusqlite::Error> {
        let noted = self.left_behind.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&row.file_id).cloned();
        let Some((path, rel)) = noted.and_then(|path| relative_db_path(sync_root, &path).map(|rel| (path, rel))) else {
            return Ok(false);
        };
        let place_is_free = entry_place(&self.db, sync_root, &row.file_id, &row.path).is_some_and(|own| {
            std::fs::symlink_metadata(own).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        });
        if !matches!(row.status, FileStatus::Local | FileStatus::CloudOnly)
            || !place_is_free
            || !names_item(&self.db, &entry_identity_at(&path), &row.file_id)?
        {
            return Ok(false);
        }
        #[cfg(target_os = "windows")]
        let whole = !row.is_dir() && crate::windows_cf::placeholders::fully_on_disk(&path);
        #[cfg(not(target_os = "windows"))]
        let whole = !row.is_dir();
        if whole && !matches!(sync_folder_content(&self.db, &row.file_id, &path, None), Ok(SyncFolderContent::Agreed)) {
            return Ok(false);
        }
        entry_is_at(&self.db, sync_root, &path, &rel, &row.file_id)?;
        if row.is_dir() {
            crate::backup_protect::mark_missing_cloud_only(&self.db, sync_root, &row.path);
        } else {
            let (was, is) = if whole {
                (FileStatus::CloudOnly, FileStatus::Local)
            } else {
                (FileStatus::Local, FileStatus::CloudOnly)
            };
            self.db.set_status_if(&row.file_id, was, is)?;
            // Not at once: it can be one of many, with the folder it is in, and that one's other entry takes it along.
            self.db.moved_place_waits(&row.file_id, None, now_secs().saturating_add(60))?;
        }
        // Which version the placeholder there shows is not known.
        self.db.placeholder_is_gone(&row.file_id)?;
        crate::state_db::note_places_freed();
        Ok(true)
    }
}

/// The entry of `id` is at `path`: its line says so, by the folder it is in when that one is known and is where the
/// state DB has it, else by its whole path.
pub(crate) fn entry_is_at(
    db: &StateDb,
    sync_root: &Path,
    path: &Path,
    rel: &str,
    id: &str,
) -> Result<(), rusqlite::Error> {
    let (folder, name) = place_as_line(db, sync_root, path, rel, id)?;
    db.set_moved_place(id, folder.as_deref(), &name)
}

/// What the line of `id` says when its entry is at `path`: the folder and the name in it, or no folder and the whole path.
pub(crate) fn place_as_line(
    db: &StateDb,
    sync_root: &Path,
    path: &Path,
    rel: &str,
    id: &str,
) -> Result<(Option<String>, String), rusqlite::Error> {
    if let Some((above, leaf)) = rel.rsplit_once('/')
        && let Some(ParentFolder::Live(folder)) = path.parent().map(|dir| folder_at(db, sync_root, dir))
        && folder != id
        && let Some(row) = db.get_file(&folder)?
        && same_place(&db.disk_path_of(&folder, &row.path)?, above)
    {
        return Ok((Some(folder), leaf.to_string()));
    }
    Ok((None, rel.to_string()))
}

/// Whether a rename or move made here, still in the queue, of `row`'s item or of a folder it is in is what brought it
/// to `rel`: the row follows once that is sent and pulled.
pub(crate) fn moved_here_to(db: &StateDb, row: &FileEntry, rel: &str) -> Result<bool, rusqlite::Error> {
    let (was, now) = (row.path.trim_matches('/').to_lowercase(), rel.trim_matches('/').to_lowercase());
    Ok(db.queued_moves_at_or_above(&row.file_id)?.iter().any(|(path, new_name)| {
        // What is below the moved item keeps its place in it.
        was.strip_prefix(path.trim_matches('/').to_lowercase().as_str())
            .filter(|below| below.is_empty() || below.starts_with('/'))
            .and_then(|below| now.strip_suffix(below))
            .is_some_and(|moved| moved.rsplit('/').next() == Some(new_name.to_lowercase().as_str()))
    }))
}
