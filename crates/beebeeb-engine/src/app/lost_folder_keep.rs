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
//! A staged copy that is there and cannot be read at all, at a Mac's account switch: nothing is changed either, and the
//! person is told which files those are ([`LostFolderWord::Unreadable`]) and can go on without them
//! ([`Engine::keep_the_rest_and_switch`]). Such a copy is never deleted and never read: it gets a second name in the kept
//! folder; when the disk refuses that it is moved there; when that fails too it stays where it is, with a note that keeps
//! it out of every clean-up ([`crate::left_in_place`]), and the person is told where. All of it before the account's data
//! is cleared, and taken back when the switch does not get that far, also at the start after a stop halfway.
//!
//! Another account can be the one that signed in since: what is told then says that the changes are not its own.
//!
//! A Mac's account switch keeps the previous account's changes the same way ([`Engine::keep_what_waits`]). There, and
//! for a lost folder on a Mac, the copies always go in the app's own kept folder: the folder the engine is given is
//! private to the app, so nobody would find a folder beside it.
//!
//! Must not: log a name or a path, remove a staged copy before the database is set aside.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::account_switch::{copy_new, same_bytes};
use super::found_files::new_kept_folder;
use super::{CredentialStores, Engine};
use crate::account_binding::same_account;
use crate::config::{DesktopConfig, KeptUnsentNote};
use crate::sign_out::kept_names::{KeptRole, event_folder_name, kept_relative_path, with_suffix};
use crate::sign_out::waiting::{WaitingChanges, WaitingWrite, WriteState, staged_copy_exists};
use crate::state_db::{PendingOperation, StateDb};

/// What became of a lost folder's waiting changes, for the window that tells it ([`Engine::lost_folder_word`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LostFolderWord {
    /// The folder was let go of, and these were its changes.
    Kept(KeptFromLostFolder),
    /// Its changes could not be kept, so nothing was changed.
    NotKept,
    /// Another account's changes: these files could not be read, so nothing was changed, and the person decides.
    Unreadable(UnreadableFiles),
}

/// The waiting files whose staged copies are there and cannot be read.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct UnreadableFiles {
    /// The names of all of them, also of the ones the person answered for before, for the person's own screen only.
    pub names: Vec<String>,
    /// There are other files, which can be copied.
    pub other_files: bool,
    /// The staged copies, with the ones of earlier questions: an answer is about these and no others.
    copies: Vec<PathBuf>,
}

impl std::fmt::Debug for UnreadableFiles {
    /// The count only: a name is the person's and never goes into a log line.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnreadableFiles").field("files", &self.names.len()).finish_non_exhaustive()
    }
}

/// Why a keep left nothing behind: a fixed word, and the files it could not read (none for another reason).
#[derive(Debug)]
pub(super) struct NothingKept {
    pub(super) why: &'static str,
    pub(super) unreadable: UnreadableFiles,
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
    /// Files that cannot be read and could not be moved: they stay in `in_place_folder`.
    pub in_place: usize,
    pub in_place_folder: Option<PathBuf>,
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
            in_place: self.in_place,
            in_place_folder: self.in_place_folder.as_ref().map(|folder| folder.to_string_lossy().into_owned()),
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
            in_place: note.in_place,
            in_place_folder: note.in_place_folder.map(PathBuf::from),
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
    /// The unreadable copies that were moved into the folder, by where they were staged, and the ones that got a note.
    moved: Vec<(PathBuf, PathBuf)>,
    left: Vec<PathBuf>,
    /// The sealed copies this call made, and the folder they are in when this call made it.
    sealed: Vec<PathBuf>,
    sealed_folder: Option<PathBuf>,
}

impl Keeping {
    /// Everything this keep made goes again: the staged copies are all still there.
    pub(super) fn undo(mut self) {
        for copy in &self.left {
            crate::left_in_place::forget(copy);
        }
        // A moved file is the only one there is: a folder that still has one stays, and the next start tries again.
        let mut all_back = true;
        for (copy, to) in &self.moved {
            all_back &= crate::left_in_place::carry_back(copy, to);
        }
        if all_back {
            self.drop_folder();
        }
        for copy in &self.sealed {
            let _ = std::fs::remove_file(copy);
        }
        if let Some(folder) = &self.sealed_folder {
            let _ = std::fs::remove_dir(folder);
        }
    }

