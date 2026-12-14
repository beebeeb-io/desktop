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
    let existed = dest.exists();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let end = options
        .open(dest)
        .and_then(|mut f| f.write_all(bytes).and_then(|()| f.sync_all()))
        .map_err(|_| ());
    if end.is_err() && !existed {
        let _ = std::fs::remove_file(dest);
    }
    end
}
