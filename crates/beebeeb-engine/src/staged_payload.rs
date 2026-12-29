//! Durable ownership of plaintext copies, including work cancelled before an
//! upload session exists. Rows survive failed unlink and operation/resume purges.
use crate::state_db::StateDb;
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

// Which copies nothing names can go, and which stay as changes that were never sent.
pub mod unfinished;

/// The bytes of a staged copy are not the bytes that were staged (M13: a power cut, a bad disk). It is never sent.
#[derive(Debug)]
pub struct StagedCopyDamaged;

impl std::fmt::Display for StagedCopyDamaged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("staged upload payload is damaged")
    }
}

impl std::error::Error for StagedCopyDamaged {}

/// Compares the bytes an upload seals with the hash its staged copy was given (M13), as they are read: what is
/// compared is what is sent, and a large copy is not read twice. The caller asks [`Self::verify`] when the last chunk
/// was read and before it is sent, so a session with every chunk acknowledged always holds a whole copy.
pub struct CopyCheck {
    expected: String,
    seen: Arc<Mutex<sha2::Sha256>>,
}

impl CopyCheck {
    pub fn new(expected: String) -> Self {
        use sha2::Digest;
        Self {
            expected,
            seen: Arc::new(Mutex::new(sha2::Sha256::new())),
        }
    }

    /// `source`, with every byte read from it taken into the hash.
    pub fn read<R: Read + Send + 'static>(&self, source: R) -> impl Read + Send + 'static {
        HashedRead {
            source,
            seen: self.seen.clone(),
        }
    }

    /// Whether the bytes read so far are the whole copy as it was staged.
    pub fn verify(&self) -> Result<(), StagedCopyDamaged> {
        use sha2::Digest;
        let seen = self.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if format!("{:x}", seen.finalize()) == self.expected {
            Ok(())
        } else {
            Err(StagedCopyDamaged)
        }
    }
}

struct HashedRead<R> {
    source: R,
    seen: Arc<Mutex<sha2::Sha256>>,
}

impl<R: Read> Read for HashedRead<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use sha2::Digest;
        let n = self.source.read(buf)?;
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .update(&buf[..n]);
        Ok(n)
    }
}

