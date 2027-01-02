//! A small file of the app's own that is whole after the computer stopped at any moment: its bytes are on the disk
//! before it takes its name.
//!
//! Must not: log a path or what is in a file.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::staged_payload::{flush_entry, flush_file};

/// `bytes` take the place of what is at `path`: written beside it, flushed, then given its name. A stop at any moment
/// leaves the old file or the new one, whole, and so does a failure. Only this user can read the file.
pub fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let beside = beside(path);
    let placed = write_private(&beside, bytes).and_then(|()| std::fs::rename(&beside, path));
    if placed.is_err() {
        let _ = std::fs::remove_file(&beside);
    }
    placed?;
    entry(path);
    Ok(())
}

/// The bytes of the file at `path` are on the disk before anything done after this.
pub(crate) fn file(path: &Path) -> std::io::Result<()> {
    // Windows flushes only through a handle that may write.
    flush_file(&std::fs::OpenOptions::new().write(true).open(path)?)
}

/// The name of `path` is on the disk too, where that is a step of its own. The file has its name by now, so a folder
/// that cannot be flushed fails nothing.
pub(crate) fn entry(path: &Path) {
    let _ = flush_entry(path);
}

/// The whole file name with `.new` behind it, in the same folder.
fn beside(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".new");
    PathBuf::from(name)
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        // One that stood there keeps its own mode through the open.
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    flush_file(&file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_replaced_whole_and_nothing_stays_beside_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("note.txt");
        replace(&path, b"the first and longer text").expect("a new file");
        assert_eq!(std::fs::read(&path).expect("exists"), b"the first and longer text");
        replace(&path, b"short").expect("replaced");
        assert_eq!(std::fs::read(&path).expect("exists"), b"short");

        let names: Vec<_> = std::fs::read_dir(dir.path())
            .expect("the folder")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert_eq!(names, ["note.txt"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).expect("exists").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_failure_leaves_the_old_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("note.txt");
        std::fs::write(&path, b"old").expect("write");
        std::fs::create_dir(dir.path().join("note.txt.new")).expect("a folder in the way");
        assert!(replace(&path, b"new").is_err());
        assert_eq!(std::fs::read(&path).expect("exists"), b"old");
    }
}
