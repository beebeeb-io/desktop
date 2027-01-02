//! Free up space: make unpinned local files online-only again. One implementation ([`free_up_space_in`]); the
//! native shell and the Windows Explorer flyout reach it through the engine handle (`app::Engine::free_up_space`,
//! the account-bound handle; the flyout by `crate::explorer_command`, task 2490). Must not touch a pinned file, an
//! unsent change, or a path outside the allowed roots.

use std::path::PathBuf;

#[derive(Debug, serde::Serialize)]
pub struct FreeUpSpaceResult {
    pub bytes_freed: u64,
    /// Copies the reclaim left on this computer, each with its plain words: on Windows every file Free up space
    /// picked and did not make online only (win-16), elsewhere those whose bytes could not be shown to equal the
    /// synced content ([`free_up_space_unix`]).
    pub not_freed: Vec<NotFreed>,
}

/// One copy [`free_up_space_unix`] kept, and why (words fit to show a person).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct NotFreed {
    pub file_id: String,
    pub reason: &'static str,
}

/// The copy's bytes are not the synced content: it was edited here after the sync.
pub const KEPT_EDITED: &str = "This copy was changed on this computer after it was last synced, so it was left here.";
/// The row holds no synced content to compare the copy with.
pub const KEPT_NO_AGREED: &str =
    "Beebeeb cannot confirm that this copy matches the synced version, so it was left here.";
/// A change of the file is waiting to be sent.
pub const KEPT_UPLOAD_QUEUED: &str = "A change to this file is waiting to be sent, so it was left here.";
/// The copy could not be opened or read.
pub const KEPT_UNREADABLE: &str = "Beebeeb could not read this copy to check it, so it was left here.";
/// The state database could not answer, so the copy was never opened.
pub const KEPT_CHECK_FAILED: &str = "Beebeeb could not check this copy, so it was left here.";
/// The copy is a link or a special file, not a plain file.
pub const KEPT_NOT_A_FILE: &str = "This is not a plain file (a link or a special file), so it was left here.";
/// The copy was written, or replaced, while Free up space was running.
pub const KEPT_CHANGED: &str = "This copy changed while Free up space was running, so it was left here.";
/// The file was kept, or changed state, while Free up space was running.
pub const KEPT_NOW_KEPT: &str =
    "This file was kept on this computer while Free up space was running, so it was left here.";
/// The copy was written moments ago, so a later write could not be told from it.
pub const KEPT_JUST_WRITTEN: &str = "This copy was written a moment ago, so it was left here.";
/// The file's row left the state it was in (not a local copy any more, or gone) while Free up space was running.
pub const KEPT_STATE_CHANGED: &str = "This file changed while Free up space was running, so it was left here.";
/// Free up space was stopped (locked or signed out) before this copy was removed.
pub const KEPT_STOPPED: &str = "Free up space was stopped before this copy was removed, so it was left here.";
/// Another program has this copy open.
pub const KEPT_OPEN_ELSEWHERE: &str = "Another program has this copy open, so it was left here.";
/// Beebeeb cannot tell whether another program has this copy open.
pub const KEPT_NO_LEASE: &str = "Beebeeb cannot check that no other program has this copy open, so it was left here.";
/// The operating system refused to remove the copy.
pub const KEPT_REMOVE_FAILED: &str = "Beebeeb could not remove this copy, so it was left here.";

/// Allowed roots a cache file may live under for `free_up_space` to delete it.
/// The engine writes hydrated cache copies under the sync root (Windows
/// Cloud Files placeholders) and under the system cache dir
/// (`dirs::cache_dir()/beebeeb`, e.g. the macOS File Provider staging area).
/// Both are trusted, engine-written locations.
pub fn free_up_space_allowed_roots(
    identity: &crate::identity::EngineIdentity,
    sync_root: &std::path::Path,
) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(canon) = sync_root.canonicalize() {
        roots.push(canon);
    } else {
        roots.push(sync_root.to_path_buf());
    }
    if let Some(cache_dir) = dirs::cache_dir() {
        let beebeeb_cache = cache_dir.join(identity.config_dir_name());
        match beebeeb_cache.canonicalize() {
            Ok(canon) => roots.push(canon),
            Err(_) => roots.push(beebeeb_cache),
        }
    }
    // Task 1670 round 2, Codex P1 (PR #75): same reasoning as
    // `disposable_cache_roots` above — a macOS hydrate-cache `cache_path`
    // must be an allowed target for the smart-cache "free up space" eviction
    // path too, not just sign-out's purge.
    #[cfg(target_os = "macos")]
    {
        let hydrate_dir = crate::ipc_socket::macos_hydrate_cache_dir(identity);
        match hydrate_dir.canonicalize() {
            Ok(canon) => roots.push(canon),
            Err(_) => roots.push(hydrate_dir),
        }
    }
    roots
}

#[cfg(target_os = "linux")]
pub fn remove_linux_freedesktop_thumbnails_for_evicted_files(
    db: &crate::state_db::StateDb,
    sync_root: &std::path::Path,
    file_ids: &[String],
) {
    for file_id in file_ids {
        let entry = match db.get_file(file_id) {
            Ok(Some(entry)) if !entry.is_dir() => entry,
            Ok(_) => continue,
            Err(error) => {
                tracing::debug!(file_id = %file_id, error = %error, "linux thumbnail cleanup skipped: state row unavailable");
                continue;
            }
        };
        let Some(source_path) = crate::linux_thumbnail::source_path_under_sync_root(sync_root, &entry.path) else {
            continue;
        };
        if let Err(error) = crate::linux_thumbnail::remove_freedesktop_thumbnails(&source_path) {
            tracing::warn!(file_id = %file_id, error = %error, "linux freedesktop thumbnail cleanup failed");
        }
    }
}

