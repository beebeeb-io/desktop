//! M11: the changes a lost sync folder's database still had to send. The folder is gone, so their only bytes are the
//! staged copies the queue names; once `state.db` is set aside no queue sends them any more. So before that
//! ([`Engine::release_lost_sync_folder`]) every one of them, a parked one too, is copied under its real name into a
//! new, dated folder in `Beebeeb - not uploaded` where the sync folder was, or in the nearest folder above it that is
//! still there, or else in this app's own kept folder ("Changes not sent"). Each copy is new (never over a name),
//! flushed and compared. One that cannot be made stops the release with everything as it was.
//!
//! An Office save an older version staged is sealed with the account's key. With the key in memory the document itself
//! is kept; without it the sealed copy is kept beside the database set aside, and counted apart: nobody is told that
//! it is a document they can open.
//!
//! Changes with no bytes here (a rename, a delete, a new folder, an edit that was held in the lost folder, a save
//! whose staged copy is gone) are only counted. So is a save whose staged copy cannot be read, or no longer holds what
//! was staged (M13): that copy stays where it is. On a Mac it would not (the engine's next start removes a staged copy no
//! row names), so there it is kept too, as it is, with "may be damaged" in its name, and counted apart; when even that
//! copy cannot be made, nothing is changed. What was kept is also saved in desktop.toml until the window told it.
//!
//! Another account can be the one that signed in since: what is told then says that the changes are not its own.
//!
//! A Mac's account switch keeps the previous account's changes the same way ([`Engine::keep_what_waits`]). There, and
//! for a lost folder on a Mac, the copies always go in the app's own kept folder: the folder the engine is given is
//! private to the app, so nobody would find a folder beside it.
//!
//! Must not: log a name or a path, remove a staged copy before the database is set aside.

use std::path::{Path, PathBuf};

use super::account_switch::{copy_new, same_bytes};
use super::found_files::new_kept_folder;
use super::{CredentialStores, Engine};
use crate::account_binding::same_account;
use crate::config::{DesktopConfig, KeptUnsentNote};
use crate::sign_out::kept_names::{KeptRole, event_folder_name, kept_relative_path, with_suffix};
use crate::sign_out::waiting::{WaitingChanges, WriteState};
use crate::state_db::StateDb;

/// What became of a lost folder's waiting changes, for the window that tells it ([`Engine::lost_folder_word`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LostFolderWord {
    /// The folder was let go of, and these were its changes.
    Kept(KeptFromLostFolder),
    /// Its changes could not be kept, so nothing was changed.
    NotKept,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeptFromLostFolder {
    /// The files now in `folder` (an earlier save of the same file counts too).
    pub files: usize,
    /// Changes with nothing to keep.
    pub others: usize,
    /// Sealed Office saves that could not be opened: kept, still sealed, beside the database set aside.
    pub sealed: usize,
    /// Files now in `folder` whose bytes are not the ones that were saved: kept as they are, not counted in `files`.
    pub damaged: usize,
    /// The dated folder the files are in; `None` when there were none.
    pub folder: Option<PathBuf>,
    /// The changes are not proven to be the signed-in account's own.
    pub of_another_account: bool,
}

impl KeptFromLostFolder {
    /// As desktop.toml holds it until it is told.
    pub(super) fn to_note(&self) -> KeptUnsentNote {
        KeptUnsentNote {
            files: self.files,
            others: self.others,
            sealed: self.sealed,
            damaged: self.damaged,
            folder: self.folder.as_ref().map(|folder| folder.to_string_lossy().into_owned()),
            of_another_account: self.of_another_account,
        }
    }

    fn of_note(note: KeptUnsentNote) -> Self {
        Self {
            files: note.files,
            others: note.others,
            sealed: note.sealed,
            damaged: note.damaged,
            folder: note.folder.map(PathBuf::from),
            of_another_account: note.of_another_account,
        }
    }
}

/// What a damaged copy has in its name.
const DAMAGED: &str = " (may be damaged)";

/// A keep that was made and can still be taken back.
#[derive(Default)]
pub(super) struct Keeping {
    pub(super) kept: KeptFromLostFolder,
    /// The copies go in the app's own kept folder, never beside the sync folder.
    in_kept_root: bool,
    /// The staged copies that now have a copy.
    staged: Vec<PathBuf>,
    /// The sealed copies this call made, and the folder they are in when this call made it.
    sealed: Vec<PathBuf>,
    sealed_folder: Option<PathBuf>,
}