pub struct StagedPayload {
    db: Arc<StateDb>,
    path: String,
    source: PathBuf,
    /// Set by [`StagedPayload::copy_from_file`]: the open source, which the
    /// drop compares against instead of re-opening `source` by path.
    source_file: Option<std::fs::File>,
    retained: bool,
    /// Let go of after [`Drop`] settled the copy, or [`StagedPayload::retain`] was told its accept committed.
    _being_made: unfinished::BeingMade,
}
impl StagedPayload {
    /// The copy is on the disk (flushed, its directory entry too) and its hash is recorded when this returns: the
    /// queue row that names it is written after, so a power cut never leaves a row whose copy did not make it (M13).
    pub fn copy(db: Arc<StateDb>, source: &Path, root: PathBuf) -> anyhow::Result<Self> {
        anyhow::ensure!(source.is_file(), "Upload source is not a file");
        std::fs::create_dir_all(&root)?;
        let path = root
            .join(uuid::Uuid::new_v4().to_string())
            .to_string_lossy()
            .into_owned();
        let being_made = unfinished::BeingMade::at(&path);
        // Journal BEFORE creating any plaintext; a crash cannot orphan the copy.
        db.track_staged_payload(&path, Some(&source.to_string_lossy()), false)?;
        let staged = Self {
            db,
            path,
            source: source.to_path_buf(),
            source_file: None,
            retained: false,
            _being_made: being_made,
        };
        let hash = copy_open_file(&std::fs::File::open(source)?, Path::new(&staged.path))?;
        staged.record_hash(hash)?;
        Ok(staged)
    }
    /// [`Self::copy`] from a file the caller already holds open and checked
    /// (the macOS handed-over Finder write contents, opened without following
    /// links). Only that descriptor is read; `source` is the journal's label
    /// and is never opened.
    pub fn copy_from_file(
        db: Arc<StateDb>,
        file: &std::fs::File,
        source: &Path,
        root: PathBuf,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(file.metadata()?.is_file(), "Upload source is not a file");
        let source_file = file.try_clone()?;
        std::fs::create_dir_all(&root)?;
        let path = root
            .join(uuid::Uuid::new_v4().to_string())
            .to_string_lossy()
            .into_owned();
        let being_made = unfinished::BeingMade::at(&path);
        // Journal BEFORE creating any plaintext; a crash cannot orphan the copy.
        db.track_staged_payload(&path, Some(&source.to_string_lossy()), false)?;
        let staged = Self {
            db,
            path,
            source: source.to_path_buf(),
            source_file: Some(source_file),
            retained: false,
            _being_made: being_made,
        };
        let hash = copy_open_file(file, Path::new(&staged.path))?;
        staged.record_hash(hash)?;
        Ok(staged)
    }
    /// Records the copy's `hash` (`None`: a clone too large to read here). A copy of another staged copy ("Keep both")
    /// is refused when the bytes are not the ones that one was staged with: a new hash would hide the damage.
    fn record_hash(&self, hash: Option<String>) -> anyhow::Result<()> {
        if let Some(expected) = self.db.staged_payload_hash(&self.source.to_string_lossy())? {
            let hash = match &hash {
                Some(hash) => hash.clone(),
                None => crate::engine_bridge::sha256_file_hex(Path::new(&self.path))?,
            };
            anyhow::ensure!(hash == expected, StagedCopyDamaged);
        }
        if let Some(hash) = hash {
            self.db.set_staged_payload_hash(&self.path, &hash)?;
        }
        Ok(())
    }
    /// SHA-256 (hex) of the copy: the recorded one, else (a large clone) read now and recorded.
    pub fn content_hash(&self) -> anyhow::Result<String> {
        if let Some(hash) = self.db.staged_payload_hash(&self.path)? {
            return Ok(hash);
        }
        let hash = crate::engine_bridge::sha256_file_hex(Path::new(&self.path))?;
        self.db.set_staged_payload_hash(&self.path, &hash)?;
        Ok(hash)
    }
    pub fn path(&self) -> &str {
        &self.path
    }
    pub fn retain(mut self) {
        self.retained = true;
    }
}
impl Drop for StagedPayload {
    fn drop(&mut self) {
        if self.retained {
            return;
        }
        // Never discard the only unsynced copy if the original disappeared or
        // changed during the upload. Its journal blocks sign-out for recovery.
        // A copy taken from an open file is compared with that file: its
        // directory entry may already be gone, its contents are not.
        let duplicate = match &self.source_file {
            Some(file) => same_bytes_as_open_file(Path::new(&self.path), file),
            None => same_bytes(Path::new(&self.path), &self.source),
        }
        .unwrap_or(false);
        if (!Path::new(&self.path).exists() || duplicate)
            && let Err(error) = remove(&self.db, Path::new(&self.path))
        {
            tracing::warn!(
                reason = crate::engine_bridge::error_category(error.as_ref()),
                "staged payload cleanup deferred; journal retained"
            );
        }
    }
}
pub fn remove(db: &StateDb, path: &Path) -> anyhow::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    db.forget_staged_payload(&path.to_string_lossy())?;
    Ok(())
}
/// [`remove`], for a copy whose upload is done: a failure keeps the journal row, so a later
/// start or sign-out still finds the copy. The line logs the error's category only; its text
/// can carry a path (spec §11).
pub fn remove_or_log(db: &StateDb, path: &Path) {
    if let Err(e) = remove(db, path) {
        tracing::warn!(
            reason = crate::engine_bridge::error_category(e.as_ref()),
            "staged upload cleanup deferred; journal retained"
        );
    }
}
/// Engine start (spec §8.7 S6): unlink the released copies `StateDb::engine_start_repair` listed,
/// each by its journalled absolute path, so a copy staged in a folder an earlier build used goes
/// too (spec §8.4). A copy that cannot be removed keeps its row for the next start. Returns how
/// many were removed.
pub fn remove_released(db: &StateDb, paths: &[String]) -> usize {
    let mut removed = 0;
    for path in paths {
        match remove(db, Path::new(path)) {
            Ok(()) => removed += 1,
            Err(e) => tracing::warn!(
                reason = crate::engine_bridge::error_category(e.as_ref()),
                "released upload copy kept; removal is retried at the next start"
            ),
        }
    }
    removed
}
/// What [`sweep_unreferenced`] did at engine start. Counts only (spec §11).
#[cfg(unix)]
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UnreferencedSweep {
    /// Journal rows of copies nothing names that went ([`unfinished::settle`]).
    pub unfinished: usize,
    /// Files that no row names, unlinked.
    pub unjournalled: usize,
    /// Copies the sweep would remove but could not; the next start or a sign-out finds them.
    pub kept: usize,
    /// The category of the first failure: a copy that could not be removed, or a staging folder
    /// that could not be opened or listed.
    pub failure: Option<&'static str>,
}

#[cfg(unix)]
impl UnreferencedSweep {
    fn kept(&mut self, error: &std::io::Error) {
        self.kept += 1;
        self.failed(error);
    }

    fn failed(&mut self, error: &std::io::Error) {
        self.failure.get_or_insert(crate::engine_bridge::error_category(error));
    }
}