/// The Tauri shell's reclaim (its `free_up_space` IPC). A synchronous blocking fn (DB + filesystem work).
///
/// Task 2488: `pub` only with the `direct-state-db` feature (the Tauri shell): it opens the state database itself,
/// asking nobody whose it is. Task 2490: Explorer's command no longer calls it; it asks the engine handle
/// (`crate::explorer_command`), whose reclaim runs through the account-bound handle.
#[cfg(any(test, feature = "direct-state-db"))]
pub fn free_up_space_blocking(identity: &'static crate::identity::EngineIdentity) -> Result<FreeUpSpaceResult, String> {
    let cfg = crate::config::DesktopConfig::load_for(identity)?;
    let Some(sync_root) = cfg.sync_root.clone() else {
        return Ok(FreeUpSpaceResult {
            bytes_freed: 0,
            not_freed: Vec::new(),
        });
    };
    let db_path = crate::state_paths::beebeeb_state_dir_for(identity)?.join(crate::state_paths::STATE_DB_FILENAME);
    if !db_path.exists() {
        return Ok(FreeUpSpaceResult {
            bytes_freed: 0,
            not_freed: Vec::new(),
        });
    }
    let db = crate::state_db::StateDb::open(&db_path).map_err(|e| format!("open state.db: {e}"))?;
    free_up_space_in(identity, &db, &sync_root, &|| true)
}

/// `each` for every item, in order, asking `go_on` before each: the first no ends it, and the items after it are
/// left alone. `true`: every item was reached.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn each_while<T>(
    items: impl IntoIterator<Item = T>,
    go_on: &dyn Fn() -> bool,
    mut each: impl FnMut(T),
) -> bool {
    for item in items {
        if !go_on() {
            return false;
        }
        each(item);
    }
    true
}

/// The reclaim itself, in a state database the caller already holds: the engine handle's is the signed-in
/// account's (`app::Engine::free_up_space`, through the account-bound handle).
///
/// `go_on` is asked before each file: once it says no (the session that asked is gone: a lock, a sign-out), no
/// further file is made online only, and what was freed until then is the answer.
pub(crate) fn free_up_space_in(
    identity: &'static crate::identity::EngineIdentity,
    db: &crate::state_db::StateDb,
    sync_root: &std::path::Path,
    go_on: &dyn Fn() -> bool,
) -> Result<FreeUpSpaceResult, String> {
    #[cfg(target_os = "windows")]
    {
        free_up_space_windows_while(identity, db, sync_root, go_on)
    }
    #[cfg(not(target_os = "windows"))]
    {
        // Each file is decided and removed together in `free_up_space_unix`, which asks `go_on` before each one:
        // a lock or sign-out ends it there, and what was freed until then is the answer.
        free_up_space_unix(identity, db, sync_root, go_on)
    }
}

/// Free up space for a SELECTION: the downloaded copies of `ids` (a file, or a folder with everything in it) become
/// online only; nothing else on this computer is touched. Answers per id, in the order asked, from the rows as they
/// are AFTER the reclaim ([`Reclaimed`]): freed only when every file at or under it is online only.
///
/// The same per-file guards as the whole reclaim (`dehydrate_these`): a kept file, a file with a change that is not
/// sent and a path outside the allowed roots are never touched. `go_on` is asked before each file.
/// Windows only today ([`SELECTION_RECLAIM`]): elsewhere the engine has no reclaim for a selection, and says so
/// before anything is read.
pub(crate) fn free_up_space_of(
    identity: &'static crate::identity::EngineIdentity,
    db: &crate::state_db::StateDb,
    sync_root: &std::path::Path,
    ids: &[String],
    go_on: &dyn Fn() -> bool,
) -> Result<Vec<SelectionAnswer>, String> {
    #[cfg(target_os = "windows")]
    {
        let candidates = db
            .unpinned_local_files_for_dehydration()
            .map_err(|e| format!("list dehydration candidates: {e}"))?;
        Ok(free_selection(db, ids, candidates, |wanted| {
            dehydrate_these(identity, db, sync_root, wanted, go_on, &mut Default::default());
        }))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (identity, db, sync_root, ids, go_on);
        Err(NO_SELECTION_RECLAIM.to_string())
    }
}

/// Can a selection be reclaimed on this system ([`free_up_space_of`])? A host asks BEFORE it changes anything for a
/// Free up space (a kept item is released first): where this is `false`, nothing is released and nothing is asked.
pub const SELECTION_RECLAIM: bool = cfg!(target_os = "windows");

/// What [`free_up_space_of`] answers where a selection cannot be reclaimed (not Windows).
pub const NO_SELECTION_RECLAIM: &str = "freeing up space for a selection is not available on this system";

/// One selected id's answer of [`free_up_space_of`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionAnswer {
    pub id: String,
    pub what: Reclaimed,
    /// At least one file at or under it was made online only by THIS call. Also `true` beside a `what` that is
    /// not `Freed`: a folder that was freed in part. A host that released a pin for the reclaim keeps the item
    /// again only where this is `false` (keeping a folder again downloads what was just freed).
    pub freed_some: bool,
}

/// What a selection's reclaim did for ONE selected id, read from the rows after it ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reclaimed {
    /// Every file at or under it is online only now (also when it already was, or when it holds no file). A file
    /// that was deleted here and waits for the server's trash has no bytes here and does not count.
    Freed,
    /// No row has this id.
    NoSuchItem,
    /// A file at or under it holds a change that is not sent (uploading, a conflict, or in error with its change still
    /// queued: an upload that failed and waits, or gave up): its bytes are the only copy and stay.
    Unsent,
    /// A file at or under it is kept on this computer (also one that was kept after the selection was read).
    Kept,
    /// A file at or under it is in error here with no change of it queued (its download failed): it was not freed, and
    /// it is no change that waits to be sent, so it is never answered as one. (A file in error whose upload failed is
    /// [`Reclaimed::Unsent`]: review of #463, P3-11.)
    Error,
    /// A file at or under it is still downloaded: the reclaim did not reach it or could not free it (open in an
    /// app, the session ended first, a call that failed), or the rows could not be read to prove otherwise.
    Left,
}