impl Keeping {
    /// Everything this keep made goes again: the staged copies are all still there.
    pub(super) fn undo(self) {
        if let Some(folder) = &self.kept.folder {
            let _ = std::fs::remove_dir_all(folder);
            if let Some(all) = folder.parent() {
                let _ = std::fs::remove_dir(all);
            }
        }
        for copy in &self.sealed {
            let _ = std::fs::remove_file(copy);
        }
        if let Some(folder) = &self.sealed_folder {
            let _ = std::fs::remove_dir(folder);
        }
    }
}

impl<C: CredentialStores> Engine<C> {
    /// What the last release of a lost folder has to say; `None` when nothing waited, or it was told.
    pub fn lost_folder_word(&self) -> Option<LostFolderWord> {
        self.lost_folder
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// The app's start: what a run before this one kept and nobody was told of is told in this one.
    pub fn recall_lost_folder_word(&self) {
        let note = DesktopConfig::load_for(self.identity).ok().and_then(|config| config.kept_unsent_untold);
        if let Some(note) = note {
            self.set_lost_folder_word(Some(LostFolderWord::Kept(KeptFromLostFolder::of_note(note))));
        }
    }

    /// The person was told, or a new release starts.
    pub fn forget_lost_folder_word(&self) {
        let was = self.lost_folder_word();
        self.set_lost_folder_word(None);
        if matches!(was, Some(LostFolderWord::Kept(_)))
            && DesktopConfig::update_for(self.identity, |config| (config.kept_unsent_untold.take().is_some(), ())).is_err()
        {
            tracing::warn!("that the kept changes were told could not be saved");
        }
    }

    /// Whether the last answer about another account's changes could not keep them ([`LostFolderWord::NotKept`]). What was
    /// kept and not told yet stays to be told.
    pub(super) fn set_changes_not_kept(&self, not_kept: bool) {
        match self.lost_folder_word() {
            None if not_kept => self.set_lost_folder_word(Some(LostFolderWord::NotKept)),
            Some(LostFolderWord::NotKept) if !not_kept => self.set_lost_folder_word(None),
            _ => (),
        }
    }

    pub(super) fn set_lost_folder_word(&self, word: Option<LostFolderWord>) {
        *self
            .lost_folder
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = word;
    }

    /// Copies what `root`'s database still had to send (see the module). `sealed_to` takes the Office saves that
    /// cannot be opened. `Err` (a fixed word): nothing of it is left behind, and nothing was changed.
    pub(super) fn keep_a_lost_folders_changes(&self, root: &Path, sealed_to: &Path) -> Result<Keeping, &'static str> {
        let path = crate::state_paths::state_db_path_from_state_dir(&self.config.state_dir);
        if !path.exists() {
            return Ok(Keeping::default());
        }
        let db = match StateDb::open(&path).and_then(|db| db.has_account_data().map(|_| db)) {
            Ok(db) => db,
            // A corrupt list names nothing: it is set aside as it is, as a start does with one.
            Err(error) if crate::local_state::is_corrupt_state_db_error(&error) => return Ok(Keeping::default()),
            Err(_) => return Err("the local list could not be read"),
        };
        self.keep_what_waits(&db, root, sealed_to, cfg!(target_os = "macos"), !self.is_the_sessions_own(&db))
    }

