//! Saving a secret (the master key words, the backup codes) to a file the person chose: the platform's save panel
//! names the place, the text is written to that path and nowhere else (no temp copy), and the buffer is wiped after.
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
pub fn save_text(platform: &dyn Platform, name: &str, text: Zeroizing<String>) -> Result<Option<PathBuf>, String> {
    let dest = match platform.pick_save_path(name, super::viewer_save::start_folder()) {
        SaveAnswer::Chosen(dest) => dest,
        SaveAnswer::Cancelled => return Ok(None),
        SaveAnswer::Failed => return Err(NOT_SAVED.into()),
    };
    write_private(&dest, text.as_bytes()).map_err(|()| NOT_SAVED.to_string())?;
    Ok(Some(dest))
}

fn write_private(dest: &Path, bytes: &[u8]) -> Result<(), ()> {
    write_private_with(dest, bytes, |f, bytes| f.write_all(bytes).and_then(|()| f.sync_all()))
}

/// [`write_private`] with the write itself as `write` (a test makes it fail half way).
///
/// - The file is private to the person before the first byte lands: `0600` at creation, and `set_permissions` on the
///   open file as well, because a REPLACED file keeps the mode it had (a 0644 file would carry the secret readable by
///   others). A mode that cannot be set fails the save.
/// - A write that fails leaves no partial secret under the chosen name: a file that was not there is removed; a file
///   that was there gets its old bytes back (read before the first one is replaced), or, when they could not be read,
///   is left empty.
fn write_private_with(
    dest: &Path,
    bytes: &[u8],
    write: impl FnOnce(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
) -> Result<(), ()> {
    let existed = dest.exists();
    // Before anything is truncated: what the replaced file held.
    let old = if existed {
        std::fs::read(dest).ok().map(Zeroizing::new)
    } else {
        None
    };
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = match options.open(dest) {
        Ok(file) => file,
        // Not opened: nothing was truncated, nothing was written.
        Err(_) => return Err(()),
    };
    let end = private_mode(&file).and_then(|()| write(&mut file, bytes));
    if end.is_err() {
        match (existed, old) {
            (false, _) => {
                drop(file);
                let _ = std::fs::remove_file(dest);
            }
            (true, Some(old)) => {
                use std::io::Seek;
                let _ = file.set_len(0);
                let _ = file.rewind();
                let _ = file.write_all(&old).and_then(|()| file.sync_all());
            }
            (true, None) => {
                let _ = file.set_len(0);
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
        // A whole write works.
        write_private(&old, b"twelve words here").unwrap();
        assert_eq!(std::fs::read(&old).unwrap(), b"twelve words here");
    }
}
