//! A staged copy that cannot be read, and that the person went on without at an account switch (`app::lost_folder_keep`):
//! it is never deleted. It is moved as it is into the kept folder, or, when the disk refuses that, stays where it was
//! staged. A note says so before the account's rows are cleared, because after that no row names the file and every
//! clean-up of staged copies would take it for one nothing needs.
//!
//! The note is a small file with the copy's own name in [`NOTES`], a folder beside the copies: no clean-up looks in a
//! folder there, and whoever holds a copy's path finds its note without a database. An empty note: the file stays here,
//! and [`is_left`] keeps it out of every clean-up. On a Mac the file is locked as well (Finder's "Locked"), so that an
//! older version, which knows no notes, leaves it too. A note with a path: the file was on its way to that place, so a
//! stop halfway can be put right ([`settle`]).
//!
//! Must not: read a copy's content, move over an existing file, or copy and delete instead of a move.

use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::io::{ErrorKind, Result, Write};
use std::path::{Path, PathBuf};

use crate::state_db::StateDb;

const NOTES: &str = ".left-in-place";

fn note_of(copy: &Path) -> Option<PathBuf> {
    Some(copy.parent()?.join(NOTES).join(copy.file_name()?))
}

/// Whether `copy` is to stay where it is. A note that is there but cannot be asked for counts.
pub fn is_left(copy: &Path) -> bool {
    note_of(copy).is_some_and(|note| match note.symlink_metadata() {
        Ok(_) => true,
        Err(error) => !matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::InvalidFilename),
    })
}

/// The names of every copy with a note in `folders`.
pub fn names_in<'a>(folders: impl IntoIterator<Item = &'a Path>) -> Result<Vec<OsString>> {
    let mut names = Vec::new();
    for folder in folders {
        let notes = match std::fs::read_dir(folder.join(NOTES)) {
            Ok(notes) => notes,
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => continue,
            Err(error) => return Err(error),
        };
        for note in notes {
            names.push(note?.file_name());
        }
    }
    Ok(names)
}

/// From here on `copy` stays where it is.
pub fn leave(copy: &Path) -> Result<()> {
    write_note(copy, None)?;
    set_locked(copy, true);
    Ok(())
}

/// Moves `copy` to `to` without reading it. The way back is noted first; a move that fails leaves the note, for
/// [`leave`] or [`forget`].
pub fn carry(copy: &Path, to: &Path) -> Result<()> {
    write_note(copy, Some(to))?;
    let moved = rename_untouched(copy, to);
    // A disk can report a fault after the move was made.
    if moved.is_err() && !(is_gone(copy) && is_there(to)) {
        return moved;
    }
    flush_folder(to);
    flush_folder(copy);
    Ok(())
}

/// Takes a [`carry`] back. `false`: the file is still at `to`, and its note stays.
pub fn carry_back(copy: &Path, to: &Path) -> bool {
    let back = rename_untouched(to, copy).is_ok();
    if back {
        flush_folder(copy);
        forget(copy);
    }
    back
}

/// The note goes: `copy` is an ordinary staged copy again, or is gone.
pub fn forget(copy: &Path) {
    set_locked(copy, false);
    let Some(note) = note_of(copy) else { return };
    let _ = std::fs::remove_file(&note);
    // Only an empty folder goes.
    if let Some(notes) = note.parent() {
        let _ = std::fs::remove_dir(notes);
    }
}