    /// Copies what `db` still has to send, or leaves nothing behind (`Err`, a fixed word). Changes nothing in `db`.
    pub(super) fn keep_what_waits(
        &self,
        db: &StateDb,
        root: &Path,
        sealed_to: &Path,
        in_kept_root: bool,
        of_another_account: bool,
    ) -> Result<Keeping, &'static str> {
        let mut keeping = Keeping {
            in_kept_root,
            ..Keeping::default()
        };
        keeping.kept.of_another_account = of_another_account;
        match self.keep_all(db, root, sealed_to, &mut keeping) {
            Ok(()) => Ok(keeping),
            Err(why) => {
                keeping.undo();
                Err(why)
            }
        }
    }

    /// Whether `db` is proven to be the signed-in account's.
    fn is_the_sessions_own(&self, db: &StateDb) -> bool {
        let Ok((_keys, session)) = crate::signin::start::keys_for_engine_start(&self.acct) else {
            return false;
        };
        let session = self.with_recorded_user_id(session);
        matches!(db.owner(), Ok(Some(owner)) if same_account(&owner, &session) == Some(true))
    }

    fn keep_all(
        &self,
        db: &StateDb,
        root: &Path,
        sealed_to: &Path,
        keeping: &mut Keeping,
    ) -> Result<(), &'static str> {
        const UNREADABLE: &str = "the local list could not be read";
        let waiting = WaitingChanges::read(db).map_err(|_| UNREADABLE)?;
        keeping.kept.others = waiting.others.len() + held_changes(db).map_err(|_| UNREADABLE)?;
        for file in &waiting.files {
            let mut earlier = 0;
            // The newest copy could not be handed over: the save before it is then the best there is.
            let mut newer_given_up = false;
            // The newest first: it gets the plain name.
            for write in file.writes.iter().rev() {
                let staged = match (write.state, &write.payload_path) {
                    (WriteState::Copied, Some(staged)) => staged,
                    (WriteState::Covered, Some(staged))
                        if newer_given_up && crate::sign_out::waiting::staged_copy_exists(staged) =>
                    {
                        staged
                    }
                    (WriteState::Covered, _) => continue,
                    _ => {
                        keeping.kept.others += 1;
                        continue;
                    }
                };
                let op = db.get_operation(&write.op_id).map_err(|_| UNREADABLE)?.ok_or(UNREADABLE)?;
                // An older version's folder backup: the source is the person's own file and stays where it is.
                if op.backup_source_key.is_some()
                    && !staged.starts_with(root)
                    && !crate::is_disposable_cache_path(self.identity, staged)
                {
                    continue;
                }
                // Before a folder is made for it: a copy that cannot be read, or is damaged, is no file to hand over.
                let recorded = db.staged_payload_hash(&staged.to_string_lossy()).map_err(|_| UNREADABLE)?;
                let damaged = hash_of_staged(staged).is_none_or(|hash| recorded.is_some_and(|recorded| recorded != hash));
                if damaged && !keeping.in_kept_root {
                    keeping.kept.others += 1;
                    newer_given_up = true;
                    continue;
                }
                let role = if earlier == 0 { KeptRole::Newest } else { KeptRole::EarlierSave(earlier) };
                let mut name = kept_relative_path(file.path.as_deref(), &write.op_id, role);
                let sealed = is_sealed(op.metadata_json.as_deref());
                if damaged && !sealed {
                    if let Some(last) = name.last_mut() {
                        *last = with_suffix(last, DAMAGED);
                    }
                    let (folder, name) = self.place_for(keeping, root, name)?;
                    let copy = copy_new(staged, &folder, &name).map_err(|_| "a damaged copy could not be kept")?;
                    if !same_bytes(staged, &copy).unwrap_or(false) {
                        return Err("a damaged copy could not be kept");
                    }
                    keeping.kept.damaged += 1;
                    keeping.staged.push(staged.clone());
                    newer_given_up = true;
                    continue;
                }
                if sealed {
                    let sealed = std::fs::read(staged).map_err(|_| "a staged copy could not be read")?;
                    match self.open_sealed(op.file_id.as_deref(), &sealed) {
                        Some(plain) => {
                            let (folder, name) = self.place_for(keeping, root, name)?;
                            write_new(&folder, &name, &plain).map_err(|_| "a copy could not be made")?;
                        }
                        None => {
                            if std::fs::create_dir(sealed_to).is_ok() {
                                keeping.sealed_folder = Some(sealed_to.to_path_buf());
                            }
                            let copy = write_new(sealed_to, &format!("{}.sealed", write.op_id), &sealed)
                                .map_err(|_| "a sealed copy could not be made")?;
                            keeping.sealed.push(copy);
                            keeping.kept.sealed += 1;
                            keeping.staged.push(staged.clone());
                            newer_given_up = damaged;
                            continue;
                        }
                    }
                } else {
                    let (folder, name) = self.place_for(keeping, root, name)?;
                    let copy = copy_new(staged, &folder, &name).map_err(|_| "a copy could not be made")?;
                    if !same_bytes(staged, &copy).unwrap_or(false) {
                        return Err("a copy does not hold the same bytes");
                    }
                }
                earlier += 1;
                newer_given_up = false;
                keeping.kept.files += 1;
                keeping.staged.push(staged.clone());
            }
        }
        Ok(())
    }

    /// The folder and the file name for one copy, at its own path in the kept folder (made at the first one). A
    /// folder of that path that cannot be made leaves the file in the kept folder itself, under its own name.
    fn place_for(
        &self,
        keeping: &mut Keeping,
        root: &Path,
        mut path: Vec<String>,
    ) -> Result<(PathBuf, String), &'static str> {
        let kept = match &keeping.kept.folder {
            Some(folder) => folder.clone(),
            None => {
                let folder = self
                    .new_folder_for_a_lost_one((!keeping.in_kept_root).then_some(root))
                    .ok_or("the folder for the copies could not be made")?;
                keeping.kept.folder = Some(folder.clone());
                folder
            }
        };
        if cfg!(windows) {
            for part in &mut path {
                *part = crate::app::owned_state::parked_exit_api::part_windows_takes(part);
            }
        }
        let name = path.pop().ok_or("a file has no name")?;
        let folder = path.iter().fold(kept.clone(), |at, part| at.join(part));
        let folder = if std::fs::create_dir_all(&folder).is_ok() { folder } else { kept };
        Ok((folder, name))
    }

    /// Beside where the sync folder was, else the nearest folder above it that is there, else this app's kept folder
    /// (always that one without a `root`).
    fn new_folder_for_a_lost_one(&self, root: Option<&Path>) -> Option<PathBuf> {
        let there = root.and_then(|root| root.ancestors().skip(1).find(|folder| folder.is_dir()));
        if let Some(folder) = there.and_then(|folder| new_kept_folder(folder).ok()) {
            return Some(folder);
        }
        let all = self.kept_root()?;
        std::fs::create_dir_all(&all).ok()?;
        let event = event_folder_name(chrono::Local::now());
        (1..1000).find_map(|n| {
            let folder = all.join(if n == 1 { event.clone() } else { format!("{event} ({n})") });
            std::fs::create_dir(&folder).is_ok().then_some(folder)
        })
    }

    /// The document in a sealed Office save, with the key of the session in memory (as the upload opens it).
    fn open_sealed(&self, file_id: Option<&str>, sealed: &[u8]) -> Option<zeroize::Zeroizing<Vec<u8>>> {
        let ((_token, key), _identity) = crate::signin::start::keys_for_engine_start(&self.acct).ok()?;
        beebeeb_core::local_seal::open_recovery_snapshot(
            &beebeeb_core::kdf::MasterKey::from_bytes(*key),
            file_id?,
            sealed,
        )
        .ok()
        .map(|(_, plain)| plain)
    }

    /// Once the database is set aside: the staged copies that were kept go. One that is not ours to delete stays.
    pub(super) fn drop_kept_staged_copies(&self, keeping: &Keeping) {
        for staged in &keeping.staged {
            if crate::is_disposable_cache_path(self.identity, staged) {
                let _ = std::fs::remove_file(staged);
            }
        }
    }
}