/// Which of `candidates` (id, path, size) a selection names, handed to `reclaim` (which makes them online only and
/// records that in the rows), and the answer per selected id. The answer is decided from the rows AFTER `reclaim`,
/// never from what was handed over: an id with nothing to hand over (a file that is uploading, in conflict, in
/// error, or kept since) is not "freed" while its bytes are here. A folder ROW is not a file to free: it never
/// counts against its folder.
///
/// Reads: the rows of what is selected, once before and once after; a folder's through the path index, never every
/// row of the account.
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) fn free_selection(
    db: &crate::state_db::StateDb,
    ids: &[String],
    candidates: Vec<(String, String, i64)>,
    reclaim: impl FnOnce(Vec<(String, String, i64)>),
) -> Vec<SelectionAnswer> {
    use crate::state_db::{FileEntry, FileStatus, PinState};
    // Each selected id's place: its path, without slashes at the ends, and whether it is a folder. `None`: no row.
    let places: Vec<Option<(String, bool)>> = ids
        .iter()
        .map(|id| match db.get_file(id) {
            Ok(Some(entry)) => Some((entry.path.trim_matches('/').to_string(), entry.is_dir())),
            _ => None,
        })
        .collect();
    let under = |path: &str, place: &str| {
        let path = path.trim_matches('/');
        path == place || (path.len() > place.len() && path.starts_with(place) && path.as_bytes()[place.len()] == b'/')
    };
    // The files (never a folder's row) at or under a selected place, as the rows say now: a folder's through the path
    // index, so it costs what is in the folder and not the whole account. A path is stored with or without a slash
    // before it: both are asked.
    let selected_files = || -> Option<Vec<FileEntry>> {
        let mut seen = std::collections::HashSet::new();
        let mut rows = Vec::new();
        for (id, place) in ids.iter().zip(&places) {
            let Some((place, is_dir)) = place else { continue };
            let found = if *is_dir {
                let mut below = db.ids_below(place).ok()?;
                below.extend(db.ids_below(&format!("/{place}")).ok()?);
                below
            } else {
                vec![id.clone()]
            };
            for id in found {
                if seen.insert(id.clone())
                    && let Some(row) = db.get_file(&id).ok()?
                    && !row.is_dir()
                {
                    rows.push(row);
                }
            }
        }
        Some(rows)
    };
    let files: std::collections::HashSet<String> = selected_files()
        .unwrap_or_default()
        .into_iter()
        .map(|row| row.file_id)
        .collect();
    let wanted: Vec<(String, String, i64)> = candidates.into_iter().filter(|(id, _, _)| files.contains(id)).collect();
    let handed: std::collections::HashSet<String> = wanted.iter().map(|(id, _, _)| id.clone()).collect();
    if !wanted.is_empty() {
        reclaim(wanted);
    }
    // What is there now decides. Rows that cannot be read prove nothing: nothing is called freed.
    let after = selected_files();
    let kept = |id: &str| matches!(db.get_file_contract_state(id), Ok(Some(contract)) if contract.effective_pin_state() == PinState::Pinned);
    // P3-11: the files whose change is still queued (the "Not sent" list), read once and only when a file in error is
    // met: in error with its change queued is an upload that failed, not a download.
    let unsent = std::cell::OnceCell::new();
    let change_queued = |id: &str| unsent.get_or_init(|| files_with_unsent_changes(db)).contains(id);
    ids.iter()
        .zip(&places)
        .map(|(id, place)| {
            let (Some((place, _)), Some(after)) = (place, &after) else {
                let what = if place.is_none() {
                    Reclaimed::NoSuchItem
                } else {
                    Reclaimed::Left
                };
                return SelectionAnswer {
                    id: id.clone(),
                    what,
                    freed_some: false,
                };
            };
            let (mut what, mut freed_some) = (Reclaimed::Freed, false);
            for row in after.iter().filter(|row| under(&row.path, place)) {
                let this = match row.status {
                    FileStatus::CloudOnly => {
                        freed_some |= handed.contains(&row.file_id);
                        continue;
                    }
                    // Deleted here, waiting for the server's trash: its placeholder is gone, nothing to free.
                    FileStatus::Trashing => continue,
                    FileStatus::Uploading | FileStatus::Conflict => Reclaimed::Unsent,
                    FileStatus::Error if change_queued(&row.file_id) => Reclaimed::Unsent,
                    FileStatus::Error => Reclaimed::Error,
                    FileStatus::Local if kept(&row.file_id) => Reclaimed::Kept,
                    FileStatus::Local | FileStatus::Downloading => Reclaimed::Left,
                };
                // The reason that says most, whatever the order of the rows: an unsent change, then a kept file, then a
                // file in error, then a file merely left.
                what = match (what, this) {
                    (Reclaimed::Unsent, _) | (_, Reclaimed::Unsent) => Reclaimed::Unsent,
                    (Reclaimed::Kept, _) | (_, Reclaimed::Kept) => Reclaimed::Kept,
                    (Reclaimed::Error, _) | (_, Reclaimed::Error) => Reclaimed::Error,
                    _ => Reclaimed::Left,
                };
            }
            SelectionAnswer {
                id: id.clone(),
                what,
                freed_some,
            }
        })
        .collect()
}

/// The files of the sync folder whose change is still queued: every row of the "Not sent" list (`unsent_changes`, the
/// same predicates as its count) that names a file, a backup's own uploads left out. A page that cannot be read ends
/// the read with what was found: a file it would have named is answered as in error, never as freed.
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
fn files_with_unsent_changes(db: &crate::state_db::StateDb) -> std::collections::HashSet<String> {
    const PAGE: u32 = 500;
    let now = now_unix_seconds();
    let mut found = std::collections::HashSet::new();
    let mut offset = 0u32;
    while let Ok(page) = db.unsent_changes(offset, PAGE, now) {
        let read = u32::try_from(page.items.len()).unwrap_or(PAGE);
        found.extend(
            page.items
                .into_iter()
                .filter(|change| !change.backup)
                .filter_map(|change| change.file_id),
        );
        offset = offset.saturating_add(read);
        if read == 0 || i64::from(offset) >= page.total {
            break;
        }
    }
    found
}

