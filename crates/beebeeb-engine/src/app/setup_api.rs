//! The first run on this computer, for a host without a UI toolkit (the native first-run steps): whether it is
//! still to do, marking it done, the sync folder a person chooses in it, and the one switch of its steps that
//! lives in the settings file (notifications), and the mark that Beebeeb said it doesn't open at login.
//!
//! "Still to do" is the settings file's `native_setup_done` (sync-start contract §5.1): [`decide_first_run`]
//! writes it once when the native app first opens on this computer (done for an install whose settings already
//! name a sync folder, so an upgrade from 0.8.x never sees the first run), `mark_first_run_done_for` writes it
//! when the person ends the first run.
//!
//! The sync folder: [`Engine::check_sync_folder`] is the rule before a start (`crate::sync_folder_rule`);
//! [`Engine::keep_sync_root`] writes the folder a start succeeded in to the settings, once, and only when they
//! name none, so a home folder that moves later cannot move the sync folder.
//!
//! The session-bound writes are for the session a person pressed under and no other: a session that moved on (a
//! lock, a sign-out, another sign-in) writes nothing. They are this computer's settings, not the account's: the
//! check is that the person who pressed is still the one signed in. Each BLOCKS (it reads or writes the settings
//! file, or asks the OS): a worker's, never the UI thread's. Must not: log a path.

use std::path::{Path, PathBuf};

use super::{CredentialStores, Engine, LocalState, LostFolderWord};
use crate::account::SessionGeneration;
use crate::config::DesktopConfig;
use crate::identity::EngineIdentity;
use crate::sync_folder_rule::{self, Facts, OnDisk, Owner, SyncFolderRefused};
use crate::sync_root_owner::{self, Registration};

#[cfg(test)]
#[path = "setup_api_tests.rs"]
mod tests;

/// Why a first-run read or write did not happen. Nothing was written in either case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupRefused {
    /// The session of the press is not the one in memory any more (or a session change is under way).
    SessionMoved,
    /// The settings file could not be read or written.
    Settings,
}

impl SetupRefused {
    /// The refusal's name, for a log line.
    // words for the log
    pub fn kind(self) -> &'static str {
        match self {
            Self::SessionMoved => "session_moved",
            Self::Settings => "settings",
        }
    }
}

impl<C: CredentialStores> Engine<C> {
    /// Whether this computer still has its first run to do. A settings file that cannot be read is an error, never
    /// a "yes": a first run is not shown to a person because a file did not read.
    pub fn first_run_due(&self) -> Result<bool, SetupRefused> {
        DesktopConfig::load_for(self.identity)
            .map(|config| config.native_setup_done != Some(true))
            .map_err(|_| SetupRefused::Settings)
    }

    /// WRITES the settings file: the first run on this computer is done, and nothing else. `session` is
    /// [`Engine::session_turn`] as the host read it AT THE PRESS.
    pub fn mark_first_run_done_for(&self, session: SessionGeneration) -> Result<(), SetupRefused> {
        self.setup_write(session, |config| {
            let changed = config.native_setup_done != Some(true);
            config.native_setup_done = Some(true);
            changed
        })
    }

    /// Whether nothing is to be said about a Beebeeb that doesn't open at login: it was said here or chosen here, or
    /// this computer's first run, which asks it, is still to do. Settings that cannot be read: nothing is said.
    pub fn start_off_told(&self) -> bool {
        DesktopConfig::load_for(self.identity).map_or(true, |config| {
            config.native_setup_done != Some(true) || config.start_at_login_told
        })
    }

    /// WRITES the settings file: it was said, or chosen. A mark of this computer, not of an account: no session is
    /// asked.
    pub fn tell_start_off(&self) -> Result<(), SetupRefused> {
        DesktopConfig::update_for(self.identity, |config| {
            let changed = !config.start_at_login_told;
            config.start_at_login_told = true;
            (changed, ())
        })
        .map_err(|_| SetupRefused::Settings)
    }

    /// The sync folder the settings name, if they name one. `Err`: the settings could not be read.
    pub fn settings_sync_root(&self) -> Result<Option<PathBuf>, SetupRefused> {
        DesktopConfig::load_for(self.identity)
            .map(|config| config.sync_root)
            .map_err(|_| SetupRefused::Settings)
    }

    /// The folder a first run suggests: the identity's sync folder in the home folder.
    pub fn sync_root_suggestion(&self) -> PathBuf {
        crate::config::default_sync_root_suggestion(self.identity)
    }

