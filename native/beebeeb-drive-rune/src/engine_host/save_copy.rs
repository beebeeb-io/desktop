//! A copy of one file at a place the person chose: the viewer's "Save a copy…" and "Download to…", and Photos' Save to
//! PC (`shell::viewer_save`).
//!
//! Where the bytes come from:
//! - sync is on and the item's file is in the Beebeeb folder: copied from there, in chunks, whatever the size (on
//!   Windows reading a placeholder hydrates it as it is read). The path is the engine's own (`file_ops::item_path_for`),
//!   refused when another row's file sits at that place.
//! - otherwise: downloaded and decrypted in memory (`Engine::open_file_in_memory`), up to [`IN_MEMORY_MAX`]; a larger file
//!   is refused with words ([`SaveRefused::TooLarge`]), not cut short.
//!
//! The copy is written to a part file in the app's temp folder and put at the destination only when it is whole, the session of
//! the press is still the session and nobody cancelled. Any other end removes the part file: no partial file is ever
//! left at the destination, and a session that ended writes nothing at all.
//!
//! A copy of an item from somebody else's share gets the system's mark of a download (Windows and macOS), so the system
//! asks before a program in it runs. The person's own items never get it.
//!
//! Must not: log a path, a name or a byte. The words of a refusal name no file.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use beebeeb_engine::account::SessionGeneration;
use beebeeb_engine::app::viewer_api::OpenFileError;
use beebeeb_engine::app::{CredentialStores, Engine};
use beebeeb_engine::file_ops;
use beebeeb_engine::state_db::{Namespace, StateDb};

pub use super::viewer::IN_MEMORY_MAX;

/// What the copy reports as it goes: (bytes written, bytes in all). Cheap.
pub type Progress = dyn Fn(u64, u64) + Send + Sync + 'static;

/// Why a copy was not made. Nothing is left at the destination in any case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveRefused {
    /// The session of the press is not the session any more (a lock, a sign-out, another account).
    NotSignedIn,
    /// The person (or the window leaving) stopped it.
    Cancelled,
    /// Sync is off and the file is larger than what is decrypted in memory: `limit` bytes.
    TooLarge { limit: u64 },
    /// Beebeeb could not be reached.
    Offline,
    /// The file is gone, or no longer shared with this account.
    NotThere,
    /// The place is inside the Beebeeb folder: a copy is not renamed in there (it would skip the 8.3-alias check).
    InSyncRoot,
    /// The place could not be written (full, no right to write, in use) or the copy could not be read.
    Failed,
}

impl SaveRefused {
    /// The words for the person, naming no file and no folder.
    pub fn words(self) -> String {
        match self {
            Self::NotSignedIn => "Not saved: you are not signed in any more".into(),
            Self::Cancelled => "Not saved: stopped".into(),
            Self::TooLarge { limit } => format!(
                "Not saved: with sync off, files over {} MB cannot be saved from here. Turn sync on, or download it from the web app",
                limit / (1024 * 1024)
            ),
            Self::Offline => "Not saved: Beebeeb could not be reached".into(),
            Self::NotThere => "Not saved: the file is gone or no longer shared with you".into(),
            Self::InSyncRoot => {
                "Not saved: save the copy outside the Beebeeb folder, or use Save to keep it in Beebeeb".into()
            }
            Self::Failed => "Not saved: the copy could not be written there".into(),
        }
    }
}

/// What the shell asks for a copy: the engine behind it is generic over the credential stores, the shell is not.
pub trait CopySaver: Send + Sync {
    /// The session now (`Engine::session_turn`): it moves at every sign-in, unlock, lock and sign-out.
    fn turn(&self) -> SessionGeneration;
    /// [`save_copy`] on this engine.
    fn save(
        &self,
        session: SessionGeneration,
        file_id: &str,
        dest: &Path,
        progress: &Progress,
        cancel: &AtomicBool,
    ) -> Result<(), SaveRefused>;
}

/// The running app's saver, on its one engine handle.
pub struct EngineSaver<C: CredentialStores>(pub Arc<Engine<C>>);

impl<C: CredentialStores + 'static> CopySaver for EngineSaver<C> {
    fn turn(&self) -> SessionGeneration {
        self.0.session_turn()
    }
    fn save(
        &self,
        session: SessionGeneration,
        file_id: &str,
        dest: &Path,
        progress: &Progress,
        cancel: &AtomicBool,
    ) -> Result<(), SaveRefused> {
        save_copy(&self.0, session, file_id, dest, progress, cancel)
    }
}

