//! dc-166: what changed under the sync root since the scan last looked, so an idle pass opens no file.
//!
//! At 41,510 placeholders the full walk every [`SCAN_INTERVAL`] cost 4,300-4,600 file operations a second
//! (one listing per folder and one attribute open per skip candidate). On Windows the volume's USN change
//! journal names every create, write, rename and delete NTFS records, Cloud Files filter or not (the filter
//! sits above NTFS; the `notify`/ReadDirectoryChanges route does not fire on a connected root, see the
//! watcher module docs). The scan then visits only the named paths; a full walk still runs every
//! [`FULL_RECHECK_INTERVAL`] (an hour) as the backstop, and at once whenever the feed cannot say
//! ([`Changes::Unknown`]: a journal gap or overflow) or the app resumes from sleep.
//! Elsewhere, or when the journal cannot be opened, there is no feed and every pass is a full walk, as before.
//!
//! RC2-1: read without administrator rights (what an installed app gets), the journal's records carry no
//! file name. A record then named only its parent folder: a file in a subfolder was found because that
//! folder was walked, a file in the top level became "the sync root itself", which the scan passes over,
//! so it waited for the hourly walk. A nameless record is now resolved through the file's own id; one
//! whose file is gone names its folder, and the scan lists the top level when the root itself is named.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

/// What changed since the last [`ChangeFeed::take`].
#[derive(Debug, PartialEq, Eq)]
pub enum Changes {
    /// Nothing under the sync root.
    Nothing,
    /// These paths (files or folders, under the sync root) were created, written, renamed to or deleted.
    Paths(BTreeSet<PathBuf>),
    /// The feed cannot say (no feed, journal reset or overflow): walk everything.
    Unknown,
}

/// 0.9.4: what happened to a folder, by its file id. The paths of [`Changes`] cannot say it: a folder that is gone names
/// only the folder it was in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderChange {
    /// Deleted, or moved into the Recycle Bin.
    Gone,
    /// Renamed or moved: in the sync folder, or out of it.
    Moved,
}

/// 0.9.4: the folders of the whole volume that went or moved since the last [`ChangeFeed::take_folders`], in the order
/// it happened.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FolderChanges {
    pub changes: Vec<(u64, FolderChange)>,
    /// Some are missing (a journal gap, or more than are kept): nothing known before says where a folder is now.
    pub lost: bool,
}

/// A source of [`Changes`].
pub trait ChangeFeed: Send {
    fn take(&mut self) -> Changes;

    /// win/094: whether the last [`ChangeFeed::take`] named a path whose content or place can have changed (written,
    /// created, renamed, deleted), not only marks on it (attributes, the Cloud Files in-sync and pin state, security).
    /// The status says "Checking" for the first only; the scan and the placeholder passes get every path either way.
    /// A feed that does not know says yes.
    fn told_content(&self) -> bool {
        true
    }

    /// 0.9.4: the folder changes read by the takes so far. A feed that cannot say names none.
    fn take_folders(&mut self) -> FolderChanges {
        FolderChanges::default()
    }

    /// 0.9.5: the files the journal says were deleted or moved into the Recycle Bin since the last take, by their file id:
    /// read without administrator rights it carries no name. What was where is for the taker to know. A feed that cannot
    /// say names none.
    fn take_deleted(&mut self) -> BTreeSet<u64> {
        BTreeSet::new()
    }
}

/// No feed: every pass walks the whole tree.
pub struct NoFeed;

impl ChangeFeed for NoFeed {
    fn take(&mut self) -> Changes {
        Changes::Unknown
    }
}

/// The best feed this platform has for `sync_root`.
pub fn open(sync_root: &Path) -> Box<dyn ChangeFeed> {
    #[cfg(target_os = "windows")]
    match usn::UsnFeed::open(sync_root) {
        Ok(feed) => {
            tracing::info!(
                mode = feed.mode(),
                "enumeration scan: following the change journal; full walk every 60 min"
            );
            return Box::new(feed);
        }
        Err(why) => {
            // Zero-knowledge: a reason word, never a path.
            tracing::warn!(
                why,
                "enumeration scan: no change journal; walking the whole folder every pass"
            );
        }
    }
    let _ = sync_root;
    Box::new(NoFeed)
}

/// Above this many changed paths in one take, a full walk is cheaper than visiting them one by one.
pub(super) const MAX_PATHS_PER_TAKE: usize = 20_000;

/// 0.9.5: deleted files kept until they are taken; above this they are forgotten (a feed nobody takes them from: the
/// placeholder pass's own).
const MAX_DELETED: usize = 100_000;

/// 0.9.5: a delete read this long after the last read is not handed over: whether its event came, or the engine made it
/// itself, may be forgotten by then (`suppression::TOLD_FOR`, which is longer). After a very long walk, that is. The next
/// full walk finds the file missing, and it comes back.
const TOO_LATE: Duration = Duration::from_secs(8 * 60);

/// RC5-1: how often the scan loop reads the feed between scans, so the status knows of a change long before the
/// scan (every [`SCAN_INTERVAL`], which stays: it lets a copied file finish landing) looks at it.
pub(super) const GATHER_INTERVAL: Duration = Duration::from_millis(500);

/// RC5-1: the feed named a change under the sync root that no scan has looked at yet. Read by the status pulse:
/// in the seconds between a copy and the scan the status said "Up to date" with the copied files waiting. One
/// engine runs a watcher at a time (as with the Cloud Files notify sender), so one flag.
static CHANGES_PENDING: AtomicBool = AtomicBool::new(false);

/// RC5-1: has the change feed named something the scan has not looked at yet? `false` where there is no feed.
pub fn changes_pending() -> bool {
    CHANGES_PENDING.load(Ordering::Relaxed)
}

pub(super) fn set_changes_pending(pending: bool) {
    CHANGES_PENDING.store(pending, Ordering::Relaxed);
}

/// RC5-1: a feed read often, its changes held for the scan. [`Gathered::gather`] reads the inner feed and keeps what
/// it named; [`ChangeFeed::take`] hands everything held since the last take to the scan. [`Gathered::named`] is the
/// status signal: a take that named changed content ([`ChangeFeed::told_content`]) since the scan's last take. A feed
/// that cannot say ([`Changes::Unknown`], which [`NoFeed`] always answers) names nothing, so no feed never reads as a
/// change waiting.
pub struct Gathered {
    feed: Box<dyn ChangeFeed>,
    held: Changes,
    /// 0.9.5: the files the inner feed said were deleted, held until the scan takes them. When they are too many, or
    /// lost with a scan that panicked, a full walk is owed: it finds those files missing, and they come back online only.
    deleted: BTreeSet<u64>,
    /// When the inner feed was read last.
    read_at: Instant,
    named: bool,
}