    fn drop_folder(&mut self) {
        if let Some(folder) = self.kept.folder.take() {
            let _ = std::fs::remove_dir_all(&folder);
            if let Some(all) = folder.parent() {
                let _ = std::fs::remove_dir(all);
            }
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

    /// Whether the last answer about another account's changes could not keep them, and why ([`LostFolderWord::NotKept`],
    /// [`LostFolderWord::Unreadable`]). What was kept and not told yet stays to be told.
    pub(super) fn set_changes_not_kept(&self, word: Option<LostFolderWord>) {
        if !matches!(self.lost_folder_word(), Some(LostFolderWord::Kept(_))) {
            self.set_lost_folder_word(word);
        }
    }

    /// The staged copies the person was told cannot be read, for the answer that goes on without them.
    pub(super) fn copies_told_unreadable(&self) -> Vec<PathBuf> {
        match self.lost_folder_word() {
            Some(LostFolderWord::Unreadable(files)) => files.copies,
            _ => Vec::new(),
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
        self.keep_what_waits(&db, root, sealed_to, cfg!(target_os = "macos"), !self.is_the_sessions_own(&db), &[])
            .map_err(|nothing| nothing.why)
    }

    /// Copies what `db` still has to send, or leaves nothing behind (`Err`). Changes nothing in `db`. `without`: the
    /// staged copies the person goes on without, when they still cannot be read.
    pub(super) fn keep_what_waits(
        &self,
        db: &StateDb,
        root: &Path,
        sealed_to: &Path,
        in_kept_root: bool,
        of_another_account: bool,
        without: &[PathBuf],
    ) -> Result<Keeping, NothingKept> {
        const UNREADABLE: &str = "the local list could not be read";
        let nothing = |why| NothingKept { why, unreadable: UnreadableFiles::default() };
        if in_kept_root {
            crate::left_in_place::settle(db, Vec::new());
        }
        let waiting = WaitingChanges::read(db).map_err(|_| nothing(UNREADABLE))?;
        let (hashes, mut unreadable) = self.read_the_copies(db, root, &waiting).map_err(nothing)?;
        // One the person did not answer for: asked about before anything is made, with all the others.
        if in_kept_root && unreadable.copies.iter().any(|copy| !without.contains(copy)) {
            // What was answered before stays answered: the next answer is about all of them.
            unreadable.copies.extend_from_slice(without);
            return Err(NothingKept { why: "a staged copy could not be read", unreadable });
        }
        let mut keeping = Keeping {
            in_kept_root,
            ..Keeping::default()
        };
        keeping.kept.of_another_account = of_another_account;
        match self.keep_all(db, root, sealed_to, without, &waiting, hashes, &mut keeping) {
            Ok(()) => Ok(keeping),
            Err(why) => {
                keeping.undo();
                Err(nothing(why))
            }
        }
    }

    /// The hash of every staged copy a keep looks at (`None`: it cannot be read), and the ones that cannot. A virus scanner
    /// can hold a copy a moment, so those are tried a few times: one short wait for all of them together.
    fn read_the_copies(
        &self,
        db: &StateDb,
        root: &Path,
        waiting: &WaitingChanges,
    ) -> Result<(Hashes, UnreadableFiles), &'static str> {
        let mut hashes = Hashes::new();
        for wait in [200, 200, 200, 200, 0] {
            let unreadable = self.look_at_the_copies(db, root, waiting, &mut hashes)?;
            if unreadable.copies.is_empty() || wait == 0 {
                return Ok((hashes, unreadable));
            }
            std::thread::sleep(std::time::Duration::from_millis(wait));
            hashes.retain(|_, hash| hash.is_some());
        }
        Err("a staged copy could not be read")
    }

    /// One look at the copies that are not in `hashes` yet, in the order [`Self::keep_all`] takes them.
    fn look_at_the_copies(
        &self,
        db: &StateDb,
        root: &Path,
        waiting: &WaitingChanges,
        hashes: &mut Hashes,
    ) -> Result<UnreadableFiles, &'static str> {
        let mut unreadable = UnreadableFiles::default();
        for file in &waiting.files {
            let mut earlier = 0;
            let mut newer_given_up = false;
            let mut named = false;
            for write in file.writes.iter().rev() {
                let Some(staged) = copy_of(write, newer_given_up) else { continue };
                let op = operation(db, write)?;
                if self.is_the_persons_own_file(&op, root, staged) {
                    continue;
                }
                let hash = hashes.entry(staged.clone()).or_insert_with(|| hash_of_staged(staged)).clone();
                newer_given_up = is_damaged(db, staged, hash.as_deref())?;
                if hash.is_none() {
                    if !std::mem::replace(&mut named, true) {
                        let mut name = kept_relative_path(file.path.as_deref(), &write.op_id, role(earlier));
                        unreadable.names.extend(name.pop());
                    }
                    unreadable.copies.push(staged.clone());
                    continue;
                }
                // A sealed one is not copied as a file: only its account opens it.
                // An earlier save of a file that is named is no other file.
                unreadable.other_files |= !named && !is_sealed(op.metadata_json.as_deref());
                if !newer_given_up {
                    earlier += 1;
                }
            }
        }
        Ok(unreadable)
    }

    /// An older version's folder backup: the source is the person's own file and stays where it is.
    fn is_the_persons_own_file(&self, op: &PendingOperation, root: &Path, staged: &Path) -> bool {
        op.backup_source_key.is_some()
            && !staged.starts_with(root)
            && !crate::is_disposable_cache_path(self.identity, staged)
    }

    /// Whether `db` is proven to be the signed-in account's.
    fn is_the_sessions_own(&self, db: &StateDb) -> bool {
        let Ok((_keys, session)) = crate::signin::start::keys_for_engine_start(&self.acct) else {
            return false;
        };
        let session = self.with_recorded_user_id(session);
        matches!(db.owner(), Ok(Some(owner)) if same_account(&owner, &session) == Some(true))
    }

    #[allow(clippy::too_many_arguments)] // what one keep reads, and what it makes
    fn keep_all(
        &self,
        db: &StateDb,
        root: &Path,
        sealed_to: &Path,
        without: &[PathBuf],
        waiting: &WaitingChanges,
        mut hashes: Hashes,
        keeping: &mut Keeping,
    ) -> Result<(), &'static str> {
        const UNREADABLE: &str = "the local list could not be read";
        // The unreadable copies the disk gave no second name, moved last: until then everything can be taken back.
        let mut to_move = Vec::new();
        keeping.kept.others = waiting.others.len() + held_changes(db).map_err(|_| UNREADABLE)?;
        for file in &waiting.files {
            let mut earlier = 0;
            // The newest copy could not be handed over: the save before it is then the best there is.
            let mut newer_given_up = false;
            // The newest first: it gets the plain name.
            for write in file.writes.iter().rev() {
                let Some(staged) = copy_of(write, newer_given_up) else {
                    if write.state != WriteState::Covered {
                        keeping.kept.others += 1;
                    }
                    continue;
                };
                let op = operation(db, write)?;
                if self.is_the_persons_own_file(&op, root, staged) {
                    continue;
                }
                // Before a folder is made for it: a copy that cannot be read, or is damaged, is no file to hand over.
                let hash = hashes.entry(staged.clone()).or_insert_with(|| hash_of_staged(staged)).clone();
                let damaged = is_damaged(db, staged, hash.as_deref())?;
                if damaged && !keeping.in_kept_root {
                    keeping.kept.others += 1;
                    newer_given_up = true;
                    continue;
                }
                let mut name = kept_relative_path(file.path.as_deref(), &write.op_id, role(earlier));
                if hash.is_none() {
                    if !without.contains(staged) {
                        return Err("a staged copy could not be read");
                    }
                    newer_given_up = true;
                    if let Some(last) = name.last_mut() {
                        *last = with_suffix(last, DAMAGED);
                    }
                    if self.give_a_second_name(keeping, root, staged, name.clone()) {
                        keeping.kept.damaged += 1;
                        keeping.staged.push(staged.clone());
                    } else if !to_move.iter().any(|(copy, _)| copy == staged) {
                        to_move.push((staged.clone(), name));
                    }
                    continue;
                }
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
        for (staged, name) in to_move {
            self.move_or_leave(keeping, root, staged, name)?;
        }
        // A folder that was made for a file that then stayed where it was.
        if keeping.kept.files + keeping.kept.damaged == 0
            && let Some(folder) = keeping.kept.folder.take_if(|folder| remove_empty_folders(folder))
            && let Some(all) = folder.parent()
        {
            let _ = std::fs::remove_dir(all);
        }
        Ok(())
    }

    /// A copy that cannot be read, kept without reading it: the same bytes on the disk under a second name, which stay when
    /// the staged one goes. `false`: the disk refused (another volume, or the fault is there too).
    fn give_a_second_name(&self, keeping: &mut Keeping, root: &Path, staged: &Path, name: Vec<String>) -> bool {
        let Ok((folder, name)) = self.place_for(keeping, root, name) else { return false };
        for to in free_names(&folder, &name) {
            match std::fs::hard_link(staged, &to) {
                Ok(()) => {
                    crate::left_in_place::flush_folder(&to);
                    return true;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return false,
            }
        }
        false
    }

    /// The same without a second name: the copy itself moves, unread. When that is refused too it stays where it is, with
    /// the note that keeps it from being cleaned up. `Err`: not even the note could be made, so nothing may be cleared.
    fn move_or_leave(
        &self,
        keeping: &mut Keeping,
        root: &Path,
        staged: PathBuf,
        name: Vec<String>,
    ) -> Result<(), &'static str> {
        if let Ok((folder, name)) = self.place_for(keeping, root, name) {
            for to in free_names(&folder, &name) {
                match crate::left_in_place::carry(&staged, &to) {
                    Ok(()) => {
                        keeping.kept.damaged += 1;
                        keeping.moved.push((staged, to));
                        return Ok(());
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(_) => break,
                }
            }
        }
        if !staged_copy_exists(&staged) {
            crate::left_in_place::forget(&staged);
            keeping.kept.others += 1;
            return Ok(());
        }
        keeping.left.push(staged.clone());
        crate::left_in_place::leave(&staged).map_err(|_| "a file could not be left in its place")?;
        keeping.kept.in_place += 1;
        keeping.kept.in_place_folder = staged.parent().map(Path::to_path_buf);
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
    pub(super) fn new_folder_for_a_lost_one(&self, root: Option<&Path>) -> Option<PathBuf> {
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

/// The hashes of staged copies, by path; `None` for one that cannot be read.
type Hashes = HashMap<PathBuf, Option<String>>;

pub(super) fn hash_of_staged(staged: &Path) -> Option<String> {
    crate::engine_bridge::sha256_file_hex(staged).ok()
}

/// The staged copy a keep hands over for `write`: its own, or that of a covered save when the newer one was given up.
fn copy_of(write: &WaitingWrite, newer_given_up: bool) -> Option<&PathBuf> {
    match (write.state, &write.payload_path) {
        (WriteState::Copied, Some(staged)) => Some(staged),
        (WriteState::Covered, Some(staged)) if newer_given_up && staged_copy_exists(staged) => Some(staged),
        _ => None,
    }
}

fn operation(db: &StateDb, write: &WaitingWrite) -> Result<PendingOperation, &'static str> {
    const UNREADABLE: &str = "the local list could not be read";
    db.get_operation(&write.op_id).map_err(|_| UNREADABLE)?.ok_or(UNREADABLE)
}

/// Whether a staged copy with this `hash` (`None`: unreadable) is not what was staged.
fn is_damaged(db: &StateDb, staged: &Path, hash: Option<&str>) -> Result<bool, &'static str> {
    let recorded = db
        .staged_payload_hash(&staged.to_string_lossy())
        .map_err(|_| "the local list could not be read")?;
    Ok(hash.is_none_or(|hash| recorded.is_some_and(|recorded| recorded != hash)))
}

fn role(earlier: u32) -> KeptRole {
    if earlier == 0 { KeptRole::Newest } else { KeptRole::EarlierSave(earlier) }
}

/// Removes `folder` and the folders in it, never a file. Whether it is gone.
fn remove_empty_folders(folder: &Path) -> bool {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            remove_empty_folders(&entry.path());
        }
    }
    std::fs::remove_dir(folder).is_ok()
}

/// `name` in `folder`, then `name (2)` and on.
fn free_names(folder: &Path, name: &str) -> impl Iterator<Item = PathBuf> {
    (1..1000).map(move |n| folder.join(if n == 1 { name.to_string() } else { with_suffix(name, &format!(" ({n})")) }))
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