/// Windows reclaim path (task 0781). On Cloud Files the hydrated bytes live
/// INSIDE the placeholder's data stream, not in a separate cache copy — so the
/// old Unix-style `remove_file` would either delete the user's whole file or
/// (on a still-present placeholder) no-op while the DB falsely flipped the row
/// to cloud_only with `bytes_freed = 0` (fictional free).
///
/// Here we `CfDehydratePlaceholder` each unpinned file, computing `bytes_freed`
/// from the REAL reclaimed size, and only mark a row cloud_only AFTER its
/// dehydrate succeeds. Pinned files are already excluded from `paths`. The same
/// allowed-roots guard is kept: we only touch placeholders under the sync root
/// (or the engine cache dir), never an arbitrary path from a corrupt DB row.
#[cfg(target_os = "windows")]
pub fn free_up_space_windows(
    identity: &crate::identity::EngineIdentity,
    db: &crate::state_db::StateDb,
    sync_root: &std::path::Path,
) -> Result<FreeUpSpaceResult, String> {
    free_up_space_windows_while(identity, db, sync_root, &|| true)
}

/// [`free_up_space_windows`], asking `go_on` before each file: after the first no, no further file is made online
/// only; the files already made online only are recorded as such, and their bytes are the answer.
#[cfg(target_os = "windows")]
pub(crate) fn free_up_space_windows_while(
    identity: &crate::identity::EngineIdentity,
    db: &crate::state_db::StateDb,
    sync_root: &std::path::Path,
    go_on: &dyn Fn() -> bool,
) -> Result<FreeUpSpaceResult, String> {
    let candidates = db
        .unpinned_local_files_for_dehydration()
        .map_err(|e| format!("list dehydration candidates: {e}"))?;
    Ok(dehydrate_these(identity, db, sync_root, candidates, go_on, &mut Default::default()).0)
}

/// Win-16: why [`dehydrate_these`] left a file on this PC. One log line per file, the counts in one line, and the
/// words a person sees in `not_freed` ([`Left::words`]).
#[cfg(target_os = "windows")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Left {
    /// `name_alias::reclaim_place_of`: the place is another row's entry, or the check could not finish.
    NoPlace,
    /// Nothing at the file's place on disk: nothing to free.
    Missing,
    /// The place resolves outside the sync root.
    OutsideRoot,
    /// Kept (pinned) since the list was read.
    PinnedSince,
    /// Pinned on disk (a pin made in Explorer the state database does not show yet).
    PinnedOnDisk,
    /// The file's attributes could not be read.
    Unreadable,
    /// Its bytes are not known to be the agreed content.
    Bytes(crate::windows_cf::placeholders::NotAgreed),
    /// Another program has the file open.
    OpenElsewhere,
    /// The platform refused to make it online only.
    DehydrateFailed,
}

#[cfg(target_os = "windows")]
impl Left {
    /// The words a person sees for this file in `not_freed`; `None`: not listed. A file with nothing on disk holds
    /// no space, and a file pinned on disk is kept, as every kept file the list leaves out.
    fn words(self) -> Option<&'static str> {
        use crate::windows_cf::placeholders::NotAgreed;
        Some(match self {
            Left::Missing | Left::PinnedOnDisk => return None,
            Left::NoPlace | Left::OutsideRoot | Left::Bytes(NotAgreed::CheckFailed) => KEPT_CHECK_FAILED,
            Left::PinnedSince => KEPT_NOW_KEPT,
            Left::Unreadable => KEPT_UNREADABLE,
            Left::Bytes(NotAgreed::Queued) => KEPT_UPLOAD_QUEUED,
            Left::Bytes(NotAgreed::Changed) => KEPT_EDITED,
            Left::Bytes(NotAgreed::Partly | NotAgreed::Unknown | NotAgreed::OwnPlacement) => KEPT_NO_AGREED,
            Left::OpenElsewhere => KEPT_OPEN_ELSEWHERE,
            Left::DehydrateFailed => KEPT_REMOVE_FAILED,
        })
    }

    /// The file's one log line: its id and the reason, never its name or path.
    fn log(self, file_id: &str) {
        use crate::windows_cf::placeholders::NotAgreed;
        match self {
            Left::NoPlace => {
                tracing::info!(file_id = %file_id, "free_up_space: its place could not be checked; keeping it local")
            }
            Left::Missing => tracing::info!(file_id = %file_id, "free_up_space: nothing on disk at its place; skipped"),
            Left::OutsideRoot => {
                tracing::warn!(file_id = %file_id, "free_up_space: its place is outside the sync root; skipped")
            }
            Left::PinnedSince => {
                tracing::info!(file_id = %file_id, "free_up_space: file pinned after enumeration; keeping local")
            }
            Left::PinnedOnDisk => {
                tracing::info!(file_id = %file_id, "free_up_space: the file is pinned on disk; keeping it local")
            }
            Left::Unreadable => {
                tracing::info!(file_id = %file_id, "free_up_space: the file's state could not be read; keeping it local")
            }
            Left::Bytes(NotAgreed::Partly) => {
                tracing::info!(file_id = %file_id, "free_up_space: the file is partly on disk and not in sync; keeping it local")
            }
            Left::Bytes(NotAgreed::Queued) => {
                tracing::info!(file_id = %file_id, "free_up_space: an upload of the file is queued; keeping it local")
            }
            Left::Bytes(NotAgreed::Changed) => {
                tracing::warn!(file_id = %file_id, "free_up_space: the file holds a change that is not sent; keeping it local")
            }
            Left::Bytes(NotAgreed::Unknown) => {
                tracing::info!(file_id = %file_id, "free_up_space: the file's content is unknown; keeping it local")
            }
            Left::Bytes(NotAgreed::OwnPlacement) => {
                tracing::warn!(file_id = %file_id, "free_up_space: the file holds the engine's own failed placement; keeping it local")
            }
            Left::Bytes(NotAgreed::CheckFailed) => {
                tracing::warn!(file_id = %file_id, "free_up_space: the file could not be checked; keeping it local")
            }
            Left::OpenElsewhere => {
                tracing::info!(file_id = %file_id, "free_up_space: the file is open in another program; keeping it local")
            }
            // Logged where the platform's error is known (`dehydrate_these`).
            Left::DehydrateFailed => {}
        }
    }
}

