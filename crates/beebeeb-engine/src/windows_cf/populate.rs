//! The placeholder pass: mint a cloud-only placeholder for every `CloudOnly` row (task 2240 slice 2;
//! LD-0113: the Backups tree read-only, its manifest never minted). Moved here verbatim from `mod.rs`
//! to keep that file under the size ratchet.

#![cfg(target_os = "windows")]

use super::placeholders;
use crate::drive_v2::case_place;
use crate::runner::{PassOutcome, Scope};
use crate::state_db::{FileEntry, FileStatus, StateDb, Touched};

// dc-164: one create call per folder batch; placeholders while the first pull still writes rows.
#[cfg(test)]
#[path = "populate_tests.rs"]
mod tests;

/// What one [`populate_placeholders`] pass did. Counts and
/// milliseconds only, never a path.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PopulateStats {
    pub rows: usize,
    pub skipped: usize,
    pub ensure_dir_errors: usize,
    /// `CfCreatePlaceholders` calls (w36: none for a name its folder's listing already shows).
    pub create_calls: usize,
    pub created: usize,
    pub already_existed: usize,
    pub create_errors: usize,
    /// Rows whose name (or a folder's on their path) Windows does not allow: no placeholder, no call, and no retry
    /// until the path changes. The file stays in the cloud.
    pub refused: usize,
    /// Rows skipped because a folder on their path reaches a different folder (an 8.3 short name).
    pub name_conflicts: usize,
    /// Rows skipped because that check could not finish (retried next pass).
    pub name_check_errors: usize,
    /// 0.9.4: rows that get no entry yet: their own is at another place and waits to be moved (or its rename to be sent),
    /// or their place still has the entry of an item that does.
    pub waiting: usize,
    /// w36: rows that got per-row file work this pass (every row but the ones the memo skipped).
    pub visited: usize,
    /// dc-164: rows an early pass left for later (their folder is not on disk yet).
    pub deferred: usize,
    /// w36: folders listed to see that the memo's placeholders are still there.
    pub dirs_listed: usize,
    /// Rows of folders that had no entry in their folder's listing, and did not wait: made in this pass, or tried.
    pub folders_made: usize,
    /// Every online-only row was looked at: none was held back for the first walk, and nothing could not be read.
    pub whole: bool,
    pub db_ms: u64,
    pub elapsed_ms: u64,
}

/// Which rows have their entry at which place: per row two hashes and no text. Two rows whose ids gave one hash would push
/// each other out, and the one pushed out is only asked again.
#[derive(Debug, Default)]
struct Placed {
    /// Hash of the file id: hash of the place.
    rows: std::collections::HashMap<u64, u64>,
    /// Hash of the file id: the name the folder lists, only where it is not the last part of the place.
    other_names: std::collections::HashMap<u64, std::ffi::OsString>,
}

impl Placed {
    fn with_capacity(rows: usize) -> Self {
        Self {
            rows: std::collections::HashMap::with_capacity(rows),
            other_names: Default::default(),
        }
    }

    fn hash(text: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hasher);
        hasher.finish()
    }

    fn is_at(&self, file_id: &str, place: &str) -> bool {
        self.rows
            .get(&Self::hash(file_id))
            .is_some_and(|at| *at == Self::hash(place))
    }

    /// `None`: not placed there. `name` is the last part of `place`.
    fn listed_name(&self, file_id: &str, place: &str, name: &str) -> Option<std::ffi::OsString> {
        self.is_at(file_id, place).then(|| {
            self.other_names
                .get(&Self::hash(file_id))
                .cloned()
                .unwrap_or_else(|| std::ffi::OsString::from(name))
        })
    }

    /// The entry of `file_id` is at `place`, and its folder lists it as `listed`. `name` is the last part of `place`.
    fn put(&mut self, file_id: &str, place: &str, name: &str, listed: &std::ffi::OsStr) {
        let id = Self::hash(file_id);
        self.other_names.remove(&id);
        if listed != name {
            self.other_names.insert(id, listed.to_os_string());
        }
        self.rows.insert(id, Self::hash(place));
    }

    /// What a pass over a few rows placed; the rest stays.
    fn take_in(&mut self, placed: Placed) {
        for id in placed.rows.keys() {
            self.other_names.remove(id);
        }
        self.rows.extend(placed.rows);
        self.other_names.extend(placed.other_names);
    }

    /// The next pass asks for this row again.
    fn forget(&mut self, file_id: &str) {
        let id = Self::hash(file_id);
        self.rows.remove(&id);
        self.other_names.remove(&id);
    }
}

/// w36: the rows an earlier pass placed (created, or found already there), with the place they were placed
/// at ([`Placed`]).
/// A row in it whose name is still in its folder's listing gets no per-row work at all: before, every tick did
/// the path check, the parent check and a `CfCreatePlaceholders` call for every cloud-only row (8 to 19 metadata
/// operations per row), and that call keeps one Process handle (access 0x1410, on this process) each time it answers
/// "already exists" (the Windows test machine: 500 calls, +500 handles; a 41k-row root reaches the 16.7 M per-process limit about
/// 4 hours after start). A row missing from the listing (deleted, restored after the fact), moved, or new is done
/// in full. One memo belongs to one sync root; [`PlacedMemo::default`] is a full pass.
///
/// w37: with the place, the name the folder LISTS for the row's entry. It is the row's own name, or, for a row whose
/// name reaches its entry in another case or through an 8.3 short name, that entry's long name: such a row is
/// skipped like any other while that name is listed (before, it was called for, and kept a handle, every tick).
#[derive(Debug, Default)]
pub struct PlacedMemo {
    root: std::path::PathBuf,
    placed: Placed,
    /// Rows Windows refused by name, by file id with the path it refused.
    refused: std::collections::HashMap<String, String>,
    /// Rows whose folder is not at its place, by file id with the mark of the journal reading they wait for
    /// (`watcher::wait_for_the_journal`).
    missed: std::collections::HashMap<String, u64>,
    /// The last pass over everything looked at every row, and every pass since left nothing: a pass may look at a few
    /// places alone.
    is_whole: bool,
    /// The rows written up to this line (`state_db/files_touched.rs`) were looked at once; the next pass is their second.
    touched_upto: i64,
}

impl PlacedMemo {
    /// A run of the engine starts: the memo outlives the one before it, which may have been another account's.
    pub(super) fn run_starts(&mut self) {
        self.is_whole = false;
        self.touched_upto = 0;
    }
}

/// RC2-6b: the tick's two per-row passes, [`super::refresh_placeholders`] then [`super::reconcile_placeholder_state`], run only
/// when the runner's gate (`runner::pass_gate`) says something can have changed. What they report back: how many
/// rows were left for the next pass, and how many rows the reconcile changed (a native pin or "Free up space").
///
/// `scope`: with [`Scope::Around`] they look at a few places alone, when every other row is known to be as it was
/// ([`rows_around`]); in any doubt, and with [`Scope::All`], at everything. No other pass and no mover runs beside them.
pub fn placeholder_passes(sync_root: &std::path::Path, scope: &Scope) -> (PassOutcome, usize) {
    let Some(bridge) = super::bridge() else {
        tracing::debug!("refresh_placeholders called before bridge was set; skipping");
        return Default::default();
    };
    passes_in(bridge.db(), sync_root, &mut super::placed_memo(), scope)
}

/// [`placeholder_passes`] with a database and a memo of the caller's.
fn passes_in(db: &StateDb, sync_root: &std::path::Path, memo: &mut PlacedMemo, scope: &Scope) -> (PassOutcome, usize) {
    if let Scope::Around(paths) = scope
        && let Some(around) = rows_around(db, sync_root, memo, paths)
        && let Some(ran) = pass_around(db, sync_root, memo, &around)
    {
        return ran;
    }
    pass_over_all(db, sync_root, memo)
}

/// Rows left for the next pass: a folder not made or not on disk yet, a create that failed, a name check that did not
/// finish. Not `skipped` / `name_conflicts` / `refused`: those wait for a change, so a name Windows does not
/// allow asks for no pass.
fn left_by(placed: &PopulateStats) -> usize {
    placed.ensure_dir_errors + placed.create_errors + placed.name_check_errors + placed.deferred
}