    /// WRITES the settings file: `folder` is the sync folder from now on, only when the settings name none (the
    /// first start that worked decides; no later start moves it). `Ok(true)`: it was written.
    pub fn keep_sync_root(&self, folder: &Path) -> Result<bool, SetupRefused> {
        DesktopConfig::update_for(self.identity, |config| {
            let free = config.sync_root.is_none();
            if free {
                config.sync_root = Some(folder.to_path_buf());
            }
            (free, free)
        })
        .map_err(|_| SetupRefused::Settings)
    }

    /// Whether `folder` may be the sync folder (`crate::sync_folder_rule`): asked before the first start, for the
    /// folder a person chose. Reads the disk and asks the OS; creates, registers and writes nothing.
    pub fn check_sync_folder(&self, folder: &Path) -> Result<(), SyncFolderRefused> {
        self.check_sync_folder_among(folder, &self.places())
    }

    /// The places the rule keeps a sync folder out of, as this computer names them (not yet resolved).
    pub(crate) fn places(&self) -> Places {
        let settings = DesktopConfig::path_for(self.identity)
            .ok()
            .and_then(|file| file.parent().map(Path::to_path_buf));
        Places {
            home: dirs::home_dir(),
            system: system_folders().into_iter().map(PathBuf::from).collect(),
            own: [Some(self.config.state_dir.clone()), settings]
                .into_iter()
                .flatten()
                .collect(),
            other_builds: vec![crate::config::default_sync_root_suggestion(self.identity.other_build())],
        }
    }

    /// [`Engine::check_sync_folder`] against `places`. The text the person gave is read first; then the rule is
    /// asked with the FINAL path of the folder and of every place (links, junctions and short names resolved).
    pub(crate) fn check_sync_folder_among(&self, folder: &Path, places: &Places) -> Result<(), SyncFolderRefused> {
        let Some(given) = folder.to_str() else {
            return Err(SyncFolderRefused::NotAFullPath);
        };
        let resolved = final_path(folder);
        let resolved_text = match &resolved {
            Some(path) => match path.to_str() {
                Some(text) => Some(text),
                None => return Err(SyncFolderRefused::NotAFullPath),
            },
            None => None,
        };
        let facts = self.sync_folder_facts(folder, resolved.as_deref(), places);
        match sync_folder_rule::refusal_resolved(given, resolved_text, &facts) {
            Some(refused) => {
                tracing::warn!(kind = refused.kind(), "a folder was refused as the sync folder");
                Err(refused)
            }
            None => Ok(()),
        }
    }

    /// What the OS says about `folder` and this computer, for the rule. Places are read by their final path; a
    /// place that cannot be resolved still protects by its own text.
    fn sync_folder_facts(&self, folder: &Path, resolved: Option<&Path>, places: &Places) -> Facts {
        let resolved_text = |path: &PathBuf| final_path(path).as_deref().unwrap_or(path).to_str().map(str::to_string);
        let on_disk = match std::fs::symlink_metadata(folder) {
            Ok(found) if found.file_type().is_dir() => OnDisk::Folder,
            Ok(_) => OnDisk::NotAFolder,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => OnDisk::Missing,
            Err(_) => OnDisk::Unreadable,
        };
        // The owner check is the start's own (`sync_root_owner`): this app's provider, or nobody, is free.
        let registered = sync_root_owner::registered(folder);
        let owner = match (
            &registered,
            sync_root_owner::refusal(self.identity, &registered, folder),
        ) {
            (_, None) => Owner::Free,
            (Registration::Unreadable, Some(_)) => Owner::Unreadable,
            (_, Some(_)) => Owner::Another,
        };
        Facts {
            windows: cfg!(target_os = "windows"),
            home: places.home.as_ref().and_then(resolved_text),
            system: places.system.iter().filter_map(resolved_text).collect(),
            own: places.own.iter().filter_map(resolved_text).collect(),
            other_builds: places.other_builds.iter().filter_map(resolved_text).collect(),
            remote_drive: on_a_network_drive(folder) || resolved.is_some_and(on_a_network_drive),
            on_disk,
            owner,
        }
    }

    /// WRITES the settings file: whether this computer shows Beebeeb's notifications at all (`notify_allow`, the
    /// switch Settings › Notifications reads). `session` as for [`Engine::mark_first_run_done_for`].
    pub fn set_notifications_allowed_for(&self, session: SessionGeneration, on: bool) -> Result<(), SetupRefused> {
        self.setup_write(session, |config| {
            let changed = config.notify_allow != on;
            config.notify_allow = on;
            changed
        })
    }

    /// The one path of this file's writes: only while the session in memory is still `session`, asked with no
    /// session change half done; then the settings file, under its own lock.
    fn setup_write(
        &self,
        session: SessionGeneration,
        change: impl FnOnce(&mut DesktopConfig) -> bool,
    ) -> Result<(), SetupRefused> {
        self.acct
            .while_session_is(&self.writes, session, |_| ())
            .ok_or(SetupRefused::SessionMoved)?;
        DesktopConfig::update_for(self.identity, |config| (change(config), ())).map_err(|_| SetupRefused::Settings)
    }
}

