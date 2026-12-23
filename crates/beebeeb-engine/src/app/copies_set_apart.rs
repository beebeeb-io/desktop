//! At an account switch where the files are in the sync folder: the previous account's staged copies nothing names
//! (`crate::staged_payload::unfinished`) that no question can name either. The switch asks about a copy by the name of the
//! file it was made from (`super::account_switch`); a save made in the app has none, and a sealed document is nothing a
//! person can open. Neither can be sent or settled by any later start, its own account's included, so left where it is
//! one would keep every other account out for good.
//!
//! So these are kept and told before the switch looks: a plain one in a new dated folder in `Beebeeb - not uploaded`
//! beside the sync folder, a sealed one, as it is, in a folder beside `state.db`. The order, so that a stop in between
//! loses nothing: all the copies, compared; the note that tells of them; the staged copies and their rows. A copy that
//! cannot be read is not touched, and keeps the other account out.

use super::account_switch::{copy_new, same_bytes};
use super::found_files::new_kept_folder;
use super::lost_folder_keep::{KeptFromLostFolder, hash_of_staged};
use super::{CredentialStores, Engine};
use crate::account_binding::Identity;
use crate::staged_payload::unfinished::is_being_made;
use crate::state_db::{StateDb, UnfinishedCopy};
use std::io::Read;
use std::path::{Path, PathBuf};

/// The copies this step made, and the folders for them.
#[derive(Default)]
struct Made {
    kept: KeptFromLostFolder,
    sealed_in: Option<PathBuf>,
}

impl Made {
    /// Only folders this step made, with its copies in them, and the folder of the dated ones when it is empty.
    fn undo(self) {
        if let Some(folder) = self.sealed_in {
            let _ = std::fs::remove_dir_all(folder);
        }
        if let Some(folder) = self.kept.folder {
            let _ = std::fs::remove_dir_all(&folder);
            let _ = folder.parent().map(std::fs::remove_dir);
        }
    }
}

impl<C: CredentialStores> Engine<C> {
    /// See the module. A no-op when the data in `db` is not proven to be another account's than `session`'s. A failure
    /// changes nothing. `true`: copies are left that a next try can keep, once what was kept earlier is shown or there is
    /// room on the disk. One that cannot be read is no such copy.
    pub(super) fn set_copies_apart(&self, db: &StateDb, session: &Identity, sync_root: &Path) -> bool {
        let owner = db.owner().ok().flatten().and_then(|owner| owner.user_id);
        if !matches!((&owner, &session.user_id), (Some(owner), Some(session)) if owner != session) {
            return false;
        }
        let Ok(copies) = db.unfinished_copies() else { return false };
        let copies: Vec<(UnfinishedCopy, bool)> = copies
            .into_iter()
            .filter(|copy| self.is_a_staged_copy(Path::new(&copy.path), sync_root))
            .filter(|copy| !is_being_made(&copy.path) && db.is_unfinished_unreferenced(&copy.path).unwrap_or(false))
            .filter_map(|copy| {
                let sealed = is_sealed(Path::new(&copy.path))?;
                (sealed || !has_a_name(&copy)).then_some((copy, sealed))
            })
            .collect();
        if copies.is_empty() {
            return false;
        }
        if self.a_word_waits() {
            tracing::info!("account switch: staged copies wait until what was kept earlier is shown");
            return true;
        }
        let mut made = Made::default();
        made.kept.of_another_account = true;
        let kept = self.copy_each(&copies, sync_root, &mut made).and_then(|()| {
            self.note_for_the_person(&made.kept).map_err(|_| "the settings stay")
        });
        if let Err(why) = kept {
            tracing::warn!(why, "account switch: staged copies could not be kept");
            made.undo();
            return copies.iter().all(|(copy, _)| hash_of_staged(Path::new(&copy.path)).is_some());
        }
        for (copy, _) in &copies {
            let gone = match std::fs::remove_file(&copy.path) {
                Err(error) => error.kind() == std::io::ErrorKind::NotFound,
                Ok(()) => true,
            };
            // One that is held open now is a copy whose change is done with: the clean-up of those takes it.
            let settled = if gone {
                db.forget_unfinished_unreferenced(&copy.path).map(|_| ())
            } else {
                db.track_staged_payload(&copy.path, copy.source.as_deref(), true)
            };
            if settled.is_err() {
                tracing::warn!("account switch: the row of a staged copy stays");
            }
        }
        self.tell_kept(made.kept);
        false
    }

    fn copy_each(
        &self,
        copies: &[(UnfinishedCopy, bool)],
        sync_root: &Path,
        made: &mut Made,
    ) -> Result<(), &'static str> {
        for (copy, sealed) in copies {
            let (folder, name) = if *sealed {
                let folder = match &made.sealed_in {
                    Some(folder) => folder.clone(),
                    None => made.sealed_in.insert(self.new_folder_for_sealed()?).clone(),
                };
                (folder, format!("{}.sealed", copy.id().ok_or("a staged copy has no name")?))
            } else {
                let folder = match &made.kept.folder {
                    Some(folder) => folder.clone(),
                    None => {
                        let beside = sync_root.parent().ok_or("the folder for the copies could not be made")?;
                        let folder = new_kept_folder(beside).map_err(|_| "the folder for the copies could not be made")?;
                        made.kept.folder.insert(folder).clone()
                    }
                };
                (folder, copy.person_name())
            };
            let new = copy_new(Path::new(&copy.path), &folder, &name).map_err(|_| "a copy could not be made")?;
            if !same_bytes(Path::new(&copy.path), &new).unwrap_or(false) {
                return Err("a copy does not hold the same bytes");
            }
            *(if *sealed { &mut made.kept.sealed } else { &mut made.kept.files }) += 1;
        }
        Ok(())
    }

    fn new_folder_for_sealed(&self) -> Result<PathBuf, &'static str> {
        let name = format!("unsent-{}", chrono::Local::now().format("%Y%m%d-%H%M%S"));
        (1..1000)
            .map(|n| self.config.state_dir.join(if n == 1 { name.clone() } else { format!("{name}-{n}") }))
            .find(|folder| std::fs::create_dir(folder).is_ok())
            .ok_or("the folder for the copies could not be made")
    }
}

/// Whether the switch can ask about `copy` by the name of the file it was made from: a path, and not another staged copy's.
fn has_a_name(copy: &UnfinishedCopy) -> bool {
    copy.source.as_deref().map(Path::new).is_some_and(|source| {
        source.is_absolute()
            && source.parent() != Path::new(&copy.path).parent()
            && source.file_name().is_some_and(|name| name.to_str().is_some())
    })
}

/// Whether a staged copy is sealed with its account's key, by its first bytes. `None`: it cannot be read, or is no file.
fn is_sealed(copy: &Path) -> Option<bool> {
    if !copy.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let mut start = Vec::new();
    std::fs::File::open(copy).ok()?.take(4).read_to_end(&mut start).ok()?;
    Some(start == b"BBSN")
}
