//! Backups as a shell reaches them (LD-0113): what the Backups section reads about THIS computer's backup, and the
//! switch of one known folder. Additive: it composes the engine's own parts (`backup::kfm`, `backup::stop`,
//! `backup_protect`, the settings file and the state database's backup rows); nothing here changes how a backup
//! pass runs.
//!
//! The local state is reached only through the account-bound handle (task 2488): a state that is not the signed-in
//! account's is never read or changed, and the settings file is not written for it either. A computer where nothing
//! has synced yet has no state database: the folders are still read from the settings file (they are this
//! computer's), there is no Backups root yet, and a switch writes the settings file alone, as the 0.8 app does.
//!
//! The folders a person chose beside the six (DW-0737 "chosen by you") are rows too, after the six: added and removed
//! in `app/bindings/backup_folders.rs`, switched like a known folder ("Back up again" after a stop).
//!
//! What waits and what could not be backed up ([`Engine::backups_uploads`]) is a read of its own, counts from two
//! small indexes and no disk: a page may ask it every few seconds while files wait.
//!
//! Not here (no engine function for them yet): other devices' backups and the running pass's progress.
//!
//! Must not: log a folder's path or a name; walk a folder on the caller's thread for the switch; hold the state
//! database while a folder is counted.

use std::collections::BTreeMap;
use std::path::Path;

use super::{CredentialStores, Engine, LocalStateRefused};
use crate::app::bindings::backup_folders::{owner_tag, record_the_askers_id, switch_on_refusal};
use crate::backup::kfm::{self, KnownFolderPaths, SourceResolution};
use crate::backup::sources::ChosenFolder;
use crate::config::{DesktopConfig, KnownFolderSource};
use crate::known_folder::{KNOWN_FOLDERS, known_folder_by_key};
use crate::state_db::StateDb;

/// The account's Backups root and this computer's folder inside it, as the backup layout resolved them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupsRootRow {
    pub root_id: String,
    /// This computer's folder name (core's `find_device_folder`, e.g. `Laptop (a3f2)` after a collision).
    pub device_folder: String,
}

/// Where one known folder's backup stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderState {
    /// Switched off by the person (or never on).
    Off,
    /// On, and read from where it is.
    On,
    /// On, but OneDrive moved it and the person has not said which folder to back up: not backed up until then.
    Waiting,
    /// Turned off by the backup itself (its folder was removed or deleted elsewhere), with "Back up again".
    Stopped,
    /// This computer has no such folder.
    Unavailable,
}

/// One of Windows' six known folders, or a folder the person chose (its key `custom:<name>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFolderRow {
    /// The settings file's key (`documents`, `custom:Projects`): a catalog id or core's custom key, never a path.
    pub key: String,
    pub name: String,
    /// In the backup set (`known_folder_backup`).
    pub on: bool,
    pub state: FolderState,
    /// A bounded count of its files, when it is read from its default location (never inside OneDrive's folder:
    /// listing an online-only one can fetch it). `None`: not counted.
    pub items: Option<u64>,
    /// When its last pass that was through began (server clock, milliseconds): what changed until then was read.
    /// `None` before its first.
    pub last_pass_at_ms: Option<i64>,
    /// Why the backup is off when the person did not switch it off: core's words (`backup_stop_words`) while it is
    /// stopped, or [`OWNER_UNSURE`] while it is `Off` for that reason. `None` otherwise.
    pub stop_words: Option<String>,
    /// Files, bytes and skipped folders from its last completed scan (LD-130); `None` before the first pass since
    /// the app started.
    pub scan: Option<crate::backup::stats::FolderScan>,
    /// OneDrive (or the person) moved this folder: its two places and which one the person said to back up. Also while
    /// it is off: switched on, it is asked first.
    pub moved: Option<MovedQuestion>,
    /// It is read from one of OneDrive's folders.
    pub in_onedrive: bool,
    /// It was passed before, by a version that did not keep how that ended.
    pub passed_before: bool,
}

/// The two places of a known folder that was moved, and which one is backed up (`Engine::choose_backup_source_for`).
#[derive(Clone, PartialEq, Eq)]
pub struct MovedQuestion {
    /// It is in OneDrive's folder; else the person or a policy moved it.
    pub by_onedrive: bool,
    /// Where the folder is now, where its files are.
    pub now: String,
    /// Where Windows keeps it by default.
    pub default: String,
    /// The person's answer. `None`: not given yet, and the folder is not backed up until then.
    pub answer: Option<KnownFolderSource>,
}