/// Whether `db` holds a change of a person's that was not sent: what [`Engine::keep_what_waits`] keeps or counts.
pub(super) fn has_unsent_changes(db: &StateDb) -> Result<bool, &'static str> {
    const UNREADABLE: &str = "the local list could not be read";
    let waiting = WaitingChanges::read(db).map_err(|_| UNREADABLE)?;
    Ok(!waiting.is_empty() || held_changes(db).map_err(|_| UNREADABLE)? > 0)
}

/// The edits held for the person: every reason but "content_unknown" is a change they made.
fn held_changes(db: &StateDb) -> rusqlite::Result<usize> {
    let held = db.list_held_edits()?;
    Ok(held.iter().filter(|(_, _, reason, _)| reason != "content_unknown").count())
}

/// The hash of a staged copy; `None` when it cannot be read. Tried a few times: a virus scanner can hold it a moment.
fn hash_of_staged(staged: &Path) -> Option<String> {
    for wait in [200, 200, 200, 200, 0] {
        if let Ok(hash) = crate::engine_bridge::sha256_file_hex(staged) {
            return Some(hash);
        }
        std::thread::sleep(std::time::Duration::from_millis(wait));
    }
    None
}

fn is_sealed(metadata: Option<&str>) -> bool {
    metadata
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .is_some_and(|metadata| crate::engine_bridge::is_sealed_office(&metadata))
}

/// `bytes` in a new file in `folder`, flushed and read back (`name (2)` when taken). A write that fails leaves no file.
fn write_new(folder: &Path, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let mut n = 1;
    loop {
        let to = folder.join(if n == 1 { name.to_string() } else { with_suffix(name, &format!(" ({n})")) });
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&to) {
            Ok(mut file) => {
                let written = file.write_all(bytes).and_then(|()| file.sync_all());
                drop(file);
                let same = written.and_then(|()| Ok(std::fs::read(&to)? == bytes));
                return match same {
                    Ok(true) => Ok(to),
                    other => {
                        let _ = std::fs::remove_file(&to);
                        Err(other.err().unwrap_or_else(|| std::io::ErrorKind::InvalidData.into()))
                    }
                };
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(error) => return Err(error),
        }
    }
}
