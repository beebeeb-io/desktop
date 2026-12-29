//! What becomes of the databases that were moved aside (`crate::moved_aside`), at each start once the local data is the
//! session's account's.
//!
//! What one still had to send is kept first, when that did not happen as it was moved (the app stopped, or an older
//! version left it): in the app's kept folder, told like a lost folder's. After that its content is needed for two more
//! things: the check of the files on disk that a fresh database owes, and the sealed copies kept beside it. It goes when
//! neither is left, or, whatever that check still owes, when the account's data was thrown away. A corrupt one cannot
//! say what it had to send: every staged copy nothing names is then taken for a change of it, and kept and told the same
//! way. It stays while one of those cannot be read or is still being made. Every doubt keeps it.
//!
//! The order, so that a stop in between loses nothing: the copies for the person, the note that tells of them, the mark
//! in the database that says so, the staged copies, and the database itself last.

use super::lost_folder_keep::{KeptFromLostFolder, LostFolderWord};
use super::{CredentialStores, Engine};
use crate::account_binding::{Identity, same_account};
use crate::config::DesktopConfig;
use crate::local_state::RebuiltCheck;
use crate::moved_aside::{self, MovedAside, Why};
use crate::sign_out::waiting::{WaitingChanges, WriteState};
use crate::staged_payload::unfinished::is_being_made;
use crate::state_db::StateDb;
use std::path::{Path, PathBuf};

const UNREADABLE: &str = "a database moved aside could not be read";

impl<C: CredentialStores> Engine<C> {
    /// See the module. `live`: the database in use. `thrown_away`: this start removed the data of the account before.
    pub(super) fn settle_moved_aside(&self, live: &StateDb, session: &Identity, sync_root: &Path, thrown_away: bool) {
        let state_dir = &self.config.state_dir;
        let Ok(asides) = moved_aside::list(state_dir) else {
            tracing::warn!("a database moved aside could not be read");
            return;
        };
        let may_go = thrown_away || matches!(RebuiltCheck::read(state_dir), Ok(None));
        // Whose the changes in a corrupt one are cannot be read: the session's, unless another account was used here.
        let another = thrown_away || self.parked_ids().iter().any(|id| session.user_id.as_deref() != Some(id.as_str()));
        for aside in &asides {
            match self.settle_one(aside, &asides, live, session, sync_root, another, may_go) {
                Ok(true) => tracing::info!("a database moved aside was removed"),
                Ok(false) => {}
                Err(reason) => tracing::info!(reason, "a database moved aside stays"),
            }
        }
    }