/// Never a path.
impl std::fmt::Debug for MovedQuestion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MovedQuestion")
            .field("by_onedrive", &self.by_onedrive)
            .finish_non_exhaustive()
    }
}

/// One backup's files that are not in Beebeeb yet, and how its last pass ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderUploads {
    /// Queued, or left for the next pass.
    pub waiting: u64,
    pub failed: u64,
    /// Not on this computer (online-only) and not in the backup: files, and folders with all that is in them. They are
    /// never read, so never backed up.
    pub online_files: u64,
    pub online_folders: u64,
    /// The last pass could not look at the folder: changes in it may not be backed up.
    pub not_looked_at: bool,
}

/// One file or folder that could not be backed up.
#[derive(Clone, PartialEq, Eq)]
pub struct NotBackedUpRow {
    /// The backup it belongs to ([`BackupFolderRow::key`]).
    pub folder: String,
    /// Its path inside that folder, `/`-joined.
    pub path: String,
    /// Why, in words, to follow the folder's name.
    pub why: &'static str,
    /// It is a folder with all that is in it, not one file.
    pub is_folder: bool,
}

/// Never a name.
impl std::fmt::Debug for NotBackedUpRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotBackedUpRow").field("why", &self.why).finish_non_exhaustive()
    }
}

/// What still has to be backed up on this computer, and what could not be.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackupsUploads {
    pub folders: BTreeMap<String, FolderUploads>,
    /// The first [`FAILURES_LISTED`] of them; `folders` has the whole count.
    pub not_backed_up: Vec<NotBackedUpRow>,
}

/// How many files that could not be backed up are named at once.
pub const FAILURES_LISTED: u32 = 200;

impl BackupFolderRow {
    /// It was moved and the person has not said which one to back up: nothing of it is backed up until then.
    pub fn asks_which(&self) -> bool {
        self.moved.as_ref().is_some_and(|moved| moved.answer.is_none())
    }

    /// A folder the person chose (DW-0737 "chosen by you"): removed, never switched off.
    pub fn chosen_by_you(&self) -> bool {
        matches!(
            beebeeb_types::backup::Category::from_key(&self.key),
            Some(beebeeb_types::backup::Category::Custom(_))
        )
    }
}

/// Why a known folder an older version backed up is off: more than one account may have turned it on (S13).
pub const OWNER_UNSURE: &str = "Beebeeb can't tell which account turned it on";

/// What the Backups section reads about this computer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackupsOverview {
    /// `None`: no layout yet (no pass has resolved the root, or nothing has synced on this computer).
    pub root: Option<BackupsRootRow>,
    pub folders: Vec<BackupFolderRow>,
}

/// Why a Backups read or a switch did not happen. Nothing was changed in any of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupsError {
    /// The local state is not handed out (signed out, locked, another account's, the session changed, ...).
    Refused(LocalStateRefused),
    /// Not one of the six known folders, nor a folder the person chose.
    UnknownFolder,
    /// The settings file could not be read or written.
    Settings,
    /// The state database answered with an error.
    State,
    /// Switching it on would back a folder up twice (P3-3): it is, holds or lies inside another folder of the
    /// account's that is backed up now. `Engine::switch_on_refused` names that folder.
    Nested,
}

impl BackupsError {
    /// The error's name, for a log line (no name, no path).
    // words for the log
    pub fn kind(self) -> &'static str {
        match self {
            Self::Refused(refused) => refused.kind(),
            Self::UnknownFolder => "unknown_folder",
            Self::Settings => "settings",
            Self::State => "state",
            Self::Nested => "nested",
        }
    }
}

/// What the local state says about the backup, read under the handle (no disk walk).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StateRead {
    pub root: Option<BackupsRootRow>,
    /// The known folders the backup turned off itself.
    pub stopped: Vec<String>,
    /// Each known folder's last pass that was through (server clock, milliseconds).
    pub last_pass: BTreeMap<String, i64>,
    /// The folders an older version passed, before their first pass in this one.
    pub passed_before: std::collections::BTreeSet<String>,
    /// The stop rows themselves (reason and time), for the words of a stopped folder.
    pub stops: Vec<crate::state_db::BackupStop>,
}

