//! 0.9.4: an item that is deleted for good (the Trash was emptied, here or elsewhere, or its time ran out) can hold files
//! that were never sent: new ones, or edits, whose only bytes are the queue's staged copies. Before the delete drops
//! their changes, each is copied under its own name into a dated folder in `Beebeeb - not uploaded`, beside the sync folder
//! (on a Mac, or when no folder can be made there, in this app's own kept folder), with the folders it was in. Nothing is
//! sent from there, and the card about changes that were never sent says where they are.
//!
//! The change and its staged copy go only after that worked. When it did not (a full disk, a copy that cannot be read), the
//! rows stay in the Trash with their changes, the other changes of the account go on, and the delete is tried again later.
//! A try goes on in the folder of the one before it and finds what that one copied, so a stop in between makes no second
//! copy.
//!
//! Must not: log a name or a path.

use super::trashed_place::wholly_here;
use super::*;
use crate::config::DesktopConfig;
use crate::sign_out::kept_names::{KeptRole, event_folder_name, kept_relative_path, kept_root_for_this_app, with_suffix};
use crate::state_db::{PrunedRow, SubtreeDelete, UnsentCopy, UnsentFile};

/// How long a delete waits after a file in it could not be kept.
const TRIED_AGAIN_AFTER_SECS: i64 = 1800;
/// What a copy whose bytes are not the ones that were staged has in its name.
const DAMAGED: &str = " (may be damaged)";

/// Something was kept that the person was not told of yet.
static WAS_KEPT: AtomicBool = AtomicBool::new(false);

/// Whether files were kept since the last call: what is saved in desktop.toml says how many, and where
/// (`Engine::recall_lost_folder_word`).
pub fn take_unsent_was_kept() -> bool {
    WAS_KEPT.swap(false, Ordering::SeqCst)
}

#[derive(Default)]
pub(super) struct Kept {
    files: usize,
    damaged: usize,
    folder: Option<PathBuf>,
}

impl EngineBridge {
    /// `file_id` was deleted for good on the server: its rows go, with what is left of it in the sync folder. Returns the
    /// ids that changed. A file in it that could not be kept holds the delete back ([`Self::retry_deletes_for_good`]).
    pub(super) fn delete_for_good(&self, sync_root: &Path, file_id: &str, now: i64) -> Result<Vec<String>, EngineError> {
        let gone = self.delete_once_kept(sync_root, file_id, |removed| {
            let ids: Vec<String> = removed.iter().map(|row| row.file_id.clone()).collect();
            let removed = leave_what_was_put_back(&self.db, sync_root, removed);
            remove_pruned_placeholders(&self.db, sync_root, &removed);
            ids
        })?;
        let mut keeping = self.db.unsent_keeping()?;
        if let Some(ids) = gone {
            if keeping.waiting.iter().any(|id| id == file_id) {
                keeping.waiting.retain(|id| id != file_id);
                keeping.busy &= !keeping.waiting.is_empty();
                self.db.set_unsent_keeping(&keeping)?;
            }
            return Ok(ids);
        }
        if !keeping.waiting.iter().any(|id| id == file_id) {
            keeping.waiting.push(file_id.to_string());
        }
        keeping.next_at = now + TRIED_AGAIN_AFTER_SECS;
        self.db.set_unsent_keeping(&keeping)?;
        // Until then it is what it was: an item in the Trash. One that was not there yet goes there now.
        let _landing = trash_landing();
        let put_back = self.db.put_back_here()?;
        let mut marked = self.db.mark_subtree_trashing(file_id)?;
        let ids = marked.iter().map(|row| row.file_id.clone()).collect();
        // One that was put back here is in the Trash again: its files stay, as after the delete itself.
        for row in &mut marked {
            row.was_trashing = put_back.contains(&row.file_id);
        }
        let marked = leave_what_was_put_back(&self.db, sync_root, marked);
        remove_pruned_placeholders(&self.db, sync_root, &marked);
        Ok(ids)
    }

