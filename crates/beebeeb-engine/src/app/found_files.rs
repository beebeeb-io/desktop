//! S14: files a new install finds in its sync folder. An install that never had an account's list (no `state.db`, or
//! one no list was ever read into) cannot say whose the files in the folder are, or whether they are on the server
//! already. Sent as new they would go silently into the account that signs in: a folder left by an earlier install, or
//! a person's own Documents chosen in the first run. So the start is refused before anything is recorded, registered
//! or queued ([`super::SyncStartRefused::FilesFoundInFolder`]), and the person answers:
//!
//! - "Keep them aside" ([`Engine::keep_aside_and_switch`]): what was made here moves into a new, dated folder in
//!   `Beebeeb - not uploaded` beside the sync folder, and sync starts. Someone who wants the files in the account
//!   moves them back once sync is up to date: that is a new save like any other.
//! - "Choose another folder" ([`Engine::let_go_of_folder_with_found_files`]).
//!
//! What counts is an ordinary file the scan would send as new (`SyncRootPort::made_here`). A Cloud Files placeholder,
//! a link, and the files a system or an app leaves (`desktop.ini`, `Thumbs.db`, `.DS_Store`, lock and temporary files)
//! are no question and stay where they are. Folders with no file in them hold nothing of a person's to keep (as in
//! `account_switch`), so they alone are no question either; they go along when files are kept aside. The look stops at
//! the first file that counts.
//!
//! The move is by rename, one item at a time and never over a name, so each file is in exactly one of the two places
//! whenever the app or the PC stops: the next start finds what is left, asks again, and moves the rest into a new
//! folder. Only a file on another volume than the folder beside it is copied, compared and then removed.
//!
//! Not asked: a database rebuilt after a corrupt or a lost one (`RebuiltCheck`): files there may be work that was
//! never sent, and the check after the rebuild deals with them where they are. Nor an account that started here
//! before: the folder was clean then, and what is in it now was put there since.
//!
//! Must not: run on a UI thread, log a name or a path, move a placeholder.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::account_switch::{copy_new, discard_offered_on_this_os, same_bytes};
use super::setup_api::SetupRefused;
use super::{CredentialStores, Engine, LocalState, SyncStartRefused};
use crate::account_binding::{DiscardRefused, Identity, same_account};
use crate::config::DesktopConfig;
use crate::local_state::RebuiltCheck;
use crate::sign_out::kept_names::BESIDE_FOLDER_NAME;
use crate::state_db::StateDb;
use crate::sync_root_port::SyncRootPort;

impl<C: CredentialStores> Engine<C> {
    /// Step 7's part, before the binding: refuses when a new install's folder already holds files. An OS that cannot
    /// say what was made here (`SyncRootPort::made_here`) never asks, so nothing is read there.
    pub(super) fn refuse_found_files(
        &self,
        data: &LocalState,
        session: &Identity,
        sync_root: &Path,
        port: &dyn SyncRootPort,
    ) -> Result<(), SyncStartRefused> {
        if !discard_offered_on_this_os() {
            return Ok(());
        }
        if !self
            .never_had_a_list(&data.db, session, sync_root)
            .map_err(|_| SyncStartRefused::Other)?
        {
            return Ok(());
        }
        match a_file_made_here(sync_root, port) {
            Ok(false) => Ok(()),
            Ok(true) => {
                tracing::warn!("sync start: a new install found files in the sync folder; the person is asked");
                Err(SyncStartRefused::FilesFoundInFolder)
            }
            Err(_) => Err(SyncStartRefused::Other),
        }
    }

    /// Whether `db` never held an account's list and no rebuild explains that. An owner alone, the session's own, says
    /// a start got past the question already (its first list has not landed yet), but only for the folder the settings
    /// name: they name one once a start in it worked. A start that failed after the owner was recorded (Windows refused
    /// the folder) says nothing about the folder chosen next.
    fn never_had_a_list(&self, db: &StateDb, session: &Identity, sync_root: &Path) -> rusqlite::Result<bool> {
        // The owner first: every later start ends here, with no table counted.
        let past_it = db.owner()?.is_some_and(|owner| same_account(&owner, session) == Some(true))
            && matches!(self.settings_sync_root(), Ok(Some(named)) if named == sync_root);
        if past_it || db.has_account_data()? {
            return Ok(false);
        }
        Ok(!matches!(RebuiltCheck::read(&self.config.state_dir), Ok(Some(_))))
    }