fn pass_over_all(db: &StateDb, sync_root: &std::path::Path, memo: &mut PlacedMemo) -> (PassOutcome, usize) {
    memo.is_whole = false;
    // Before a row is read: one written while this pass runs keeps its line for the next.
    if let Err(e) = db.files_touched_upto().and_then(|upto| db.forget_touched(upto)) {
        tracing::debug!(error = %e, "placeholder passes: the written rows are looked at once more");
    }
    // One list of every row for both halves: the refresh looks at its online-only rows; the reconcile gets the
    // same list, with what was written meanwhile read again and put in its place.
    let rows = db.file_overview_rows();
    let placed = super::refresh_placeholders(db, sync_root, memo, None, rows.as_deref().ok());
    // A lock waits for the caller's hold on the engine (`super::revoke_callbacks`): the second pass does not begin then.
    if super::REVOCATION_PENDING.load(std::sync::atomic::Ordering::SeqCst) {
        let outcome = PassOutcome {
            retry: true,
            left: left_by(&placed).max(1),
            narrow: false,
            rows: placed.rows,
        };
        return (outcome, 0);
    }
    let reconciled = match rows {
        Ok(rows) => reconcile_rows_after(db, sync_root, rows),
        Err(_) => super::reconcile_placeholder_state_over(db, sync_root, None),
    };
    let counts = reconciled.counts;
    if placed.whole && rows_were_read(&counts) {
        memo.is_whole = true;
        memo.touched_upto = 0;
    }
    // And a folder the reconcile could not list.
    let left = left_by(&placed) + counts.list_errors;
    let outcome = PassOutcome {
        retry: left > 0,
        left,
        narrow: false,
        rows: counts.rows.max(placed.rows),
    };
    (outcome, reconciled.deltas.len())
}

/// The rows the refresh read, with the ones written meanwhile read again and put in their place. `None`: `files_touched`
/// cannot say which were written, so every row is read again.
fn rows_for_reconcile(db: &StateDb, mut rows: Vec<(FileEntry, bool)>) -> Option<Vec<(FileEntry, bool)>> {
    let touched = match db.files_touched() {
        Ok(Some(touched)) => touched,
        Ok(None) => return None,
        Err(e) => {
            tracing::debug!(error = %e, "placeholder passes: the rows written meanwhile could not be read; every row is read again");
            return None;
        }
    };
    if touched.ids.is_empty() {
        return Some(rows);
    }
    let fresh = match db.overview_rows_of(&touched.ids) {
        Ok(fresh) => fresh,
        Err(e) => {
            tracing::debug!(error = %e, "placeholder passes: the written rows could not be read again; every row is read again");
            return None;
        }
    };
    let written: std::collections::HashSet<&str> = touched.ids.iter().map(String::as_str).collect();
    let mut fresh_by_id: std::collections::HashMap<String, (FileEntry, bool)> =
        fresh.into_iter().map(|row| (row.0.file_id.clone(), row)).collect();
    let mut at = 0;
    while at < rows.len() {
        let file_id = rows[at].0.file_id.clone();
        if written.contains(file_id.as_str()) {
            if let Some(now) = fresh_by_id.remove(&file_id) {
                rows[at] = now;
                at += 1;
            } else {
                rows.remove(at);
            }
        } else {
            at += 1;
        }
    }
    // A row written meanwhile that the first list did not have.
    rows.extend(fresh_by_id.into_values());
    Some(rows)
}

/// The reconcile over `rows`, after [`rows_for_reconcile`] read again what was written since they were read.
fn reconcile_rows_after(
    db: &StateDb,
    sync_root: &std::path::Path,
    rows: Vec<(FileEntry, bool)>,
) -> crate::os_state_reconcile::ReconcilePlan {
    super::reconcile_placeholder_state_over(db, sync_root, rows_for_reconcile(db, rows))
}

/// Every folder the pass made was among its rows with everything below it: its own row was in the rows and not on
/// disk when they were chosen, and every row below such a folder was among them.
fn whole_around(around: &RowsAround, placed: &PopulateStats) -> bool {
    if placed.folders_made == 0 {
        return true;
    }
    let made = around
        .rows
        .iter()
        .filter(|(row, _)| row.is_dir() && around.made_folders.contains(row.path.trim_matches('/')))
        .count();
    made >= placed.folders_made
        && around
            .whole_folders
            .iter()
            .all(|folder| around.rows.iter().any(|(row, _)| &row.file_id == folder))
}

/// Whether a reconcile over every row got to read them: one that did not has an error and no row.
fn rows_were_read(counts: &crate::os_state_reconcile::ReconcileCounts) -> bool {
    counts.rows > 0 || counts.list_errors == 0
}

/// Both passes over the rows of `around`. `None`: a folder came back, and what is in it needs its entry too: everything is
/// looked at now.
fn pass_around(
    db: &StateDb,
    sync_root: &std::path::Path,
    memo: &mut PlacedMemo,
    around: &RowsAround,
) -> Option<(PassOutcome, usize)> {
    // Until this pass has left nothing, whoever asks next gets a pass over everything.
    memo.is_whole = false;
    let placed = super::refresh_placeholders(db, sync_root, memo, Some(around), None);
    if !whole_around(around, &placed) {
        return None;
    }
    let mut left = left_by(&placed);
    let mut changed = 0;
    // Read again: the refresh and the person may have changed them.
    match around.read_again(db) {
        Ok(rows) => {
            let cursor = std::sync::atomic::AtomicUsize::new(0);
            let reconciled = super::reconcile_placeholder_state_with(db, sync_root, &cursor, Some(rows));
            left += reconciled.counts.list_errors;
            changed = reconciled.deltas.len();
        }
        Err(e) => {
            tracing::warn!(error = %e, "reconcile_placeholder_state: could not list files");
            left += 1;
        }
    }
    if left == 0 {
        match db.forget_touched_with_room(memo.touched_upto) {
            Ok(complete) => {
                memo.touched_upto = around.touched.upto;
                memo.is_whole = complete && placed.waiting == 0;
            }
            // Their lines stay, so they are looked at once more.
            Err(e) => {
                tracing::debug!(error = %e, "placeholder passes: the written rows are looked at once more");
                memo.is_whole = placed.waiting == 0;
            }
        }
    }
    let outcome = PassOutcome {
        retry: left > 0,
        left,
        narrow: true,
        rows: around.rows.len(),
    };
    Some((outcome, changed))
}

/// The rows a pass over a few places looks at, and what they were found by.
pub(super) struct RowsAround {
    touched: Touched,
    /// By id; `None`: the top level.
    folders: std::collections::BTreeSet<Option<String>>,
    /// The rows at the named paths and the ones that were written.
    ids: Vec<String>,
    /// Folders whose rows and all below them are among `rows`.
    whole_folders: std::collections::HashSet<String>,
    /// Online-only folder rows whose folder was not on disk when the rows were chosen.
    made_folders: std::collections::HashSet<String>,
    rows: Vec<(FileEntry, bool)>,
}

impl RowsAround {
    fn read_again(&self, db: &StateDb) -> rusqlite::Result<Vec<(FileEntry, bool)>> {
        rows_of(db, &self.folders, &self.ids)
    }
}

/// The rows in `folders` and those of `ids`, each row once.
fn rows_of(
    db: &StateDb,
    folders: &std::collections::BTreeSet<Option<String>>,
    ids: &[String],
) -> rusqlite::Result<Vec<(FileEntry, bool)>> {
    let mut rows = Vec::new();
    for folder in folders {
        rows.extend(db.overview_rows_in(folder.as_deref())?);
    }
    rows.extend(db.overview_rows_of(ids)?);
    let mut seen = std::collections::HashSet::new();
    rows.retain(|(row, _)| seen.insert(row.file_id.clone()));
    Ok(rows)
}