    /// The deletes that wait for a file that could not be kept, once their time is over. One row is read when there is none.
    pub(super) fn retry_deletes_for_good(&self, sync_root: &Path, now: i64) -> Result<Vec<String>, EngineError> {
        let keeping = self.db.unsent_keeping()?;
        // A wait longer than the longest: the clock was set back.
        let waits = keeping.next_at > now && keeping.next_at <= now + TRIED_AGAIN_AFTER_SECS;
        if keeping.waiting.is_empty() || waits {
            return Ok(Vec::new());
        }
        let mut changed = Vec::new();
        for file_id in &keeping.waiting {
            changed.extend(self.delete_for_good(sync_root, file_id, now)?);
        }
        Ok(changed)
    }

    /// The rows of `file_id` and what is in it go, once every file in it that was never sent is somewhere else; `finish`
    /// gets them before another trash can land. `None`: one could not be kept, and nothing was deleted.
    pub(super) fn delete_once_kept<R>(
        &self,
        sync_root: &Path,
        file_id: &str,
        finish: impl FnOnce(Vec<PrunedRow>) -> R,
    ) -> Result<Option<R>, rusqlite::Error> {
        let mut kept = Kept::default();
        // The staged copies that now have a copy.
        let mut copied: HashSet<String> = HashSet::new();
        // Again when a save came in meanwhile.
        for _ in 0..4 {
            let landing = trash_landing();
            let mut outcome = self.db.delete_file_subtree_once_kept(file_id, &copied)?;
            let mut to_copy = Vec::new();
            if let SubtreeDelete::Unsent(files) = outcome {
                let mut settled = copied.clone();
                for file in files {
                    if self.has_its_bytes_here(sync_root, &file)? {
                        settled.extend(file.copies.iter().map(|copy| copy.payload_path.clone()));
                    } else {
                        to_copy.push(file);
                    }
                }
                outcome = if to_copy.is_empty() {
                    self.db.delete_file_subtree_once_kept(file_id, &settled)?
                } else {
                    SubtreeDelete::Unsent(Vec::new())
                };
            }
            if let SubtreeDelete::Done(rows) = outcome {
                let done = finish(rows);
                drop(landing);
                self.after_the_delete(&copied, kept)?;
                return Ok(Some(done));
            }
            // Large files take long: a delete in the app does not wait for them.
            drop(landing);
            for file in to_copy {
                if self.is_stopping() {
                    return Ok(None);
                }
                if let Err(why) = self.keep_unsent(sync_root, &file, &mut kept) {
                    tracing::warn!(
                        file_id = %file.row.file_id,
                        reason = why,
                        "a file that was never sent could not be kept; the delete of its folder waits"
                    );
                    return Ok(None);
                }
                copied.extend(file.copies.into_iter().map(|copy| copy.payload_path));
            }
        }
        Ok(None)
    }

    /// Whether the bytes of `file` stay on this PC without its staged copy: in the file at its place, or in the copy that
    /// was made when that file went. A file of an item that is not in the Trash that was changed since it was staged holds
    /// the later save, and what removes it keeps those (`remove_pruned_entry`).
    fn has_its_bytes_here(&self, sync_root: &Path, file: &UnsentFile) -> Result<bool, rusqlite::Error> {
        let Some(staged) = file.copies.first().map(|copy| copy.payload_path.as_str()) else {
            return Ok(true);
        };
        let row = &file.row;
        let recorded = self.db.staged_payload_hash(staged)?;
        if let Some(recorded) = &recorded
            && self.db.was_kept_as_a_copy(&row.file_id, recorded)?
        {
            return Ok(true);
        }
        let Some(place) = Self::placeholder_path_under(sync_root, row.entry_path()) else {
            return Ok(false);
        };
        if !wholly_here(&place)
            || !matches!(crate::name_alias::conflict_below(sync_root, &place), Ok(None))
            || !is_items_own(&self.db, &place, &row.file_id)
        {
            return Ok(false);
        }
        let Ok(here) = sha256_file_hex(&place) else {
            return Ok(false);
        };
        let agreed = row.local_hash.as_ref().or(row.fetched_hash.as_ref());
        Ok(recorded.or_else(|| sha256_file_hex(Path::new(staged)).ok()).as_ref() == Some(&here)
            || (!row.was_trashing && agreed != Some(&here)))
    }