/// Win-16: how many files [`dehydrate_these`] left, per reason (one log line).
#[cfg(target_os = "windows")]
#[derive(Debug, Default)]
struct LeftCounts {
    no_place: usize,
    missing: usize,
    outside_root: usize,
    pinned: usize,
    unreadable: usize,
    partly: usize,
    queued: usize,
    unsent: usize,
    unknown: usize,
    own_placement: usize,
    check_failed: usize,
    open_elsewhere: usize,
    failed: usize,
}

#[cfg(target_os = "windows")]
impl LeftCounts {
    fn add(&mut self, left: Left) {
        use crate::windows_cf::placeholders::NotAgreed;
        let count = match left {
            Left::NoPlace => &mut self.no_place,
            Left::Missing => &mut self.missing,
            Left::OutsideRoot => &mut self.outside_root,
            Left::PinnedSince | Left::PinnedOnDisk => &mut self.pinned,
            Left::Unreadable => &mut self.unreadable,
            Left::Bytes(NotAgreed::Partly) => &mut self.partly,
            Left::Bytes(NotAgreed::Queued) => &mut self.queued,
            Left::Bytes(NotAgreed::Changed) => &mut self.unsent,
            Left::Bytes(NotAgreed::Unknown) => &mut self.unknown,
            Left::Bytes(NotAgreed::OwnPlacement) => &mut self.own_placement,
            Left::Bytes(NotAgreed::CheckFailed) => &mut self.check_failed,
            Left::OpenElsewhere => &mut self.open_elsewhere,
            Left::DehydrateFailed => &mut self.failed,
        };
        *count += 1;
    }
}

/// The reclaim of `candidates` (rows of `StateDb::unpinned_local_files_for_dehydration`, all of them or the ones a
/// selection names): the bytes freed and the files left here with their reasons, and the ids of the files that are
/// online only now. The ids of the files with nothing on disk are added to `nothing_here`. Every guard is here, once,
/// for every caller (also the downloaded limit, [`free_over_limit_now`]).
#[cfg(target_os = "windows")]
fn dehydrate_these(
    identity: &crate::identity::EngineIdentity,
    db: &crate::state_db::StateDb,
    sync_root: &std::path::Path,
    candidates: Vec<(String, String, i64)>,
    go_on: &dyn Fn() -> bool,
    nothing_here: &mut std::collections::HashSet<String>,
) -> (FreeUpSpaceResult, Vec<String>) {
    // Reclaim targets are the UNPINNED, LOCAL files — addressed by their
    // server-relative path, NOT by `cache_path`. On Windows CF the bytes live
    // inside the placeholder in the sync root, and `cache_path` records the
    // already-deleted `%TEMP%` decrypt path from the fetch callback, so it is
    // useless as a dehydration target. We reconstruct the real placeholder path
    // exactly as `windows_cf::populate_placeholders` does.
    let allowed_roots = free_up_space_allowed_roots(identity, sync_root);
    let mut bytes_freed: u64 = 0;
    let mut dehydrated_ids: Vec<String> = Vec::new();
    let mut not_freed: Vec<NotFreed> = Vec::new();
    let mut counts = LeftCounts::default();
    let total = candidates.len();
    let mut reached = 0usize;
    // One pass over the places: each folder on the way is read once.
    let mut places =
        crate::drive_v2::case_place::PlaceCheck::new(db, sync_root, crate::drive_v2::case_place::CaseRule::host());

    // Win-20c (way 2): a candidate of unknown content has no hash in its metadata to compare with, so it is
    // downloaded and hashed now, and only now that Free up space picked it: equal, it is recorded agreed and freed
    // below; different (or not decided), `local_bytes_agreed` keeps it local as before.
    crate::engine_bridge::syncflow::check_unknown_before_freeing_blocking(sync_root, &candidates, go_on);
    let finished = each_while(candidates, go_on, |(file_id, rel_path, _size_bytes)| {
        reached += 1;
        match dehydrate_one(db, &allowed_roots, &mut places, &file_id, &rel_path) {
            Ok(freed) => {
                bytes_freed = bytes_freed.saturating_add(freed);
                // Only NOW is this file genuinely cloud-only on disk — record
                // it so the DB flip below applies ONLY to files we actually
                // dehydrated. (`freed == 0` still means "successfully cloud-only
                // / already dehydrated", a valid end state.)
                dehydrated_ids.push(file_id);
            }
            Err(left) => {
                left.log(&file_id);
                counts.add(left);
                if matches!(left, Left::Missing) {
                    nothing_here.insert(file_id.clone());
                }
                if let Some(reason) = left.words() {
                    not_freed.push(NotFreed { file_id, reason });
                }
            }
        }
    });
    if !finished {
        tracing::info!(
            left = total - reached,
            "free_up_space: stopped before the last file (the session that asked is gone)"
        );
    }

    // Mark cloud_only ONLY for the files we actually dehydrated.
    if let Err(e) = db.mark_cloud_only_after_dehydrate(&dehydrated_ids) {
        tracing::warn!(error = %e, "free_up_space: could not mark dehydrated files cloud_only");
    }

    let LeftCounts {
        no_place,
        missing,
        outside_root,
        pinned,
        unreadable,
        partly,
        queued,
        unsent,
        unknown,
        own_placement,
        check_failed,
        open_elsewhere,
        failed,
    } = counts;
    tracing::info!(
        bytes_freed,
        freed = dehydrated_ids.len(),
        no_place,
        missing,
        outside_root,
        pinned,
        unreadable,
        partly,
        queued,
        unsent,
        unknown,
        own_placement,
        check_failed,
        open_elsewhere,
        failed,
        "free_up_space dehydrated unpinned placeholders"
    );
    (FreeUpSpaceResult { bytes_freed, not_freed }, dehydrated_ids)
}