/// The rows in the folders around `paths`, at `paths`, and written since the last passes. `None`: it is not certain that
/// every other row is as the passes left it, or that these can be placed on their own: look at everything.
fn rows_around(
    db: &StateDb,
    sync_root: &std::path::Path,
    memo: &PlacedMemo,
    paths: &std::collections::BTreeSet<std::path::PathBuf>,
) -> Option<RowsAround> {
    if !memo.is_whole || memo.root != sync_root {
        return None;
    }
    find_rows_around(db, sync_root, paths).unwrap_or_else(|e| {
        tracing::debug!(error = %e, "placeholder passes: the rows could not be read by place; everything is looked at");
        None
    })
}

const AROUND_ROW_LIMIT: usize = 5_000;
const MOVED_PLACES_AROUND_LIMIT: usize = 1_000;

fn find_rows_around(
    db: &StateDb,
    sync_root: &std::path::Path,
    paths: &std::collections::BTreeSet<std::path::PathBuf>,
) -> rusqlite::Result<Option<RowsAround>> {
    let Some(touched) = db.files_touched()? else {
        return Ok(None);
    };
    let mut folders = std::collections::BTreeSet::new();
    let mut ids = touched.ids.clone();
    // The live folder rows at each path asked for: there can be several at one.
    let mut folders_at: std::collections::HashMap<String, Vec<String>> = Default::default();
    for path in paths {
        if crate::engine_bridge::path_is_engine_internal(sync_root, path) {
            continue;
        }
        let Some(rel) = stored_form(sync_root, path) else {
            return Ok(None);
        };
        for (at, _) in rel.match_indices('/') {
            use std::collections::hash_map::Entry;
            let above = &rel[..at];
            let found = match folders_at.entry(above.to_string()) {
                Entry::Occupied(known) => known.into_mut(),
                Entry::Vacant(new) => new.insert(live_folders_at(db, above)?),
            };
            if found.is_empty() {
                return Ok(None);
            }
        }
        match rel.rsplit_once('/') {
            Some((above, _)) => folders.extend(folders_at[above].iter().cloned().map(Some)),
            // At the top, or the sync folder itself: something in it went.
            None => {
                folders.insert(None);
            }
        }
        if rel.is_empty() {
            continue;
        }
        for row in db.file_rows_at_path(&rel)? {
            if row.status == FileStatus::Trashing {
                continue;
            }
            // The journal names the folder when something in it went.
            if row.is_dir() {
                folders.insert(Some(row.file_id.clone()));
            }
            ids.push(row.file_id);
        }
    }
    // After the rows, as in a pass over everything: what waits to be moved needs all rows to be judged.
    if db.placeable_before_the_walk()?.is_some() || !RenamedHere::read(db).ids.is_empty() {
        return Ok(None);
    }
    if db.any_entry_to_find()? {
        return Ok(None);
    }
    if db.any_moved_place()? {
        let lines = db.moved_entries()?;
        if lines.len() > MOVED_PLACES_AROUND_LIMIT {
            return Ok(None);
        }
        // Every line knows where its entry is: its row is one of the rows looked at.
        for (file_id, _, _) in lines {
            ids.push(file_id);
        }
    }
    let mut rows = rows_of(db, &folders, &ids)?;
    if rows.len() > AROUND_ROW_LIMIT {
        return Ok(None);
    }
    // A folder whose row was written: its rows and all below it are added, folder by folder, a parent before what is in
    // it. More rows than the limit: everything is looked at.
    let written: std::collections::HashSet<&str> = touched.ids.iter().map(String::as_str).collect();
    let mut queue = std::collections::VecDeque::new();
    for (row, _) in &rows {
        if row.is_dir() && row.status != FileStatus::Trashing && written.contains(row.file_id.as_str()) {
            queue.push_back(row.file_id.clone());
        }
    }
    let mut expanded = std::collections::HashSet::new();
    let mut whole_folders = std::collections::HashSet::new();
    let mut seen: std::collections::HashSet<String> = rows.iter().map(|(row, _)| row.file_id.clone()).collect();
    while let Some(folder) = queue.pop_front() {
        if !expanded.insert(folder.clone()) {
            continue;
        }
        folders.insert(Some(folder.clone()));
        whole_folders.insert(folder.clone());
        let children = db.overview_rows_in(Some(&folder))?;
        for (row, pinned) in children {
            let is_new = seen.insert(row.file_id.clone());
            let is_folder = row.is_dir() && row.status != FileStatus::Trashing;
            if is_new {
                if rows.len() >= AROUND_ROW_LIMIT {
                    return Ok(None);
                }
                rows.push((row.clone(), pinned));
                ids.push(row.file_id.clone());
            }
            if is_folder && expanded.insert(row.file_id.clone()) {
                queue.push_back(row.file_id);
            }
        }
    }
    let (there, made_folders) = folders_are_there(sync_root, &rows);
    if !there {
        return Ok(None);
    }
    Ok(Some(RowsAround {
        touched,
        folders,
        ids,
        whole_folders,
        made_folders,
        rows,
    }))
}

/// Whether the folder of each row is on disk. A pass that finds none makes one: a plain folder where a placeholder
/// belongs. With all rows the folder's own row comes first.
fn folders_are_there(
    sync_root: &std::path::Path,
    rows: &[(FileEntry, bool)],
) -> (bool, std::collections::HashSet<String>) {
    let folder_rows: std::collections::HashSet<&str> = rows
        .iter()
        .filter(|(row, _)| row.is_dir() && row.status == FileStatus::CloudOnly)
        .map(|(row, _)| row.path.trim_matches('/'))
        .filter(|rel| !rel.is_empty())
        .collect();
    fn placeable<'a>(
        sync_root: &std::path::Path,
        folder_rows: &std::collections::HashSet<&'a str>,
        is_there: &mut std::collections::HashMap<&'a str, (bool, bool)>,
        rel: &'a str,
    ) -> (bool, bool) {
        if rel.is_empty() {
            return (sync_root.is_dir(), false);
        }
        if let Some(&known) = is_there.get(rel) {
            return known;
        }
        let known = match crate::stored_path::path_under(sync_root, rel) {
            // A folder Windows has no place for is never on disk, and nothing is made in it.
            None => (true, false),
            Some(dir) if dir.is_dir() => (true, false),
            // Its own row, online only, is among the rows and is made first.
            Some(_) if folder_rows.contains(rel) => {
                let above = rel.rsplit_once('/').map_or("", |(above, _)| above);
                let (above_ok, _) = placeable(sync_root, folder_rows, is_there, above);
                (above_ok, above_ok)
            }
            Some(_) => (false, false),
        };
        is_there.insert(rel, known);
        known
    }
    let mut is_there: std::collections::HashMap<&str, (bool, bool)> = Default::default();
    let mut made = std::collections::HashSet::new();
    let mut ok = true;
    for rel in rows
        .iter()
        .map(|(row, _)| row.path.trim_matches('/'))
        .filter(|rel| !rel.is_empty())
    {
        if rel.rsplit_once('/').is_none() && folder_rows.contains(rel) {
            let (there, _) = placeable(sync_root, &folder_rows, &mut is_there, rel);
            let on_disk = crate::stored_path::path_under(sync_root, rel).is_some_and(|dir| dir.is_dir());
            if there && !on_disk {
                made.insert(rel.to_string());
            }
        }
        let above = rel.rsplit_once('/').map_or("", |(above, _)| above);
        let (there, _) = placeable(sync_root, &folder_rows, &mut is_there, above);
        ok &= there;
    }
    (ok, made)
}