/// The backup rows of the signed-in account's state database.
pub fn read_state(db: &StateDb) -> Result<StateRead, BackupsError> {
    // LD-133: the last scans stored by an earlier run, served before the first pass.
    crate::backup::stats::load(db);
    let root = db
        .backup_layout()
        .map_err(|_| BackupsError::State)?
        .map(|layout| BackupsRootRow {
            root_id: layout.root_id,
            device_folder: layout.device_folder_name,
        });
    let stops = db.backup_stops().map_err(|_| BackupsError::State)?;
    let stopped = stops.iter().map(|stop| stop.category.clone()).collect();
    let mut last_pass = db.backup_finished_at().map_err(|_| BackupsError::State)?;
    last_pass.retain(|key, _| known_folder_by_key(key).is_some());
    let passed_before = db.backups_passed_before().map_err(|_| BackupsError::State)?;
    Ok(StateRead {
        root,
        stopped,
        last_pass,
        passed_before,
        stops,
    })
}

/// The six rows, from the settings' backup set and answers, what the state says, each folder's two locations
/// (`paths`) and a bounded count (`count`, called only for a folder read from its default location).
pub fn overview_from(
    enabled: &[String],
    choices: &BTreeMap<String, KnownFolderSource>,
    state: &StateRead,
    paths: impl Fn(&str) -> KnownFolderPaths,
    count: impl Fn(&Path) -> Option<u64>,
) -> BackupsOverview {
    let folders = KNOWN_FOLDERS
        .iter()
        .map(|folder| {
            let on = enabled.iter().any(|key| key == folder.key);
            let both = paths(folder.key);
            let answer = choices.get(folder.key).copied();
            let resolution = kfm::resolve(&both, answer);
            let stopped = state.stopped.iter().any(|key| key == folder.key);
            let moved = match (&both.default, &both.current) {
                (Some(default), Some(now)) if kfm::is_moved(&both) => Some(MovedQuestion {
                    by_onedrive: kfm::moved_by_onedrive(now),
                    now: now.to_string_lossy().into_owned(),
                    default: default.to_string_lossy().into_owned(),
                    answer,
                }),
                _ => None,
            };
            let (folder_state, read_from) = match resolution {
                SourceResolution::Unavailable => (FolderState::Unavailable, None),
                SourceResolution::Waiting { .. } if on => (FolderState::Waiting, None),
                SourceResolution::Waiting { .. } => (
                    if stopped {
                        FolderState::Stopped
                    } else {
                        FolderState::Off
                    },
                    None,
                ),
                SourceResolution::Read(path) => {
                    let folder_state = match (on, stopped) {
                        (true, _) => FolderState::On,
                        (false, true) => FolderState::Stopped,
                        (false, false) => FolderState::Off,
                    };
                    (folder_state, Some(path))
                }
            };
            let reads_default = read_from.is_some() && read_from == both.default;
            let in_onedrive = read_from.as_deref().is_some_and(kfm::moved_by_onedrive);
            BackupFolderRow {
                key: folder.key.to_string(),
                name: folder.display_name.to_string(),
                on,
                state: folder_state,
                items: read_from.as_deref().filter(|_| reads_default).and_then(&count),
                last_pass_at_ms: state.last_pass.get(folder.key).copied(),
                scan: crate::backup::stats::last_scan(folder.key),
                stop_words: (folder_state == FolderState::Stopped)
                    .then(|| crate::backup::stop::stop_view(&state.stops, folder.key, folder.display_name, false))
                    .and_then(|view| view.stop_words),
                moved,
                in_onedrive,
                passed_before: state.passed_before.contains(folder.key),
            }
        })
        .collect();
    BackupsOverview {
        root: state.root.clone(),
        folders,
    }
}

/// [`read_state`], and the last pass of each folder the person chose.
pub fn read_state_with(db: &StateDb, chosen: &[ChosenFolder]) -> Result<StateRead, BackupsError> {
    let mut state = read_state(db)?;
    let mut finished = db.backup_finished_at().map_err(|_| BackupsError::State)?;
    for folder in chosen {
        let key = folder.key();
        if let Some(at) = finished.remove(&key) {
            state.last_pass.insert(key, at);
        }
    }
    Ok(state)
}