    /// "Keep them aside" for found files: `None` when this is no such case (the caller goes on with another
    /// account's files). `Some`: the folder they are in now, and how many items moved. Items that could not be moved
    /// stay in the sync folder, and the start that follows asks about them again.
    pub(super) fn keep_found_files_aside(
        &self,
        sync_root: &Path,
        port: &dyn SyncRootPort,
    ) -> Result<Option<(PathBuf, usize)>, DiscardRefused> {
        self.runtime.block_on(async {
            let _step = self.transition.lock().await;
            let slot = self.acct.engine.lock().await;
            if slot.as_ref().is_some_and(|runner| runner.is_running()) {
                return Err(DiscardRefused::SyncRunning);
            }
            let Ok((_keys, session)) = crate::signin::start::keys_for_engine_start(&self.acct) else {
                return Ok(None);
            };
            let session = self.with_recorded_user_id(session);
            let path = crate::state_paths::state_db_path_from_state_dir(&self.config.state_dir);
            // The refused start made the database; without one nothing was asked.
            if !path.exists() {
                return Ok(None);
            }
            let db = StateDb::open(&path).map_err(|_| DiscardRefused::Unreadable)?;
            if !self
                .never_had_a_list(&db, &session, sync_root)
                .map_err(|_| DiscardRefused::Unreadable)?
                || !a_file_made_here(sync_root, port).map_err(|_| DiscardRefused::Unreadable)?
            {
                return Ok(None);
            }
            // As the start: another live engine, or another provider's folder, and nothing is touched.
            if port.engine_lock_held(&self.config.state_dir) {
                return Err(DiscardRefused::SyncRunning);
            }
            if crate::sync_root_owner::refusal(self.identity, &port.registration(sync_root), sync_root).is_some() {
                return Err(DiscardRefused::Unreadable);
            }
            if holds_a_known_folder(sync_root) {
                tracing::warn!("keep aside: a folder of the system is in the sync folder; nothing was moved");
                return Err(DiscardRefused::KeepFailed);
            }
            let (kept_in, moved, stays) = move_aside(sync_root, port).map_err(|_| {
                tracing::warn!("keep aside: the folder beside the sync folder could not be made; nothing was moved");
                DiscardRefused::KeepFailed
            })?;
            tracing::info!(moved, stays, "keep aside: found files are beside the sync folder");
            if moved == 0 {
                return Err(DiscardRefused::KeepFailed);
            }
            Ok(Some((kept_in, moved)))
        })
    }

    /// "Choose another folder" for found files: this computer's settings name no sync folder any more and the first
    /// run is due again, so its folder step asks. Nothing in the folder is touched. `Ok(false)`: this PC has an
    /// account's data for its folder, or sync runs, and nothing was changed. BLOCKS: a worker's.
    pub fn let_go_of_folder_with_found_files(&self) -> Result<bool, SetupRefused> {
        self.runtime.block_on(async {
            let _step = self.transition.lock().await;
            let slot = self.acct.engine.lock().await;
            if slot.as_ref().is_some_and(|runner| runner.is_running()) {
                return Ok(false);
            }
            let path = crate::state_paths::state_db_path_from_state_dir(&self.config.state_dir);
            if path.exists() {
                let held = StateDb::open(&path).and_then(|db| db.has_account_data());
                if held.map_err(|_| SetupRefused::Settings)? {
                    return Ok(false);
                }
            }
            DesktopConfig::update_for(self.identity, |config| {
                config.sync_root = None;
                config.native_setup_done = Some(false);
                (true, true)
            })
            .map_err(|_| SetupRefused::Settings)
        })
    }
}

/// What the look and the move leave alone wherever they are met: the engine's own files, and the files a system or an
/// app leaves behind (never sent either; a folder of such a name is read like any other, as the scan does).
fn left_alone(sync_root: &Path, entry: &std::fs::DirEntry) -> bool {
    crate::engine_bridge::path_is_engine_internal(sync_root, &entry.path())
        || (crate::engine_bridge::is_ignored_finder_name(&entry.file_name().to_string_lossy())
            && !entry.file_type().is_ok_and(|kind| kind.is_dir()))
}

/// Whether the folder holds one file that would be sent as new. Only reads, and stops at the first. A folder that is
/// not there holds nothing; one below that cannot be listed holds nothing the scan could send.
fn a_file_made_here(sync_root: &Path, port: &dyn SyncRootPort) -> std::io::Result<bool> {
    let mut folders = vec![sync_root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) if folder == sync_root => return Err(error),
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if left_alone(sync_root, &entry) {
                continue;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => folders.push(path),
                Ok(kind) if kind.is_file() && port.made_here(&path) => return Ok(true),
                _ => (),
            }
        }
    }
    Ok(false)
}

/// Whether one of the person's own system folders (Desktop, Documents, …) is inside the sync folder: moving it would
/// leave Windows without it.
fn holds_a_known_folder(sync_root: &Path) -> bool {
    #[cfg(target_os = "windows")]
    {
        let root = sync_root.to_string_lossy().to_lowercase();
        let root = root.trim_end_matches('\\');
        crate::known_folder::KNOWN_FOLDERS
            .iter()
            .filter_map(|folder| crate::known_folder::resolve_known_folder_current(folder.key))
            .any(|at| {
                let at = at.to_string_lossy().to_lowercase();
                at.strip_prefix(root).is_some_and(|rest| rest.starts_with('\\') && rest.len() > 1)
            })
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = sync_root;
        false
    }
}