/// One candidate of [`dehydrate_these`]: the bytes freed, or why it stays.
#[cfg(target_os = "windows")]
fn dehydrate_one(
    db: &crate::state_db::StateDb,
    allowed_roots: &[std::path::PathBuf],
    places: &mut crate::drive_v2::case_place::PlaceCheck<'_>,
    file_id: &str,
    rel_path: &str,
) -> Result<u64, Left> {
    // Task 2407 (core 2404): never another file this name reaches (an 8.3 short name; `canonicalize` below would
    // follow it to that file's long name), nor the entry of another row at this place (two server items with one
    // name, or one name but for case). A check that cannot finish keeps the file local.
    let local_path = crate::name_alias::reclaim_place_of(places, file_id, rel_path).ok_or(Left::NoPlace)?;
    // Path-safety: only dehydrate placeholders that actually resolve under an allowed engine root (the sync root).
    // A corrupt `path` row can never point us at a file outside the vault. A placeholder missing on disk has
    // nothing to reclaim: the row is left for the next reconcile to re-seed.
    let canonical = local_path.canonicalize().map_err(|_| Left::Missing)?;
    if !allowed_roots.iter().any(|root| canonical.starts_with(root)) {
        return Err(Left::OutsideRoot);
    }
    // Pin TOCTOU re-check: the list filtered on pin state when it was read, but the user could have PINNED this
    // file since. Re-read the row's effective pin state immediately before dehydrating and keep it if it is
    // pinned now. A read error here is non-fatal: the file's own attributes below and the post-dehydrate
    // predicate (`mark_cloud_only_after_dehydrate`) still guard it.
    if let Ok(Some(contract)) = db.get_file_contract_state(file_id)
        && contract.effective_pin_state() == crate::state_db::PinState::Pinned
    {
        return Err(Left::PinnedSince);
    }
    // Its content could not be fetched again: the version Beebeeb holds does not open with the keys here.
    if db.served_version_unreadable(file_id).unwrap_or(true) {
        return Err(Left::Bytes(crate::windows_cf::placeholders::NotAgreed::CheckFailed));
    }
    // Nor could that of a file the account's list does not name (`state_db/only_here.rs`): the copy here may be the last one.
    if db.stays_without_a_list(file_id).unwrap_or(true) {
        return Err(Left::Bytes(crate::windows_cf::placeholders::NotAgreed::CheckFailed));
    }
    // Task 2240 (spec D2, the lead's ruling on self-review #1): confirm before evict. A pin made in Explorer
    // reaches the DB only when the tick's folder listing shows it, and a listing can lag while another process
    // holds the file open, so the DB's "unpinned" may be stale. The file's own attributes decide: pinned on disk
    // (or unreadable) keeps it local, and its OS pin is never cleared below.
    let attrs = crate::windows_cf::placeholders::read_os_placeholder_state(&canonical).ok_or(Left::Unreadable)?;
    if crate::state_db::decode_os_state(attrs, crate::state_db::FileStatus::Local).1
        == Some(crate::state_db::PinState::Pinned)
    {
        return Err(Left::PinnedOnDisk);
    }
    // Task 1640: never free a file whose bytes are a change that is not sent (an edit, a queued upload) or are not
    // known to be the agreed content: they are the only copy.
    crate::windows_cf::placeholders::local_bytes_agreed(db, file_id, &canonical).map_err(Left::Bytes)?;
    // OS-level unpin BEFORE dehydrating. This file passed both pin checks above, so it is MEANT to be reclaimed —
    // but its placeholder may still carry a pin it inherits from a pinned folder, which the DB does not reflect.
    // `CfDehydratePlaceholder` fails with ERROR_CLOUD_FILE_PINNED on any OS-pinned placeholder, so we clear the OS
    // pin first (non-recursive — this is a single file). Best-effort: a failure here is logged (never the path) and
    // we still attempt the dehydrate, which simply no-ops/errors if the file was genuinely pinned.
    if let Err(error) = crate::windows_cf::placeholders::set_pin_state(&canonical, false, false) {
        tracing::warn!(file_id = %file_id, error = %error, "free_up_space: OS unpin before dehydrate failed; attempting dehydrate anyway");
    }
    // Task 2199 (dc-103b): read before the dehydrate, so a fetch recorded after it keeps its candidate.
    let seq_before = crate::engine_bridge::content_seq_for_wipe(db, file_id);
    match crate::windows_cf::placeholders::dehydrate_placeholder(&canonical) {
        Ok(freed) => {
            // Task 2199 (dc-103b; design 1640 "Not done" (a)): the dehydrate removed every byte (it reported bytes
            // freed and the platform now shows nothing on disk), so the record of what was fetched is wiped to
            // empty, unless a fetch was recorded since `seq_before`. The next range fetch then names one version
            // instead of mixing in versions whose bytes are gone.
            let nothing_left = freed > 0
                && matches!(
                    crate::windows_cf::placeholders::platform_view(&canonical),
                    crate::unknown_check::PlatformView::Placeholder {
                        on_disk: crate::unknown_check::OnDisk::Nothing,
                        ..
                    }
                );
            if let Some(seq_before) = seq_before.filter(|_| nothing_left)
                && let Err(error) = db.wipe_fetched_content_if_unchanged(file_id, seq_before)
            {
                tracing::warn!(file_id = %file_id, error = %error, "free_up_space: could not wipe the fetch record");
            }
            Ok(freed)
        }
        Err(error) if crate::windows_cf::placeholders::dehydrate_refused_in_use(&error) => Err(Left::OpenElsewhere),
        Err(error) => {
            // Leave the DB row `local` so the next sweep retries; never claim space we did not actually reclaim.
            // Zero-knowledge: log the file_id only.
            tracing::warn!(file_id = %file_id, error = %error, "free_up_space: CfDehydratePlaceholder failed; keeping file local");
            Err(Left::DehydrateFailed)
        }
    }
}

