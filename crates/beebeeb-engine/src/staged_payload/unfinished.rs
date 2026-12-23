//! Which staged copies nothing names can go ([`settle`]). Such a copy can be the only one of a change a person made, so
//! it goes in two cases only: its file is gone already, or the file it was copied from holds the same bytes now, compared
//! by reading both. Every doubt keeps it: a source that is gone, is not wholly on this computer, cannot be read, or
//! changes while it is read; a copy that cannot be read; a copy the caller says is not ours to delete.
//!
//! A copy this process is still making, or whose accept still runs, is not judged ([`BeingMade`]).

use super::same_contents;
use crate::state_db::StateDb;
use std::{
    collections::HashSet,
    fs::{File, Metadata, OpenOptions},
    io,
    path::Path,
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
};

/// The copies of the live [`super::StagedPayload`]s of this process.
static BEING_MADE: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

fn being_made() -> MutexGuard<'static, HashSet<String>> {
    BEING_MADE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// From before a copy's journal row is written until its accept committed or gave up. Each copy has a path of its own, so
/// one that was let go of is never being made again.
pub(super) struct BeingMade(String);

impl BeingMade {
    pub(super) fn at(path: &str) -> Self {
        being_made().insert(path.to_string());
        Self(path.to_string())
    }
}

impl Drop for BeingMade {
    fn drop(&mut self) {
        being_made().remove(&self.0);
    }
}

pub fn is_being_made(path: &str) -> bool {
    being_made().contains(path)
}

/// What [`settle`] did. Counts only.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Settled {
    /// Rows that went, with their copies.
    pub gone: usize,
    /// Copies that stay as changes that were never sent.
    pub stays: usize,
    /// Copies that could go and could not be deleted; asked again at the next start.
    pub kept: usize,
    /// The category of the first of those failures.
    pub failure: Option<&'static str>,
}

/// Lets go of the copies in `db` that nothing names and that hold nothing of their own (see the module). `remove` deletes
/// a copy, or answers `None` when it is not ours to delete. The copy goes before its row: a stop in between leaves a row
/// whose copy is gone, which the next call forgets.
pub fn settle(
    db: &StateDb,
    remove: &dyn Fn(&Path) -> Option<io::Result<()>>,
) -> rusqlite::Result<Settled> {
    let mut settled = Settled::default();
    for copy in db.unfinished_copies()? {
        // In this order: a copy that is not being made any more was committed before this read of the rows, or never.
        if is_being_made(&copy.path) || !db.is_unfinished_unreferenced(&copy.path)? {
            continue;
        }
        let path = Path::new(&copy.path);
        let gone = matches!(path.symlink_metadata(), Err(error) if error.kind() == io::ErrorKind::NotFound);
        if !gone {
            let source = copy.source.as_deref().map(Path::new);
            // Held open until the copy is gone: where the system can, nobody writes to the source meanwhile.
            let Some(_source) = source.and_then(|source| source_with_the_same_bytes(path, source).ok().flatten()) else {
                settled.stays += 1;
                continue;
            };
            match remove(path) {
                None => {
                    settled.stays += 1;
                    continue;
                }
                Some(Err(error)) if error.kind() != io::ErrorKind::NotFound => {
                    settled.kept += 1;
                    settled.failure.get_or_insert(crate::engine_bridge::error_category(&error));
                    continue;
                }
                Some(_) => {}
            }
        }
        settled.gone += usize::from(db.forget_unfinished_unreferenced(&copy.path)?);
    }
    Ok(settled)
}

/// The open source, when it is another file than the copy and holds exactly its bytes; `None` when it does not, or when
/// that cannot be told without fetching it.
fn source_with_the_same_bytes(copy: &Path, source: &Path) -> io::Result<Option<File>> {
    if !source.is_absolute() || !wholly_here(copy) || !wholly_here(source) {
        return Ok(None);
    }
    if copy.canonicalize()? == source.canonicalize()? {
        return Ok(None);
    }
    let held = open_to_compare(source)?;
    let before = Stamp::of(&held.metadata()?)?;
    if !same_contents(File::open(copy)?, held.try_clone()?)? {
        return Ok(None);
    }
    #[cfg(test)]
    tests::after_the_read();
    // Still that file, at that path, as it was before the read.
    let unchanged = Stamp::of(&held.metadata()?)? == before
        && Stamp::of(&source.symlink_metadata()?)? == before
        && wholly_here(source);
    Ok(unchanged.then_some(held))
}

/// A plain file with every byte on this computer, asked of its attributes: reading any other would fetch it.
fn wholly_here(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|metadata| {
        let attrs = beebeeb_backup::attrs_of(&metadata);
        !(attrs.is_dir || attrs.is_link || attrs.not_local)
    })
}

fn open_to_compare(source: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_FLAG_OPEN_NO_RECALL: u32 = 0x0010_0000;
        // Nobody writes to it while it is held; one that is open for writing now is refused, and the copy stays.
        options.share_mode(FILE_SHARE_READ).custom_flags(FILE_FLAG_OPEN_NO_RECALL);
    }
    options.open(source)
}

/// What changes when a file is written to or replaced. It only says that a source changed during the read, never that two
/// files are the same.
#[derive(PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    inode: (u64, u64, i64, i64),
    #[cfg(windows)]
    created: u64,
}