/// What waits and what could not be backed up, from the queue and the last passes. No file and no operation is read.
pub fn read_uploads(db: &StateDb) -> rusqlite::Result<BackupsUploads> {
    let mut folders: BTreeMap<String, FolderUploads> = db
        .backup_upload_counts()?
        .into_iter()
        .map(|(key, counts)| {
            let uploads = FolderUploads {
                waiting: counts.waiting,
                failed: counts.failed,
                ..FolderUploads::default()
            };
            (key, uploads)
        })
        .collect();
    for (key, end) in db.backup_pass_ends()? {
        let uploads = folders.entry(key).or_default();
        uploads.waiting += end.left;
        uploads.not_looked_at = end.not_looked_at;
        uploads.online_files = end.online_files;
        uploads.online_folders = end.online_folders;
    }
    let not_backed_up = db
        .backup_failures(FAILURES_LISTED)?
        .into_iter()
        .map(|failure| NotBackedUpRow {
            why: crate::backup::failures::words(&failure.reason, failure.detail.as_deref()),
            is_folder: crate::backup::failures::is_folder(&failure.reason),
            folder: failure.category,
            path: failure.key,
        })
        .collect();
    Ok(BackupsUploads { folders, not_backed_up })
}

/// The rows of the folders the person chose, after the six, in the order they were added. On while its key is in the
/// backup set and it is still a folder on this PC; stopped (core's words) when its backup turned itself off; a folder
/// gone from this PC is `Unavailable` and not on (it backs up nothing), and stays listed so it can be removed. Counted
/// (`count`) only while on: the pass walks it then anyway.
pub fn chosen_rows(
    chosen: &[ChosenFolder],
    enabled: &[String],
    state: &StateRead,
    count: impl Fn(&Path) -> Option<u64>,
) -> Vec<BackupFolderRow> {
    chosen
        .iter()
        .map(|folder| {
            let key = folder.key();
            let switched_on = enabled.contains(&key);
            let present = folder.path.is_absolute() && folder.path.is_dir();
            let stopped = state.stopped.contains(&key);
            let folder_state = match (present, switched_on, stopped) {
                (false, _, _) => FolderState::Unavailable,
                (true, true, _) => FolderState::On,
                (true, false, true) => FolderState::Stopped,
                (true, false, false) => FolderState::Off,
            };
            let on = folder_state == FolderState::On;
            BackupFolderRow {
                items: on.then(|| count(&folder.path)).flatten(),
                last_pass_at_ms: state.last_pass.get(&key).copied(),
                in_onedrive: kfm::moved_by_onedrive(&folder.path),
                passed_before: state.passed_before.contains(&key),
                scan: crate::backup::stats::last_scan(&key),
                stop_words: (folder_state == FolderState::Stopped)
                    .then(|| crate::backup::stop::stop_view(&state.stops, &key, &folder.name, false))
                    .and_then(|view| view.stop_words),
                key,
                name: folder.name.clone(),
                on,
                state: folder_state,
                moved: None,
            }
        })
        .collect()
}

/// The switch's work in the state database: protection follows the switch at once; off purges the folder's
/// pending uploads (what is already backed up stays: nothing in Beebeeb is deleted); on clears a stop and starts
/// over ("Back up again"). The 0.8 app's `set_known_folder_backup`, through the handle.
pub fn apply_switch(
    identity: &'static crate::identity::EngineIdentity,
    db: &StateDb,
    key: &str,
    on: bool,
) -> Result<(), BackupsError> {
    crate::backup_protect::refresh_own_backups(identity, db);
    // Off: nothing of it waits or failed any more. On: no pass of it is through yet.
    db.forget_backup_outcome(key).map_err(|_| BackupsError::State)?;
    if on {
        crate::backup::stop::restart(db, key).map_err(|_| BackupsError::State)
    } else {
        let purged = db.purge_backup_source_ops(key).map_err(|_| BackupsError::State)?;
        tracing::info!(folder = %key, purged, "backups: a known folder was switched off; its pending uploads went");
        Ok(())
    }
}

/// A bounded count of a known folder's files. Windows only: no other system has known folders.
fn count(path: &Path) -> Option<u64> {
    #[cfg(target_os = "windows")]
    {
        crate::backup::sources::count_items_bounded(path)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
        None
    }
}