/// Copies the file `file_id` to `dest` for `session` (the session of the press). Blocks: run it on a worker.
pub fn save_copy<C: CredentialStores>(
    engine: &Engine<C>,
    session: SessionGeneration,
    file_id: &str,
    dest: &Path,
    progress: &Progress,
    cancel: &AtomicBool,
) -> Result<(), SaveRefused> {
    let still = || engine.session_turn() == session;
    if let Ok(root) = engine.sync_root()
        && inside_root(dest, &root)
    {
        return Err(SaveRefused::InSyncRoot);
    }
    // Read before the copy: the row may be gone by the time the bytes are here.
    let from_a_share = engine
        .local_state_for_changes()
        .and_then(|state| state.with(|db| is_from_a_share(db, file_id)))
        .unwrap_or(false);
    place_copy(dest, from_a_share, &still, cancel, |out| {
        if let Some(source) = kept_path(engine, file_id) {
            return copy_stream(&source, out, &still, cancel, progress);
        }
        let opened = engine
            .open_file_in_memory(file_id, IN_MEMORY_MAX, progress, cancel)
            .map_err(open_refused)?;
        if opened.session != session {
            return Err(SaveRefused::NotSignedIn);
        }
        let total = opened.bytes.len() as u64;
        write_all(out, &opened.bytes, &still, cancel)?;
        progress(total, total);
        Ok(())
    })
}

/// Whether the item is of a share another account owns. A row that is not there or cannot be read counts as not.
pub(super) fn is_from_a_share(db: &StateDb, file_id: &str) -> bool {
    matches!(db.get_file_contract_state(file_id), Ok(Some(contract)) if contract.namespace == Namespace::SharedWithMe)
}

/// [`place`], and the mark of a download on the copy when the item is `from_a_share`. A mark that cannot be set (a
/// volume without room for one) is a line in the log: the copy is whole and counts as saved.
fn place_copy(
    dest: &Path,
    from_a_share: bool,
    still: &dyn Fn() -> bool,
    cancel: &AtomicBool,
    fill: impl FnOnce(&mut File) -> Result<(), SaveRefused>,
) -> Result<(), SaveRefused> {
    place(dest, still, cancel, fill)?;
    if from_a_share && !mark_as_download(dest) {
        tracing::warn!("files: the saved copy could not be marked as a download");
    }
    Ok(())
}

/// The system's own mark of a download on `file`; `false` when it could not be set.
#[cfg(target_os = "windows")]
fn mark_as_download(file: &Path) -> bool {
    beebeeb_engine::windows_cf::mark_of_web::mark(file).is_ok()
}

#[cfg(target_os = "macos")]
fn mark_as_download(file: &Path) -> bool {
    crate::shell::platform::macos::macos_fp::open::mark_as_download(file)
}

/// Linux has no such mark, so there is nothing to set and nothing that failed.
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn mark_as_download(_file: &Path) -> bool {
    true
}

/// Whether `dest` is at or below `root`. The destination itself may not exist yet, so its folder is resolved; a
/// destination whose folder cannot be resolved is compared as written.
fn inside_root(dest: &Path, root: &Path) -> bool {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let folder = dest.parent().map(Path::to_path_buf).unwrap_or_default();
    let folder = folder.canonicalize().unwrap_or(folder);
    let name = dest.file_name().map(PathBuf::from).unwrap_or_default();
    folder.join(name).starts_with(&root)
}

/// The item's file in the Beebeeb folder, while sync is on and the file is there.
fn kept_path<C: CredentialStores>(engine: &Engine<C>, file_id: &str) -> Option<PathBuf> {
    if !engine.is_syncing() {
        return None;
    }
    let root = engine.sync_root().ok()?;
    let path = engine
        .local_state_for_changes()
        .ok()?
        .with(|db| {
            let entry = file_ops::resolve(db, file_id).ok()?;
            if entry.is_dir() {
                return None;
            }
            file_ops::item_path_for(db, &root, &entry).ok()
        })
        .ok()??;
    path.is_file().then_some(path)
}

fn open_refused(error: OpenFileError) -> SaveRefused {
    match error {
        OpenFileError::TooLarge { .. } | OpenFileError::OverLimit => SaveRefused::TooLarge { limit: IN_MEMORY_MAX },
        OpenFileError::Cancelled => SaveRefused::Cancelled,
        OpenFileError::NotSignedIn | OpenFileError::SessionEnded | OpenFileError::NotYours => SaveRefused::NotSignedIn,
        OpenFileError::NotFound | OpenFileError::NoAccess => SaveRefused::NotThere,
        OpenFileError::Offline => SaveRefused::Offline,
        _ => SaveRefused::Failed,
    }
}

const CHUNK: usize = 256 * 1024;

fn stopped(still: &dyn Fn() -> bool, cancel: &AtomicBool) -> Result<(), SaveRefused> {
    if cancel.load(Ordering::SeqCst) {
        return Err(SaveRefused::Cancelled);
    }
    if !still() {
        return Err(SaveRefused::NotSignedIn);
    }
    Ok(())
}

fn write_all(out: &mut File, bytes: &[u8], still: &dyn Fn() -> bool, cancel: &AtomicBool) -> Result<(), SaveRefused> {
    for chunk in bytes.chunks(CHUNK) {
        stopped(still, cancel)?;
        out.write_all(chunk).map_err(|_| SaveRefused::Failed)?;
    }
    Ok(())
}