/// Before a start or a keep reads `db`: the notes of a switch that stopped halfway are taken back. A copy a row still
/// names is its account's to send: one that was moved goes back to its place, and no note keeps it from being cleaned up
/// once it is sent. For every other copy the switch was finished, and only the notes of files that are still here stay.
pub fn settle(db: &StateDb, folders: Vec<PathBuf>) {
    let Ok(named) = db.staged_copy_names() else {
        tracing::warn!("account switch: the files left in place could not be settled");
        return;
    };
    let named: Vec<PathBuf> = named.into_iter().map(PathBuf::from).collect();
    let folders: BTreeSet<PathBuf> =
        folders.into_iter().chain(named.iter().filter_map(|path| path.parent().map(Path::to_path_buf))).collect();
    let named: HashSet<OsString> = named.iter().filter_map(|path| path.file_name().map(ToOwned::to_owned)).collect();
    for folder in &folders {
        for name in names_in([folder.as_path()]).unwrap_or_default() {
            let copy = folder.join(&name);
            let gone = is_gone(&copy);
            if !named.contains(&name) {
                if gone {
                    forget(&copy);
                }
                continue;
            }
            match on_its_way_to(&copy) {
                Some(to) if gone && !is_gone(&to) => {
                    if !carry_back(&copy, &to) {
                        tracing::warn!("account switch: a file that was moved could not be put back");
                    }
                }
                _ => forget(&copy),
            }
        }
    }
}

fn is_gone(path: &Path) -> bool {
    matches!(path.symlink_metadata(), Err(error) if error.kind() == ErrorKind::NotFound)
}

fn is_there(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// macOS: the owner's lock on a file, under which nobody can delete, move or change it. Best effort: the note is what this
/// version goes by.
#[cfg(target_os = "macos")]
fn set_locked(copy: &Path, locked: bool) {
    use std::os::macos::fs::MetadataExt;
    use std::os::unix::ffi::OsStrExt;
    let Ok(metadata) = copy.symlink_metadata() else { return };
    let (was, lock) = (metadata.st_flags(), libc::UF_IMMUTABLE);
    let flags = if locked { was | lock } else { was & !lock };
    if flags == was || metadata.is_symlink() {
        return;
    }
    let Ok(path) = std::ffi::CString::new(copy.as_os_str().as_bytes()) else { return };
    // SAFETY: the path is NUL-terminated and lives for the call.
    let _ = unsafe { libc::chflags(path.as_ptr(), flags) };
}

#[cfg(not(target_os = "macos"))]
fn set_locked(_copy: &Path, _locked: bool) {}

fn on_its_way_to(copy: &Path) -> Option<PathBuf> {
    let to = std::fs::read(note_of(copy)?).ok()?;
    let to = String::from_utf8(to).ok().filter(|to| !to.is_empty())?;
    Some(PathBuf::from(to))
}

/// Writes the note so that it survives a power cut.
fn write_note(copy: &Path, to: Option<&Path>) -> Result<()> {
    let to = match to {
        Some(to) => to.to_str().ok_or(ErrorKind::InvalidFilename)?,
        None => "",
    };
    let note = note_of(copy).ok_or(ErrorKind::InvalidFilename)?;
    if let Some(notes) = note.parent() {
        std::fs::create_dir_all(notes)?;
        flush_folder(notes);
    }
    let mut file = std::fs::File::create(&note)?;
    file.write_all(to.as_bytes())?;
    file.sync_all()?;
    flush_folder(&note);
    Ok(())
}

/// The entry of `path` in its folder is on the disk. Windows writes it with the file.
pub fn flush_folder(path: &Path) {
    if let Some(folder) = path.parent() {
        let _ = std::fs::File::open(folder).and_then(|folder| folder.sync_all());
    }
}

/// A rename on the same disk that fails when something is at `to`: no byte is read, and another disk refuses.
fn rename_untouched(from: &Path, to: &Path) -> Result<()> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::ffi::OsStrExt;
        let c_path = |path: &Path| std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(std::io::Error::from);
        let (from, to) = (c_path(from)?, c_path(to)?);
        // SAFETY: both strings are NUL-terminated and live for the call.
        #[cfg(target_os = "macos")]
        let renamed = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
        // SAFETY: as above.
        #[cfg(target_os = "linux")]
        let renamed = unsafe {
            libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::RENAME_NOREPLACE)
        };
        if renamed == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    crate::engine_bridge::move_no_replace(from, to)
}

#[cfg(test)]
#[path = "left_in_place_tests.rs"]
mod tests;