impl<C: CredentialStores> Engine<C> {
    /// This computer's backup, for the signed-in account. The state rows are read through the account-bound handle
    /// first; the folders are counted after it (a disk walk: BLOCKS, a worker's). Nothing has synced yet: the
    /// folders without a root. Any other refusal: nothing.
    pub fn backups_overview(&self) -> Result<BackupsOverview, BackupsError> {
        // The refusal first: nothing is read, not even the settings file, for a state that is not handed out.
        let handle = match self.local_state() {
            Ok(handle) => Some(handle),
            Err(LocalStateRefused::NothingSynced) => None,
            Err(refused) => return Err(BackupsError::Refused(refused)),
        };
        let config = DesktopConfig::load_for(self.identity).map_err(|_| BackupsError::Settings)?;
        // This account's chosen folders alone (P3-8).
        let chosen = self.chosen_folders_seen(handle.as_ref(), &config.backup_chosen_folders);
        // This account's switches and answers alone (S13).
        let asker = self.switch_asker(handle.as_ref());
        let on = config.backup_keys_for(asker.as_ref());
        // The handle goes before anything is counted.
        let state = match handle {
            Some(handle) => handle
                .with(|db| read_state_with(db, &chosen))
                .map_err(BackupsError::Refused)??,
            None => StateRead::default(),
        };
        let mut overview = overview_from(
            &on,
            &config.backup_sources_chosen_for(asker.as_ref()),
            &state,
            kfm::known_folder_paths,
            count,
        );
        for row in &mut overview.folders {
            if row.state == FolderState::Off && config.backup_owner_unsure_for(asker.as_ref(), &row.key) {
                row.stop_words = Some(OWNER_UNSURE.to_string());
            }
        }
        overview
            .folders
            .extend(chosen_rows(&chosen, &on, &state, count));
        Ok(overview)
    }

    /// What waits to be backed up and what could not be, for the signed-in account: counts, and the first files that
    /// could not be. Nothing has synced yet: nothing waits. Asks no disk and no server; BLOCKS on the local state.
    pub fn backups_uploads(&self) -> Result<BackupsUploads, BackupsError> {
        match self.local_state() {
            Ok(handle) => handle
                .with(read_uploads)
                .map_err(BackupsError::Refused)?
                .map_err(|_| BackupsError::State),
            Err(LocalStateRefused::NothingSynced) => Ok(BackupsUploads::default()),
            Err(refused) => Err(BackupsError::Refused(refused)),
        }
    }

    /// "Try again" on one file that could not be backed up (`(folder, path)` as [`NotBackedUpRow`] has them), or on
    /// all of them (`None`), for the session of the press. The next pass reads the file again; the caller asks for it.
    /// No file on this computer is touched. BLOCKS on the local state.
    pub fn retry_not_backed_up_for(
        &self,
        session: crate::account::SessionGeneration,
        only: Option<(&str, &str)>,
    ) -> Result<(), BackupsError> {
        let handle = self.local_state_for_changes().map_err(BackupsError::Refused)?;
        if handle.session() != session {
            return Err(BackupsError::Refused(LocalStateRefused::SessionChanged));
        }
        let again = handle
            .with(|db| {
                let folders = match only {
                    Some((folder, _)) => vec![folder.to_string()],
                    None => db.backup_upload_counts()?.into_keys().collect(),
                };
                folders.iter().for_each(|key| crate::backup::skips::forget_scan(key));
                db.retry_backup_failures(only)
            })
            .map_err(BackupsError::Refused)?;
        again.map_err(|_| BackupsError::State)
    }

    /// "Back up now": the running engine passes every folder that is on at a tick of its own now, not at its next one, up
    /// to half a minute later. Never waits; no engine: the ask is dropped (`scheduler::request_pass_now`).
    pub fn back_up_now(&self) {
        crate::backup::scheduler::request_pass_now();
        if let Some(board) = self.host.transfer_board() {
            board.ask_pull_now();
        }
    }