    /// The newest staged copy of `file` that is what was staged, else the newest there is, goes into the kept folder. A
    /// copy that is gone has nothing to keep.
    pub(super) fn keep_unsent(&self, sync_root: &Path, file: &UnsentFile, kept: &mut Kept) -> Result<(), &'static str> {
        let mut damaged = None;
        for copy in &file.copies {
            let hash = match sha256_file_hex(Path::new(&copy.payload_path)) {
                Ok(hash) => hash,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return Err("unreadable"),
            };
            let recorded = self.db.staged_payload_hash(&copy.payload_path).map_err(|_| "database")?;
            if recorded.is_some_and(|recorded| recorded != hash) {
                damaged.get_or_insert((copy, hash));
                continue;
            }
            self.copy_out(sync_root, file, copy, &hash, false, kept)?;
            kept.files += 1;
            return Ok(());
        }
        if let Some((copy, hash)) = damaged {
            self.copy_out(sync_root, file, copy, &hash, true, kept)?;
            kept.damaged += 1;
        }
        Ok(())
    }

    /// The bytes of `copy` (`hash`) in a new file at the file's own path in the kept folder, `name (2)` when another file has
    /// the name. One that holds the same bytes already is it.
    fn copy_out(
        &self,
        sync_root: &Path,
        file: &UnsentFile,
        copy: &UnsentCopy,
        hash: &str,
        damaged: bool,
        kept: &mut Kept,
    ) -> Result<(), &'static str> {
        let metadata = copy.metadata_json.as_deref().and_then(|text| serde_json::from_str(text).ok());
        // An Office save an older version staged: the document itself is kept.
        let document = if metadata.as_ref().is_some_and(is_sealed_office) {
            let op = self.db.get_operation(&copy.op_id).map_err(|_| "database")?.ok_or("database")?;
            let plain = self.open_sealed_office(&op, Path::new(&copy.payload_path), None).map_err(|_| "sealed")?;
            Some(plain)
        } else {
            None
        };
        let hash = document.as_ref().map_or_else(|| hash.to_string(), |plain| sha256_hex(plain));
        let folder = self.folder_for_unsent(sync_root)?;
        kept.folder = Some(folder.clone());
        let mut path = kept_relative_path(Some(&file.row.path), &copy.op_id, KeptRole::Newest);
        if cfg!(windows) {
            for part in &mut path {
                *part = crate::app::owned_state::parked_exit_api::part_windows_takes(part);
            }
        }
        let mut name = path.pop().ok_or("name")?;
        if damaged {
            name = with_suffix(&name, DAMAGED);
        }
        let dir = path.iter().fold(folder.clone(), |at, part| at.join(part));
        let dir = if std::fs::create_dir_all(&dir).is_ok() { dir } else { folder };
        // Under its own name only once it is whole and on the disk. What a stop left is made again.
        let temp = dir.join(format!(".{}.tmp", file.row.file_id));
        let _ = std::fs::remove_file(&temp);
        for n in 1..1000 {
            let to = dir.join(if n == 1 { name.clone() } else { with_suffix(&name, &format!(" ({n})")) });
            if std::fs::symlink_metadata(&to).is_ok() {
                if sha256_file_hex(&to).is_ok_and(|there| there == hash) {
                    let _ = std::fs::remove_file(&temp);
                    return Ok(());
                }
                continue;
            }
            if std::fs::symlink_metadata(&temp).is_err() {
                let written = match &document {
                    Some(plain) => write_document(plain, &temp).map(|()| hash.clone()),
                    None => std::fs::File::open(&copy.payload_path)
                        .and_then(|mut source| super::landing::write_flushed(&mut source, &temp)),
                };
                if written.map_err(|_| "copy")? != hash {
                    let _ = std::fs::remove_file(&temp);
                    return Err("copy");
                }
            }
            match move_no_replace(&temp, &to) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => {
                    let _ = std::fs::remove_file(&temp);
                    return Err("name");
                }
            }
        }
        let _ = std::fs::remove_file(&temp);
        Err("name")
    }

    /// The dated folder the copies go in: the one of a delete that is not done yet, the one the person still has to be told
    /// of (the card names one folder for all its files), else today's. Written down before anything is copied into it.
    fn folder_for_unsent(&self, sync_root: &Path) -> Result<PathBuf, &'static str> {
        let mut keeping = self.db.unsent_keeping().map_err(|_| "database")?;
        let there = |folder: &String| Path::new(folder).is_dir();
        let of_today = |folder: &String| {
            let today = chrono::Local::now().format("%Y-%m-%d").to_string();
            Path::new(folder).file_name().is_some_and(|name| name.to_string_lossy().starts_with(&today))
        };
        let folder = if keeping.busy {
            keeping.folder.clone().filter(there)
        } else {
            let config = DesktopConfig::load_for(self.identity).ok();
            let untold = config.and_then(|config| config.kept_unsent_untold?.folder);
            untold.filter(there).or_else(|| keeping.folder.clone().filter(of_today).filter(there))
        };
        if let Some(folder) = folder {
            if !keeping.busy {
                keeping.folder = Some(folder.clone());
                keeping.busy = true;
                self.db.set_unsent_keeping(&keeping).map_err(|_| "database")?;
            }
            return Ok(folder.into());
        }
        // On a Mac the folder the engine works in is private to the app: nobody finds a folder beside it.
        let beside = sync_root.parent().filter(|_| cfg!(test) || !cfg!(target_os = "macos"));
        let folder = match beside.and_then(|beside| crate::app::new_kept_folder(beside).ok()) {
            Some(folder) => folder,
            // A test never writes in the real one.
            None if cfg!(test) => return Err("folder"),
            None => {
                let all = kept_root_for_this_app(self.identity).ok_or("folder")?;
                std::fs::create_dir_all(&all).map_err(|_| "folder")?;
                let event = event_folder_name(chrono::Local::now());
                (1..1000)
                    .map(|n| all.join(if n == 1 { event.clone() } else { format!("{event} ({n})") }))
                    .find(|folder| std::fs::create_dir(folder).is_ok())
                    .ok_or("folder")?
            }
        };
        keeping.folder = Some(folder.to_string_lossy().into_owned());
        keeping.busy = true;
        self.db.set_unsent_keeping(&keeping).map_err(|_| "database")?;
        Ok(folder)
    }

    /// The changes are gone from the queue: the staged copies that were copied go, and the person is told.
    fn after_the_delete(&self, copied: &HashSet<String>, kept: Kept) -> Result<(), rusqlite::Error> {
        if copied.is_empty() {
            return Ok(());
        }
        for staged in copied.iter().map(Path::new) {
            if crate::is_disposable_cache_path(self.identity, staged) {
                crate::staged_payload::remove_or_log(&self.db, staged);
            }
        }
        let mut keeping = self.db.unsent_keeping()?;
        if keeping.busy && keeping.waiting.is_empty() {
            keeping.busy = false;
            self.db.set_unsent_keeping(&keeping)?;
        }
        let Some(folder) = kept.folder else {
            return Ok(());
        };
        tracing::info!(files = kept.files, damaged = kept.damaged, "files that were never sent were kept before their folder was deleted");
        let saved = DesktopConfig::update_for(self.identity, |config| {
            let note = config.kept_unsent_untold.get_or_insert_default();
            note.files += kept.files;
            note.damaged += kept.damaged;
            note.folder = Some(folder.to_string_lossy().into_owned());
            (true, ())
        });
        match saved {
            Ok(()) => WAS_KEPT.store(true, Ordering::SeqCst),
            Err(_) => tracing::warn!("where files that were never sent are could not be saved; they are kept"),
        }
        Ok(())
    }
}

/// `plain` in the new file `to`, flushed. Nothing is left when it fails.
fn write_document(plain: &[u8], to: &Path) -> std::io::Result<()> {
    use std::io::Write;
    let mut out = std::fs::OpenOptions::new().write(true).create_new(true).open(to)?;
    let written = out.write_all(plain).and_then(|()| out.sync_all());
    drop(out);
    written.inspect_err(|_| {
        let _ = std::fs::remove_file(to);
    })
}