/// `path` as rows have it, empty for the sync folder itself. `None`: it is not in the sync folder, or no row can have it.
fn stored_form(sync_root: &std::path::Path, path: &std::path::Path) -> Option<String> {
    let below = path.strip_prefix(sync_root).ok()?;
    let names: Option<Vec<&str>> = below
        .components()
        .map(|part| match part {
            std::path::Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    Some(names?.join("/"))
}

fn live_folders_at(db: &StateDb, rel: &str) -> rusqlite::Result<Vec<String>> {
    let rows = db.file_rows_at_path(rel)?.into_iter();
    Ok(rows
        .filter(|row| row.is_dir() && row.status != FileStatus::Trashing)
        .map(|row| row.file_id)
        .collect())
}

/// The names in `dir`, one listing (`FindFirstFile`/`FindNextFile`: no entry is opened). `None`: it could not be listed.
fn names_in(dir: &std::path::Path) -> Option<std::collections::HashSet<std::ffi::OsString>> {
    Some(std::fs::read_dir(dir).ok()?.flatten().map(|e| e.file_name()).collect())
}

/// dc-164: placeholders per `CfCreatePlaceholders` call, at most (one call per folder holds up to this many).
const MINT_BATCH: usize = 1_000;

/// dc-164: how a pass treats a row whose folder is not on disk yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// The tick's pass: the folder is made (`ensure_directory`), as before.
    Full,
    /// A pass while the first pull still writes rows ([`EarlyPasses`]): the row waits for a later pass, so a folder
    /// whose own row is not in yet never becomes a plain directory where its placeholder belongs.
    Early,
    /// What a protected item lost is put back ([`restore_placeholders`]): as `Full`, but what is at or under the Backups folder
    /// waits for no journal, because a delete there is never the person's to send.
    Restore,
}

/// Walk the engine bridge's DB file list and drop a cloud-only placeholder
/// into Explorer for every file currently marked `CloudOnly`. Returns what it
/// did; `created` is the number of placeholders created now (task 1640: an
/// already-existing one is no error, but is not counted as created).
///
/// The placeholder is created under `sync_root joined with the file's
/// parent directory` — we mint the parent path from the stored relative
/// path and ensure it exists first, so nested cloud files land in the right
/// Explorer subfolder.
///
/// dc-164: in batches. The rows of one folder are minted in one `CfCreatePlaceholders` call (per [`MINT_BATCH`]), and
/// the two marks of the files it created are written in one transaction.
pub(super) fn populate_placeholders(
    db: &crate::state_db::StateDb,
    sync_root: &std::path::Path,
    memo: &mut PlacedMemo,
) -> PopulateStats {
    populate_placeholders_in(db, sync_root, memo, Mode::Full)
}

/// [`populate_placeholders`] over rows already read (`None`: read them here).
pub(super) fn populate_placeholders_from(
    db: &crate::state_db::StateDb,
    sync_root: &std::path::Path,
    memo: &mut PlacedMemo,
    rows: Option<&[(FileEntry, bool)]>,
) -> PopulateStats {
    populate_placeholders_with_rows(db, sync_root, memo, Mode::Full, rows)
}

/// [`populate_placeholders`] in `mode`.
pub(super) fn populate_placeholders_in(
    db: &crate::state_db::StateDb,
    sync_root: &std::path::Path,
    memo: &mut PlacedMemo,
    mode: Mode,
) -> PopulateStats {
    populate_placeholders_with_rows(db, sync_root, memo, mode, None)
}

fn populate_placeholders_with_rows(
    db: &crate::state_db::StateDb,
    sync_root: &std::path::Path,
    memo: &mut PlacedMemo,
    mode: Mode,
    rows: Option<&[(FileEntry, bool)]>,
) -> PopulateStats {
    if memo.root != sync_root {
        *memo = PlacedMemo {
            root: sync_root.to_path_buf(),
            ..Default::default()
        };
    }
    if mode == Mode::Early {
        memo.is_whole = false;
    }
    // 0.9.4: an item renamed while the app was closed may have its entry anywhere in the sync folder, so a library
    // synced before gets no new entry until the first walk ended (at most 15 minutes). Its end wakes the tick's pass. An
    // item that came in since the start has none yet, and gets it at once: a file saved under its name would be held.
    match db.placeable_before_the_walk() {
        Ok(only) => populate_only_with_rows(db, sync_root, memo, mode, only, rows),
        Err(e) => {
            tracing::warn!(error = %e, "could not read which items came in since the start; no placeholder is made this pass");
            PopulateStats {
                name_check_errors: 1,
                ..Default::default()
            }
        }
    }
}

/// The online-only rows, or while the first walk is owed those of them in `only`.
fn populate_only(
    db: &StateDb,
    sync_root: &std::path::Path,
    memo: &mut PlacedMemo,
    mode: Mode,
    only: Option<std::collections::HashSet<String>>,
) -> PopulateStats {
    populate_only_with_rows(db, sync_root, memo, mode, only, None)
}

/// [`populate_only`] over `rows` read already (`None`: read the online-only ones here).
fn populate_only_with_rows(
    db: &StateDb,
    sync_root: &std::path::Path,
    memo: &mut PlacedMemo,
    mode: Mode,
    only: Option<std::collections::HashSet<String>>,
    rows: Option<&[(FileEntry, bool)]>,
) -> PopulateStats {
    let started = std::time::Instant::now();
    let mut stats = PopulateStats::default();
    if only.as_ref().is_some_and(|new| new.is_empty()) {
        return stats;
    }
    let mut entries: Vec<FileEntry> = match rows {
        Some(rows) => rows
            .iter()
            .filter(|(entry, _)| entry.status == crate::state_db::FileStatus::CloudOnly)
            .map(|(entry, _)| entry.clone())
            .collect(),
        None => match db.list_by_status(crate::state_db::FileStatus::CloudOnly) {
            Ok(entries) => entries,
            Err(e) => {
                tracing::warn!(error = %e, "could not list cloud-only files for placeholder seeding");
                return stats;
            }
        },
    };
    if let Some(new) = &only {
        entries.retain(|entry| new.contains(&entry.file_id));
    }
    // After the rows: one renamed elsewhere in between has its line here, so its old path gets no second entry.
    let moved = match Moved::read(db) {
        Ok(moved) => moved,
        Err(e) => {
            tracing::warn!(error = %e, "could not read which items wait to be moved; no placeholder is made this pass");
            // Asked again next pass.
            stats.name_check_errors = 1;
            return stats;
        }
    };
    stats.db_ms = started.elapsed().as_millis() as u64;
    stats.rows = entries.len();

    let how = How {
        mode,
        walk_owed: only.is_some(),
        moved: moved.as_ref(),
    };
    let done = place_rows(db, sync_root, memo, how, &mut entries, &mut stats);
    let refused_before = memo.refused.len();
    // Replaced every pass, so a row that left the online-only set leaves the memo, and a mark is gone once its row was
    // found, made or left the list.
    memo.placed = done.placed;
    memo.refused = done.refused;
    memo.missed = done.missed;
    note_refused(refused_before, memo.refused.len());
    // While a row waits for something that is not always told, every pass looks at everything.
    stats.whole = only.is_none() && done.all_read && stats.waiting == 0;
    stats.elapsed_ms = started.elapsed().as_millis() as u64;
    stats
}

/// The online-only rows of `around`. The memo takes in what the pass did with them and keeps the rest.
pub(super) fn populate_around(
    db: &StateDb,
    sync_root: &std::path::Path,
    memo: &mut PlacedMemo,
    around: &RowsAround,
) -> PopulateStats {
    let started = std::time::Instant::now();
    let refused_before = memo.refused.len();
    // A row that was written goes through all of `prepare` again.
    for file_id in &around.touched.ids {
        memo.placed.forget(file_id);
        memo.refused.remove(file_id);
    }
    let online_only = around.rows.iter().filter(|(row, _)| row.status == FileStatus::CloudOnly);
    let mut entries: Vec<FileEntry> = online_only.map(|(row, _)| row.clone()).collect();
    let mut stats = PopulateStats {
        rows: entries.len(),
        ..Default::default()
    };
    let moved = match Moved::read(db) {
        Ok(moved) => moved,
        Err(e) => {
            tracing::warn!(error = %e, "could not read which items wait to be moved; no placeholder is made this pass");
            stats.name_check_errors = 1;
            stats.elapsed_ms = started.elapsed().as_millis() as u64;
            return stats;
        }
    };
    // `rows_around`: the first walk has ended, and every line that waits knows where its entry is.
    let how = How {
        mode: Mode::Full,
        walk_owed: false,
        moved: moved.as_ref(),
    };
    let done = place_rows(db, sync_root, memo, how, &mut entries, &mut stats);
    for file_id in entries.iter().map(|entry| &entry.file_id).chain(&around.touched.ids) {
        memo.placed.forget(file_id);
        memo.refused.remove(file_id);
        memo.missed.remove(file_id);
    }
    memo.placed.take_in(done.placed);
    memo.refused.extend(done.refused);
    memo.missed.extend(done.missed);
    note_refused(refused_before, memo.refused.len());
    stats.elapsed_ms = started.elapsed().as_millis() as u64;
    stats
}

fn note_refused(before: usize, now: usize) {
    if now != before {
        // A count only: the names are the user's.
        tracing::warn!(
            files = now,
            "files whose names Windows does not allow stay in the cloud, not in Explorer"
        );
    }
}

/// What one pass goes by.
struct How<'a> {
    mode: Mode,
    /// The first walk of this run is still owed, and these rows came in since it began.
    walk_owed: bool,
    moved: Option<&'a Moved>,
}