    /// Start or stop backing up one known folder, or a folder the person chose ("Back up again" after its stop).
    /// Never runs a pass here: the runner's scheduler sees the change on its next tick. Switching off deletes nothing
    /// in Beebeeb. Refused, with nothing written, unless the local state is the signed-in account's or nothing has
    /// synced on this computer yet, and for a known folder while the account's user id is not known (its switch is
    /// that account's, S13). BLOCKS: a worker's.
    pub fn set_backup_folder(&self, key: &str, on: bool) -> Result<(), BackupsError> {
        // A chosen folder of this account's alone (P3-8).
        let chosen = || self.chosen_key_seen(key);
        if known_folder_by_key(key).is_none() && !chosen() {
            return Err(BackupsError::UnknownFolder);
        }
        let handle = match self.local_state_for_changes() {
            Ok(handle) => Some(handle),
            Err(LocalStateRefused::NothingSynced) => None,
            Err(refused) => return Err(BackupsError::Refused(refused)),
        };
        if let Some(handle) = &handle {
            // Still this session before the settings file is written.
            handle.still_this_session().map_err(BackupsError::Refused)?;
        }
        let identity = self.identity;
        let asker = self.switch_asker(handle.as_ref());
        // A known folder's switch is this account's: without its user id nothing is read as its or written (S13).
        if known_folder_by_key(key).is_some() && asker.as_ref().and_then(owner_tag).is_none() {
            return Err(BackupsError::Refused(LocalStateRefused::IdentityUnknown));
        }
        if let (Some(handle), Some(asker)) = (&handle, &asker) {
            record_the_askers_id(handle, asker)?;
        }
        switch_in_order(
            on,
            || {
                DesktopConfig::update_for(identity, |config| {
                    // Never backed up twice (P3-3), read from the file this update holds: the rule is the add's.
                    if on && switch_on_refusal(config, key, asker.as_ref()).is_some() {
                        return (false, Err(BackupsError::Nested));
                    }
                    let was = config.backup_enabled_for(asker.as_ref(), key);
                    let changed = config.set_backup_for(asker.as_ref(), key, on);
                    (changed, Ok(was))
                })
                .map_err(|_| BackupsError::Settings)?
            },
            || match handle {
                Some(handle) => handle
                    .with(|db| apply_switch(identity, db, key, on))
                    .map_err(BackupsError::Refused)?,
                None => Ok(()),
            },
            |was| {
                // Best effort: the switch must read as it did before, not half done.
                if DesktopConfig::update_for(identity, |config| {
                    config.set_backup_for(asker.as_ref(), key, was);
                    (true, ())
                })
                .is_err()
                {
                    tracing::warn!("backups: a failed switch could not be put back in the settings file");
                }
            },
        )
    }
}

/// Task drive-complete-118 (backlog 2398): the order of the two parts. Off: the settings file first, then the purge
/// (`switched_or_undone`). On: the database part first (it clears the stop), then the settings flip. With the flip
/// first, `reconcile_stopped_switches` could run between the two, see a stop row with its switch on, and switch it
/// off again. A failed flip after the clear leaves the backup off with no stop: the person's click can be repeated.
fn switch_in_order<W: Copy>(
    on: bool,
    write: impl FnOnce() -> Result<W, BackupsError>,
    database: impl FnOnce() -> Result<(), BackupsError>,
    undo: impl FnOnce(W),
) -> Result<(), BackupsError> {
    if on {
        database()?;
        write().map(|_| ())
    } else {
        switched_or_undone(write, database, undo)
    }
}

/// The switch as one step: `write` changes the settings file first (and says what it was), then `database` does the
/// state database's part (off purges the folder's pending uploads, on clears a stop). When the database part does not
/// happen (a failed purge, or the session changed in between) `undo` puts the settings file back, so a folder is
/// never left "off" with its uploads still queued. Nothing here names a folder.
fn switched_or_undone<W: Copy>(
    write: impl FnOnce() -> Result<W, BackupsError>,
    database: impl FnOnce() -> Result<(), BackupsError>,
    undo: impl FnOnce(W),
) -> Result<(), BackupsError> {
    let was = write()?;
    match database() {
        Ok(()) => Ok(()),
        Err(error) => {
            undo(was);
            Err(error)
        }
    }
}

#[cfg(test)]
#[path = "backups_api_tests.rs"]
mod tests;

#[cfg(test)]
mod order_tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn switching_on_clears_the_stop_before_the_switch_flips() {
        let log = RefCell::new(Vec::new());
        let done = switch_in_order(
            true,
            || {
                log.borrow_mut().push("flip");
                Ok(false)
            },
            || {
                log.borrow_mut().push("clear");
                Ok(())
            },
            |_| log.borrow_mut().push("undo"),
        );
        assert_eq!(done, Ok(()));
        assert_eq!(*log.borrow(), ["clear", "flip"], "a flip first races reconcile_stopped_switches");
    }

    #[test]
    fn switching_off_still_flips_first_and_undoes_a_failed_purge() {
        let log = RefCell::new(Vec::new());
        let done = switch_in_order(
            false,
            || {
                log.borrow_mut().push("flip");
                Ok(true)
            },
            || {
                log.borrow_mut().push("purge");
                Err(BackupsError::State)
            },
            |_| log.borrow_mut().push("undo"),
        );
        assert_eq!(done, Err(BackupsError::State));
        assert_eq!(*log.borrow(), ["flip", "purge", "undo"]);
    }

    #[test]
    fn a_failed_clear_flips_nothing() {
        let done = switch_in_order(
            true,
            || -> Result<bool, BackupsError> { panic!("no flip after a failed clear") },
            || Err(BackupsError::State),
            |_| panic!("nothing to undo"),
        );
        assert_eq!(done, Err(BackupsError::State));
    }
}