/// Engine start on macOS, after the queue claims are cleared and before the IPC server serves a
/// write (spec §8.7 S6): remove every staged plaintext copy in the staging `roots` that nothing
/// will upload.
///
/// 1. A journal row with `completed = 0` that nothing names: it goes with its copy as [`unfinished::settle`] decides,
///    which keeps every copy that can be the only one of a change.
/// 2. A regular file directly in a staging folder that no row of `staged_payloads`,
///    `operation_queue`, `upload_resume` or `upload_finalizations` names: a copy whose row an
///    older build's sign-out deleted. It is unlinked. Each folder is listed before the rows are
///    read: a copy is made only after its journal row, so a copy the listing saw is named by the
///    rows read after it, unless nothing names it. Read the other way round, an accept that
///    journalled after the read and copied before the listing would lose its copy.
///
/// Step 2 leaves the copies alone that a database moved aside still names, and every copy while one is there that cannot
/// say what it named (`crate::moved_aside`).
///
/// A copy no row names is never the only copy of a save still to upload: it has a row from before it is made until its
/// change is sent, or it was kept for the person. A copy whose op an older build's sign-out purged belongs to a save that
/// sign-out already discarded.
///
/// It never follows a link. Each folder is opened without following one, and must be a directory
/// this user owns; inside it, only regular files are touched (`lstat`), never a link, a subfolder
/// or the folder itself. A file counts as named when a row names a path with the same file name:
/// a copy is named by a fresh UUID, and comparing names rather than whole paths keeps a copy whose
/// row spells its folder another way. A row of step 1 whose folder is not one of `roots` is left
/// alone. A copy that cannot be removed stays, counted in `kept`.
#[cfg(unix)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn sweep_unreferenced(db: &StateDb, roots: &[PathBuf]) -> rusqlite::Result<UnreferencedSweep> {
    use crate::ipc_socket::{StagingDir, StagingDirRefusal};
    let mut sweep = UnreferencedSweep::default();
    let mut folders: Vec<(&Path, StagingDir)> = Vec::new();
    for root in roots {
        match StagingDir::open(root) {
            Ok(dir) => folders.push((root.as_path(), dir)),
            Err(StagingDirRefusal::Missing) => {}
            Err(refusal) => sweep.failed(&refusal.into_io_error()),
        }
    }
    // 1. Copies nothing names.
    let settled = unfinished::settle(db, &|path| {
        let (parent, name) = (path.parent()?, path.file_name()?);
        let (_, dir) = folders.iter().find(|(root, _)| *root == parent)?;
        match dir.stat_entry(name) {
            // A link or a folder is never removed.
            Ok(stat) if !is_regular_file(&stat) => None,
            Ok(_) => Some(dir.unlink_entry(name)),
            Err(error) => Some(Err(error)),
        }
    })?;
    sweep.unfinished = settled.gone;
    sweep.kept += settled.kept;
    sweep.failure = sweep.failure.or(settled.failure);
    let state_dir = db.file_path().and_then(|file| file.parent().map(Path::to_path_buf));
    let Some(named_aside) = state_dir.map_or(Some(Default::default()), |dir| crate::moved_aside::copies_named(&dir))
    else {
        return Ok(sweep);
    };
    // 2. Files no row names. Every folder is listed before the rows are read: a copy is made only
    // after its journal row (`StagedPayload`), so a copy the listing saw is named by the rows read
    // after it unless nothing names it.
    let mut listings = Vec::with_capacity(folders.len());
    for (_, dir) in &folders {
        match dir.entry_names() {
            Ok(names) => listings.push((dir, names)),
            Err(e) => sweep.failed(&e),
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    run_between_listing_and_names();
    // A copy the person's answer left where it is has no row either; without the list of those nothing goes.
    let left = match crate::left_in_place::names_in(roots.iter().map(PathBuf::as_path)) {
        Ok(left) => left,
        Err(e) => {
            sweep.failed(&e);
            return Ok(sweep);
        }
    };
    let mut named = crate::moved_aside::copies_of(db)?;
    named.extend(named_aside);
    named.extend(left);
    for (dir, names) in listings {
        for name in names.iter().filter(|name| !named.contains(*name)) {
            match dir.stat_entry(name) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => sweep.kept(&e),
                Ok(stat) if !is_regular_file(&stat) => {}
                Ok(_) => match dir.unlink_entry(name) {
                    Ok(()) => sweep.unjournalled += 1,
                    // Gone already: done, not kept.
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => sweep.unjournalled += 1,
                    Err(e) => sweep.kept(&e),
                },
            }
        }
    }
    Ok(sweep)
}