/// What one pass leaves for the memo.
struct Done {
    placed: Placed,
    refused: std::collections::HashMap<String, String>,
    missed: std::collections::HashMap<String, u64>,
    /// Which rows wait for their version record could be read.
    all_read: bool,
}

/// Every row of `entries` through one [`Pass`], folder by folder.
fn place_rows(
    db: &StateDb,
    sync_root: &std::path::Path,
    memo: &PlacedMemo,
    how: How<'_>,
    entries: &mut [FileEntry],
    stats: &mut PopulateStats,
) -> Done {
    // PARENTS-BEFORE-CHILDREN. A nested file's placeholder must land INSIDE its
    // parent directory's placeholder, and a directory placeholder must exist
    // before anything is created under it. Sorting by path depth (number of
    // '/'-separated segments, ascending) guarantees every ancestor directory
    // row is processed before its descendants. Folders and files at the same
    // depth are independent, so their relative order is irrelevant.
    //
    // Why this matters with directory placeholders: a folder row is minted as a
    // real CF directory placeholder (DISABLE_ON_DEMAND_POPULATION) so Explorer
    // treats it as fully enumerated by its on-disk children. If we instead
    // processed a child first, `ensure_directory` would `mkdir` a PLAIN OS
    // directory at the parent path, and the later folder-row `create_placeholder`
    // would no-op on ERROR_ALREADY_EXISTS — leaving a plain dir where a CF
    // directory placeholder was wanted. Depth-ordering avoids that race.
    // dc-164: within a depth, by folder, so one folder's rows are one run (one create call).
    entries.sort_by_cached_key(|e| {
        let rel = e.path.trim_matches('/');
        (
            rel.split('/').count(),
            rel.rsplit_once('/').map_or("", |(parent, _)| parent).to_string(),
        )
    });
    let needs_identity = db.files_needing_identity();
    let all_read = needs_identity.is_ok();
    let mut pass = Pass {
        db,
        sync_root,
        mode: how.mode,
        walk_owed: how.walk_owed,
        earlier: &memo.placed,
        placed: Placed::with_capacity(entries.len()),
        earlier_refused: &memo.refused,
        refused: Default::default(),
        earlier_missed: &memo.missed,
        missed: Default::default(),
        listings: Default::default(),
        needs_identity: needs_identity.unwrap_or_default(),
        // LD-0113: the Backups tree, read once for the pass.
        backups: crate::backup_protect::BackupsTree::read(db),
        // Task 2407 (core 2404): the folders this pass found to be their own names, each looked up once per pass.
        dirs: crate::name_alias::CheckedDirs::new(sync_root),
        moved: how.moved,
        renamed_here: RenamedHere::read(db),
        gone_now: Default::default(),
        stats,
    };
    let folder_of = |e: &FileEntry| {
        let rel = e.path.trim_matches('/');
        (
            rel.split('/').count(),
            rel.rsplit_once('/').map(|(parent, _)| parent.to_string()),
        )
    };
    for folder in entries.chunk_by(|a, b| folder_of(a) == folder_of(b)) {
        pass.folder(folder);
    }
    Done {
        placed: pass.placed,
        refused: pass.refused,
        missed: pass.missed,
        all_read,
    }
}

/// 0.9.4: the items whose entry is not at their row's place, read once for the pass.
struct Moved {
    own: std::collections::HashSet<String>,
    /// Their rows' paths.
    rows: std::collections::HashSet<String>,
    /// Where their entries are, without case.
    places: std::collections::HashSet<String>,
}

impl Moved {
    /// `None`: every entry is at its row's place, and the pass asks nothing more.
    fn read(db: &crate::state_db::StateDb) -> rusqlite::Result<Option<Self>> {
        if !db.any_moved_place()? {
            return Ok(None);
        }
        let mut moved = Self {
            own: Default::default(),
            rows: Default::default(),
            places: Default::default(),
        };
        for (file_id, row, place) in db.moved_entries()? {
            moved.own.insert(file_id);
            moved.rows.insert(row);
            moved.places.insert(place.trim_matches('/').to_lowercase());
        }
        Ok(Some(moved))
    }

    /// Whether `paths` has `rel` or a folder it is in.
    fn has(paths: &std::collections::HashSet<String>, rel: &str) -> bool {
        paths.contains(rel) || rel.match_indices('/').any(|(at, _)| paths.contains(&rel[..at]))
    }

    /// Where the entry of `entry` (a row at `rel`) is made: in its folder's place on disk. `None`: not now.
    fn place(
        &self,
        db: &crate::state_db::StateDb,
        entry: &crate::state_db::FileEntry,
        rel: &str,
    ) -> rusqlite::Result<Option<String>> {
        if self.own.contains(&entry.file_id) {
            return Ok(None);
        }
        let place = if Self::has(&self.rows, rel) {
            db.disk_path_of(&entry.file_id, rel)?.trim_matches('/').to_string()
        } else {
            rel.to_string()
        };
        // The entry of an item that waits is there, or a folder that is another one than this row's.
        if Self::has(&self.places, &place.to_lowercase()) && db.row_path_at_disk(&place)?.trim_matches('/') != rel {
            return Ok(None);
        }
        Ok(Some(place))
    }
}

/// 0.9.4: the items with an entry that was renamed on this PC and cannot be sent yet: that is their entry, and what is in
/// such a folder is in it. A second one at the old place would make the renamed one read as a copy that was left behind.
#[derive(Default)]
struct RenamedHere {
    ids: std::collections::HashSet<String>,
    /// Their rows' paths.
    rows: std::collections::HashSet<String>,
}

impl RenamedHere {
    fn read(db: &crate::state_db::StateDb) -> Self {
        let ids = super::bridge().map(|bridge| bridge.renamed_here_ids()).unwrap_or_default();
        let rows = ids
            .iter()
            .filter_map(|id| db.get_file(id).ok().flatten())
            .map(|row| row.path.trim_matches('/').to_string())
            .filter(|path| !path.is_empty())
            .collect();
        Self { ids, rows }
    }

    /// Whether the row `entry` at `rel`, or a folder it is in, is one of them.
    fn has(&self, entry: &crate::state_db::FileEntry, rel: &str) -> bool {
        !self.ids.is_empty()
            && (self.ids.contains(&entry.file_id)
                || rel.match_indices('/').any(|(at, _)| self.rows.contains(&rel[..at])))
    }
}

/// One row on its way to a create call.
struct ToMint<'e> {
    entry: &'e crate::state_db::FileEntry,
    rel: &'e str,
    /// 0.9.4: where its entry goes; `rel`, unless a folder it is in waits to be moved.
    place: String,
    parent_dir: std::path::PathBuf,
    name: String,
    in_backups: bool,
}

/// What one pass carries from folder to folder.
struct Pass<'a> {
    db: &'a crate::state_db::StateDb,
    sync_root: &'a std::path::Path,
    mode: Mode,
    /// The first walk of this run is still owed, and these rows came in since it began.
    walk_owed: bool,
    earlier: &'a Placed,
    placed: Placed,
    earlier_refused: &'a std::collections::HashMap<String, String>,
    refused: std::collections::HashMap<String, String>,
    earlier_missed: &'a std::collections::HashMap<String, u64>,
    missed: std::collections::HashMap<String, u64>,
    listings: std::collections::HashMap<std::path::PathBuf, Option<std::collections::HashSet<std::ffi::OsString>>>,
    needs_identity: std::collections::HashSet<String>,
    backups: crate::backup_protect::BackupsTree,
    dirs: crate::name_alias::CheckedDirs<'a>,
    moved: Option<&'a Moved>,
    renamed_here: RenamedHere,
    /// 0.9.4: folders placed before and gone now, while the journal was not read since: nothing is made in them this pass.
    gone_now: std::collections::HashSet<std::path::PathBuf>,
    stats: &'a mut PopulateStats,
}