/// Why [`Engine::release_lost_sync_folder`] released nothing. Nothing was changed in any case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LostFolderRefused {
    /// The settings name no sync folder, or the folder is there: there is nothing lost to let go of.
    NotLost,
    /// Sync is running: its folder is not let go of under it.
    Running,
    /// The settings, or the local data, could not be read or written.
    Failed,
    /// M11: changes that were never sent could not be copied to a safe place, so the folder's record stays.
    NotKept,
}

impl LostFolderRefused {
    /// The refusal's name, for a log line.
    // words for the log
    pub fn kind(self) -> &'static str {
        match self {
            Self::NotLost => "not_lost",
            Self::Running => "running",
            Self::Failed => "failed",
            Self::NotKept => "not_kept",
        }
    }
}

impl<C: CredentialStores> Engine<C> {
    /// win-35: the way out of "The sync folder is gone". Only while the folder the settings name is really not on
    /// this PC, and no sync runs: this computer's record of that folder is let go of, so the first-run folder step
    /// asks for a folder again (a new one at the old path, or another). The local list (`state.db`, with its `-wal`
    /// and `-shm`) is MOVED aside, never deleted, and the check of the files on disk against Beebeeb's is owed
    /// (as after a rebuilt list), so the new folder fills from the server and the empty folder is never read as
    /// "the person deleted everything". First the changes in it that were never sent are kept in a visible folder
    /// (M11, `lost_folder_keep`; [`Engine::lost_folder_word`] says how many and where). Nothing is sent to Beebeeb, nothing is deleted there or here. WRITES the
    /// settings (`sync_root` empty; with `reopen_setup`, the first run due again). BLOCKS (the disk, the start's turn): a worker's.
    pub fn release_lost_sync_folder(&self, reopen_setup: bool) -> Result<(), LostFolderRefused> {
        let root = match self.settings_sync_root() {
            Ok(Some(root)) => root,
            Ok(None) => return Err(LostFolderRefused::NotLost),
            Err(_) => return Err(LostFolderRefused::Failed),
        };
        match std::fs::symlink_metadata(&root) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => return Err(LostFolderRefused::NotLost),
            Err(_) => return Err(LostFolderRefused::Failed),
        }
        self.runtime.block_on(async {
            let _step = self.transition.lock().await;
            let slot = self.acct.engine.lock().await;
            if slot.as_ref().is_some_and(|runner| runner.is_running()) {
                return Err(LostFolderRefused::Running);
            }
            // S13: an older version's folder backups get their owner from this list while it still says whose it is;
            // the next start's fresh list cannot tell. Best effort: what is not settled here goes off there. The list is
            // closed again before it is moved.
            if crate::state_paths::state_db_path_from_state_dir(&self.config.state_dir).exists()
                && let Ok(session) = self.session_identity()
            {
                let settled = LocalState::for_engine_start(&self.config.state_dir, &root)
                    .is_ok_and(|data| self.settle_older_backup_settings(&data, &session).is_ok());
                if !settled {
                    tracing::warn!("lost folder: an older version's backup switches were not settled");
                }
            }
            self.forget_kept_read_handles();
            self.forget_lost_folder_word();
            let aside = crate::moved_aside::MovedAside {
                path: crate::moved_aside::unused_path(&self.config.state_dir, crate::moved_aside::Why::LostFolder)
                    .map_err(|_| LostFolderRefused::Failed)?,
                why: crate::moved_aside::Why::LostFolder,
            };
            let keeping = self
                .keep_a_lost_folders_changes(&root, &aside.sealed_folder())
                .map_err(|why| {
                    tracing::warn!(why, "lost folder: its changes were not kept; nothing was changed");
                    self.set_lost_folder_word(Some(LostFolderWord::NotKept));
                    LostFolderRefused::NotKept
                })?;
            // Whose they are: only the list says so, and it goes aside now.
            let whose = Some(crate::state_paths::state_db_path_from_state_dir(&self.config.state_dir))
                .filter(|path| path.exists())
                .and_then(|path| crate::state_db::StateDb::open(&path).ok()?.owner().ok()?);
            if let Err(error) = move_state_db_aside(&self.config.state_dir, &aside.path) {
                tracing::warn!(error, "the local list of the lost folder was not moved aside");
                keeping.undo();
                return Err(LostFolderRefused::Failed);
            }
            let kept = keeping.kept.clone();
            tracing::info!(
                files = kept.files,
                others = kept.others,
                sealed = kept.sealed,
                damaged = kept.damaged,
                "lost folder: its unsent changes were kept"
            );
            let kept_in = kept.folder.as_ref().map(|folder| folder.to_string_lossy().into_owned());
            let untold = (kept.files + kept.others + kept.sealed + kept.damaged > 0).then(|| kept.to_note());
            if untold.is_some() {
                self.set_lost_folder_word(Some(LostFolderWord::Kept(kept)));
            }
            let saved = DesktopConfig::update_for(self.identity, |config| {
                config.sync_root = None;
                if let Some(folder) = kept_in {
                    config.note_kept_unsent(whose.as_ref(), folder);
                }
                if untold.is_some() {
                    config.kept_unsent_untold = untold;
                }
                if reopen_setup {
                    config.native_setup_done = Some(false);
                }
                (true, ())
            });
            // Only once what was kept is saved to be told. While it is not, or after a stop in between, the staged copies
            // are there for a later start, which keeps them once more and tells it (`moved_aside_settle`).
            if saved.is_ok() {
                self.drop_kept_staged_copies(&keeping);
            }
            saved.map_err(|_| LostFolderRefused::Failed)
        })
    }
}