#[cfg(all(any(test, feature = "test-support"), unix))]
thread_local! {
    /// Runs once, on this thread, between step 2's listing and its read of the rows (tests only).
    static BETWEEN_LISTING_AND_NAMES: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `hook` at the next sweep on this thread, between its listing and its read of the rows.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn between_listing_and_names_for_test(hook: impl FnOnce() + 'static) {
    BETWEEN_LISTING_AND_NAMES.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

#[cfg(all(any(test, feature = "test-support"), unix))]
fn run_between_listing_and_names() {
    if let Some(hook) = BETWEEN_LISTING_AND_NAMES.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}

#[cfg(unix)]
fn is_regular_file(stat: &libc::stat) -> bool {
    stat.st_mode & libc::S_IFMT == libc::S_IFREG
}

/// Whether the copy at `path` is a sealed document (`beebeeb_core::local_seal`) and no plain file, by its first bytes.
pub(crate) fn is_sealed_copy(path: &Path) -> bool {
    let mut start = [0u8; 6];
    std::fs::File::open(path).is_ok_and(|mut file| file.read_exact(&mut start).is_ok())
        && start[..5] == *b"BBSN\x01"
        && (1..=3).contains(&start[5])
}

pub fn same_bytes(a: &Path, b: &Path) -> std::io::Result<bool> {
    same_contents(std::fs::File::open(a)?, std::fs::File::open(b)?)
}

/// [`same_bytes`] against a file already open, read from its start.
fn same_bytes_as_open_file(path: &Path, open: &std::fs::File) -> std::io::Result<bool> {
    use std::io::Seek;
    let mut open = open.try_clone()?;
    open.seek(std::io::SeekFrom::Start(0))?;
    same_contents(std::fs::File::open(path)?, open)
}

/// Copy everything in `source` (from its start) into a new, private file at `dest`, flushed to the disk with its
/// directory entry (M13). Returns its SHA-256 (hex), taken from the bytes as they are written.
/// On macOS this first tries an APFS clone of the open file
/// (`fclonefileat`), which is what `std::fs::copy` does by path: instant and
/// no extra disk blocks for a large file. A clone reads nothing, so its hash costs a read of its own: taken up to
/// [`CLONE_HASHED_UP_TO`], `None` above it (such a copy is sent without the check, as before).
fn copy_open_file(source: &std::fs::File, dest: &Path) -> std::io::Result<Option<String>> {
    use sha2::{Digest, Sha256};
    use std::io::{Seek, Write};
    // A copy that fails partway is never kept: a partial plaintext copy would outlive its write,
    // and the drop would keep it as "not a duplicate". The file is this call's own (`create_new`, or its clone).
    let or_remove = |error: std::io::Error| {
        let _ = std::fs::remove_file(dest);
        error
    };
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        use std::os::unix::ffi::OsStrExt;
        let c_dest = std::ffi::CString::new(dest.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
        // SAFETY: the source descriptor is open for the call; `c_dest` is
        // NUL-terminated and lives for the call.
        let rc = unsafe { libc::fclonefileat(source.as_raw_fd(), libc::AT_FDCWD, c_dest.as_ptr(), 0) };
        if rc == 0 {
            // The clone keeps the source's mode: make the copy private through the file itself
            // (`fchmod`). A copy that cannot be made private is not kept.
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            return std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(dest)
                .and_then(|copy| {
                    copy.set_permissions(std::fs::Permissions::from_mode(0o600))?;
                    flush_file(&copy)?;
                    flush_entry(dest)?;
                    if copy.metadata()?.len() > CLONE_HASHED_UP_TO {
                        return Ok(None);
                    }
                    crate::engine_bridge::sha256_file_hex(dest).map(Some)
                })
                .map_err(or_remove);
        }
        // Not clonable (another volume, a filesystem without clones): copy
        // the bytes below. A failed clone creates nothing at `dest`.
    }
    let mut reader = source.try_clone()?;
    reader.seek(std::io::SeekFrom::Start(0))?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut writer = options.open(dest)?;
    let mut copy = || -> std::io::Result<String> {
        let mut hasher = Sha256::new();
        let mut buf = zeroize::Zeroizing::new(vec![0u8; COPY_STEP]);
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    hasher.update(&buf[..n]);
                    writer.write_all(&buf[..n])?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        // The copy has the source's time, as Windows' own copy call gave it: a save's row takes its time from here.
        #[cfg(windows)]
        if let Ok(modified) = source.metadata().and_then(|meta| meta.modified()) {
            writer.set_modified(modified)?;
        }
        flush_file(&writer)?;
        flush_entry(dest)?;
        Ok(format!("{:x}", hasher.finalize()))
    };
    let copied = copy();
    drop(writer);
    copied.map(Some).map_err(or_remove)
}

/// How much one step of a copy reads.
const COPY_STEP: usize = 1024 * 1024;

/// macOS: a cloned copy up to this size is read once for its hash when it is staged. A larger one would hold up the
/// system's hand-over of the write for as long as reading it takes.
#[cfg(target_os = "macos")]
const CLONE_HASHED_UP_TO: u64 = 64 * 1024 * 1024;

/// The file's bytes are on the disk before anything written after this (M13).
///
/// macOS: `F_BARRIERFSYNC`, never `F_FULLFSYNC` (what `File::sync_all` does there, and which empties the whole drive's
/// cache for every save). What is needed is the order: the copy before the queue row that names it. The barrier gives
/// exactly that; the row itself (SQLite's own `fsync`) is no more durable than the copy, so a cut can lose both,
/// never leave the row with a torn copy. A volume without the barrier gets a plain `fsync`.
pub(crate) fn flush_file(file: &std::fs::File) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor is open for both calls; neither takes a pointer.
        let flushed =
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_BARRIERFSYNC) != -1 || libc::fsync(file.as_raw_fd()) == 0 };
        if flushed { Ok(()) } else { Err(std::io::Error::last_os_error()) }
    }
    #[cfg(not(target_os = "macos"))]
    file.sync_all()
}