impl Pass<'_> {
    /// The folder's listing, read once per pass.
    fn listing(&mut self, dir: &std::path::Path) -> &mut Option<std::collections::HashSet<std::ffi::OsString>> {
        let stats = &mut *self.stats;
        self.listings.entry(dir.to_path_buf()).or_insert_with(|| {
            stats.dirs_listed += 1;
            names_in(dir)
        })
    }

    /// The rows of one folder (one depth, one parent): the checks per row, then one create call per [`MINT_BATCH`].
    fn folder<'e>(&mut self, rows: &'e [crate::state_db::FileEntry]) {
        let mut batch: Vec<ToMint<'e>> = Vec::new();
        // Names one call may hold: a second row whose name differs from a queued one only in case is done after the
        // call, on its own, as before (the file system then finds the entry the first one made).
        let mut queued: std::collections::HashSet<String> = Default::default();
        let mut after: Vec<ToMint<'e>> = Vec::new();
        for entry in rows {
            let Some(row) = self.prepare(entry) else { continue };
            if queued.insert(row.name.to_lowercase()) {
                batch.push(row);
            } else {
                after.push(row);
            }
        }
        // One folder on disk per call: two folders with one name may be at different places while one waits.
        for chunk in batch
            .chunk_by(|a, b| a.parent_dir == b.parent_dir)
            .flat_map(|run| run.chunks(MINT_BATCH))
        {
            let parent_dir = &chunk[0].parent_dir;
            let specs: Vec<placeholders::MintSpec<'_>> = chunk
                .iter()
                .map(|r| placeholders::MintSpec {
                    file_id: &r.entry.file_id,
                    name: &r.name,
                    size_bytes: r.entry.size_bytes,
                    modified_at: r.entry.modified_at,
                    is_dir: r.entry.is_dir(),
                    read_only: r.in_backups,
                })
                .collect();
            self.stats.create_calls += 1;
            let made = placeholders::mint_batch(parent_dir, &specs);
            let mut fresh = Vec::new();
            for (row, made) in chunk.iter().zip(made) {
                let listed = std::ffi::OsString::from(&row.name);
                if self.settle(row, made, listed) {
                    fresh.push(row.entry);
                }
            }
            self.mark_fresh(&fresh);
        }
        for row in after {
            let (made, listed) = self.mint_one(&row);
            if self.settle(&row, made, listed) {
                self.mark_fresh(&[row.entry]);
            }
        }
    }

    /// The checks of one row before its create call. `None`: nothing to create (skipped, waiting, or already there
    /// and settled here).
    fn prepare<'e>(&mut self, entry: &'e crate::state_db::FileEntry) -> Option<ToMint<'e>> {
        // Stored paths are server-relative, '/'-separated, possibly with a
        // leading slash. Map onto the local sync root with native
        // separators.
        let rel = entry.path.trim_matches('/');
        if rel.is_empty() {
            self.stats.skipped += 1;
            return None;
        }
        // LD-0113 (core's `is_hidden_backup_item`): a device folder's manifest is never in the drive.
        if self.backups.is_hidden(rel) {
            self.stats.skipped += 1;
            return None;
        }
        if self.renamed_here.has(entry, rel) {
            self.stats.waiting += 1;
            return None;
        }
        let place = match self.moved.map(|moved| moved.place(self.db, entry, rel)) {
            None => rel.to_string(),
            Some(Ok(Some(place))) => place,
            Some(Ok(None)) => {
                self.stats.waiting += 1;
                return None;
            }
            Some(Err(e)) => {
                tracing::debug!(error = %e, file_id = %entry.file_id, "placeholder skipped: its place could not be read");
                self.stats.name_check_errors += 1;
                return None;
            }
        };
        // Before anything touches the disk by this path: a `:` would open an alternate data stream, and a refused
        // folder name fails for every row below it. A row placed at this path before had its name checked then.
        let has_place = self.earlier.is_at(&entry.file_id, &place) || case_place::has_place_on_windows(&place);
        if self.earlier_refused.get(&entry.file_id).is_some_and(|at| *at == place) || !has_place {
            self.refuse(entry, &place);
            return None;
        }
        let local_path = self.sync_root.join(place.replace('/', std::path::MAIN_SEPARATOR_STR));
        let (parent_dir, name) = match (local_path.parent(), local_path.file_name()) {
            (Some(parent), Some(name)) => (parent.to_path_buf(), name.to_string_lossy().into_owned()),
            _ => {
                // Zero-knowledge: log the file_id only, never the decrypted
                // plaintext path/name.
                tracing::warn!(file_id = %entry.file_id, "skipping placeholder for path with no file name");
                self.stats.skipped += 1;
                return None;
            }
        };

        // Only in a folder that names its item: a plain one may be a new folder at a renamed one's old place. The walk's end
        // asks for the next pass.
        if self.walk_owed && parent_dir != self.sync_root && !self.is_its_folder(&parent_dir, entry) {
            self.stats.waiting += 1;
            return None;
        }

        // w36: placed at this path by an earlier pass and still in its folder's listing: nothing to do.
        if let Some(listed) = self.earlier.listed_name(&entry.file_id, &place, &name) {
            if self
                .listing(&parent_dir)
                .as_ref()
                .is_some_and(|names| names.contains(&listed))
            {
                self.placed.put(&entry.file_id, &place, &name, &listed);
                return None;
            }
            // 0.9.4: a folder (or a file with its folder) that is not at its place is made again only after the journal was
            // read, because it may have been deleted a moment ago: by a reading that began after this pass missed it, and
            // not while the scan runs. It stays placed, so the next pass finds it the same way.
            if (entry.is_dir() || self.listing(&parent_dir).is_none()) && !self.comes_back_at_once(rel) {
                let missed = self.earlier_missed.get(&entry.file_id).copied();
                let waits = crate::watcher::wait_for_the_journal(self.sync_root, missed);
                if crate::watcher::scan_runs() || waits.is_some() {
                    if let Some(mark) = waits.or(missed) {
                        self.missed.insert(entry.file_id.clone(), mark);
                    }
                    self.gone_now.insert(if entry.is_dir() { local_path } else { parent_dir });
                    self.placed.put(&entry.file_id, &place, &name, &listed);
                    self.stats.deferred += 1;
                    return None;
                }
            }
        }
        // 0.9.7: nor in an ordinary folder in the folder of several shares: it can be a new one that only has the item's name,
        // and what is made in it would go with it.
        if crate::shared_container::shared_item_of(&place).is_some_and(|shared| self.sync_root.join(shared) != parent_dir)
            && !crate::shared_container::is_directly_in(&place)
            && placeholders::entry_identity(&parent_dir) == crate::unknown_check::EntryIdentity::NotPlaceholder
            && !matches!(
                crate::engine_bridge::shares_in(self.db, self.sync_root, &place),
                Ok(crate::engine_bridge::SharesIn::One)
            )
            && parent_dir.is_dir()
        {
            self.stats.waiting += 1;
            return None;
        }
        // 0.9.4: a folder just deleted in Explorer is not made again, nor anything in it, before its delete is judged.
        // 0.9.5: nor an item whose delete the journal named and the scan has not handled yet.
        if crate::watcher::folder_gone_here(&local_path)
            || crate::watcher::pending_delete_here(&local_path)
            || (!self.gone_now.is_empty() && local_path.ancestors().skip(1).any(|above| self.gone_now.contains(above)))
        {
            self.stats.deferred += 1;
            return None;
        }
        // 0.9.4: its folder waits to be moved and is not where it was: found again, or made, before what is in it.
        if place != rel && self.listing(&parent_dir).is_none() {
            self.stats.waiting += 1;
            return None;
        }
        // 0.9.3: a live row in a folder that is in the Trash (its own row not settled yet) does not bring that folder
        // back in Explorer. Asked only when the folder is not there, so a pass over a synced tree looks nothing up.
        // 0.9.4: nor one above it (a live folder in a trashed one: a move out of it that the server refused).
        if parent_dir != self.sync_root
            && self.listing(&parent_dir).is_none()
            && rel.rmatch_indices('/').any(|(at, _)| {
                matches!(self.db.get_file_by_path(&rel[..at]), Ok(Some(row)) if row.status == crate::state_db::FileStatus::Trashing)
            })
        {
            self.stats.skipped += 1;
            return None;
        }
        // dc-164: while the first pull still writes rows, a row whose folder is not there yet waits for a later pass.
        if self.mode == Mode::Early && parent_dir != self.sync_root && self.listing(&parent_dir).is_none() {
            self.stats.deferred += 1;
            return None;
        }
        self.stats.visited += 1;
        // What is in a folder without an entry needs one too (`pass_around`).
        if entry.is_dir()
            && !self
                .listing(&parent_dir)
                .as_ref()
                .is_some_and(|names| names.contains(std::ffi::OsStr::new(&name)))
        {
            self.stats.folders_made += 1;
        }

        // Task 2407 (core 2404): a folder on the way whose name reaches a DIFFERENT folder (a Windows 8.3 short name)
        // would put the placeholder into that folder, and every later delete or fetch by this row's path would reach
        // it. The row is skipped: its file stays on the server, in the web app. Placeholder creation itself never
        // replaces (`CF_CREATE_FLAG_NONE`), so a leaf name that reaches another file only answers "already exists".
        match self.dirs.check(&parent_dir) {
            Ok(None) => {}
            Ok(Some(_)) => {
                tracing::warn!(file_id = %entry.file_id, "placeholder skipped: a folder on its path reaches a different folder (8.3 alias or link)");
                self.stats.name_conflicts += 1;
                return None;
            }
            Err(e) => {
                // Zero-knowledge: the kind only (the error text can carry the plaintext path).
                tracing::warn!(kind = ?e.kind(), file_id = %entry.file_id, "placeholder skipped: its path could not be checked");
                self.stats.name_check_errors += 1;
                return None;
            }
        }

        // 0.9.4: the rows were read as the pass began. One deleted, renamed or moved here since is not made again: its
        // placeholder would read as a delete that was taken back, or as a copy left behind. Before its folder is made, which
        // would come back with it. Asked only for a name the folder does not list.
        if self.mode != Mode::Early
            && !self
                .listing(&parent_dir)
                .as_ref()
                .is_some_and(|names| names.contains(std::ffi::OsStr::new(&name)))
        {
            match self.db.get_file(&entry.file_id) {
                Ok(Some(now)) if now.status != crate::state_db::FileStatus::Trashing && now.path == entry.path => {}
                Ok(_) => {
                    self.stats.skipped += 1;
                    return None;
                }
                Err(e) => {
                    tracing::debug!(error = %e, file_id = %entry.file_id, "placeholder skipped: its row could not be read");
                    self.stats.name_check_errors += 1;
                    return None;
                }
            }
        }

        // Ensure the immediate parent directory exists on disk. For a nested
        // row, depth-ordering means the parent FOLDER row was already minted as
        // a CF directory placeholder above, so this is a no-op for it; this call
        // only materialises the sync root itself (depth-1 rows) or backfills any
        // intermediate dir the server didn't surface as its own row.
        if let Err(e) = crate::config::ensure_directory(&parent_dir) {
            // Zero-knowledge: the parent dir is built from the decrypted
            // relative path, so it can carry plaintext folder names — log the
            // file_id only, not the path.
            tracing::warn!(error = %e, file_id = %entry.file_id, "could not create placeholder parent dir");
            self.stats.ensure_dir_errors += 1;
            return None;
        }

        // LD-0113 Amendment 7: a file at or under the Backups root is minted read-only.
        let in_backups = self.backups.below_root(rel).is_some();
        let row = ToMint {
            entry,
            rel,
            place,
            parent_dir,
            name,
            in_backups,
        };
        // w36: a name already in its folder's listing is "already exists" without the call: `CfCreatePlaceholders`
        // keeps one Process handle every time it gives that answer. w37: a name the listing does not show under
        // these exact characters is asked of the file system, which also finds the entry it reaches in another case
        // or through an 8.3 short name. `listed` is the name the listing has for the row's entry.
        if let Some(listed) = self.already_there(&row) {
            self.settle(&row, Ok(false), listed);
            return None;
        }
        Some(row)
    }

    /// Whether the placeholder folder at `dir` names the folder `entry` is in.
    fn is_its_folder(&self, dir: &std::path::Path, entry: &crate::state_db::FileEntry) -> bool {
        matches!(
            placeholders::entry_identity(dir),
            crate::unknown_check::EntryIdentity::Names(identity)
                if crate::engine_bridge::item_id_of(self.db, &identity).is_ok_and(|id| Some(id) == entry.parent_id)
        )
    }

    /// Whether the row at `rel` is one the pass puts back without waiting for the journal ([`Mode::Restore`]).
    fn comes_back_at_once(&self, rel: &str) -> bool {
        self.mode == Mode::Restore && self.backups.below_root(rel).is_some()
    }

    /// `entry` has a name Windows does not allow: remembered with its path, so it is left alone until that changes.
    fn refuse(&mut self, entry: &crate::state_db::FileEntry, rel: &str) {
        self.stats.refused += 1;
        self.refused.insert(entry.file_id.clone(), rel.to_string());
    }

    /// The name the folder lists for `row`'s entry, when one is there (see [`Self::prepare`]).
    fn already_there(&mut self, row: &ToMint<'_>) -> Option<std::ffi::OsString> {
        let os_name = std::ffi::OsStr::new(&row.name);
        if self
            .listing(&row.parent_dir)
            .as_ref()
            .is_some_and(|names| names.contains(os_name))
        {
            return Some(os_name.to_os_string());
        }
        placeholders::entry_name_at(&row.parent_dir, &row.name)
    }

    /// One row on its own (a name one call already holds in another case): asked first, then created alone.
    fn mint_one(&mut self, row: &ToMint<'_>) -> (anyhow::Result<bool>, std::ffi::OsString) {
        if let Some(listed) = self.already_there(row) {
            return (Ok(false), listed);
        }
        self.stats.create_calls += 1;
        let made = placeholders::mint(
            &row.parent_dir,
            &row.entry.file_id,
            &row.name,
            row.entry.size_bytes,
            row.entry.modified_at,
            row.entry.is_dir(),
            row.in_backups,
        );
        (made, std::ffi::OsString::from(&row.name))
    }

    /// What a create call's answer for `row` means. `true`: a FILE placeholder was created now, and its two marks are
    /// owed ([`Self::mark_fresh`]).
    fn settle(&mut self, row: &ToMint<'_>, made: anyhow::Result<bool>, listed: std::ffi::OsString) -> bool {
        let (entry, rel, parent_dir, name) = (row.entry, row.rel, &row.parent_dir, &row.name);
        let place = &row.place;
        match made {
            Ok(true) => {
                if let Some(names) = self.listing(parent_dir).as_mut() {
                    names.insert(std::ffi::OsString::from(name));
                }
                self.stats.created += 1;
                self.placed.put(&entry.file_id, place, name, &listed);
                // Created under exactly its name: rows below it need no lookup of it this pass.
                if entry.is_dir() {
                    self.dirs.mark_own(parent_dir.join(name));
                    // The engine may have removed one here before: a delete from now on is the person's.
                    crate::watcher::forget_engine_removed_folder(&parent_dir.join(name));
                }
                // LD-0113 Amendment 8a: a Backups root minted again (the after-the-fact restore) shows its
                // badge again.
                if entry.is_dir() && self.backups.position(rel) == beebeeb_core::backup::BackupPosition::Root {
                    crate::backup_protect::show_read_only_badge(&parent_dir.join(name), true);
                }
                !entry.is_dir()
            }
            Ok(false) => {
                self.stats.already_existed += 1;
                // w36: a row still waiting for its version record is asked again next pass, as before.
                if entry.is_dir() || !self.needs_identity.contains(&entry.file_id) {
                    self.placed.put(&entry.file_id, place, name, &listed);
                }
                // Review P2 (task 2180): a placeholder minted before identities were recorded (0.8.21), or
                // kept across a version change, takes the listing's version when it holds nothing: as at a
                // mint, its first fetch serves that version whole. One that holds bytes stays without.
                // Only an entry that is this name's own (never a different file an 8.3 short name
                // reaches) takes the row's identity. Nor the entry of another server item at this place (one name,
                // or one name but for case): the second of two such rows is not placed, and claims nothing here.
                if !entry.is_dir()
                    && self.needs_identity.contains(&entry.file_id)
                    && matches!(
                        crate::name_alias::conflict_below(parent_dir, &parent_dir.join(name)),
                        Ok(None)
                    )
                    && not_another_rows(self.db, self.sync_root, entry)
                    // 0.9.4: while entries wait at other places, only its own identity says whose this one is.
                    && (self.moved.is_none() || names_row(self.db, &parent_dir.join(name), entry))
                    && matches!(
                        placeholders::platform_view(&parent_dir.join(name)),
                        crate::unknown_check::PlatformView::Placeholder {
                            on_disk: crate::unknown_check::OnDisk::Nothing,
                            ..
                        }
                    )
                    && let Err(e) = self.db.record_minted_version(&entry.file_id, entry.size_bytes)
                {
                    tracing::debug!(error = %e, file_id = %entry.file_id, "could not record the placeholder's version");
                }
                false
            }
            Err(e) if e.is::<placeholders::NameRefused>() => {
                self.refuse(entry, place);
                false
            }
            Err(e) => {
                self.stats.create_errors += 1;
                // Zero-knowledge: log the file_id only — never the decrypted
                // plaintext filename.
                tracing::warn!(
                    error = %e,
                    file_id = %entry.file_id,
                    "placeholder creation failed"
                );
                false
            }
        }
    }

    /// The marks of the file placeholders one call created, in one transaction (dc-164: they were two commits
    /// per row). Task 1640 (review F1): created where nothing was, so no fetched bytes are on disk: a first fetch
    /// starts the file's candidate. Only a row never fetched into is marked (a fetch on the new placeholder records
    /// first), so none is forgotten. Task 2180 / LD-0105 S3: the version the listing shows now is the placeholder's
    /// identity. Without a record its bytes are never trusted, so a failure only costs a later refetch, never mixed
    /// versions. W4: that version's number, only here, where the placeholder shows that version.
    fn mark_fresh(&mut self, files: &[&crate::state_db::FileEntry]) {
        if files.is_empty() {
            return;
        }
        // The batch holds the database for this thread only while these rows are written: nothing in it waits.
        let batch = match self.db.write_batch(usize::MAX) {
            Ok(batch) => Some(batch),
            Err(e) => {
                tracing::debug!(error = %e, "placeholder marks: no batch; written one by one");
                None
            }
        };
        for &entry in files {
            let file_id = entry.file_id.as_str();
            if let Err(e) = self.db.mark_no_fetched_content(file_id) {
                tracing::debug!(error = %e, file_id = %file_id, "could not mark the new placeholder empty");
            }
            if let Err(e) = self.db.record_minted_version(file_id, entry.size_bytes) {
                tracing::debug!(error = %e, file_id = %file_id, "could not record the placeholder's version");
            }
            if let Err(e) = self.db.record_minted_number(entry) {
                tracing::debug!(error = %e, file_id = %file_id, "could not record the placeholder's version");
            }
        }
        if let Some(batch) = batch
            && let Err(e) = batch.finish()
        {
            tracing::warn!(error = %e, files = files.len(), "placeholder marks: the batch did not commit");
        }
    }
}