/// Win-16: how long after a file was opened the downloaded limit leaves it alone: its fetch may still be writing.
#[cfg(target_os = "windows")]
pub(crate) const LIMIT_SPARES_OPENED_SECS: i64 = 30;

/// Win-16 (old task 1651): the downloaded limit on Windows. The files over `max_unpinned_cache_bytes`, oldest opened
/// first ([`crate::state_db::StateDb::unpinned_local_files_over_limit`]), go through [`dehydrate_these`]: the bytes
/// really leave the disk, and every guard of Free up space holds (a kept file, an unsent change, a file open in
/// another program, a file of unknown content until its check says it is agreed). A file that could not go is passed
/// over for [`LIMIT_ASKS_AGAIN_AFTER`], and the next oldest are asked instead: the same few, tried on every tick, kept
/// the limit exceeded. When the files passed over are over the limit by themselves, nothing else is asked.
#[cfg(target_os = "windows")]
pub(crate) fn free_over_limit_now(
    identity: &crate::identity::EngineIdentity,
    db: &crate::state_db::StateDb,
    sync_root: &std::path::Path,
    max_unpinned_cache_bytes: i64,
    now: i64,
    go_on: &dyn Fn() -> bool,
) -> Result<(FreeUpSpaceResult, Vec<String>), String> {
    let mut passed_over: std::collections::HashMap<String, bool> = {
        let mut left = LIMIT_LEFT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        left.retain(|_, (at, _)| at.elapsed() < LIMIT_ASKS_AGAIN_AFTER);
        left.iter().map(|(file_id, (_, on_disk))| (file_id.clone(), *on_disk)).collect()
    };
    let mut result = FreeUpSpaceResult {
        bytes_freed: 0,
        not_freed: Vec::new(),
    };
    let mut freed = Vec::new();
    // Each round asks files this pass has not asked yet, so it ends.
    while go_on() {
        let over = db
            .unpinned_local_files_over_limit(
                max_unpinned_cache_bytes,
                now.saturating_sub(LIMIT_SPARES_OPENED_SECS),
                &passed_over,
            )
            .map_err(|e| format!("list the files over the limit: {e}"))?;
        if over.is_empty() {
            break;
        }
        let asked: Vec<String> = over.iter().map(|(file_id, ..)| file_id.clone()).collect();
        let mut nothing_here = std::collections::HashSet::new();
        let (round, gone) = dehydrate_these(identity, db, sync_root, over, go_on, &mut nothing_here);
        let on_disk = |file_id: &String| !nothing_here.contains(file_id);
        result.bytes_freed = result.bytes_freed.saturating_add(round.bytes_freed);
        result.not_freed.extend(round.not_freed);
        // A round that was stopped did not ask every one of them.
        if go_on() {
            let gone: std::collections::HashSet<&String> = gone.iter().collect();
            let at = std::time::Instant::now();
            LIMIT_LEFT.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend(
                asked
                    .iter()
                    .filter(|file_id| !gone.contains(file_id))
                    .map(|file_id| (file_id.clone(), (at, on_disk(file_id)))),
            );
        }
        passed_over.extend(asked.into_iter().map(|file_id| {
            let on_disk = on_disk(&file_id);
            (file_id, on_disk)
        }));
        freed.extend(gone);
    }
    Ok((result, freed))
}

/// How long a file the limit could not make online only is passed over.
#[cfg(target_os = "windows")]
const LIMIT_ASKS_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// The files the limit could not make online only, when it asked, and whether they have bytes on disk (ids only, in
/// memory).
#[cfg(target_os = "windows")]
static LIMIT_LEFT: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, bool)>>,
> = std::sync::LazyLock::new(Default::default);