/// A new folder for today in `Beebeeb - not uploaded` in `beside` (`2026-12-22 (2)` when taken: never into a folder
/// that is there).
pub(super) fn new_kept_folder(beside: &Path) -> std::io::Result<PathBuf> {
    let all = beside.join(BESIDE_FOLDER_NAME);
    std::fs::create_dir_all(&all)?;
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let mut n = 1;
    loop {
        let folder = all.join(if n == 1 { today.clone() } else { format!("{today} ({n})") });
        match std::fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && n < 10_000 => n += 1,
            Err(error) => return Err(error),
        }
    }
}

/// [`new_kept_folder`] taken away again, with the folder it is in, as far as they are empty.
fn drop_empty_kept_folder(folder: &Path) {
    if std::fs::remove_dir(folder).is_ok()
        && let Some(all) = folder.parent()
    {
        let _ = std::fs::remove_dir(all);
    }
}

/// Moves what was made here out of the sync folder: the folder it is in now, the items moved (a folder that went
/// whole counts once) and the files that stay because they could not be moved.
fn move_aside(sync_root: &Path, port: &dyn SyncRootPort) -> std::io::Result<(PathBuf, usize, usize)> {
    let beside = sync_root.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    let aside = new_kept_folder(beside)?;
    let mut mover = Mover { sync_root, port, in_pieces: HashSet::new(), moved: 0, stays: 0 };
    mover.goes_whole(sync_root);
    mover.move_items(sync_root, &aside);
    drop_empty_kept_folder(&aside);
    Ok((aside, mover.moved, mover.stays))
}

struct Mover<'a> {
    sync_root: &'a Path,
    port: &'a dyn SyncRootPort,
    /// The folders that hold a placeholder somewhere, or are one: what was made here leaves them item by item.
    in_pieces: HashSet<PathBuf>,
    moved: usize,
    stays: usize,
}

impl Mover<'_> {
    /// Whether `folder` can be renamed as one item; every folder below it that cannot is noted.
    fn goes_whole(&mut self, folder: &Path) -> bool {
        let mut whole = folder != self.sync_root && self.port.made_here(folder);
        match std::fs::read_dir(folder) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    match entry.file_type() {
                        Ok(kind) if kind.is_dir() => whole &= self.goes_whole(&entry.path()),
                        Ok(kind) if kind.is_file() => whole &= self.port.made_here(&entry.path()),
                        Ok(_) => (),
                        Err(_) => whole = false,
                    }
                }
            }
            Err(_) => whole = false,
        }
        if !whole {
            self.in_pieces.insert(folder.to_path_buf());
        }
        whole
    }

    /// The items of `from` that were made here, into `to` (made when the first one needs it).
    fn move_items(&mut self, from: &Path, to: &Path) {
        let Ok(entries) = std::fs::read_dir(from) else {
            self.stays += 1;
            return;
        };
        // Listed first: the folder changes under the walk.
        let entries: Vec<std::fs::DirEntry> = entries.flatten().collect();
        for entry in entries {
            let (path, target) = (entry.path(), to.join(entry.file_name()));
            if left_alone(self.sync_root, &entry) {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                self.stays += 1;
                continue;
            };
            let made_here = self.port.made_here(&path);
            if kind.is_dir() {
                if made_here && !self.in_pieces.contains(&path) && renamed(&path, &target).is_ok() {
                    self.moved += 1;
                    continue;
                }
                // Not as one item (a placeholder in it, a file in use, another volume): what is in it, one by one.
                // A folder made here goes along by name, and is taken away only when that emptied it.
                let named = made_here && std::fs::create_dir_all(&target).is_ok();
                self.move_items(&path, &target);
                // While the folder stays, its new one goes again when nothing moved into it.
                if !(named && std::fs::remove_dir(&path).is_ok()) {
                    let _ = std::fs::remove_dir(&target);
                }
            } else if made_here {
                let gone = match renamed(&path, &target) {
                    Ok(()) => true,
                    Err(error) => error.kind() == std::io::ErrorKind::CrossesDevices && copied_out(&path, to),
                };
                if gone {
                    self.moved += 1;
                } else {
                    self.stays += 1;
                }
            }
        }
    }
}

/// `from` renamed to `to`, whose folder is made when it is not there; never over a name, never a copy.
fn renamed(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(folder) = to.parent() {
        std::fs::create_dir_all(folder)?;
    }
    #[cfg(target_os = "windows")]
    {
        crate::engine_bridge::move_no_replace(from, to)
    }
    #[cfg(not(target_os = "windows"))]
    {
        if std::fs::symlink_metadata(to).is_ok() {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        std::fs::rename(from, to)
    }
}

/// A file whose folder beside is on another volume: copied, flushed, compared, and only then removed. A copy whose
/// original stays is taken away again.
fn copied_out(from: &Path, folder: &Path) -> bool {
    let Some(name) = from.file_name().map(|name| name.to_string_lossy().into_owned()) else {
        return false;
    };
    let Ok(copy) = copy_new(from, folder, &name) else {
        return false;
    };
    if same_bytes(from, &copy).unwrap_or(false) && std::fs::remove_file(from).is_ok() {
        return true;
    }
    let _ = std::fs::remove_file(&copy);
    false
}