impl Stamp {
    fn of(metadata: &Metadata) -> io::Result<Self> {
        Ok(Self {
            size: metadata.len(),
            modified: metadata.modified()?,
            #[cfg(unix)]
            inode: {
                use std::os::unix::fs::MetadataExt;
                (metadata.dev(), metadata.ino(), metadata.ctime(), metadata.ctime_nsec())
            },
            #[cfg(windows)]
            created: {
                use std::os::windows::fs::MetadataExt;
                metadata.creation_time()
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::staged_payload::StagedPayload;
    use std::{cell::RefCell, path::PathBuf, sync::Arc};

    thread_local! {
        /// Runs once, between the read of both files and the look whether the source changed.
        static AFTER_THE_READ: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    pub(super) fn after_the_read() {
        if let Some(hook) = AFTER_THE_READ.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
    }

    struct Pc {
        dir: tempfile::TempDir,
        db: Arc<StateDb>,
    }

    impl Pc {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let db = Arc::new(StateDb::open(dir.path().join("state.db")).unwrap());
            Self { dir, db }
        }

        /// A copy holding `bytes` that nothing names, taken from `source`.
        fn copy(&self, name: &str, bytes: &[u8], source: Option<&Path>) -> PathBuf {
            let path = self.dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            let source = source.map(|source| source.to_string_lossy().into_owned());
            self.db
                .track_staged_payload(&path.to_string_lossy(), source.as_deref(), false)
                .unwrap();
            path
        }

        fn settle(&self) -> (usize, usize) {
            let settled = settle(&self.db, &|path| Some(std::fs::remove_file(path))).unwrap();
            (settled.gone, settled.stays)
        }
    }

    #[test]
    fn a_copy_goes_when_its_source_holds_the_same_bytes_or_it_is_gone() {
        let pc = Pc::new();
        let source = pc.dir.path().join("source.txt");
        std::fs::write(&source, b"the same").unwrap();
        let same = pc.copy("same", b"the same", Some(&source));
        let gone = pc.copy("gone", b"x", None);
        std::fs::remove_file(gone).unwrap();
        assert_eq!(pc.settle(), (2, 0));
        assert!(!same.exists());
        assert_eq!(std::fs::read(&source).unwrap(), b"the same");
        assert!(pc.db.unfinished_copies().unwrap().is_empty());
    }

    #[test]
    fn a_copy_stays_when_its_source_differs_is_gone_or_was_never_a_file() {
        let pc = Pc::new();
        let source = pc.dir.path().join("source.txt");
        std::fs::write(&source, b"newer...").unwrap();
        let copies = [
            pc.copy("same-size", b"the same", Some(&source)),
            pc.copy("no-source", b"the same", Some(&pc.dir.path().join("not-there"))),
            pc.copy("a-label", b"the same", Some(Path::new("viewer-edit"))),
            pc.copy("unknown", b"the same", None),
        ];
        assert_eq!(pc.settle(), (0, 4));
        for copy in copies {
            assert_eq!(std::fs::read(copy).unwrap(), b"the same");
        }
        assert_eq!(pc.db.unfinished_copies().unwrap().len(), 4);
    }

    /// A source that is the copy itself, or leads to it, proves nothing.
    #[test]
    fn a_source_that_is_the_copy_keeps_it() {
        let pc = Pc::new();
        let own = pc.dir.path().join("own");
        pc.copy("own", b"only here", Some(&own));
        #[cfg(unix)]
        let linked = {
            let link = pc.dir.path().join("link");
            let copy = pc.copy("linked", b"only here", Some(&link));
            std::os::unix::fs::symlink(&copy, &link).unwrap();
            copy
        };
        assert_eq!(pc.settle().0, 0);
        assert!(own.exists());
        #[cfg(unix)]
        assert!(linked.exists());
    }

    #[test]
    fn a_source_written_during_the_read_keeps_the_copy() {
        let pc = Pc::new();
        let source = pc.dir.path().join("source.txt");
        std::fs::write(&source, b"the same").unwrap();
        let copy = pc.copy("copy", b"the same", Some(&source));
        let replaced = source.clone();
        AFTER_THE_READ.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                // A program that saves by a new file and a rename: refused where the source is held.
                let new = replaced.with_extension("new");
                std::fs::write(&new, b"another!").unwrap();
                let _ = std::fs::rename(&new, &replaced);
            }));
        });
        let settled = pc.settle();
        if std::fs::read(&source).unwrap() == b"another!" {
            assert_eq!(settled, (0, 1));
            assert_eq!(std::fs::read(&copy).unwrap(), b"the same");
        } else {
            assert_eq!(settled, (1, 0), "the source could not be replaced while it was held");
        }
    }

    /// Neither a copy that is still being made nor one that is not ours is touched.
    #[test]
    fn a_copy_in_the_making_is_not_judged_and_anothers_file_stays() {
        let pc = Pc::new();
        let source = pc.dir.path().join("source.txt");
        std::fs::write(&source, b"the same").unwrap();
        let staged = StagedPayload::copy(pc.db.clone(), &source, pc.dir.path().join("staging")).unwrap();
        let path = staged.path().to_string();
        assert_eq!(pc.settle(), (0, 0));
        assert!(Path::new(&path).exists());
        staged.retain();
        let settled = settle(&pc.db, &|_| None).unwrap();
        assert_eq!((settled.gone, settled.stays), (0, 1));
        assert!(Path::new(&path).exists());
        assert_eq!(pc.settle(), (1, 0));
    }
}