/// One limit pass at a time ([`free_over_limit`]).
#[cfg(target_os = "windows")]
static LIMIT_PASS_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Win-16: [`free_over_limit_now`] on a thread of its own, outside the engine's runtime: the limit is asked right
/// after a fetch (inside it) and on every tick, and a reclaim blocks (it dehydrates, and checks files of unknown
/// content through the engine's runtime). While a pass runs, another ask does nothing. The pass stops when the
/// engine stops (a lock, a sign-out).
#[cfg(target_os = "windows")]
pub(crate) fn free_over_limit(
    identity: &'static crate::identity::EngineIdentity,
    db: std::sync::Arc<crate::state_db::StateDb>,
    max_unpinned_cache_bytes: i64,
) {
    use std::sync::atomic::Ordering;
    let Some(sync_root) = crate::windows_cf::sync_root() else {
        return;
    };
    if LIMIT_PASS_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("beebeeb-limit".into()).spawn(move || {
        let go_on = || crate::windows_cf::bridge().is_some();
        match free_over_limit_now(
            identity,
            &db,
            &sync_root,
            max_unpinned_cache_bytes,
            now_unix_seconds(),
            &go_on,
        ) {
            Ok((_, freed)) if !freed.is_empty() => {
                tracing::info!(evicted = freed.len(), "smart cache cleanup evicted unpinned files");
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "smart cache cleanup failed"),
        }
        LIMIT_PASS_RUNNING.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        LIMIT_PASS_RUNNING.store(false, Ordering::SeqCst);
        tracing::warn!("smart cache cleanup failed");
    }
}

fn now_unix_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

#[cfg(not(target_os = "windows"))]
mod unix;
#[cfg(not(target_os = "windows"))]
pub use unix::free_up_space_unix;
#[cfg(all(test, unix))]
pub(crate) use unix::{Seams, reclaim_unix};
#[cfg(all(test, unix))]
mod unix_tests;
#[cfg(all(test, target_os = "windows"))]
mod windows_tests;

#[cfg(test)]
mod selection_tests {
    //! P3-11 (review of #463): a file in error whose upload failed is answered as holding a change that is not sent,
    //! as the upload's failure leaves it (`engine_bridge/upload.rs`: the row in error, its op still queued, waiting or
    //! given up); a file in error whose download failed is still answered as in error. Every name is invented.
    use super::{Reclaimed, free_selection};
    use crate::state_db::{FileEntry, FileStatus, ItemKind, OperationKind, PendingOperation, StateDb};

    fn row(db: &StateDb, id: &str, path: &str, status: FileStatus) {
        row_of(db, id, path, status, ItemKind::File);
    }

    fn row_of(db: &StateDb, id: &str, path: &str, status: FileStatus, kind: ItemKind) {
        let entry = FileEntry {
            file_id: id.into(),
            path: path.into(),
            status,
            size_bytes: 10,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: kind,
        };
        db.upsert_file_with_contract(&entry, |contract| contract.item_kind = entry.item_kind.clone())
            .unwrap();
    }

    fn queued(db: &StateDb, op_id: &str, file_id: &str, kind: OperationKind, attempts: i64) {
        db.enqueue_operation(&PendingOperation {
            op_id: op_id.into(),
            kind,
            file_id: Some(file_id.into()),
            parent_id: None,
            target_path: Some(format!("/{file_id}.txt")),
            metadata_json: Some(r#"{"operation":"upload_version"}"#.into()),
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts,
            max_attempts: 5,
            next_retry_at: 0,
            last_error: None,
            backup_source_key: None,
            created_at: 100,
            updated_at: 100,
        })
        .unwrap();
    }

    #[test]
    fn a_file_in_error_whose_upload_failed_is_answered_as_not_sent() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        // The upload failed and waits for its next try.
        row(&db, "f-wait", "/wait.txt", FileStatus::Error);
        queued(&db, "op-wait", "f-wait", OperationKind::UploadVersion, 1);
        // The upload gave up (out of attempts): the change is still not sent.
        row(&db, "f-gave", "/gave.txt", FileStatus::Error);
        queued(&db, "op-gave", "f-gave", OperationKind::UploadVersion, 5);
        // The download failed: its op is a download, which is no change to send.
        row(&db, "f-down", "/down.txt", FileStatus::Error);
        queued(&db, "op-down", "f-down", OperationKind::HydrateFile, 5);
        // In error with nothing queued.
        row(&db, "f-err", "/err.txt", FileStatus::Error);
        let ids: Vec<String> = ["f-wait", "f-gave", "f-down", "f-err"].map(String::from).to_vec();
        let answer = free_selection(&db, &ids, Vec::new(), |_| {
            panic!("nothing in error is handed to the reclaim")
        });
        let told: Vec<(&str, Reclaimed)> = answer.iter().map(|a| (a.id.as_str(), a.what)).collect();
        assert_eq!(
            told,
            [
                ("f-wait", Reclaimed::Unsent),
                ("f-gave", Reclaimed::Unsent),
                ("f-down", Reclaimed::Error),
                ("f-err", Reclaimed::Error),
            ]
        );
        assert!(answer.iter().all(|a| !a.freed_some), "nothing was freed");
    }

    /// Frees `ids` of an account with two folders whose names begin the same, every path with `before` in front of it:
    /// the ids handed to the reclaim, sorted, and the answers.
    fn freed_of_two_folders(before: &str, ids: &[&str]) -> (Vec<String>, Vec<(String, Reclaimed, bool)>) {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        for (id, path) in [("d-trip", "Trip"), ("d-sub", "Trip/Sub"), ("d-trip2", "Trip 2")] {
            row_of(&db, id, &format!("{before}{path}"), FileStatus::Local, ItemKind::Folder);
        }
        let files = [
            ("f-a", "Trip/a.txt"),
            ("f-b", "Trip/b.txt"),
            ("f-c", "Trip/Sub/c.txt"),
            ("f-other", "Trip 2/d.txt"),
        ];
        let mut candidates = Vec::new();
        for (id, path) in files {
            let path = format!("{before}{path}");
            row(&db, id, &path, FileStatus::Local);
            candidates.push((id.to_string(), path, 10));
        }
        let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
        let mut handed = Vec::new();
        let answer = free_selection(&db, &ids, candidates, |wanted| {
            for (id, path, _) in wanted {
                row(&db, &id, &path, FileStatus::CloudOnly);
                handed.push(id);
            }
        });
        handed.sort();
        (handed, answer.into_iter().map(|a| (a.id, a.what, a.freed_some)).collect())
    }

    #[test]
    fn a_folder_hands_over_its_own_files_and_none_of_a_folder_whose_name_begins_the_same() {
        // A path is stored with or without a slash before it.
        for before in ["", "/"] {
            let (handed, told) = freed_of_two_folders(before, &["d-trip"]);
            assert_eq!(handed, ["f-a", "f-b", "f-c"], "before the path: {before:?}");
            assert_eq!(told, [("d-trip".to_string(), Reclaimed::Freed, true)]);
        }
    }

    #[test]
    fn a_folder_and_a_file_in_it_hand_each_file_over_once() {
        for before in ["", "/"] {
            let (handed, told) = freed_of_two_folders(before, &["d-trip", "f-a"]);
            assert_eq!(handed, ["f-a", "f-b", "f-c"], "before the path: {before:?}");
            assert_eq!(
                told,
                [
                    ("d-trip".to_string(), Reclaimed::Freed, true),
                    ("f-a".to_string(), Reclaimed::Freed, true),
                ]
            );
        }
    }
}