    /// `true`: `aside` is gone. `Err` (a fixed word): it is still needed.
    #[allow(clippy::too_many_arguments)] // what one database is judged by
    fn settle_one(
        &self,
        aside: &MovedAside,
        asides: &[MovedAside],
        live: &StateDb,
        session: &Identity,
        sync_root: &Path,
        mut another: bool,
        mut may_go: bool,
    ) -> Result<bool, &'static str> {
        let staging = self.staging_folders();
        // In this order: a copy made after the listing is not in it, and one that is not being made any more was named in
        // the database in use before that is read, or never.
        let staged = moved_aside::files_in(&staging);
        let being_made: Vec<bool> =
            staged.iter().flatten().map(|copy| is_being_made(&copy.to_string_lossy())).collect();
        let mut named = moved_aside::copies_of(live).map_err(|_| "the local list could not be read")?;
        let mut left = Vec::new();
        // Whose a damaged one is, when that can still be read.
        let mut of: Option<Identity> = None;
        // Closed again before its file goes.
        let names_all = match StateDb::open(&aside.path).and_then(|db| {
            db.has_account_data()?;
            // All it is asked below, read once here: one with a page that cannot be read cannot say what it had to send.
            db.changes_kept_aside()?;
            db.waiting_rows_and_copies()?;
            db.staged_copy_names()?;
            db.owner()?;
            Ok(db)
        }) {
            Ok(db) => {
                self.keep_what_it_had_to_send(aside, &db, session, sync_root)?;
                left = self.its_copies(&db, live, sync_root)?;
                named.extend(moved_aside::copies_of(&db).map_err(|_| UNREADABLE)?);
                // The data in use is the session's own: what another account had here was thrown away, also when an
                // answer did that before this start.
                let owner = db.owner().map_err(|_| UNREADABLE)?;
                may_go |= owner.is_some_and(|owner| same_account(&owner, session) == Some(false));
                aside.why == Why::LostFolder
            }
            Err(error) if crate::local_state::is_corrupt_state_db_error(&error) => {
                of = StateDb::open(&aside.path).and_then(|db| db.owner()).ok().flatten();
                another |= of.as_ref().is_some_and(|owner| same_account(owner, session) != Some(true));
                false
            }
            Err(_) => return Err(UNREADABLE),
        };
        // One that was left where it is has a note instead of a row.
        named.extend(crate::left_in_place::names_in(staging.iter().map(|root| root.as_path())).map_err(|_| UNREADABLE)?);
        if !names_all {
            for other in asides.iter().filter(|other| other.path != aside.path && other.path.exists()) {
                match StateDb::open(&other.path).and_then(|db| moved_aside::copies_of(&db)) {
                    Ok(names) => named.extend(names),
                    Err(error) if crate::local_state::is_corrupt_state_db_error(&error) => {}
                    Err(_) => return Err(UNREADABLE),
                }
            }
            let staged = staged.map_err(|_| "a staging folder could not be read")?;
            let is_loose = |copy: &Path| copy.file_name().is_some_and(|name| !named.contains(name));
            let (making, loose): (Vec<_>, Vec<_>) =
                staged.into_iter().zip(being_made).filter(|(copy, _)| is_loose(copy)).partition(|(_, making)| *making);
            let loose: Vec<PathBuf> = loose.into_iter().map(|(copy, _)| copy).collect();
            self.keep_loose_copies(live, &loose, sync_root, another, of.as_ref())?;
            if !making.is_empty() {
                return Err("a staged copy is still being made");
            }
        }
        // Only an empty folder goes this way.
        match std::fs::remove_dir(aside.sealed_folder()) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err("sealed copies are still there"),
            _ => {}
        }
        if !may_go {
            return Ok(false);
        }
        for copy in left {
            match std::fs::remove_file(copy) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err("a staged copy stays"),
                _ => {}
            }
        }
        moved_aside::remove(&aside.path).map_err(|_| "it could not be removed")?;
        Ok(true)
    }

    /// The folders a staged copy can be in. The tests of one process share those, so there each engine has its own.
    pub(super) fn staging_folders(&self) -> Vec<PathBuf> {
        #[cfg(not(any(test, feature = "test-support")))]
        {
            crate::engine_bridge::finder_staging_candidates(self.identity)
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            let own = self.config.state_dir.to_string_lossy().replace(|c: char| !c.is_ascii_alphanumeric(), "-");
            let scratch = self.identity.scratch_dir_in(&std::env::temp_dir());
            vec![scratch.join(format!("staging-{}", std::process::id())).join(own)]
        }
    }

    /// Keeps the changes of `db` that have a staged copy, once. A no-op when none has one: they were kept as the database
    /// was moved.
    fn keep_what_it_had_to_send(
        &self,
        aside: &MovedAside,
        db: &StateDb,
        session: &Identity,
        sync_root: &Path,
    ) -> Result<(), &'static str> {
        if db.changes_kept_aside().map_err(|_| UNREADABLE)? {
            return Ok(());
        }
        let waiting = WaitingChanges::read(db).map_err(|_| UNREADABLE)?;
        // What is in the sync folder now was made or fetched since: it is no staged copy.
        let has_copies = waiting.files.iter().flat_map(|file| &file.writes).any(|write| {
            write.state == WriteState::Copied
                && write.payload_path.as_deref().is_some_and(|copy| self.is_a_staged_copy(copy, sync_root))
        });
        if !has_copies {
            return Ok(());
        }
        if self.a_word_waits() {
            return Err("changes kept earlier are not shown yet");
        }
        let another = !matches!(db.owner(), Ok(Some(owner)) if same_account(&owner, session) == Some(true));
        let keeping = self
            .keep_what_waits(db, sync_root, &aside.sealed_folder(), true, another, &[])
            .map_err(|nothing| nothing.why)?;
        let owner = db.owner().ok().flatten();
        if self.note_for_the_person(&keeping.kept, owner.as_ref()).is_err() {
            keeping.undo();
            return Err("the settings stay");
        }
        // Without the mark a copy that cannot be removed now is kept once more at the next start.
        if db.note_changes_kept_aside().is_err() {
            tracing::warn!("a database moved aside could not be marked");
        }
        self.drop_kept_staged_copies(&keeping);
        self.tell_kept(keeping.kept);
        Ok(())
    }

    /// The staged copies `db` names that are still there and that `live` does not name.
    fn its_copies(&self, db: &StateDb, live: &StateDb, sync_root: &Path) -> Result<Vec<PathBuf>, &'static str> {
        let used = moved_aside::copies_of(live).map_err(|_| UNREADABLE)?;
        let names = db.staged_copy_names().map_err(|_| UNREADABLE)?;
        let copies = names.into_iter().map(PathBuf::from).filter(|copy| {
            copy.file_name().is_some_and(|name| !used.contains(name))
                && copy.symlink_metadata().is_ok_and(|metadata| metadata.is_file())
                && self.is_a_staged_copy(copy, sync_root)
        });
        Ok(copies.collect())
    }

    /// Whether `copy` is a file of the app's own, outside the sync folder.
    pub(super) fn is_a_staged_copy(&self, copy: &Path, sync_root: &Path) -> bool {
        !copy.starts_with(sync_root) && crate::is_disposable_cache_path(self.identity, copy)
    }

    /// Whether what was kept earlier is still to be told: one keep is told at a time.
    pub(super) fn a_word_waits(&self) -> bool {
        matches!(self.lost_folder_word(), Some(LostFolderWord::Kept(_)))
            || !DesktopConfig::load_for(self.identity).is_ok_and(|config| config.kept_unsent_untold.is_none())
    }

    /// `kept` in desktop.toml, before anything of it is removed: told also after a restart.
    /// `whose`: the account the files are of, when that is known.
    pub(super) fn note_for_the_person(&self, kept: &KeptFromLostFolder, whose: Option<&Identity>) -> Result<(), String> {
        let folder = kept.folder.as_ref().map(|folder| folder.to_string_lossy().into_owned());
        let note = kept.to_note();
        DesktopConfig::update_for(self.identity, |config| {
            if let Some(folder) = folder {
                config.note_kept_unsent(whose, folder);
            }
            config.kept_unsent_untold = Some(note);
            (true, ())
        })
    }

    pub(super) fn tell_kept(&self, kept: KeptFromLostFolder) {
        tracing::info!(
            files = kept.files,
            others = kept.others,
            sealed = kept.sealed,
            damaged = kept.damaged,
            "unsent changes were kept at the start"
        );
        self.set_lost_folder_word(Some(LostFolderWord::Kept(kept)));
    }
}