/// dc-164: placeholder passes while the first pull is still writing rows, so Explorer shows the top folders within a
/// minute instead of after the whole list (10-20 minutes at 41,510 items, task dc-086). The pull writes rows parent
/// first (breadth first) and commits them in batches; each pass here mints what is committed so far, top level first,
/// and leaves a row whose folder is not on disk yet to a later pass ([`Mode::Early`]). Off the async workers. Started
/// by the runner before the first pull and stopped (and waited for) right after it, before the tick's own pass.
pub struct EarlyPasses {
    stop: Option<std::sync::mpsc::Sender<()>>,
    worker: Option<tokio::task::JoinHandle<()>>,
}

/// The pause between two early passes, at least: a pass that took longer waits twice its own time.
const EARLY_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

impl EarlyPasses {
    /// Start the passes on `sync_root`, each with the engine bridge of that moment (none while there is none).
    pub fn start(sync_root: &std::path::Path) -> Self {
        let root = sync_root.to_path_buf();
        Self::start_with(EARLY_EVERY, move || {
            let bridge = super::bridge()?;
            Some(populate_placeholders_in(
                bridge.db(),
                &root,
                &mut super::placed_memo(),
                Mode::Early,
            ))
        })
    }

    /// The passes, each one `pass()`, every `every` at least, until [`Self::stop`].
    fn start_with(
        every: std::time::Duration,
        mut pass: impl FnMut() -> Option<PopulateStats> + Send + 'static,
    ) -> Self {
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let worker = tokio::task::spawn_blocking(move || {
            let mut wait = std::time::Duration::ZERO;
            // A message or a dropped sender both end it.
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(wait) {
                let started = std::time::Instant::now();
                if let Some(s) = pass() {
                    // Counts and milliseconds only, never a path.
                    tracing::debug!(
                        created = s.created,
                        deferred = s.deferred,
                        create_calls = s.create_calls,
                        elapsed_ms = s.elapsed_ms,
                        "early placeholder pass"
                    );
                }
                wait = every.max(started.elapsed() * 2);
            }
        });
        Self {
            stop: Some(stop),
            worker: Some(worker),
        }
    }