/// Moves `state.db`, with its `-wal` and `-shm`, to `aside` (never deletes), and owes the check of the files on disk. No
/// `state.db`: nothing to move. When it goes: `app::moved_aside_settle`.
fn move_state_db_aside(state_dir: &Path, aside: &Path) -> Result<(), String> {
    if !crate::state_paths::state_db_path_from_state_dir(state_dir).exists() {
        return Ok(());
    }
    crate::moved_aside::move_state_db(state_dir, aside)
}

/// The places a sync folder must stay out of, as paths (the rule reads their final form). A test passes its own.
#[derive(Debug, Clone, Default)]
pub(crate) struct Places {
    pub home: Option<PathBuf>,
    pub system: Vec<PathBuf>,
    pub own: Vec<PathBuf>,
    pub other_builds: Vec<PathBuf>,
}

/// The folder `path` really is: links, junctions and (Windows) short names resolved. A path that is not there yet
/// is resolved from the deepest folder that is, and the names below it are joined back on. `None`: it could not be
/// resolved (never read as "free").
fn final_path(path: &Path) -> Option<PathBuf> {
    let mut taken = Vec::new();
    let mut here = path.to_path_buf();
    loop {
        match std::fs::canonicalize(&here) {
            Ok(mut found) => {
                found.extend(taken.iter().rev());
                return Some(found);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                taken.push(here.file_name()?.to_owned());
                here = here.parent()?.to_path_buf();
            }
            Err(_) => return None,
        }
    }
}

/// WRITES the settings file, once per computer: decide whether the native app's first run is still to do here
/// (contract §5.1). Called by the native app's `open()` before anything else writes. Settings that already say
/// are left as they are; settings that name a sync folder are an install that was set up before (0.8.x): done;
/// any other: to do. `Ok(true)`: the first run is to do.
pub fn decide_first_run(identity: &'static EngineIdentity) -> Result<bool, String> {
    DesktopConfig::update_for(identity, |config| {
        let undecided = config.native_setup_done.is_none();
        if undecided {
            config.native_setup_done = Some(config.sync_root.is_some());
        }
        (undecided, config.native_setup_done != Some(true))
    })
}

/// The folders this computer names as the system's own (Windows' environment), beside the ones the rule knows.
fn system_folders() -> Vec<String> {
    if !cfg!(target_os = "windows") {
        return Vec::new();
    }
    [
        "SystemRoot",
        "windir",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "ProgramData",
    ]
    .into_iter()
    .filter_map(|name| std::env::var(name).ok())
    .filter(|folder| !folder.is_empty())
    .collect()
}

/// Whether `folder`'s drive is a network drive. A mapped drive reads like any drive letter: only Windows knows.
#[cfg(target_os = "windows")]
fn on_a_network_drive(folder: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};
    /// `DRIVE_REMOTE` of `GetDriveTypeW`.
    const DRIVE_REMOTE: u32 = 4;
    let Some(Component::Prefix(prefix)) = folder.components().next() else {
        return false;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        // A share is refused by its text; a device path is not a full path.
        return false;
    };
    let root: Vec<u16> = std::ffi::OsStr::new(&format!("{}:\\", letter as char))
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `root` is a NUL-terminated UTF-16 string that outlives the call; the call only reads it.
    let kind = unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(windows::core::PCWSTR(root.as_ptr())) };
    kind == DRIVE_REMOTE
}

#[cfg(not(target_os = "windows"))]
fn on_a_network_drive(_folder: &Path) -> bool {
    false
}