/// Streams `source` into `out`, asking `still` and `cancel` between chunks.
fn copy_stream(
    source: &Path,
    out: &mut File,
    still: &dyn Fn() -> bool,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64, u64),
) -> Result<(), SaveRefused> {
    let mut input = File::open(source).map_err(|_| SaveRefused::Failed)?;
    let total = input.metadata().map(|m| m.len()).map_err(|_| SaveRefused::Failed)?;
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    loop {
        stopped(still, cancel)?;
        let n = input.read(&mut buf).map_err(|_| SaveRefused::Failed)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|_| SaveRefused::Failed)?;
        done += n as u64;
        progress(done, total.max(done));
    }
    Ok(())
}

/// The part file of a save to `dest`.
///
/// macOS: a new name in the app's own temp folder (inside the container on a sandboxed Mac). It is never put beside the
/// destination there: the save panel grants the chosen path only, not its folder, so a sibling is refused.
#[cfg(target_os = "macos")]
fn part_of(_dest: &Path) -> PathBuf {
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(".beebeeb-part-{}-{nanos}-{n}", std::process::id()))
}

/// Windows and Linux: the part file next to `dest` (no sandbox there), renamed over it when whole.
#[cfg(not(target_os = "macos"))]
fn part_of(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".beebeeb-part");
    dest.with_file_name(name)
}

/// Windows and Linux: a rename over `dest`, as before. A part file that stays behind is removed by `place`.
#[cfg(not(target_os = "macos"))]
fn put_in_place(part: &Path, dest: &Path) -> Result<(), SaveRefused> {
    std::fs::rename(part, dest).map_err(|_| SaveRefused::Failed)
}

/// macOS: puts the whole part file at `dest`: a rename when the volume and the sandbox allow it (atomic), else a copy
/// into `dest` itself, which the chosen path's grant covers ([`replace_by_copy`]).
#[cfg(target_os = "macos")]
fn put_in_place(part: &Path, dest: &Path) -> Result<(), SaveRefused> {
    if std::fs::rename(part, dest).is_ok() {
        return Ok(());
    }
    replace_by_copy(part, dest, |part, out| {
        let mut input = File::open(part)?;
        std::io::copy(&mut input, out)?;
        Ok(())
    })
}

/// Writes the part file's bytes into `dest` itself with `copy` (the sandbox grants the chosen path, not a sibling,
/// so a rename is out of reach). The destination's old bytes are never lost to a copy that fails: a file that was
/// there is read first and given back when the copy fails (when its bytes cannot be read first, nothing is truncated
/// and the save is refused); a file that was not there is removed again.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn replace_by_copy(
    part: &Path,
    dest: &Path,
    copy: impl FnOnce(&Path, &mut File) -> std::io::Result<()>,
) -> Result<(), SaveRefused> {
    let existed = dest.exists();
    let old = if existed {
        Some(std::fs::read(dest).map_err(|_| SaveRefused::Failed)?)
    } else {
        None
    };
    let mut out = match std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(dest) {
        Ok(out) => out,
        Err(_) => return Err(SaveRefused::Failed),
    };
    let copied = copy(part, &mut out).and_then(|()| out.sync_all());
    if copied.is_ok() {
        return Ok(());
    }
    match old {
        Some(old) => {
            use std::io::Seek;
            let _ = out.set_len(0);
            let _ = out.rewind();
            let _ = out.write_all(&old).and_then(|()| out.sync_all());
        }
        None => {
            drop(out);
            let _ = std::fs::remove_file(dest);
        }
    }
    Err(SaveRefused::Failed)
}

/// Runs `fill` on a new part file (next to `dest`; in the temp folder on a Mac) and puts it at `dest` only when `fill`
/// finished, nobody cancelled and `still` holds. Any other end removes the part file. Nothing is created when `still`
/// fails first.
fn place(
    dest: &Path,
    still: &dyn Fn() -> bool,
    cancel: &AtomicBool,
    fill: impl FnOnce(&mut File) -> Result<(), SaveRefused>,
) -> Result<(), SaveRefused> {
    stopped(still, cancel)?;
    let part = part_of(dest);
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)
        .map_err(|_| SaveRefused::Failed)?;
    let end = fill(&mut out)
        .and_then(|()| out.sync_all().map_err(|_| SaveRefused::Failed))
        .and_then(|()| stopped(still, cancel));
    drop(out);
    let end = end.and_then(|()| put_in_place(&part, dest));
    if end.is_err() || cfg!(target_os = "macos") {
        // (A Mac's part file stays after a rename that was refused and a copy that worked.)
        let _ = std::fs::remove_file(&part);
    }
    end
}

#[cfg(test)]
#[path = "save_copy_tests.rs"]
mod tests;