impl Gathered {
    pub fn new(feed: Box<dyn ChangeFeed>) -> Self {
        Self {
            feed,
            held: Changes::Nothing,
            deleted: BTreeSet::new(),
            read_at: Instant::now(),
            named: false,
        }
    }

    /// Read the inner feed and hold what it says until the scan takes it.
    pub fn gather(&mut self) {
        let more = self.feed.take();
        let gone = self.feed.take_deleted();
        let too_late = std::mem::replace(&mut self.read_at, Instant::now()).elapsed() >= TOO_LATE;
        if matches!(more, Changes::Paths(_)) && self.feed.told_content() {
            self.named = true;
        }
        self.held = match (std::mem::replace(&mut self.held, Changes::Nothing), more) {
            (Changes::Unknown, _) | (_, Changes::Unknown) => Changes::Unknown,
            (Changes::Nothing, other) | (other, Changes::Nothing) => other,
            (Changes::Paths(mut held), Changes::Paths(more)) => {
                held.extend(more);
                if held.len() > MAX_PATHS_PER_TAKE {
                    Changes::Unknown
                } else {
                    Changes::Paths(held)
                }
            }
        };
        if !too_late && !matches!(self.held, Changes::Unknown) {
            self.deleted.extend(gone);
            if self.deleted.len() <= MAX_DELETED {
                return;
            }
        }
        // Not certain any more: none of them is sent.
        if !self.deleted.is_empty() {
            self.deleted.clear();
            self.held = Changes::Unknown;
        }
    }

    /// The deleted files held now ([`ChangeFeed::take_deleted`]).
    pub(super) fn deleted(&self) -> &BTreeSet<u64> {
        &self.deleted
    }

    /// The feed named changed content since the scan last took.
    pub fn named(&self) -> bool {
        self.named
    }
}

impl ChangeFeed for Gathered {
    fn take(&mut self) -> Changes {
        self.gather();
        self.named = false;
        std::mem::replace(&mut self.held, Changes::Nothing)
    }

    fn take_folders(&mut self) -> FolderChanges {
        self.feed.take_folders()
    }

    fn take_deleted(&mut self) -> BTreeSet<u64> {
        self.gather();
        std::mem::take(&mut self.deleted)
    }
}

/// 0.9.4: whether `path` is in the Recycle Bin of its volume.
pub(super) fn in_recycle_bin(path: &Path) -> bool {
    path.components()
        .find_map(|part| match part {
            std::path::Component::Normal(name) => Some(name.eq_ignore_ascii_case("$Recycle.Bin")),
            _ => None,
        })
        .unwrap_or(false)
}

/// Whether `path` is in `$Extend\$Deleted`, by its name: only a program with administrator rights gets to see it, and on
/// a disk that has another number for it than [`usn::DELETED_BUT_OPEN`] that name is what says it.
#[cfg(target_os = "windows")]
fn in_place_of_deleted(path: &Path) -> bool {
    let mut names = path.components().filter_map(|part| match part {
        std::path::Component::Normal(name) => Some(name),
        _ => None,
    });
    names.next().is_some_and(|name| name.eq_ignore_ascii_case("$Extend"))
        && names.next().is_some_and(|name| name.eq_ignore_ascii_case("$Deleted"))
}

