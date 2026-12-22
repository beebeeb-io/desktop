//! Saving a secret (the master key words, the backup codes) to a file the person chose: the platform's save panel
//! names the place, the text is written to that path itself (a sandboxed app is granted that file only, never a sibling), private, and a failure puts back the old file, or none. The buffer is wiped after.
//!
//! Must not: log the text, the path or the name. The file is private to the person (0600 where the OS has modes).

use std::io::Write;
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use super::platform::{Platform, SaveAnswer};

/// What the person sees when the panel did not open or the write failed. Names no file.
pub const NOT_SAVED: &str = "The file could not be saved there";

/// Asks `platform` for a place for `name` and writes `text` there. `Ok(None)`: the person closed the panel.
/// `Ok(Some(path))`: written, whole. The path is the person's own: show it, never log it.
/// `still` is asked once the panel closed: `false` drops the text, nothing is written (`Ok(None)`).
pub fn save_text(
    platform: &dyn Platform,
    name: &str,
    text: Zeroizing<String>,
    still: impl FnOnce() -> bool,
) -> Result<Option<PathBuf>, String> {
    let dest = match platform.pick_save_path(name, super::viewer_save::start_folder()) {
        SaveAnswer::Chosen(dest) => dest,
        SaveAnswer::Cancelled => return Ok(None),
        SaveAnswer::Failed => return Err(NOT_SAVED.into()),
    };
    if !still() {
        return Ok(None);
    }
    write_private(&dest, text.as_bytes()).map_err(|()| NOT_SAVED.to_string())?;
    Ok(Some(dest))
}

fn write_private(dest: &Path, bytes: &[u8]) -> Result<(), ()> {
    write_private_with(dest, bytes, |f, bytes| f.write_all(bytes).and_then(|()| f.sync_all()))
}

/// [`write_private`] with the write itself as `write` (a test makes it fail half way).
///
/// - The sandboxed Mac app is granted the chosen file only, not its folder: nothing is created beside `dest`. The
///   text is written to `dest` itself, private (`0600`) from creation (a new file) or before the first byte (a
///   file the person chose to replace), synced.
/// - A failure puts back what was there: the old bytes of a file that existed, no file at all for one that did not.
///   No empty or partial file under the chosen name.
fn write_private_with(
    dest: &Path,
    bytes: &[u8],
    write: impl FnOnce(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
) -> Result<(), ()> {
    dest.file_name().ok_or(())?;
    // The person confirmed the replace in the save panel; keep the old bytes in memory so a failure can restore them.
    let old = match std::fs::read(dest) {
        Ok(old) => Some(Zeroizing::new(old)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err(()),
    };
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if old.is_some() {
        options.create(false);
    } else {
        options.create_new(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(dest).map_err(|_| ())?;
    let end = private_mode(&file)
        .and_then(|()| file.set_len(0))
        .and_then(|()| write(&mut file, bytes))
        .and_then(|()| file.sync_all());
    if end.is_err() {
        match &old {
            Some(old) => {
                let _ = file.set_len(0);
                let _ = std::io::Seek::rewind(&mut file);
                let _ = file.write_all(old);
            }
            None => {
                drop(file);
                let _ = std::fs::remove_file(dest);
            }
        }
        return Err(());
    }
    Ok(())
}

/// Only the person reads and writes the file, also when it already existed with another mode.
fn private_mode(file: &std::fs::File) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn half_then_fail(f: &mut std::fs::File, bytes: &[u8]) -> std::io::Result<()> {
        f.write_all(&bytes[..bytes.len() / 2])?;
        Err(std::io::Error::other("the disk is full"))
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_becomes_private_before_the_secret_lands() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("keys.txt");
        std::fs::write(&dest, "old").unwrap();
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o644)).unwrap();
        // The mode is already 0600 when the first byte is written.
        let seen = std::cell::Cell::new(0);
        write_private_with(&dest, b"twelve words", |f, bytes| {
            seen.set(f.metadata()?.permissions().mode() & 0o777);
            f.write_all(bytes)
        })
        .unwrap();
        assert_eq!(seen.get(), 0o600, "private before the first byte");
        assert_eq!(std::fs::read(&dest).unwrap(), b"twelve words");
        assert_eq!(std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o600);
    }

    /// The sandboxed Mac app is granted the chosen file only, not its folder: nothing beside it can be created.
    #[cfg(unix)]
    #[test]
    fn a_save_needs_nothing_beside_the_chosen_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("keys.txt");
        std::fs::write(&dest, "old").unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let probe = dir.path().join("probe");
        let can_create = std::fs::write(&probe, "").is_ok(); // root ignores the mode
        let done = write_private(&dest, b"twelve words");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        if can_create {
            return;
        }
        done.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"twelve words");
        assert_eq!(std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn a_failed_write_at_once_puts_the_old_file_back() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old.txt");
        std::fs::write(&old, "the earlier file").unwrap();
        assert!(write_private_with(&old, b"x", |_, _| Err(std::io::Error::other("no"))).is_err());
        assert_eq!(std::fs::read(&old).unwrap(), b"the earlier file");
    }

    #[test]
    fn a_failed_write_leaves_no_partial_secret() {
        let dir = tempfile::tempdir().unwrap();
        // A new file: gone again.
        let fresh = dir.path().join("new.txt");
        assert!(write_private_with(&fresh, b"twelve words here", half_then_fail).is_err());
        assert!(!fresh.exists(), "no half of a secret under the chosen name");
        // A replaced file: its old bytes come back.
        let old = dir.path().join("old.txt");
        std::fs::write(&old, "the earlier file").unwrap();
        assert!(write_private_with(&old, b"twelve words here", half_then_fail).is_err());
        assert_eq!(std::fs::read(&old).unwrap(), b"the earlier file");
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left.len(), 1, "no temp file left behind: {left:?}");
        // A whole write works.
        write_private(&old, b"twelve words here").unwrap();
        assert_eq!(std::fs::read(&old).unwrap(), b"twelve words here");
    }
}