/// The directory entry of `path` is on the disk too. On Windows the file's own flush writes it.
pub(crate) fn flush_entry(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    if let Some(folder) = path.parent() {
        return match flush_file(&std::fs::File::open(folder)?) {
            // A filesystem that cannot flush a folder: the copy itself is flushed.
            Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOTSUP)) => Ok(()),
            flushed => flushed,
        };
    }
    let _ = path;
    Ok(())
}

fn same_contents(mut a: std::fs::File, mut b: std::fs::File) -> std::io::Result<bool> {
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let mut left = zeroize::Zeroizing::new([0u8; 8192]);
    let mut right = zeroize::Zeroizing::new([0u8; 8192]);
    loop {
        let n = a.read(&mut *left)?;
        if n == 0 {
            return Ok(b.read(&mut right[..1])? == 0);
        }
        b.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Ok(false);
        }
    }
}

/// Preflight all payloads BEFORE native removal, retaining the DB until unlink
/// succeeds. Legacy upload_resume paths are also inventoried, never forgotten.
#[cfg(any(target_os = "windows", any(test, feature = "test-support")))]
pub fn signout_paths(db: &StateDb) -> anyhow::Result<Vec<Option<String>>> {
    let mut paths = Vec::new();
    for (path, source, completed) in db.staged_payloads_for_signout()? {
        let payload = Path::new(&path);
        match std::fs::symlink_metadata(payload) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                paths.push(Some(path));
                continue;
            }
            Err(e) => return Err(e.into()),
            Ok(meta) => anyhow::ensure!(
                meta.is_file() && !meta.file_type().is_symlink(),
                "Unexpected upload staging entry"
            ),
        }
        // Completed server upload is authoritative. Otherwise keep the only
        // copy; an unchanged original remains protected by native preflight.
        let duplicate = source
            .as_deref()
            .is_some_and(|source| same_bytes(payload, Path::new(source)).unwrap_or(false));
        anyhow::ensure!(
            completed || duplicate,
            "An unfinished upload has recoverable bytes at {}. Move them to a safe folder before retrying sign-out.",
            payload.display()
        );
        paths.push(Some(path));
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round5_cancelled_staging_preserves_only_unsynced_copy() {
        let temp = tempfile::tempdir().unwrap();
        let db = Arc::new(StateDb::open(temp.path().join("state.db")).unwrap());
        let source = temp.path().join("original");
        std::fs::write(&source, b"only unsynced version").unwrap();
        let staged = StagedPayload::copy(db.clone(), &source, temp.path().join("staging")).unwrap();
        let payload = staged.path().to_string();
        std::fs::write(&source, b"different newer version").unwrap();
        drop(staged);
        assert_eq!(std::fs::read(&payload).unwrap(), b"only unsynced version");
        assert_eq!(db.staged_payloads_for_signout().unwrap().len(), 1);
        assert!(signout_paths(&db).is_err(), "sign-out discarded the only unsynced copy");
        assert!(db.finish_windows_signout().is_err());
    }
    #[test]
    fn copy_from_file_reads_the_open_file_never_the_path() {
        let temp = tempfile::tempdir().unwrap();
        let db = Arc::new(StateDb::open(temp.path().join("state.db")).unwrap());
        let source = temp.path().join("handed-over");
        std::fs::write(&source, b"validated bytes").unwrap();
        let opened = std::fs::File::open(&source).unwrap();
        // The entry is replaced after it was opened: the copy must not see it.
        std::fs::rename(&source, temp.path().join("moved-away")).unwrap();
        std::fs::write(&source, b"swapped in later").unwrap();
        let staged = StagedPayload::copy_from_file(db.clone(), &opened, &source, temp.path().join("staging")).unwrap();
        assert_eq!(std::fs::read(staged.path()).unwrap(), b"validated bytes");
        staged.retain();
    }

    #[test]
    fn copy_from_file_drops_its_copy_when_the_open_file_still_holds_the_same_bytes() {
        // The handed-over entry may already be unlinked (the extension or a
        // purge removed it) when a failed enqueue drops the payload. The open
        // file still proves the daemon's copy is a duplicate, so the copy and
        // its journal row go, instead of lingering as "the only copy".
        let temp = tempfile::tempdir().unwrap();
        let db = Arc::new(StateDb::open(temp.path().join("state.db")).unwrap());
        let source = temp.path().join("handed-over");
        std::fs::write(&source, b"same bytes").unwrap();
        let opened = std::fs::File::open(&source).unwrap();
        let staged = StagedPayload::copy_from_file(db.clone(), &opened, &source, temp.path().join("staging")).unwrap();
        let path = staged.path().to_string();
        std::fs::remove_file(&source).unwrap();
        drop(staged);
        assert!(!Path::new(&path).exists(), "a duplicate of the open file is removed");
        assert_eq!(db.staged_payloads_for_signout().unwrap().len(), 0);
    }

    #[test]
    fn round5_completed_payload_cleanup_is_retryable_and_survives_restart() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("payload");
        // A directory deliberately fails unlink on all hosts.
        std::fs::create_dir(&path).unwrap();
        let db_path = temp.path().join("state.db");
        let db = StateDb::open(&db_path).unwrap();
        db.track_staged_payload(&path.to_string_lossy(), None, true).unwrap();
        assert!(remove(&db, &path).is_err());
        assert_eq!(db.staged_payloads_for_signout().unwrap().len(), 1);
        drop(db);
        let db = StateDb::open(&db_path).unwrap();
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, b"completed upload").unwrap();
        assert_eq!(signout_paths(&db).unwrap().len(), 1);
        remove(&db, &path).unwrap();
        db.finish_windows_signout().unwrap();
        assert_eq!(db.staged_payloads_for_signout().unwrap().len(), 0);
        assert!(!path.exists());
    }
    #[test]
    fn round5_failed_enqueue_removes_duplicate_staging() {
        let temp = tempfile::tempdir().unwrap();
        let db = Arc::new(StateDb::open(temp.path().join("state.db")).unwrap());
        let source = temp.path().join("original");
        std::fs::write(&source, b"unchanged original").unwrap();
        let staged = StagedPayload::copy(db.clone(), &source, temp.path().join("staging")).unwrap();
        assert_eq!(db.staged_payloads_for_signout().unwrap().len(), 1);
        let path = staged.path().to_string();
        drop(staged); // same error/unwind path used before a Finder enqueue succeeds
        assert!(!Path::new(&path).exists());
        assert_eq!(db.staged_payloads_for_signout().unwrap().len(), 0);
        assert_eq!(std::fs::read(source).unwrap(), b"unchanged original");
    }

    /// A private staging folder, as `durable_finder_staging_root` makes it.
    #[cfg(unix)]
    fn private_root(parent: &Path) -> PathBuf {
        use std::os::unix::fs::DirBuilderExt;
        let root = parent.join("finder-writes");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)
            .unwrap();
        root
    }

    /// A copy in `root`, named as the accept names one: a fresh UUID.
    #[cfg(unix)]
    fn copy_in(root: &Path, bytes: &[u8]) -> PathBuf {
        let path = root.join(uuid::Uuid::new_v4().to_string());
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// I3: an older build's sign-out deleted the journal row and skipped the copy, or a copy
    /// lost its row some other way. No row names it, so the start removes it.
    #[cfg(unix)]
    #[test]
    fn the_start_sweep_removes_a_copy_no_row_names() {
        let temp = tempfile::tempdir().unwrap();
        let db = StateDb::open(temp.path().join("state.db")).unwrap();
        let root = private_root(temp.path());
        let stray = copy_in(&root, b"plaintext an older build left behind");
        let sweep = sweep_unreferenced(&db, &[root.clone(), temp.path().join("never-made")]).unwrap();
        assert!(!stray.exists(), "removed");
        assert_eq!(
            sweep,
            UnreferencedSweep {
                unfinished: 0,
                unjournalled: 1,
                kept: 0,
                failure: None
            },
            "a folder that does not exist is no failure"
        );
        assert!(root.is_dir(), "the folder itself stays");
    }

    /// A copy nothing names goes with its row when its source still holds the same bytes; so does a row whose copy was
    /// never made. One whose source says something else, or nothing, stays, and step 2 leaves it alone too.
    #[cfg(unix)]
    #[test]
    fn the_start_sweep_removes_only_an_unfinished_copy_that_holds_nothing_of_its_own() {
        let temp = tempfile::tempdir().unwrap();
        let db = StateDb::open(temp.path().join("state.db")).unwrap();
        let root = private_root(temp.path());
        let source = temp.path().join("source.txt");
        std::fs::write(&source, b"still there").unwrap();
        let track = |copy: &Path, source: Option<&Path>| {
            let source = source.map(|source| source.to_string_lossy().into_owned());
            db.track_staged_payload(&copy.to_string_lossy(), source.as_deref(), false)
                .unwrap();
        };
        let twice = copy_in(&root, b"still there");
        track(&twice, Some(&source));
        let never_made = root.join(uuid::Uuid::new_v4().to_string());
        track(&never_made, None);
        let only = copy_in(&root, b"nowhere else");
        track(&only, Some(&source));
        let unknown = copy_in(&root, b"handed over");
        track(&unknown, Some(Path::new("a-label")));
        let sweep = sweep_unreferenced(&db, std::slice::from_ref(&root)).unwrap();
        assert!(!twice.exists(), "its source holds the same");
        assert_eq!(std::fs::read(&only).unwrap(), b"nowhere else");
        assert_eq!(std::fs::read(&unknown).unwrap(), b"handed over");
        assert_eq!(db.unfinished_copies().unwrap().len(), 2, "their rows stay too");
        assert_eq!(
            sweep,
            UnreferencedSweep {
                unfinished: 2,
                unjournalled: 0,
                kept: 0,
                failure: None
            }
        );
    }

    /// A copy any of the four tables names is kept, file and row: an op's payload, a resume row,
    /// a finalization, and a released journal row (the release path removes that one, not the
    /// sweep). A `completed = 0` row that an op names is kept too.
    #[cfg(unix)]
    #[test]
    fn the_start_sweep_keeps_every_copy_a_row_names() {
        let temp = tempfile::tempdir().unwrap();
        let db = StateDb::open(temp.path().join("state.db")).unwrap();
        let root = private_root(temp.path());
        let queued = copy_in(&root, b"named by its op");
        let resumed = copy_in(&root, b"named by a resume row");
        let finalizing = copy_in(&root, b"named by a finalization");
        let released = copy_in(&root, b"named by a released journal row");
        let journalled_and_queued = copy_in(&root, b"journalled, and named by its op");
        let text = |path: &Path| path.to_string_lossy().into_owned();
        {
            let conn = db.hold_lock_for_test();
            conn.execute(
                "INSERT INTO operation_queue (op_id, kind, file_id, payload_path)
                 VALUES ('op-queued', 'upload_version', 'f-queued', ?1),
                        ('op-journalled', 'upload_version', 'f-journalled', ?2)",
                rusqlite::params![text(&queued), text(&journalled_and_queued)],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO upload_resume (op_id, payload_path, payload_size, payload_mtime_ns,
                     upload_session_id, server_file_id, object_version_id, chunk_size_bytes, chunk_count)
                 VALUES ('op-gone', ?1, 1, 1, 'session', 'server-file', 'object', 1, 1)",
                rusqlite::params![text(&resumed)],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO upload_finalizations (op_id, local_file_id, server_file_id, target_path, payload_path)
                 VALUES ('op-finalizing', 'local', 'server', 'target', ?1)",
                rusqlite::params![text(&finalizing)],
            )
            .unwrap();
        }
        db.track_staged_payload(&text(&released), None, true).unwrap();
        db.track_staged_payload(&text(&journalled_and_queued), Some("/handed-over"), false)
            .unwrap();
        let sweep = sweep_unreferenced(&db, std::slice::from_ref(&root)).unwrap();
        for (path, bytes) in [
            (&queued, &b"named by its op"[..]),
            (&resumed, b"named by a resume row"),
            (&finalizing, b"named by a finalization"),
            (&released, b"named by a released journal row"),
            (&journalled_and_queued, b"journalled, and named by its op"),
        ] {
            assert_eq!(std::fs::read(path).unwrap(), bytes, "{}", path.display());
        }
        assert_eq!(
            db.staged_payloads_for_signout().unwrap().len(),
            3,
            "the two journal rows and the resume row's path stay"
        );
        assert_eq!(sweep, UnreferencedSweep::default());
    }

    /// The sweep never follows a link: a link in the folder (to a file or a folder) is left as
    /// it is and its target is untouched, a subfolder is not entered, a journalled path that is a
    /// link keeps its row, and a staging root that is itself a link is refused.
    #[cfg(unix)]
    #[test]
    fn the_start_sweep_never_follows_a_link() {
        let temp = tempfile::tempdir().unwrap();
        let db = StateDb::open(temp.path().join("state.db")).unwrap();
        let root = private_root(&temp.path().join("data"));
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let target = outside.join("not-ours");
        std::fs::write(&target, b"a file the sweep must not touch").unwrap();
        let file_link = root.join(uuid::Uuid::new_v4().to_string());
        std::os::unix::fs::symlink(&target, &file_link).unwrap();
        let dir_link = root.join(uuid::Uuid::new_v4().to_string());
        std::os::unix::fs::symlink(&outside, &dir_link).unwrap();
        let journalled_link = root.join(uuid::Uuid::new_v4().to_string());
        std::os::unix::fs::symlink(&target, &journalled_link).unwrap();
        db.track_staged_payload(&journalled_link.to_string_lossy(), None, false)
            .unwrap();
        let sub = root.join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("leaf"), b"below the folder").unwrap();
        let linked_root = temp.path().join("linked-root");
        std::os::unix::fs::symlink(&outside, &linked_root).unwrap();

        let sweep = sweep_unreferenced(&db, &[root.clone(), linked_root.clone()]).unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"a file the sweep must not touch");
        for link in [&file_link, &dir_link, &journalled_link] {
            assert!(
                link.symlink_metadata().unwrap().file_type().is_symlink(),
                "a link is left as it is: {}",
                link.display()
            );
        }
        assert_eq!(std::fs::read(sub.join("leaf")).unwrap(), b"below the folder");
        assert_eq!(
            db.staged_payloads_for_signout().unwrap().len(),
            1,
            "the journalled link keeps its row"
        );
        assert_eq!(sweep.unfinished, 0, "{sweep:?}");
        assert_eq!(sweep.unjournalled, 0, "{sweep:?}");
        assert_eq!(
            sweep.failure,
            Some("permission_denied"),
            "the linked root is refused: {sweep:?}"
        );
    }

    /// P2-1: a copy that fails partway is never kept, and neither is its journal row.
    #[cfg(unix)]
    #[test]
    fn a_failed_copy_from_file_leaves_no_file_and_no_row() {
        let temp = tempfile::tempdir().unwrap();
        let db = Arc::new(StateDb::open(temp.path().join("state.db")).unwrap());
        let source = temp.path().join("handed-over");
        std::fs::write(&source, b"bytes the copy cannot read").unwrap();
        // Open for writing only: every read fails, once the copy's file exists.
        let write_only = std::fs::OpenOptions::new().write(true).open(&source).unwrap();
        let root = temp.path().join("staging");
        let result = StagedPayload::copy_from_file(db.clone(), &write_only, &source, root.clone());
        assert!(result.is_err(), "the copy failed");
        drop(result);
        let left: Vec<_> = std::fs::read_dir(&root).unwrap().collect();
        assert!(left.is_empty(), "no partial copy is kept: {left:?}");
        assert!(
            db.staged_payloads_for_signout().unwrap().is_empty(),
            "and no journal row"
        );
    }

    /// Security P3-3: the copy is private (`0600`) whatever the source's mode. An APFS clone keeps
    /// the source's mode, so the copy is `fchmod`ed after it.
    #[cfg(unix)]
    #[test]
    fn a_copy_is_private_whatever_the_sources_mode() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let db = Arc::new(StateDb::open(temp.path().join("state.db")).unwrap());
        let source = temp.path().join("handed-over");
        std::fs::write(&source, b"plaintext").unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o644)).unwrap();
        let opened = std::fs::File::open(&source).unwrap();
        let staged = StagedPayload::copy_from_file(db, &opened, &source, temp.path().join("staging")).unwrap();
        let mode = std::fs::metadata(staged.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
        staged.retain();
    }

    /// Spec §8.7 S6: an accept still running that journals its row and makes its copy after
    /// step 2 listed the folder, but before it read the rows, keeps its copy, and its accept then
    /// queues. With the rows read before the listing, the copy would be unnamed and unlinked.
    #[cfg(unix)]
    #[test]
    fn a_copy_made_between_the_listing_and_the_rows_survives_and_its_accept_queues() {
        use crate::state_db::{AcceptOutcome, FileEntry, FileStatus, FinderAccept, FinderAcceptKind, ItemKind};
        let temp = tempfile::tempdir().unwrap();
        let db = Arc::new(StateDb::open(temp.path().join("state.db")).unwrap());
        let root = private_root(temp.path());
        db.upsert_file(&FileEntry {
            file_id: "mid-accept".into(),
            path: "notes.txt".into(),
            status: FileStatus::Local,
            size_bytes: 4,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
        let mut contract = db.get_file_contract_state("mid-accept").unwrap().unwrap();
        contract.current_version = 1;
        db.set_file_contract_state(&contract).unwrap();
        let copy = root.join(uuid::Uuid::new_v4().to_string());
        let copy_path = copy.to_string_lossy().into_owned();
        let (accepting, copy_at_seam, path_at_seam) = (db.clone(), copy.clone(), copy_path.clone());
        between_listing_and_names_for_test(move || {
            // The accept's journal row, then its copy (`StagedPayload`'s order).
            accepting
                .track_staged_payload(&path_at_seam, Some("/handed-over"), false)
                .unwrap();
            std::fs::write(&copy_at_seam, b"a save mid-accept").unwrap();
        });
        let sweep = sweep_unreferenced(&db, std::slice::from_ref(&root)).unwrap();
        assert!(copy.exists(), "the copy survives: {sweep:?}");
        let accepted = db
            .accept_finder_write(
                &FinderAccept {
                    retire_parked: None,
                    op_id: "op-mid-accept",
                    file_id: "mid-accept",
                    kind: FinderAcceptKind::Modify {
                        incoming_base: Some("1"),
                    },
                    parent_id: None,
                    target_path: Some("notes.txt"),
                    metadata_json: "{}",
                    payload_path: &copy_path,
                    size_bytes: 17,
                    modified_at: 2,
                    backup_source_key: None,
                    now: 3,
                },
                &|_, _| Vec::new(),
            )
            .unwrap();
        assert!(matches!(accepted, AcceptOutcome::Queued { .. }), "{accepted:?}");
        assert_eq!(
            db.list_operations_for_file("mid-accept").unwrap()[0]
                .payload_path
                .as_deref(),
            Some(copy_path.as_str())
        );
        assert_eq!(std::fs::read(&copy).unwrap(), b"a save mid-accept");
    }
}