    /// End the passes and wait for the one running.
    pub async fn stop(mut self) {
        drop(self.stop.take());
        if let Some(worker) = self.worker.take()
            && let Err(e) = worker.await
        {
            tracing::warn!(error = %e, "early placeholder pass panicked; the tick's pass follows");
        }
    }
}

/// LD-0113 §6.3: put back every placeholder a protected row lost (the after-the-fact restore), now.
///
/// Never beside another pass or the mover (`placed_memo`): a folder renamed on disk between two of its steps would be
/// made again under its old name. It looks at every row with the memo of the tick's passes, so a folder that went a moment
/// ago waits for the journal here too.
pub fn restore_placeholders(db: &crate::state_db::StateDb, sync_root: &std::path::Path) -> usize {
    restore_with(db, sync_root, &mut super::placed_memo()).created
}

/// [`restore_placeholders`] with a memo of the caller's.
fn restore_with(db: &StateDb, sync_root: &std::path::Path, memo: &mut PlacedMemo) -> PopulateStats {
    let placed = populate_placeholders_in(db, sync_root, memo, Mode::Restore);
    let left = left_by(&placed);
    if !placed.whole || left > 0 {
        memo.is_whole = false;
    }
    if left > 0 {
        // The next tick makes what waited, and looks at everything for it.
        crate::state_db::note_places_freed();
    }
    placed
}

/// Whether the placeholder at `path` names the item of `entry`.
fn names_row(db: &crate::state_db::StateDb, path: &std::path::Path, entry: &crate::state_db::FileEntry) -> bool {
    matches!(
        placeholders::entry_identity(path),
        crate::unknown_check::EntryIdentity::Names(identity)
            if crate::engine_bridge::item_id_of(db, &identity).is_ok_and(|id| id == entry.file_id)
    )
}

/// Whether the entry at `entry`'s place is not another row's (`drive_v2::case_place`); asked only of a row whose
/// placeholder already existed and that needs its version recorded. Another row's, or not known: logged by id, and
/// nothing is recorded for this row.
fn not_another_rows(
    db: &crate::state_db::StateDb,
    sync_root: &std::path::Path,
    entry: &crate::state_db::FileEntry,
) -> bool {
    let own = matches!(
        crate::drive_v2::case_place::place_is_another_rows(db, sync_root, entry),
        Ok(false)
    );
    if !own {
        tracing::debug!(
            file_id = %entry.file_id,
            "placeholder version not recorded: another item has the same name at this place"
        );
    }
    own
}