#[cfg(target_os = "windows")]
mod usn {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAGS_AND_ATTRIBUTES, FILE_ID_DESCRIPTOR,
        FILE_ID_DESCRIPTOR_0, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FileIdType, GETFINALPATHNAMEBYHANDLE_FLAGS, GetFinalPathNameByHandleW, OpenFileById,
        VOLUME_NAME_DOS,
    };
    use windows::Win32::System::IO::DeviceIoControl;

    const FSCTL_QUERY_USN_JOURNAL: u32 = 0x000900f4;
    const FSCTL_READ_USN_JOURNAL: u32 = 0x000900bb;
    const FSCTL_READ_UNPRIVILEGED_USN_JOURNAL: u32 = 0x000903ab;
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const USN_REASON_FILE_DELETE: u32 = 0x0000_0200;
    const USN_REASON_RENAME_OLD_NAME: u32 = 0x0000_1000;
    const USN_REASON_RENAME_NEW_NAME: u32 = 0x0000_2000;
    /// win/094: the records that can mean a new, changed, moved or removed file: data overwritten, extended or cut
    /// (0x1, 0x2, 0x4), created (0x100), deleted, either half of a rename, a hard link (0x10000). What is left out
    /// (basic info 0x8000, EA 0x400, security 0x800, the reparse point 0x100000, streams, a bare close) is what our own
    /// in-sync marks, Explorer, a virus scanner and the search indexer leave on a file nobody changed: each such record
    /// turned the status to "Checking" and back, and an idle window was drawn for two seconds each time.
    const USN_CONTENT: u32 = 0x0000_0001
        | 0x0000_0002
        | 0x0000_0004
        | 0x0000_0100
        | USN_REASON_FILE_DELETE
        | USN_REASON_RENAME_OLD_NAME
        | USN_REASON_RENAME_NEW_NAME
        | 0x0001_0000;
    /// `$Extend\$Deleted` (record 29, sequence 1): where NTFS keeps a deleted folder that a program still has open.
    pub(super) const DELETED_BUT_OPEN: u64 = 0x0001_0000_0000_001d;
    /// 0.9.4: folder changes kept until they are taken; above this they are lost.
    const MAX_FOLDER_CHANGES: usize = 100_000;
    /// Reads per take before the feed gives up and asks for a full walk (64 KB each).
    const MAX_READS_PER_TAKE: usize = 256;
    const BUF: usize = 64 * 1024;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct JournalData {
        id: u64,
        first_usn: i64,
        next_usn: i64,
        lowest_valid_usn: i64,
        max_usn: i64,
        maximum_size: u64,
        allocation_delta: u64,
    }

    #[repr(C)]
    struct ReadJournal {
        start_usn: i64,
        reason_mask: u32,
        return_only_on_close: u32,
        timeout: u64,
        bytes_to_wait_for: u64,
        journal_id: u64,
    }

    pub struct UsnFeed {
        /// Handle the journal is read through (the volume, or the root folder for the unprivileged read).
        journal: std::fs::File,
        /// The root folder, the volume hint for resolving a parent folder's id.
        root_dir: std::fs::File,
        read_code: u32,
        journal_id: u64,
        next_usn: i64,
        sync_root: PathBuf,
        /// `sync_root` as the system spells it (`\\?\C:\…`), to compare resolved paths against.
        canonical_root: PathBuf,
        /// Parent folder id to its path under the sync root (`None`: elsewhere or unreadable).
        pub(super) parents: HashMap<u64, Option<PathBuf>>,
        /// 0.9.5: a folder that is not under the sync root: whether it is in the Recycle Bin (`None`: it cannot be opened).
        outside: HashMap<u64, Option<bool>>,
        /// The last take named changed content ([`ChangeFeed::told_content`]).
        told_content: bool,
        /// 0.9.4: see [`ChangeFeed::take_folders`].
        folders: FolderChanges,
        /// The last rename noted, `(folder, parent)`: the journal repeats it when the folder's handle is closed.
        last_rename: Option<(u64, u64)>,
        /// The folders not taken yet that were renamed to a place that cannot be opened, with their index in `folders`.
        unplaced: HashMap<u64, usize>,
        /// 0.9.5: see [`ChangeFeed::take_deleted`].
        deleted: BTreeSet<u64>,
        /// The files that were renamed to a place that cannot be opened.
        unplaced_files: BTreeSet<u64>,
        /// Whether the place a file was renamed from last is in the sync folder: one that was moved out of it and is thrown
        /// away later was not deleted here.
        left_from_here: HashMap<u64, bool>,
    }

    impl UsnFeed {
        pub fn open(sync_root: &Path) -> Result<Self, &'static str> {
            Self::open_by(sync_root, None)
        }

        /// [`UsnFeed::open`], through the `only`-th way of reading the journal alone (tests).
        pub(super) fn open_by(sync_root: &Path, only: Option<usize>) -> Result<Self, &'static str> {
            let canonical_root = std::fs::canonicalize(sync_root).map_err(|_| "root unreadable")?;
            let letter = canonical_root
                .components()
                .next()
                .and_then(|c| match c {
                    std::path::Component::Prefix(p) => match p.kind() {
                        std::path::Prefix::VerbatimDisk(d) | std::path::Prefix::Disk(d) => Some(d as char),
                        _ => None,
                    },
                    _ => None,
                })
                .ok_or("not a local disk")?;
            let share = FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0;
            let open_dir = || {
                std::fs::OpenOptions::new()
                    .access_mode(FILE_READ_ATTRIBUTES.0)
                    .share_mode(share)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
                    .open(&canonical_root)
            };
            let root_dir = open_dir().map_err(|_| "root unopenable")?;
            let volume = format!(r"\\.\{letter}:");
            let open_volume = |access: u32| {
                std::fs::OpenOptions::new()
                    .access_mode(access)
                    .share_mode(share)
                    .open(&volume)
            };
            // Admin: the volume read for reading; otherwise the unprivileged read, on the volume or the root.
            let mut tried = Vec::new();
            if let Ok(v) = open_volume(GENERIC_READ) {
                tried.push((0, v, FSCTL_READ_USN_JOURNAL));
            }
            if let Ok(v) = open_volume(FILE_READ_ATTRIBUTES.0) {
                tried.push((1, v, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL));
            }
            if let Ok(d) = open_dir() {
                tried.push((2, d, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL));
            }
            for (way, journal, read_code) in tried {
                if only.is_some_and(|only| only != way) {
                    continue;
                }
                let Some(data) = query(&journal) else { continue };
                let mut feed = UsnFeed {
                    journal,
                    root_dir: open_dir().map_err(|_| "root unopenable")?,
                    read_code,
                    journal_id: data.id,
                    next_usn: data.next_usn,
                    sync_root: sync_root.to_path_buf(),
                    canonical_root: canonical_root.clone(),
                    parents: HashMap::new(),
                    outside: HashMap::new(),
                    told_content: false,
                    folders: FolderChanges::default(),
                    last_rename: None,
                    unplaced: HashMap::new(),
                    deleted: BTreeSet::new(),
                    unplaced_files: BTreeSet::new(),
                    left_from_here: HashMap::new(),
                };
                let mut buf = vec![0u8; BUF];
                if feed.read(&mut buf).is_some() {
                    drop(root_dir);
                    return Ok(feed);
                }
            }
            Err("journal unreadable")
        }

        pub fn mode(&self) -> &'static str {
            if self.read_code == FSCTL_READ_USN_JOURNAL {
                "volume"
            } else {
                "unprivileged"
            }
        }

        /// Whether a record with `reason` for `path` is changed content of the person's (not the engine's own files).
        fn is_content(&self, reason: u32, path: &Path) -> bool {
            reason & USN_CONTENT != 0 && !crate::engine_bridge::path_is_engine_internal(&self.sync_root, path)
        }

        /// One read from `next_usn`; the bytes returned (the first 8 are the next USN). `None` on error.
        fn read(&mut self, buf: &mut [u8]) -> Option<usize> {
            let input = ReadJournal {
                start_usn: self.next_usn,
                reason_mask: u32::MAX,
                return_only_on_close: 0,
                timeout: 0,
                bytes_to_wait_for: 0,
                journal_id: self.journal_id,
            };
            let mut got = 0u32;
            // SAFETY: `input` and `buf` outlive the synchronous call; their sizes are passed.
            unsafe {
                DeviceIoControl(
                    HANDLE(self.journal.as_raw_handle()),
                    self.read_code,
                    Some((&input as *const ReadJournal).cast()),
                    std::mem::size_of::<ReadJournal>() as u32,
                    Some(buf.as_mut_ptr().cast()),
                    buf.len() as u32,
                    Some(&mut got),
                    None,
                )
                .ok()?;
            }
            Some(got as usize)
        }

        /// Restart from the journal's present end (after a wrap, a reset or an overflow).
        fn resync(&mut self) {
            if let Some(data) = query(&self.journal) {
                self.journal_id = data.id;
                self.next_usn = data.next_usn;
            }
            self.forget_places();
            self.deleted.clear();
            self.unplaced_files.clear();
            self.left_from_here.clear();
            self.lose_folders();
        }

        /// Where the folders are is asked again.
        fn forget_places(&mut self) {
            self.parents.clear();
            self.outside.clear();
        }

        fn lose_folders(&mut self) {
            self.folders = FolderChanges {
                changes: Vec::new(),
                lost: true,
            };
            self.last_rename = None;
            self.unplaced.clear();
        }

        /// 0.9.4: keep what a record says of the folder `folder`: gone, or somewhere else than it was. Where a rename
        /// took it is read from its new parent, and when that cannot be opened from the folder itself. When neither
        /// can, it moved: it is not where it was, and a later delete is none at that place. Unless that delete comes
        /// at once, or the new parent is [`DELETED_BUT_OPEN`]: nothing comes back from there, so the folder is gone
        /// before the program lets go of it. The delete that is recorded then says the same once more.
        pub(super) fn note_folder(&mut self, folder: u64, parent: u64, reason: u32) {
            if self.folders.lost {
                return;
            }
            let change = if reason & USN_REASON_FILE_DELETE != 0 {
                self.last_rename = None;
                if let Some(at) = self.unplaced.remove(&folder)
                    && let Some(renamed) = self.folders.changes.get_mut(at).filter(|renamed| renamed.0 == folder)
                {
                    renamed.1 = FolderChange::Gone;
                    return;
                }
                FolderChange::Gone
            } else if reason & USN_REASON_RENAME_NEW_NAME != 0 {
                if self.last_rename == Some((folder, parent)) {
                    return;
                }
                self.last_rename = Some((folder, parent));
                self.unplaced.remove(&folder);
                if self.parent_path(parent).is_some() {
                    FolderChange::Moved
                } else {
                    let own = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
                    // The number of the place of deleted folders says so only when nothing can be opened by it: on
                    // another disk it can be a person's own folder.
                    let to = resolve(&self.root_dir, parent, FILE_FLAG_BACKUP_SEMANTICS).or_else(|| {
                        (parent != DELETED_BUT_OPEN).then(|| resolve(&self.root_dir, folder, own)).flatten()
                    });
                    match to {
                        Some(to) if in_recycle_bin(&to) || in_place_of_deleted(&to) => FolderChange::Gone,
                        Some(_) => FolderChange::Moved,
                        None if parent == DELETED_BUT_OPEN => FolderChange::Gone,
                        None => {
                            self.unplaced.insert(folder, self.folders.changes.len());
                            FolderChange::Moved
                        }
                    }
                }
            } else {
                return;
            };
            if self.folders.changes.last() == Some(&(folder, change)) {
                return;
            }
            if self.folders.changes.len() >= MAX_FOLDER_CHANGES {
                self.lose_folders();
                return;
            }
            self.folders.changes.push((folder, change));
        }

        /// 0.9.5: keep the id of the file `file` when a record says it was deleted in the sync folder, or that it is in the
        /// Recycle Bin now. NTFS puts a deleted file that a program still has open in a place of its own first, which
        /// cannot be opened, as it does with a folder ([`Self::note_folder`]).
        fn note_file(&mut self, file: u64, parent: u64, reason: u32) {
            if reason & USN_REASON_FILE_DELETE != 0 {
                if !self.unplaced_files.remove(&file) && self.parent_path(parent).is_none() {
                    return;
                }
            } else if reason & USN_REASON_RENAME_OLD_NAME != 0 {
                let here = self.parent_path(parent).is_some();
                if self.left_from_here.len() >= MAX_DELETED {
                    self.left_from_here.clear();
                }
                self.left_from_here.insert(file, here);
                return;
            } else if reason & USN_REASON_RENAME_NEW_NAME != 0 {
                self.unplaced_files.remove(&file);
                if self.parent_path(parent).is_some() {
                    // Put back, or only renamed.
                    self.deleted.remove(&file);
                    return;
                }
                // Kept after this: the record comes again when the file is closed. Without one nothing is sent.
                if self.left_from_here.get(&file) != Some(&true) {
                    return;
                }
                match self.is_in_the_bin(parent) {
                    Some(true) => {}
                    Some(false) => return,
                    None => {
                        if self.unplaced_files.len() >= MAX_DELETED {
                            self.unplaced_files.clear();
                        }
                        self.unplaced_files.insert(file);
                        return;
                    }
                }
            } else {
                return;
            }
            if self.deleted.len() >= MAX_DELETED {
                self.deleted.clear();
            }
            self.deleted.insert(file);
        }

        /// Whether the folder `parent`, which is not under the sync root, is in the Recycle Bin, cached. `None`: it cannot
        /// be opened.
        fn is_in_the_bin(&mut self, parent: u64) -> Option<bool> {
            if self.outside.len() > 100_000 {
                self.outside.clear();
            }
            if let Some(known) = self.outside.get(&parent) {
                return *known;
            }
            // The place of deleted files answers the same with administrator rights, which can open it, as without.
            let is_bin = resolve(&self.root_dir, parent, FILE_FLAG_BACKUP_SEMANTICS)
                .filter(|at| !in_place_of_deleted(at))
                .map(|at| in_recycle_bin(&at));
            self.outside.insert(parent, is_bin);
            is_bin
        }

        /// The path under the sync root of the folder with file id `parent`, cached.
        pub(super) fn parent_path(&mut self, parent: u64) -> Option<PathBuf> {
            if self.parents.len() > 100_000 {
                self.parents.clear();
            }
            if let Some(known) = self.parents.get(&parent) {
                return known.clone();
            }
            let resolved = self.under_root(resolve(&self.root_dir, parent, FILE_FLAG_BACKUP_SEMANTICS));
            if resolved.as_deref().is_some_and(in_place_of_deleted) {
                // Nothing comes back from there; a program with administrator rights can open it, and answers the
                // same as one without.
                return None;
            }
            self.parents.insert(parent, resolved.clone());
            resolved
        }

        /// `full` (as the system spells it) as a path under the registered sync root; the root itself for
        /// the root. `None`: elsewhere.
        fn under_root(&self, full: Option<PathBuf>) -> Option<PathBuf> {
            let full = full?;
            let rel = full.strip_prefix(&self.canonical_root).ok()?;
            Some(if rel.as_os_str().is_empty() {
                self.sync_root.clone()
            } else {
                self.sync_root.join(rel)
            })
        }

        /// RC2-1: where the file or folder with id `file` is now, under the sync root, for a record that
        /// carries no name. One attribute-only open that follows no link and reads no data. `None`: gone,
        /// or elsewhere.
        fn own_path(&self, file: u64) -> Option<PathBuf> {
            self.under_root(resolve(
                &self.root_dir,
                file,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            ))
        }
    }

    impl ChangeFeed for UsnFeed {
        fn take(&mut self) -> Changes {
            let mut buf = vec![0u8; BUF];
            let mut paths = BTreeSet::new();
            let mut forget_parents = false;
            self.told_content = false;
            // RC2-1: nameless records by file id, so a file with many records in one take is opened once.
            let mut nameless: HashMap<u64, Option<PathBuf>> = HashMap::new();
            for _ in 0..MAX_READS_PER_TAKE {
                let Some(got) = self.read(&mut buf) else {
                    // Wrapped, deleted or reset journal: what happened in between is lost.
                    self.resync();
                    return Changes::Unknown;
                };
                if got < 8 {
                    self.resync();
                    return Changes::Unknown;
                }
                let next = i64::from_le_bytes(buf[0..8].try_into().unwrap());
                if got == 8 {
                    if forget_parents {
                        self.forget_places();
                    }
                    return if paths.is_empty() {
                        Changes::Nothing
                    } else {
                        Changes::Paths(paths)
                    };
                }
                let mut at = 8usize;
                while at + 60 <= got {
                    let rec = &buf[at..got];
                    let len = u32::from_le_bytes(rec[0..4].try_into().unwrap()) as usize;
                    if len < 60 || len > rec.len() {
                        break;
                    }
                    let major = u16::from_le_bytes(rec[4..6].try_into().unwrap());
                    if major == 2 {
                        let file = u64::from_le_bytes(rec[8..16].try_into().unwrap());
                        let parent = u64::from_le_bytes(rec[16..24].try_into().unwrap());
                        let reason = u32::from_le_bytes(rec[40..44].try_into().unwrap());
                        let attributes = u32::from_le_bytes(rec[52..56].try_into().unwrap());
                        let name_len = u16::from_le_bytes(rec[56..58].try_into().unwrap()) as usize;
                        let name_at = u16::from_le_bytes(rec[58..60].try_into().unwrap()) as usize;
                        if attributes & FILE_ATTRIBUTE_DIRECTORY != 0
                            && reason
                                & (USN_REASON_RENAME_OLD_NAME | USN_REASON_RENAME_NEW_NAME | USN_REASON_FILE_DELETE)
                                != 0
                        {
                            // A renamed or removed folder leaves stale paths for what is cached under it.
                            forget_parents = true;
                            self.note_folder(file, parent, reason);
                        } else if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
                            self.note_file(file, parent, reason);
                        }
                        if name_len == 0 {
                            // RC2-1: the read without administrator rights names no file. The file's own
                            // id says where it is; a file that is gone names the folder it was in.
                            let dir = self.parent_path(parent);
                            let own = match nameless.get(&file) {
                                Some(known) => known.clone(),
                                None => {
                                    let own = self.own_path(file);
                                    nameless.insert(file, own.clone());
                                    own
                                }
                            };
                            if let Some(path) = own.or(dir) {
                                self.told_content |= self.is_content(reason, &path);
                                paths.insert(path);
                            }
                        } else if name_at + name_len <= len
                            && let Some(dir) = self.parent_path(parent)
                        {
                            let name: Vec<u16> = rec[name_at..name_at + name_len]
                                .as_chunks::<2>()
                                .0
                                .iter()
                                .map(|c| u16::from_le_bytes(*c))
                                .collect();
                            let path = dir.join(String::from_utf16_lossy(&name));
                            self.told_content |= self.is_content(reason, &path);
                            paths.insert(path);
                        }
                    }
                    at += len;
                }
                self.next_usn = next;
                if forget_parents {
                    self.forget_places();
                    forget_parents = false;
                }
                if paths.len() > MAX_PATHS_PER_TAKE {
                    self.resync();
                    return Changes::Unknown;
                }
            }
            // More records than one take reads: walk everything and start from the present end.
            self.resync();
            Changes::Unknown
        }

        fn told_content(&self) -> bool {
            self.told_content
        }

        fn take_folders(&mut self) -> FolderChanges {
            self.unplaced.clear();
            std::mem::take(&mut self.folders)
        }

        fn take_deleted(&mut self) -> BTreeSet<u64> {
            std::mem::take(&mut self.deleted)
        }
    }

    fn query(handle: &std::fs::File) -> Option<JournalData> {
        let mut data = JournalData::default();
        let mut got = 0u32;
        // SAFETY: `data` outlives the synchronous call; its size is passed.
        unsafe {
            DeviceIoControl(
                HANDLE(handle.as_raw_handle()),
                FSCTL_QUERY_USN_JOURNAL,
                None,
                0,
                Some((&mut data as *mut JournalData).cast()),
                std::mem::size_of::<JournalData>() as u32,
                Some(&mut got),
                None,
            )
            .ok()?;
        }
        (got as usize >= std::mem::size_of::<JournalData>()).then_some(data)
    }

    /// The full path of the file or folder with NTFS file id `id` on the volume of `hint`.
    fn resolve(hint: &std::fs::File, id: u64, flags: FILE_FLAGS_AND_ATTRIBUTES) -> Option<PathBuf> {
        let descriptor = FILE_ID_DESCRIPTOR {
            dwSize: std::mem::size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: id as i64 },
        };
        // SAFETY: `descriptor` outlives the call; the returned handle is closed below.
        let handle = unsafe {
            OpenFileById(
                HANDLE(hint.as_raw_handle()),
                &descriptor,
                FILE_READ_ATTRIBUTES.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                flags,
            )
        }
        .ok()?;
        let mut buf = vec![0u16; 1024];
        // SAFETY: `handle` is open; `buf` is the output slice.
        let mut n = unsafe {
            GetFinalPathNameByHandleW(
                handle,
                &mut buf,
                GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0),
            )
        } as usize;
        if n > buf.len() {
            buf = vec![0u16; n];
            // SAFETY: as above, with the size the first call asked for.
            n = unsafe {
                GetFinalPathNameByHandleW(
                    handle,
                    &mut buf,
                    GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0),
                )
            } as usize;
        }
        // SAFETY: `handle` came from OpenFileById above and is closed once.
        let _ = unsafe { CloseHandle(handle) };
        (n > 0 && n <= buf.len()).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..n])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_client::ApiClient;
    use crate::state_db::StateDb;

    /// A feed that answers what the test told it.
    struct Told(std::collections::VecDeque<Changes>);

    impl ChangeFeed for Told {
        fn take(&mut self) -> Changes {
            self.0.pop_front().unwrap_or(Changes::Nothing)
        }
    }

    fn paths(names: &[&str]) -> Changes {
        Changes::Paths(names.iter().map(PathBuf::from).collect())
    }

    /// RC5-1: what the feed names between scans is held for the scan (none of it lost) and is the status signal
    /// until the scan takes it; a feed that cannot say is never a change waiting.
    #[test]
    fn gathered_changes_wait_for_the_scan_and_signal_until_taken() {
        let told = Told([paths(&["a"]), Changes::Nothing, paths(&["b"])].into());
        let mut feed = Gathered::new(Box::new(told));
        assert!(!feed.named());
        feed.gather();
        assert!(feed.named(), "the journal named a copied file: a change waits");
        feed.gather();
        assert!(feed.named(), "still waits: the scan has not looked");
        assert_eq!(feed.take(), paths(&["a", "b"]), "the scan gets all of it");
        assert!(!feed.named(), "taken");
        assert_eq!(feed.take(), Changes::Nothing);

        let mut none = Gathered::new(Box::new(NoFeed));
        none.gather();
        assert!(!none.named(), "no feed: never a change waiting");
        assert_eq!(none.take(), Changes::Unknown, "and the scan still walks everything");

        let mut gap = Gathered::new(Box::new(Told([paths(&["a"]), Changes::Unknown].into())));
        gap.gather();
        gap.gather();
        assert!(gap.named());
        assert_eq!(
            gap.take(),
            Changes::Unknown,
            "a gap after a change still asks for the full walk"
        );
    }

    struct Fixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
        db: Arc<StateDb>,
        bridge: EngineBridge,
    }

    fn fixture() -> Fixture {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sync-root");
        let state = temp.path().join("state");
        std::fs::create_dir_all(root.join("Photos/2026")).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        for (i, rel) in ["a.txt", "Photos/b.jpg", "Photos/2026/c.jpg", "Photos/2026/d.jpg"]
            .iter()
            .enumerate()
        {
            std::fs::write(root.join(rel), vec![b'x'; 10 + i]).unwrap();
        }
        let db = Arc::new(StateDb::open(state.join("state.db")).unwrap());
        // The first file list is in, so folders are scaffolded and no pass is owed for them.
        db.set_sync_cursor(1).unwrap();
        let api = Arc::new(ApiClient::new(
            "https://api.beebeeb.io".into(),
            "token".into(),
            [17u8; 32],
        ));
        let bridge = EngineBridge::new(&crate::identity::TEST, db.clone(), api);
        Fixture {
            _temp: temp,
            root,
            db,
            bridge,
        }
    }

    /// dc-166 red test: at 41,510 placeholders the idle scan did 4,300-4,600 file operations a second.
    /// With a feed that names no change, a tick after the first full walk looks at nothing.
    #[test]
    fn an_idle_tick_with_no_change_opens_no_file() {
        let f = fixture();
        let mut memo = ScanMemo::default();
        let mut feed = Told(Default::default());
        scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);
        assert!(memo.visited >= 6, "the first tick walks everything: {}", memo.visited);
        for _ in 0..3 {
            scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);
            assert_eq!(
                (memo.visited, memo.classified, memo.skipped),
                (0, 0, 0),
                "an idle tick opens nothing"
            );
        }
        // The backstop: once FULL_RECHECK_INTERVAL has passed, everything is walked again.
        memo.age_by(FULL_RECHECK_INTERVAL);
        scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);
        assert!(memo.visited >= 6, "the backstop walks everything: {}", memo.visited);
    }

    /// dc-174 red test: no full walk within 60 minutes of idle; a journal overflow walks at once.
    #[test]
    fn full_walk_is_hourly_and_an_overflow_walks_at_once() {
        let f = fixture();
        let mut memo = ScanMemo::default();
        let mut feed = Told(Default::default());
        scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);
        memo.age_by(Duration::from_secs(59 * 60));
        scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);
        assert_eq!(memo.visited, 0, "no full walk 59 minutes into idle");
        let mut feed = Told([Changes::Unknown].into());
        scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);
        assert!(
            memo.visited >= 6,
            "an overflow walks everything at once: {}",
            memo.visited
        );
        memo.age_by(Duration::from_secs(60 * 60));
        let mut feed = Told(Default::default());
        scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);
        assert!(memo.visited >= 6, "the hourly backstop walks");
    }

    /// A file the feed names is queued, and only it is looked at; a named folder is walked whole.
    #[test]
    fn a_named_change_is_all_a_tick_looks_at() {
        let f = fixture();
        let mut memo = ScanMemo::default();
        let mut feed = Told(Default::default());
        scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);

        let new = f.root.join("Photos/new.jpg");
        std::fs::write(&new, b"dropped by explorer").unwrap();
        feed.0.push_back(Changes::Paths([new.clone()].into()));
        scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);
        assert_eq!(memo.visited, 1);
        assert!(
            f.db.get_file_by_path("Photos/new.jpg").unwrap().is_some(),
            "the named file is queued"
        );

        std::fs::create_dir_all(f.root.join("Moved/in")).unwrap();
        std::fs::write(f.root.join("Moved/in/e.txt"), b"e").unwrap();
        std::fs::write(f.root.join("Moved/f.txt"), b"f").unwrap();
        // The folder and something under it named: the folder's walk covers both, each once.
        feed.0.push_back(Changes::Paths(
            [f.root.join("Moved"), f.root.join("Moved/f.txt")].into(),
        ));
        scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);
        assert_eq!(memo.visited, 4, "Moved, Moved/in, e.txt, f.txt");
        assert!(f.db.get_file_by_path("Moved/in/e.txt").unwrap().is_some());

        // Gone, engine-internal and outside paths are passed over.
        std::fs::create_dir_all(f.root.join(".beebeeb")).unwrap();
        std::fs::write(f.root.join(".beebeeb/state.db-wal"), b"w").unwrap();
        feed.0.push_back(Changes::Paths(
            [
                f.root.join("gone.txt"),
                f.root.join(".beebeeb/state.db-wal"),
                PathBuf::from("/elsewhere/x"),
            ]
            .into(),
        ));
        scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);
        assert_eq!(memo.visited, 0);
    }

    /// RC2-1: a new file in the top level that the feed names is queued like a nested one.
    #[test]
    fn root_level_new_file_named_by_the_feed_is_queued() {
        let f = fixture();
        let mut memo = ScanMemo::default();
        let mut feed = Told(Default::default());
        scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);

        let new = f.root.join("root-new.txt");
        std::fs::write(&new, b"dropped in the top level").unwrap();
        feed.0.push_back(Changes::Paths([new].into()));
        scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);
        assert_eq!(memo.visited, 1);
        assert!(
            f.db.get_file_by_path("root-new.txt").unwrap().is_some(),
            "the named top-level file is queued"
        );
    }

    /// RC2-1 red test: a feed that can only say "something in the sync root's top level" (a nameless
    /// journal record whose file cannot be resolved) names the root itself. The top level is listed, its
    /// new file queued once, and no subfolder is walked.
    #[test]
    fn root_level_new_file_is_queued_when_the_feed_names_the_root_itself() {
        let f = fixture();
        let mut memo = ScanMemo::default();
        let mut feed = Told(Default::default());
        scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);

        std::fs::write(f.root.join("root-new.txt"), b"dropped in the top level").unwrap();
        std::fs::write(f.root.join("root-two.txt"), b"and another").unwrap();
        feed.0.push_back(Changes::Paths(
            [f.root.clone(), f.root.join(""), f.root.join("root-two.txt")].into(),
        ));
        scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);
        assert!(f.db.get_file_by_path("root-new.txt").unwrap().is_some());
        assert!(f.db.get_file_by_path("root-two.txt").unwrap().is_some());
        assert_eq!(
            memo.visited, 3,
            "a.txt and the two new files, each once; nothing under Photos"
        );
    }

    /// RC2-1 red test on a real NTFS folder: every way the journal can be read (with administrator
    /// rights; without them on the volume or through the folder, where records carry no name) names a new
    /// file in the top level, written, copied in or renamed in, as it names a nested one. Before the fix
    /// the read without rights named `sub` and `newdir` and, for the top level, nothing.
    #[cfg(target_os = "windows")]
    #[test]
    fn root_level_new_files_are_named_by_every_way_of_reading_the_journal() {
        let mut opened = Vec::new();
        for way in 0..3 {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("sync-root");
            std::fs::create_dir_all(root.join("sub")).unwrap();
            let outside = temp.path().join("outside.txt");
            std::fs::write(&outside, b"made elsewhere").unwrap();
            let Ok(mut feed) = usn::UsnFeed::open_by(&root, Some(way)) else {
                continue;
            };
            opened.push(way);
            let _ = feed.take();
            std::fs::write(root.join("written.txt"), b"written").unwrap();
            std::fs::copy(&outside, root.join("copied.txt")).unwrap();
            std::fs::rename(&outside, root.join("renamed-in.txt")).unwrap();
            std::fs::write(root.join("sub/nested.txt"), b"nested").unwrap();
            std::fs::create_dir(root.join("newdir")).unwrap();
            std::fs::write(root.join("newdir/inside.txt"), b"inside").unwrap();
            std::fs::write(root.join("gone.txt"), b"gone").unwrap();
            std::fs::remove_file(root.join("gone.txt")).unwrap();
            let Changes::Paths(named) = feed.take() else {
                panic!("way {way}: the feed names paths");
            };
            for rel in [
                "written.txt",
                "copied.txt",
                "renamed-in.txt",
                "sub/nested.txt",
                "newdir/inside.txt",
            ] {
                assert!(
                    named.contains(&root.join(rel)),
                    "way {way}: {rel} is named in {named:?}"
                );
            }
            assert!(
                named.iter().all(|p| p.starts_with(&root)),
                "way {way}: nothing outside the root: {named:?}"
            );
            assert!(!feed.take_deleted().is_empty(), "way {way}: the deleted file is told by its id");
        }
        println!("RC2-1 ways of reading the journal opened here: {opened:?}");
        assert!(!opened.is_empty(), "no way of reading the journal opened");
    }

    /// win/094 on a real NTFS folder: a mark on a file (an attribute, its times) is named for the scan and the
    /// placeholder passes, but it is no change waiting: the status stays "Up to date". Before, each of them said
    /// "Checking" and the idle window was drawn for it. A write, a rename and a delete are a change waiting.
    #[cfg(target_os = "windows")]
    #[test]
    fn a_mark_on_a_file_is_named_but_is_no_change_waiting() {
        let mut opened = 0;
        for way in 0..3 {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("sync-root");
            std::fs::create_dir_all(root.join("sub")).unwrap();
            let file = root.join("sub/kept.txt");
            std::fs::write(&file, b"kept").unwrap();
            let Ok(feed) = usn::UsnFeed::open_by(&root, Some(way)) else {
                continue;
            };
            opened += 1;
            let mut feed = Gathered::new(Box::new(feed));
            let _ = feed.take();

            let mut marked = std::fs::metadata(&file).unwrap().permissions();
            marked.set_readonly(true);
            std::fs::set_permissions(&file, marked.clone()).unwrap();
            feed.gather();
            assert!(!feed.named(), "way {way}: an attribute is no change waiting");
            #[allow(clippy::permissions_set_readonly_false)]
            marked.set_readonly(false);
            std::fs::set_permissions(&file, marked).unwrap();
            let past = std::time::SystemTime::now() - Duration::from_secs(3600);
            std::fs::OpenOptions::new()
                .write(true)
                .open(&file)
                .unwrap()
                .set_modified(past)
                .unwrap();
            feed.gather();
            assert!(!feed.named(), "way {way}: nor are its times");
            let Changes::Paths(named) = feed.take() else {
                panic!("way {way}: the marks are still named");
            };
            assert!(named.contains(&file), "way {way}: the scan gets the path: {named:?}");

            std::fs::write(&file, b"changed").unwrap();
            feed.gather();
            assert!(feed.named(), "way {way}: a write waits for the scan");
            let _ = feed.take();
            std::fs::rename(&file, root.join("moved.txt")).unwrap();
            feed.gather();
            assert!(feed.named(), "way {way}: a rename waits for the scan");
            let _ = feed.take();
            std::fs::remove_file(root.join("moved.txt")).unwrap();
            feed.gather();
            assert!(feed.named(), "way {way}: a delete waits for the scan");
            let _ = feed.take();

            // The engine's own files are nothing the person changed.
            std::fs::create_dir_all(root.join(".beebeeb")).unwrap();
            let _ = feed.take();
            std::fs::write(root.join(".beebeeb/own"), b"own").unwrap();
            feed.gather();
            assert!(!feed.named(), "way {way}: the engine's own file");
        }
        assert!(opened > 0, "no way of reading the journal opened");
    }

    /// A folder that NTFS keeps for a program that still has it open is gone at the first read, and what is recorded when
    /// the program lets go says nothing else. Any other place that cannot be opened is a move.
    #[cfg(target_os = "windows")]
    #[test]
    fn only_the_place_of_deleted_folders_makes_a_rename_a_delete() {
        const RENAMED: u32 = 0x0000_2000;
        const DELETED: u32 = 0x0000_0200;
        const CLOSED: u32 = 0x8000_0000;
        // No folder has these ids.
        const FOLDER: u64 = 0x7ffe_7fff_ffff_fff0;
        const OTHER: u64 = 0x7ffe_7fff_ffff_fff1;
        const NOWHERE: u64 = 0x7ffe_7fff_ffff_fff2;
        let temp = tempfile::tempdir().unwrap();
        let mut feed = usn::UsnFeed::open(temp.path()).expect("the journal opens");

        feed.note_folder(FOLDER, usn::DELETED_BUT_OPEN, RENAMED);
        let first = feed.take_folders();
        assert_eq!(first.changes, [(FOLDER, FolderChange::Gone)]);
        assert!(!first.lost);
        feed.note_folder(FOLDER, usn::DELETED_BUT_OPEN, RENAMED | CLOSED);
        assert!(feed.take_folders().changes.is_empty(), "the same rename again is nothing new");
        feed.note_folder(FOLDER, usn::DELETED_BUT_OPEN, DELETED | CLOSED);
        assert_eq!(
            feed.take_folders().changes,
            [(FOLDER, FolderChange::Gone)],
            "the delete itself says the same of a folder that is not known any more"
        );

        feed.note_folder(OTHER, NOWHERE, RENAMED);
        assert_eq!(feed.take_folders().changes, [(OTHER, FolderChange::Moved)]);
    }

    /// A folder renamed into a folder the feed knows is a move, also when that folder carries the number NTFS uses
    /// for the place of deleted folders. A folder that is gone while a program has it open stays gone, also when
    /// that place can be opened.
    #[cfg(target_os = "windows")]
    #[test]
    fn a_known_folder_is_a_move_and_the_place_of_deleted_folders_is_gone() {
        const RENAMED: u32 = 0x0000_2000;
        const FOLDER: u64 = 0x7ffe_7fff_ffff_fff0;
        const OTHER: u64 = 0x7ffe_7fff_ffff_fff1;
        const THIRD: u64 = 0x7ffe_7fff_ffff_fff2;
        const FOURTH: u64 = 0x7ffe_7fff_ffff_fff3;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sync-root");
        let known_dir = root.join("own");
        std::fs::create_dir_all(&known_dir).unwrap();
        let mut feed = usn::UsnFeed::open(&root).expect("the journal opens");
        let (known, _) = crate::windows_cf::placeholders::folder_at(&known_dir).expect("the folder has an id");

        // The number belongs to a known folder: a move.
        feed.note_folder(FOLDER, known, RENAMED);
        assert_eq!(feed.take_folders().changes, [(FOLDER, FolderChange::Moved)]);

        // The number of the place of deleted folders is a folder the feed knows: a move as well.
        feed.parents.insert(usn::DELETED_BUT_OPEN, Some(known_dir));
        feed.note_folder(OTHER, usn::DELETED_BUT_OPEN, RENAMED);
        assert_eq!(feed.take_folders().changes, [(OTHER, FolderChange::Moved)]);
        feed.parents.remove(&usn::DELETED_BUT_OPEN);

        // The number does not belong to a known folder: gone.
        feed.note_folder(THIRD, usn::DELETED_BUT_OPEN, RENAMED);
        assert_eq!(feed.take_folders().changes, [(THIRD, FolderChange::Gone)]);

        // The place of deleted folders at the root of the volume can be opened: still gone, and its path is not
        // kept. Only a program with administrator rights opens it; without, the second number above stands for it.
        let letter = std::fs::canonicalize(&root)
            .unwrap()
            .components()
            .next()
            .and_then(|c| match c {
                std::path::Component::Prefix(p) => match p.kind() {
                    std::path::Prefix::VerbatimDisk(d) | std::path::Prefix::Disk(d) => Some(d as char),
                    _ => None,
                },
                _ => None,
            })
            .unwrap();
        let place = PathBuf::from(format!(r"{letter}:\$Extend\$Deleted"));
        if let Some((deleted, _)) = crate::windows_cf::placeholders::folder_at(&place) {
            let mut feed = usn::UsnFeed::open(&root).expect("the journal opens");
            assert_eq!(feed.parent_path(deleted), None);
            assert_eq!(feed.parents.get(&deleted).cloned().flatten(), None, "no path of it is kept");
            feed.note_folder(FOURTH, deleted, RENAMED);
            assert_eq!(feed.take_folders().changes, [(FOURTH, FolderChange::Gone)]);
        } else {
            feed.note_folder(FOURTH, usn::DELETED_BUT_OPEN, RENAMED);
            assert_eq!(feed.take_folders().changes, [(FOURTH, FolderChange::Gone)]);
        }
    }

    /// On a real NTFS folder: one that is deleted while it is open is gone before the handle is closed, through every way
    /// of reading the journal, and closing the handle makes nothing else of it.
    #[cfg(target_os = "windows")]
    #[test]
    fn a_folder_deleted_while_it_is_open_is_gone_before_it_is_closed() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

        let mut opened = 0;
        for way in 0..3 {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("sync-root");
            let folder = root.join("open");
            std::fs::create_dir_all(&folder).unwrap();
            let Ok(mut feed) = usn::UsnFeed::open_by(&root, Some(way)) else {
                continue;
            };
            opened += 1;
            let (id, _) = crate::windows_cf::placeholders::folder_at(&folder).expect("the folder has an id");
            let held = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
                .open(&folder)
                .unwrap();
            let _ = feed.take();
            let _ = feed.take_folders();
            // The feed names the folders of the whole volume.
            let told = |feed: &mut usn::UsnFeed| -> Vec<FolderChange> {
                assert_ne!(feed.take(), Changes::Unknown, "way {way}: the journal is read without a gap");
                let folders = feed.take_folders();
                assert!(!folders.lost, "way {way}: no folder change is lost");
                folders.changes.into_iter().filter(|(of, _)| *of == id).map(|(_, change)| change).collect()
            };

            std::fs::remove_dir(&folder).unwrap();
            assert_eq!(told(&mut feed), [FolderChange::Gone], "way {way}: gone while it is open");
            drop(held);
            assert!(
                told(&mut feed).iter().all(|change| *change == FolderChange::Gone),
                "way {way}: still gone when it is closed"
            );
        }
        assert!(opened > 0, "no way of reading the journal opened");
    }

    /// RC2-1 on a real NTFS folder, journal to queue: new files in the top level and in a subfolder are
    /// queued by the tick after they appear, through every way of reading the journal.
    #[cfg(target_os = "windows")]
    #[test]
    fn root_level_new_files_from_the_journal_are_queued() {
        for way in 0..3 {
            let f = fixture();
            let Ok(feed) = usn::UsnFeed::open_by(&f.root, Some(way)) else {
                continue;
            };
            let mut feed: Box<dyn ChangeFeed> = Box::new(feed);
            let mut memo = ScanMemo::default();
            scan_tick(&f.bridge, &f.root, &mut memo, feed.as_mut());
            // Whatever the first walk's own queueing left in the journal is taken here.
            scan_tick(&f.bridge, &f.root, &mut memo, feed.as_mut());

            for n in 0..18 {
                std::fs::write(f.root.join(format!("root-{n:02}.txt")), format!("top level {n}")).unwrap();
            }
            std::fs::write(f.root.join("Photos/nested-new.jpg"), b"nested").unwrap();
            scan_tick(&f.bridge, &f.root, &mut memo, feed.as_mut());
            for n in 0..18 {
                assert!(
                    f.db.get_file_by_path(&format!("root-{n:02}.txt")).unwrap().is_some(),
                    "way {way}: top-level file {n} is queued"
                );
            }
            assert!(
                f.db.get_file_by_path("Photos/nested-new.jpg").unwrap().is_some(),
                "way {way}: the nested file is queued"
            );
        }
    }

    /// A feed that cannot say walks everything, as does no feed at all.
    #[test]
    fn an_unknown_answer_walks_everything() {
        let f = fixture();
        let mut memo = ScanMemo::default();
        scan_tick(&f.bridge, &f.root, &mut memo, &mut NoFeed);
        let all = memo.visited;
        scan_tick(&f.bridge, &f.root, &mut memo, &mut NoFeed);
        assert_eq!(memo.visited, all);
        let mut feed = Told([Changes::Nothing, Changes::Unknown].into());
        scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);
        assert_eq!(memo.visited, 0);
        scan_tick(&f.bridge, &f.root, &mut memo, &mut feed);
        assert_eq!(memo.visited, all);
    }
}
